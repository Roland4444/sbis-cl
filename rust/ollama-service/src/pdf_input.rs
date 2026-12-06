//! PDF preparation belongs to AI service, not Lisp. No Python or pdftotext.
use anyhow::{bail, ensure, Context, Result};
use std::{path::PathBuf, time::Duration};
use tokio::process::Command;

pub struct PreparedPdf {
    pub text: Option<String>,
    pub images: Vec<Vec<u8>>,
}
const MAX_PDF:usize=7*1024*1024;
const MAX_PAGES:usize=8;
const MAX_TEXT_CHARS:usize=150_000;
const MAX_IMAGE_BYTES:usize=16*1024*1024;

pub async fn prepare(bytes:Vec<u8>)->Result<PreparedPdf> {
    ensure!(!bytes.is_empty() && bytes.len()<=MAX_PDF && bytes.starts_with(b"%PDF-"),"invalid/oversize PDF");
    let mode=std::env::var("OLLAMA_PDF_MODE").unwrap_or_else(|_|"text".into());
    ensure!(matches!(mode.as_str(),"text"|"auto"|"vision"),"invalid OLLAMA_PDF_MODE");
    if mode!="vision" {
        let copy=bytes.clone();
        // pdf-extract is an in-process Rust library. Run away from Tokio's I/O executor.
        // catch_unwind protects the broker consumer from parser panics, not native OOM.
        let result=tokio::task::spawn_blocking(move || {
            std::panic::catch_unwind(||pdf_extract::extract_text_from_mem(&copy).ok()).ok().flatten()
        }).await.context("PDF text extraction task failed")?;
        if let Some(text)=result {
            let chars=text.chars().count();
            if chars>MAX_TEXT_CHARS {bail!("PDF text too long for pilot; manual review");}
            if text.chars().filter(|c|c.is_alphanumeric()).count()>=80 {
                return Ok(PreparedPdf{text:Some(text),images:vec![]});
            }
        }
        if mode=="text" {bail!("PDF has no usable text; select a vision model and OLLAMA_PDF_MODE=auto/vision");}
    }
    render_pdf(bytes).await
}
async fn render_pdf(bytes:Vec<u8>)->Result<PreparedPdf> {
    let tmp=tempfile::tempdir().context("cannot create PDF temporary directory")?;
    let input=tmp.path().join("document.pdf");
    let output=tmp.path().join("page");
    tokio::fs::write(&input,bytes).await?;
    let program=std::env::var("PDFTOPPM").unwrap_or_else(|_|"pdftoppm".into());
    let last=(MAX_PAGES+1).to_string();
    let status=tokio::time::timeout(Duration::from_secs(90),
        Command::new(program).args(["-png","-scale-to","1800","-f","1","-l",&last])
            .arg(&input).arg(&output).kill_on_drop(true).output()).await
            .context("PDF rasterization timeout")?.context("pdftoppm missing or could not start")?;
    ensure!(status.status.success(),"PDF rasterization failed");
    let mut files:Vec<PathBuf>=std::fs::read_dir(tmp.path())?.filter_map(|r|r.ok().map(|x|x.path()))
        .filter(|p|p.extension().and_then(|x|x.to_str())==Some("png")&&p.file_name().and_then(|x|x.to_str()).is_some_and(|x|x.starts_with("page-"))).collect();
    files.sort();
    ensure!(!files.is_empty()&&files.len()<=MAX_PAGES,"empty or >8-page PDF; manual review, never truncate");
    let mut images=Vec::new();let mut total=0usize;
    for p in files {
        let size=tokio::fs::metadata(&p).await?.len() as usize;
        total=total.checked_add(size).context("image size overflow")?;
        ensure!(total<=MAX_IMAGE_BYTES,"PDF images exceed pilot limit");
        let b=tokio::fs::read(p).await?;
        ensure!(b.starts_with(b"\x89PNG\r\n\x1a\n"),"invalid page PNG");
        images.push(b);
    }
    Ok(PreparedPdf{text:None,images})
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn rejects_invalid_pdf(){assert!(super::prepare(vec![1,2,3]).await.is_err());}
}
