//! Physical PDF splitting belongs to ollama-service. No subprocesses or rasterization.
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use lopdf::Document;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const MAX_PDF: usize = 7 * 1024 * 1024;
// Existing Lisp AiResponse envelope limit is 8 MiB. Keep a margin for protobuf.
const MAX_JSON: usize = 7 * 1024 * 1024;
const MAX_PARTS_BYTES: usize = 5 * 1024 * 1024;

fn sha(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }
fn ranges(plan: &Value, actual_count: u32) -> Result<Vec<(u32,u32)>> {
    ensure!(plan["version"]==1 && (2..=8).contains(&actual_count) && plan["page_count"].as_u64()==Some(actual_count as u64), "split plan/page count mismatch");
    let groups=plan["groups"].as_array().context("missing split groups")?;
    ensure!((2..=actual_count as usize).contains(&groups.len()),"invalid group count");
    let mut next=1u32;
    let mut out=Vec::new();
    for group in groups {
        let a=group["first_page"].as_u64().context("missing first_page")?;
        let b=group["last_page"].as_u64().context("missing last_page")?;
        ensure!(a==next as u64 && a<=b && b<=actual_count as u64,"invalid/overlapping ranges");
        ensure!(group["invoice_number"].as_str().is_some_and(|s|!s.trim().is_empty()) && group["invoice_date"].as_str().is_some_and(|s|!s.trim().is_empty()),"missing source header");
        out.push((a as u32,b as u32));next=b as u32+1;
    }
    ensure!(next==actual_count+1,"split plan leaves pages uncovered");
    Ok(out)
}

fn split_payload(bytes:&[u8], plan:&Value) -> Result<Value> {
    ensure!(bytes.starts_with(b"%PDF-") && bytes.len()<=MAX_PDF,"invalid/oversize source PDF");
    let source=Document::load_mem(bytes).context("parse source PDF")?;
    ensure!(!source.is_encrypted(),"encrypted PDF requires manual review");
    let original_pages=source.get_pages();
    let count=u32::try_from(original_pages.len())?;
    let ranges=ranges(plan,count)?;
    ensure!(original_pages.keys().copied().eq(1..=count),"invalid source page numbering");
    let original=hayro::hayro_syntax::Pdf::new(bytes.to_vec()).map_err(|e|anyhow::anyhow!("source PDF validation: {e:?}"))?;
    ensure!(original.pages().len()==count as usize,"PDF parsers disagree on page count");
    let mut parts=Vec::new();let mut total=0usize;
    for (a,b) in ranges {
        let mut part=Document::load_mem(bytes).context("parse PDF for child")?;
        let remove:Vec<u32>=(1..=count).filter(|p|*p<a || *p>b).collect();
        part.delete_pages(&remove);
        let expected:Vec<_>=(a..=b).map(|p|original_pages[&p]).collect();
        ensure!(part.get_pages().values().copied().eq(expected.iter().copied()),"retained page identity/order mismatch");
        part.prune_objects();
        let mut output=Vec::new();
        part.save_to(&mut output).context("serialize child PDF")?;
        ensure!(output.starts_with(b"%PDF-") && output.len()<=MAX_PDF,"invalid/oversize child PDF");
        total=total.checked_add(output.len()).context("PDF size overflow")?;
        ensure!(total<=MAX_PARTS_BYTES,"split payload exceeds transport budget");
        let check=Document::load_mem(&output).context("reopen child PDF")?;
        ensure!(check.get_pages().len()==(b-a+1) as usize,"serialized PDF page count mismatch");
        let check=hayro::hayro_syntax::Pdf::new(output.clone()).map_err(|e|anyhow::anyhow!("child PDF validation: {e:?}"))?;
        ensure!(check.pages().len()==(b-a+1) as usize,"child renderer page count mismatch");
        parts.push(json!({"first_page":a,"last_page":b,"sha256":sha(&output),"pdf_base64":STANDARD.encode(output)}));
    }
    Ok(json!({"version":1,"producer":"ollama-service","source_sha256":sha(bytes),"parts":parts}))
}

