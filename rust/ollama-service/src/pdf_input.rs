//! Native PDF text extraction and rendering. OCR runs in-process, outside Tokio.
use crate::local_ocr;
use anyhow::{bail, ensure, Context, Result};
use image::{codecs::png::PngEncoder, ExtendedColorType, ImageEncoder};
use std::{path::PathBuf, time::Instant};

pub struct PreparedPdf {
    pub text: Option<String>,
    pub images: Vec<Vec<u8>>,
    // 1-based page numbers without usable native text in the COMBO text branch.
    pub native_missing_pages: Vec<usize>,
}
const MAX_PDF: usize = 7 * 1024 * 1024;
const MAX_PAGES: usize = 8;
const MAX_TEXT_CHARS: usize = 150_000;
const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;

pub async fn prepare(bytes: Vec<u8>) -> Result<PreparedPdf> {
    let mode = std::env::var("OLLAMA_PDF_MODE").unwrap_or_else(|_| "auto".into());
    prepare_mode(bytes, &mode).await
}

pub async fn prepare_mode(bytes: Vec<u8>, mode: &str) -> Result<PreparedPdf> {
    let mode = mode.to_owned();
    ensure!(!bytes.is_empty() && bytes.len() <= MAX_PDF && bytes.starts_with(b"%PDF-"),
        "invalid/oversize PDF");
    tokio::task::spawn_blocking(move || {
        std::panic::catch_unwind(|| prepare_sync(bytes, &mode))
            .map_err(|_| anyhow::anyhow!("PDF preparation panicked; manual review"))?
    }).await.context("PDF preparation task failed")?
}

fn usable_text(text: &str) -> bool {
    let count = text.chars().filter(|c| c.is_alphanumeric()).count();
    let invalid = text.chars().filter(|c| *c == '\u{fffd}' || ('\u{e000}'..='\u{f8ff}').contains(c)).count();
    count >= 80 && invalid.saturating_mul(20) <= count
}

// Cache compressed PNGs only; OCR keeps its existing bounded streaming queue.
// A cache overflow never changes the OCR result.
#[derive(Default)]
struct VisionCache {
    images: Vec<Vec<u8>>,
    bytes: usize,
    overflow: bool,
}
impl VisionCache {
    fn remember(&mut self, png: &[u8]) {
        if self.overflow { return; }
        if png.len() > MAX_IMAGE_BYTES.saturating_sub(self.bytes) {
            self.images.clear();
            self.bytes = 0;
            self.overflow = true;
            return;
        }
        self.bytes += png.len();
        self.images.push(png.to_vec());
    }
}

/// Prepare OCR and VISION together on a blocking worker, using exactly the
/// same rendering parameters as the individual methods. An OCR failure must
/// not suppress VISION; use its original independent preparation as fallback.
pub async fn prepare_ocr_vision(bytes: Vec<u8>, id: &str) -> (Result<PreparedPdf>, Result<PreparedPdf>) {
    let id = id.to_owned();
    if bytes.is_empty() || bytes.len() > MAX_PDF || !bytes.starts_with(b"%PDF-") {
        return (Err(anyhow::anyhow!("invalid/oversize PDF")), Err(anyhow::anyhow!("invalid/oversize PDF")));
    }
    let task = tokio::task::spawn_blocking(move || {
        let started = Instant::now();
        let mut cache = VisionCache::default();
        let ocr = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            prepare_sync_cached(bytes.clone(), "ocr", Some(&mut cache))
        })).map_err(|_| anyhow::anyhow!("OCR preparation panicked; manual review")).and_then(|r| r);
        println!("[COMBO PREP] id={id} method=ocr elapsed_ms={} success={}", started.elapsed().as_millis(), ocr.is_ok());
        let vision_started = Instant::now();
        let vision = if ocr.is_ok() && !cache.overflow && !cache.images.is_empty() {
            println!("[VISION CACHE] id={id} reused_pages={} bytes={}", cache.images.len(), cache.bytes);
            Ok(PreparedPdf { text: None, images: cache.images, native_missing_pages: vec![] })
        } else {
            // Free retained pages before re-rendering. Preserve the independent
            // VISION result even when OCR errors or the cache overflows.
            println!("[VISION CACHE] id={id} fallback=true overflow={}", cache.overflow);
            drop(cache);
            std::panic::catch_unwind(|| prepare_sync(bytes, "vision"))
                .map_err(|_| anyhow::anyhow!("VISION preparation panicked; manual review")).and_then(|r| r)
        };
        println!("[COMBO PREP] id={id} method=vision elapsed_ms={} success={} (shared render included in OCR preparation)", vision_started.elapsed().as_millis(), vision.is_ok());
        (ocr, vision)
    }).await;
    match task {
        Ok(pair) => pair,
        Err(e) => (Err(anyhow::anyhow!("OCR preparation task failed: {e}")), Err(anyhow::anyhow!("VISION preparation task failed: {e}"))),
    }
}

