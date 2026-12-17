//! Native PDF text extraction and rendering. OCR runs in-process, outside Tokio.
use crate::local_ocr;
use anyhow::{bail, ensure, Context, Result};
use image::{codecs::png::PngEncoder, ExtendedColorType, ImageEncoder};
use std::{path::PathBuf, time::{Duration, Instant}};

pub struct PreparedPdf {
    pub text: Option<String>,
    pub images: Vec<Vec<u8>>,
    // 1-based page numbers without usable native text in the COMBO text branch.
    pub native_missing_pages: Vec<usize>,
}
const MAX_PDF: usize = 7 * 1024 * 1024;
const MAX_PAGES: usize = 8;
const MAX_TEXT_CHARS: usize = 150_000;
// Contracts use the same PDF/OCR pipeline but feed the existing chunk recognizer.
// Do not use the invoice-specific 8-page cap for legal documents.
const MAX_CONTRACT_PAGES: usize = 128;
const MAX_CONTRACT_TEXT_CHARS: usize = 256_000;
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

/// Extract text only. No Qwen, invoice prompts, image-mode inference or CRM call.
pub async fn prepare_contract_text(bytes: Vec<u8>, timeout: Duration) -> Result<String> {
    ensure!(!bytes.is_empty() && bytes.len() <= MAX_PDF && bytes.starts_with(b"%PDF-"),
        "invalid/oversize PDF; manual review");
    let deadline = Instant::now().checked_add(timeout).context("invalid PDF extraction timeout")?;
    let prepared = tokio::task::spawn_blocking(move || {
        std::panic::catch_unwind(|| prepare_sync_cached_limits(
            bytes, "auto", None, MAX_CONTRACT_PAGES, MAX_CONTRACT_TEXT_CHARS, Some(deadline),
        )).map_err(|_| anyhow::anyhow!("PDF preparation panicked; manual review"))?
    }).await.context("contract PDF preparation worker failed")??;
    ensure!(prepared.images.is_empty() && prepared.native_missing_pages.is_empty(),
        "contract text extraction incomplete; manual review");
    prepared.text.context("no usable PDF text; manual review")
}