/// Only an existing source-verified plan may cause splitting. The parent stays
/// unknown/manual_review; Lisp must not submit it to CRM. Incomplete/oversized
/// payloads are never returned as successful split artifacts.
pub fn attach(result:&mut Value, bytes:&[u8]) {
    let multi=&result["_combo"]["multi_invoice"];
    if multi["status"]!="multiple_headers" || !multi["split_plan"].is_object(){return;}
    let payload=std::panic::catch_unwind(std::panic::AssertUnwindSafe(||split_payload(bytes,&multi["split_plan"])))
        .map_err(|_|anyhow::anyhow!("PDF split panicked; manual review"))
        .and_then(|p|p);
    let multi=&mut result["_combo"]["multi_invoice"];
    match payload {
        Ok(payload)=>{multi["split_payload"]=payload;multi["split_status"]=json!("ready");},
        Err(e)=>{multi["split_status"]=json!("manual_review");multi["split_error"]=json!(format!("{e:#}"));return;}
    }
    if serde_json::to_vec(result).map_or(true,|v|v.len()>MAX_JSON){
        let multi=&mut result["_combo"]["multi_invoice"];
        multi.as_object_mut().expect("multi_invoice object").remove("split_payload");
        multi["split_status"]=json!("manual_review");multi["split_error"]=json!("response JSON exceeds transport budget");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    fn original()->&'static [u8]{include_bytes!("../tests/fixtures/clean_scans/48.pdf")}
    fn actual_plan()->Value{
        let text=include_str!("../tests/fixtures/multi_invoice_48/combined_actual_ocr.txt");
        let mut v=json!({"document_type":"invoice"});
        crate::bank_recovery::guard_pdf_multiple_titles(&mut v,None,Some(text));
        assert_eq!(v["document_type"],"unknown");v
    }
    fn render_page(bytes:Vec<u8>,i:usize)->(u32,u32,Vec<u8>){
        let pdf=hayro::hayro_syntax::Pdf::new(bytes).unwrap();
        let page=pdf.pages().iter().nth(i).unwrap();
        let cache=hayro::RenderCache::new();
        let interpreter=hayro::hayro_interpret::InterpreterSettings::default();
        let settings=hayro::RenderSettings{force_image_interpolation:false,..Default::default()};
        let pix=hayro::render(page,&cache,&interpreter,&settings,&hayro::PixmapSettings{x_scale:1.0,y_scale:1.0,bg_color:hayro::vello_cpu::color::palette::css::WHITE});
        (pix.width() as u32,pix.height() as u32,pix.data_as_u8_slice().to_vec())
    }
    #[test]
    fn basic_pdf_split_v10_wire(){
        let mut v=actual_plan();attach(&mut v,original());
        let m=&v["_combo"]["multi_invoice"];
        assert_eq!(m["split_status"],"ready","{}",m["split_error"]);
        let p=&m["split_payload"];assert_eq!(p["source_sha256"],sha(original()));
        let parts=p["parts"].as_array().unwrap();assert_eq!(parts.len(),2);
        for (i,p) in parts.iter().enumerate(){
            assert_eq!(p["first_page"],i+1);assert_eq!(p["last_page"],i+1);
            let bytes=STANDARD.decode(p["pdf_base64"].as_str().unwrap()).unwrap();assert_eq!(p["sha256"],sha(&bytes));
            let (w,h,pix)=render_page(bytes,0);let (ow,oh,opix)=render_page(original().to_vec(),i);
            assert_eq!((w,h),(ow,oh));assert!(pix==opix,"rendered page {} differs",i+1);
        }
        let path=Path::new(env!("CARGO_MANIFEST_DIR")).join("multi-invoice-rust-split.json");
        std::fs::write(&path,serde_json::to_vec(&v).unwrap()).unwrap();
        println!("[RUST PDF SPLIT] PASS: 2 PDFs, hashes, page render equality; {}",path.display());
    }
    #[test]
    fn basic_pdf_split_v10_reject_invalid(){
        let mut v=actual_plan();v["_combo"]["multi_invoice"]["split_plan"]["page_count"]=json!(3);attach(&mut v,original());
        assert_eq!(v["_combo"]["multi_invoice"]["split_status"],"manual_review");assert!(v["_combo"]["multi_invoice"]["split_payload"].is_null());
        let mut v=actual_plan();attach(&mut v,b"%PDF-invalid");assert_eq!(v["_combo"]["multi_invoice"]["split_status"],"manual_review");
        let mut v=actual_plan();v["_combo"]["multi_invoice"]["split_plan"]["groups"][1]["first_page"]=json!(1);attach(&mut v,original());assert_eq!(v["_combo"]["multi_invoice"]["split_status"],"manual_review");
    }
}
