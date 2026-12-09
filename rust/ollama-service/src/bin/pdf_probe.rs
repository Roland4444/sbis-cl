use anyhow::{Context, Result};
use ollama_service::pdf_input;
#[tokio::main]
async fn main() -> Result<()> {
    if std::path::Path::new(".env").is_file() {
        dotenvy::from_path(".env")?;
    }
    let path = std::env::args_os()
        .nth(1)
        .context("usage: pdf_probe <PDF> [--show-text]")?;
    let show = std::env::args().skip(2).any(|s| s == "--show-text");
    let started = std::time::Instant::now();
    let result = pdf_input::prepare(std::fs::read(path)?).await?;
    if let Some(text) = result.text {
        println!("Text: {} characters", text.chars().count());
        if show {
            println!("{text}");
        }
    } else {
        println!("Vision: {} rendered pages", result.images.len());
    }
    println!("Elapsed: {:.2?}", started.elapsed());
    Ok(())
}