fn prepare_sync(bytes: Vec<u8>, mode: &str) -> Result<PreparedPdf> {
    prepare_sync_cached(bytes, mode, None)
}

fn prepare_sync_cached(bytes: Vec<u8>, mode: &str, mut vision_cache: Option<&mut VisionCache>) -> Result<PreparedPdf> {
    ensure!(matches!(mode, "auto" | "text" | "combo-text" | "ocr" | "vision"), "invalid OLLAMA_PDF_MODE");
    let pdf = hayro::hayro_syntax::Pdf::new(bytes.clone())
        .map_err(|e| anyhow::anyhow!("Hayro PDF parse failed: {e:?}"))?;
    let total = pdf.pages().len();
    ensure!(total > 0 && total <= MAX_PAGES, "empty or >8-page PDF; manual review, never truncate");

    let extracted = if matches!(mode, "auto" | "text" | "combo-text") {
        std::panic::catch_unwind(|| pdf_extract::extract_text_from_mem_by_pages(&bytes).ok())
            .ok().flatten().filter(|pages| pages.len() == total)
    } else { None };
    let mut texts = extracted.unwrap_or_else(|| vec![String::new(); total]);
    let missing: Vec<usize> = (0..total)
        .filter(|&i| matches!(mode, "ocr" | "vision") || !usable_text(&texts[i]))
        .collect();
    if missing.is_empty() {
        println!("[PDF] {total} page(s), native text only");
        return finish_text(texts);
    }
    if mode == "combo-text" {
        return finish_partial_native_text(texts, missing);
    }
    if mode == "text" {
        bail!("PDF has pages without usable text; use auto/ocr/vision");
    }

    let cache = hayro::RenderCache::new();
    let interpreter = hayro::hayro_interpret::InterpreterSettings::default();
    let settings = hayro::RenderSettings {
        force_image_interpolation: false,
        ..Default::default()
    };
    let render_page = |index: usize| -> Result<Vec<u8>> {
        let render_started = Instant::now();
        let page = pdf.pages().iter().nth(index).context("PDF page not found")?;
        let (width, height) = page.render_dimensions();
        let longest = (width as f64).max(height as f64);
        ensure!(longest.is_finite() && longest > 0.0, "invalid PDF page dimensions");
        // Default 144 DPI as in ID-Control; cap pathological page dimensions.
        let scale = (2.0_f64.min(2400.0 / longest)) as f32;
        let pixmap_settings = hayro::PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: hayro::vello_cpu::color::palette::css::WHITE,
        };
        let pixmap = hayro::render(page, &cache, &interpreter, &settings, &pixmap_settings);
        let mut png = Vec::new();
        PngEncoder::new(&mut png).write_image(
            pixmap.data_as_u8_slice(), pixmap.width() as u32, pixmap.height() as u32,
            ExtendedColorType::Rgba8,
        ).context("PNG encoding failed")?;
        ensure!(png.len() <= MAX_IMAGE_BYTES, "rendered page too large");
        println!("[PDF RENDER] method={mode} page={} elapsed_ms={} png_bytes={}", index+1, render_started.elapsed().as_millis(), png.len());
        Ok(png)
    };

    if mode == "vision" {
        let mut images = Vec::with_capacity(total);
        let mut size = 0usize;
        for i in missing {
            let png = render_page(i)?;
            size = size.checked_add(png.len()).context("image size overflow")?;
            ensure!(size <= MAX_IMAGE_BYTES, "PDF images exceed pilot limit");
            images.push(png);
        }
        println!("[PDF] {total} page(s), Hayro -> vision");
        return Ok(PreparedPdf { text: None, images, native_missing_pages: vec![] });
    }

    let model_dir = PathBuf::from(std::env::var("OCR_MODEL_DIR").unwrap_or_else(|_| "models/ocr".into()));
    let workers = std::env::var("OCR_WORKERS").unwrap_or_else(|_| "2".into())
        .parse::<usize>().context("invalid OCR_WORKERS")?;
    ensure!((1..=16).contains(&workers), "OCR_WORKERS must be 1..16");
    println!("[PDF] {total} page(s), {} need local OCR", missing.len());
    let ocr_started = Instant::now();
    let pages = local_ocr::recognize_stream(
        missing.len(), &model_dir, workers, None,
        |emit| {
            for (relative, &original) in missing.iter().enumerate() {
                let png = render_page(original)?;
                if let Some(cache) = vision_cache.as_deref_mut() { cache.remember(&png); }
                emit(relative, png)?;
            }
            Ok(())
        },
    )?;
    println!("[OCR PIPELINE] elapsed_ms={} (model load, rendering, recognition, worker joins)", ocr_started.elapsed().as_millis());
    for (index, page) in missing.into_iter().zip(pages) {
        // Never silently omit a failed or empty OCR page.
        ensure!(!page.text.trim().is_empty(), "OCR page {} empty; manual review", index + 1);
        println!("[OCR] page {} confidence={:?}", index + 1, page.confidence);
        texts[index] = page.text;
    }
    finish_text(texts)
}