fn extraction_deadline(deadline: Option<Instant>) -> Result<()> {
    if let Some(deadline) = deadline {
        ensure!(Instant::now() < deadline, "PDF text extraction deadline exceeded");
    }
    Ok(())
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

fn prepare_sync_cached(bytes: Vec<u8>, mode: &str, vision_cache: Option<&mut VisionCache>) -> Result<PreparedPdf> {
    prepare_sync_cached_limits(bytes, mode, vision_cache, MAX_PAGES, MAX_TEXT_CHARS, None)
}

fn prepare_sync_cached_limits(bytes: Vec<u8>, mode: &str, mut vision_cache: Option<&mut VisionCache>,
                              max_pages: usize, max_text_chars: usize, deadline: Option<Instant>) -> Result<PreparedPdf> {
    extraction_deadline(deadline)?;
    ensure!(matches!(mode, "auto" | "text" | "combo-text" | "ocr" | "vision"), "invalid OLLAMA_PDF_MODE");
    let pdf = hayro::hayro_syntax::Pdf::new(bytes.clone())
        .map_err(|e| anyhow::anyhow!("Hayro PDF parse failed: {e:?}; manual review"))?;
    let total = pdf.pages().len();
    ensure!(total > 0 && total <= max_pages, "empty or >{max_pages}-page PDF; manual review, never truncate");

    let extracted = if matches!(mode, "auto" | "text" | "combo-text") {
        std::panic::catch_unwind(|| pdf_extract::extract_text_from_mem_by_pages(&bytes).ok())
            .ok().flatten().filter(|pages| pages.len() == total)
    } else { None };
    extraction_deadline(deadline)?;
    let mut texts = extracted.unwrap_or_else(|| vec![String::new(); total]);
    let missing: Vec<usize> = (0..total)
        .filter(|&i| matches!(mode, "ocr" | "vision") || !usable_text(&texts[i]))
        .collect();
    if missing.is_empty() {
        println!("[PDF] {total} page(s), native text only");
        return finish_text_limit(texts, max_text_chars);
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
        extraction_deadline(deadline)?;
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
    extraction_deadline(deadline)?;
    finish_text_limit(texts, max_text_chars)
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
    finish_text_limit(texts, MAX_TEXT_CHARS)
}
fn finish_text_limit(texts: Vec<String>, max_text_chars: usize) -> Result<PreparedPdf> {
    let text = texts.into_iter().enumerate()
        .map(|(i, text)| format!("--- PAGE {} ---\n{}", i+1, text))
        .collect::<Vec<_>>().join("\n\n");
    ensure!(text.chars().count() <= max_text_chars, "PDF text exceeds {max_text_chars} characters; manual review");
    Ok(PreparedPdf { text: Some(text), images: vec![], native_missing_pages: vec![] })
}


/// Second pass for a scan only. Render the first page at up to 288 DPI and
/// OCR two overlapping header regions, with long horizontal rules removed.
/// No changes to the ordinary full-document OCR or the shared vision cache.
pub struct BankHeaderOcr {
    pub text: String,
    pub engine: &'static str,
}

fn clean_header_rules(mut gray: image::GrayImage) -> image::GrayImage {
    let (w,h) = gray.dimensions();
    let mut mask = vec![false; (w as usize)*(h as usize)];
    let min_run = (w/22).max(48);
    for y in 0..h {
        let mut x=0;
        while x<w {
            if gray.get_pixel(x,y)[0]>=160 { x+=1; continue; }
            let start=x;
            while x<w && gray.get_pixel(x,y)[0]<160 { x+=1; }
            if x-start>=min_run {
                for yy in y.saturating_sub(1)..(y+2).min(h) {
                    let a=(yy*w+start.saturating_sub(1)) as usize;
                    let b=(yy*w+(x+1).min(w)) as usize;
                    mask[a..b].fill(true);
                }
            }
        }
    }
    for (p,erase) in gray.pixels_mut().zip(mask) {
        if erase { p[0]=255; }
    }
    gray
}

// Remove long vertical table rules without changing digits. This is used
// only on the wider retry crop; keep the proven narrow crop unchanged.
fn clean_vertical_rules(mut gray: image::GrayImage) -> image::GrayImage {
    let (w,h)=gray.dimensions();
    let min_run=(h/12).max(60);
    let mut mask=vec![false;(w as usize)*(h as usize)];
    for x in 0..w {
        let mut y=0;
        while y<h {
            if gray.get_pixel(x,y)[0]>=160 {y+=1;continue;}
            let start=y;
            while y<h && gray.get_pixel(x,y)[0]<160 {y+=1;}
            if y-start>=min_run {
                for yy in start..y {mask[(yy*w+x) as usize]=true;}
            }
        }
    }
    for (p,erase) in gray.pixels_mut().zip(mask) {if erase {p[0]=255;}}
    gray
}

fn bank_header_images(bytes: Vec<u8>) -> Result<Vec<Vec<u8>>> {
    ensure!(!bytes.is_empty() && bytes.len()<=MAX_PDF && bytes.starts_with(b"%PDF-"),"invalid/oversize PDF");
    let pdf=hayro::hayro_syntax::Pdf::new(bytes).map_err(|e|anyhow::anyhow!("Hayro PDF parse failed: {e:?}"))?;
    ensure!(pdf.pages().len()>0 && pdf.pages().len()<=MAX_PAGES,"empty or >8-page PDF");
    let page=pdf.pages().iter().next().context("missing first page")?;
    let (w,h)=page.render_dimensions();
    let longest=(w as f64).max(h as f64);
    ensure!(longest.is_finite() && longest>0.0,"invalid page dimensions");
    let scale=(4.0_f64.min(3600.0/longest)) as f32;
    let cache=hayro::RenderCache::new();
    let interpreter=hayro::hayro_interpret::InterpreterSettings::default();
    let settings=hayro::RenderSettings { force_image_interpolation:false, ..Default::default() };
    let pixmap=hayro::render(page,&cache,&interpreter,&settings,&hayro::PixmapSettings {
        x_scale:scale,y_scale:scale,bg_color:hayro::vello_cpu::color::palette::css::WHITE,
    });
    let rgba=image::RgbaImage::from_raw(pixmap.width() as u32,pixmap.height() as u32,pixmap.data_as_u8_slice().to_vec()).context("invalid bank retry image")?;
    let gray=image::DynamicImage::ImageRgba8(rgba).to_luma8();
    let (w,h)=gray.dimensions();
    ensure!(w>0 && h>0,"empty bank retry image");
    let mut images=Vec::new();
    // First crop avoids unrelated payer blocks; second handles right-hand cells.
    for (i,(cw,ch)) in [((w*78/100).max(1),(h*20/100).max(1)),(w,(h*55/100).max(1))].into_iter().enumerate() {
        let raw=image::imageops::crop_imm(&gray,0,0,cw,ch).to_image();
        let crop=if i==0 {clean_header_rules(raw)} else {clean_vertical_rules(raw)};
        let mut png=Vec::new();
        PngEncoder::new(&mut png).write_image(crop.as_raw(),cw,ch,ExtendedColorType::L8).context("bank header PNG")?;
        ensure!(png.len()<=MAX_IMAGE_BYTES,"bank header image too large");
        images.push(png);
    }
    Ok(images)
}

async fn tesseract_header(exe: &str, png: &[u8]) -> Result<String> {
    use tokio::io::AsyncWriteExt;
    use std::process::Stdio;
    tokio::time::timeout(std::time::Duration::from_secs(30),async {
        let mut child=tokio::process::Command::new(exe)
            .args(["stdin","stdout","-l","rus+eng","--psm","6"])
            .env("OMP_THREAD_LIMIT","2")
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
            .kill_on_drop(true).spawn().context("start BANK_OCR_TESSERACT")?;
        let mut input=child.stdin.take().context("Tesseract stdin")?;
        input.write_all(png).await.context("write header PNG")?;
        drop(input);
        let output=child.wait_with_output().await.context("wait Tesseract")?;
        ensure!(output.status.success(),"Tesseract header OCR failed: {}",String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).context("Tesseract output not UTF-8")
    }).await.context("Tesseract header OCR timeout")?
}

pub async fn prepare_bank_header_ocr(bytes: Vec<u8>) -> Result<BankHeaderOcr> {
    let images=tokio::task::spawn_blocking(move || {
        std::panic::catch_unwind(||bank_header_images(bytes))
            .map_err(|_|anyhow::anyhow!("bank header rendering panicked"))?
    }).await.context("bank header rendering task")??;
    let (texts,engine)=if let Ok(exe)=std::env::var("BANK_OCR_TESSERACT") {
        // Explicit opt-in; default uses the same local ONNX models as before.
        let mut texts=Vec::new();
        for png in &images { texts.push(tesseract_header(&exe,png).await?); }
        (texts,"tesseract")
    } else {
        let texts=tokio::task::spawn_blocking(move || -> Result<Vec<String>> {
            let dir=PathBuf::from(std::env::var("OCR_MODEL_DIR").unwrap_or_else(|_|"models/ocr".into()));
            let n=images.len();
            let pages=local_ocr::recognize_stream(n,&dir,1,None,|emit| {
                for (i,png) in images.into_iter().enumerate() { emit(i,png)?; }
                Ok(())
            })?;
            Ok(pages.into_iter().map(|p|p.text).collect())
        }).await.context("bank header ONNX task")??;
        (texts,"rapidocr")
    };
    let text=texts.into_iter().enumerate().map(|(i,t)|format!("--- PAGE {} ---\n{}",i+1,t)).collect::<Vec<_>>().join("\n\n");
    ensure!(!text.trim().is_empty() && text.chars().count()<=MAX_TEXT_CHARS,"empty/oversize bank header OCR");
    Ok(BankHeaderOcr {text,engine})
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