// COMBO keeps native text from usable pages instead of dropping the entire
// branch. OCR and vision remain separate full-document branches.
fn finish_partial_native_text(mut texts: Vec<String>, missing: Vec<usize>) -> Result<PreparedPdf> {
    ensure!(missing.len() < texts.len(), "PDF has no usable native text");
    let total = texts.len();
    let pages: Vec<usize> = missing.iter().map(|&i| i + 1).collect();
    for i in missing {
        texts[i] = "[No usable native text on this page; see OCR/vision]".into();
    }
    println!("[PDF] {total} page(s), partial native text; missing native pages={pages:?}");
    let mut prepared = finish_text(texts)?;
    prepared.native_missing_pages = pages;
    Ok(prepared)
}

fn finish_text(texts: Vec<String>) -> Result<PreparedPdf> {
    let text = texts.into_iter().enumerate()
        .map(|(i, text)| format!("--- PAGE {} ---\n{}", i+1, text))
        .collect::<Vec<_>>().join("\n\n");
    ensure!(text.chars().count() <= MAX_TEXT_CHARS, "PDF text too long for pilot; manual review");
    Ok(PreparedPdf { text: Some(text), images: vec![], native_missing_pages: vec![] })
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn rejects_invalid_pdf() {
        assert!(super::prepare(vec![1,2,3]).await.is_err());
    }
    #[test]
    fn v063_vision_cache_limit_and_order() {
        let mut cache = super::VisionCache::default();
        cache.remember(&[1,2]);
        cache.remember(&[3]);
        assert_eq!(cache.images, vec![vec![1,2],vec![3]]);
        assert_eq!(cache.bytes, 3);
        cache.remember(&vec![0; super::MAX_IMAGE_BYTES]);
        assert!(cache.overflow && cache.images.is_empty());
        cache.remember(&[4]);
        assert!(cache.images.is_empty());
    }
    #[tokio::test]
    async fn v063_pair_rejects_bad_pdf() {
        let (ocr, vision) = super::prepare_ocr_vision(vec![1,2,3], "bad-pdf").await;
        assert!(ocr.is_err() && vision.is_err());
    }
    #[test]
    fn text_heuristic() {
        assert!(!super::usable_text("123"));
        assert!(super::usable_text(&"Счет на оплату. Поставщик. Покупатель. Сумма. ".repeat(5)));
        assert!(!super::usable_text(&format!("{}{}", "А".repeat(100), "\u{fffd}".repeat(30))));
    }
    #[test]
    fn combo_keeps_native_invoice_with_image_only_appendix() {
        let invoice = "Счет на оплату. Поставщик. Покупатель. Сумма. ".repeat(5);
        let result = super::finish_partial_native_text(
            vec![invoice.clone(), "Powered by TCPDF".into()], vec![1],
        ).unwrap();
        let text = result.text.unwrap();
        assert!(text.contains(&invoice));
        assert!(text.contains("--- PAGE 2 ---"));
        assert_eq!(result.native_missing_pages, vec![2]);
    }
    #[test]
    fn combo_does_not_invent_native_text_for_scans() {
        assert!(super::finish_partial_native_text(vec!["".into()], vec![0]).is_err());
    }
    #[test]
    fn page_order_is_preserved() {
        let result=super::finish_text(vec!["first".into(),"second".into()]).unwrap();
        assert_eq!(result.text.unwrap(),"--- PAGE 1 ---\nfirst\n\n--- PAGE 2 ---\nsecond");
    }

}
