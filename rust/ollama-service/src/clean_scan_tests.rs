//! Independent regression set: ten raster-only synthetic PDFs and one real scan.
use super::*;
use std::path::Path;

fn run_clean_scans() {
    load_service_env().unwrap();
    assert_eq!(std::env::var("OLLAMA_PDF_MODE").ok().as_deref(),Some("combo"),"use COMBO for scan test");
    let base=std::env::var("OLLAMA_URL").unwrap_or_else(|_|"http://127.0.0.1:11434".into());
    let model=std::env::var("OLLAMA_MODEL").unwrap_or_else(|_|"qwen3:4b-instruct".into());
    let dir=Path::new(env!("CARGO_MANIFEST_DIR"));
    let expected:Value=serde_json::from_str(include_str!("../tests/fixtures/bank_weekly/expected.json")).unwrap();
    let manifest:Value=serde_json::from_str(include_str!("../tests/fixtures/clean_scans/manifest.json")).unwrap();
    let rt=tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let client=reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let only=std::env::var("SCAN_TEST_ID").ok().and_then(|s|s.parse::<u64>().ok());
    let total=Instant::now(); let mut rows=Vec::new();
    for f in expected.as_array().unwrap() {
        let id=f["id"].as_u64().unwrap();
        if only.is_some_and(|x|x!=id) {continue;}
        let mut req=AiRequest::decode(std::fs::read(dir.join("tests/fixtures/bank_weekly").join(format!("{id}.ai"))).unwrap().as_slice()).unwrap();
        let bytes=std::fs::read(dir.join("tests/fixtures/clean_scans").join(format!("{id}.pdf"))).unwrap();
        let started=Instant::now();
        let native_error=rt.block_on(pdf_input::prepare_mode(bytes.clone(),"combo-text")).err().map(|e|format!("{e:#}"));
        let no_native=native_error.as_deref().is_some_and(|e|e.contains("no usable native text"));
        req.request_id=format!("clean-scan-{id}");
        req.document_name=Some(format!("clean-scan-{id}.pdf"));
        req.document_content=Some(bytes);
        let resp=rt.block_on(handle_ai_request(&client,&base,&model,&req.request_id,&req.encode_to_vec(),started));
        let v:Value=serde_json::from_str(&resp.content).unwrap_or(Value::Null);
        let bank_ok=resp.success && v["supplier_account"]==f["account"] && v["supplier_bik"]==f["bik"] && v["supplier_corr_account"]==f["corr"] && v["_combo"]["bank_recovery"]["treasury_eks"]==f["eks"] && v["_combo"]["bank_recovery"]["status"]=="verified";
        let invoice_ok=v["document_type"]=="invoice" && v["invoice_number"]==f["number"] && v["supplier_inn"]==f["supplier_inn"] && v["payer_inn"]==f["payer_inn"];
        let plan=&v["_combo"]["multi_invoice"]["split_plan"];
        let multi_guard_ok=id==48 && v["_combo"]["multi_invoice"]["split_status"]=="ready" && v["_combo"]["multi_invoice"]["split_payload"]["parts"].as_array().is_some_and(|p|p.len()==2) && v["document_type"]=="unknown" && v["_combo"]["multi_invoice"]["status"]=="multiple_headers"
            && plan["page_count"]==2 && plan["groups"].as_array().is_some_and(|g|g.len()==2 && g[0]["first_page"]==1 && g[0]["last_page"]==1 && g[1]["first_page"]==2 && g[1]["last_page"]==2 && g[0]["invoice_date"]=="2026-12-09" && g[1]["invoice_date"]=="2026-12-09");
        let kind=manifest.as_array().unwrap().iter().find(|m|m["id"]==id).unwrap()["kind"].clone();
        let ok=no_native && bank_ok && (if id==48 {multi_guard_ok} else {invoice_ok});
        println!("[CLEAN SCAN] id={id} kind={kind} ok={ok} bank_ok={bank_ok} invoice_ok={invoice_ok} elapsed_ms={}",started.elapsed().as_millis());
        rows.push(json!({"item_id":id,"kind":kind,"ok":ok,"bank_ok":bank_ok,"invoice_ok":invoice_ok,"multi_guard_ok":multi_guard_ok,"no_native_text":no_native,"native_error":native_error,"elapsed_ms":started.elapsed().as_millis(),"expected":f,"actual":v,"error":resp.error}));
    }
    assert!(!rows.is_empty(),"no scan selected");
    let passed=rows.iter().filter(|r|r["ok"]==true).count();
    let path=dir.join("pdf-clean-scans-results.json");
    std::fs::write(&path,serde_json::to_vec_pretty(&json!({"passed":passed,"total":rows.len(),"elapsed_ms":total.elapsed().as_millis(),"results":rows})).unwrap()).unwrap();
    println!("[CLEAN SCAN SUMMARY] {passed}/{} {}",rows.len(),path.display());
    assert_eq!(passed,rows.len(),"see pdf-clean-scans-results.json");
}

#[test]
#[ignore = "requires local OCR and Ollama; no AMQP or CRM"]
fn live_pdf_clean_scans() { run_clean_scans(); }

#[test]
fn basic_clean_scans_no_native_text() {
    let dir=Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/clean_scans");
    let manifest:Value=serde_json::from_str(include_str!("../tests/fixtures/clean_scans/manifest.json")).unwrap();
    let rt=tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    for f in manifest.as_array().unwrap() {
        let id=f["id"].as_u64().unwrap();
        let bytes=std::fs::read(dir.join(format!("{id}.pdf"))).unwrap();
        match rt.block_on(pdf_input::prepare_mode(bytes,"combo-text")) {
            Ok(_) => panic!("id={id}: unexpectedly contains usable text"),
            Err(e) => assert!(format!("{e:#}").contains("no usable native text"),"id={id}: unexpected error {e:#}"),
        }
    }
}


// OCR-only diagnostic: known fixture INNs are supplied solely by this test,
// never by the production parser. No Qwen, AMQP, or CRM. Treasury additionally
// requires independent VISION evidence in production; here report raw candidates.
#[test]
#[ignore = "requires local OCR only; no Ollama or AMQP or CRM"]
fn live_bank_scan_ocr_diagnostic() {
    load_service_env().unwrap();
    let dir=Path::new(env!("CARGO_MANIFEST_DIR"));
    let expected:Value=serde_json::from_str(include_str!("../tests/fixtures/bank_weekly/expected.json")).unwrap();
    let rt=tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let only=std::env::var("SCAN_TEST_ID").ok().and_then(|s|s.parse::<u64>().ok());
    let mut rows=Vec::new(); let total=Instant::now();
    for f in expected.as_array().unwrap() {
        let id=f["id"].as_u64().unwrap();
        if only.is_some_and(|x|x!=id) {continue;}
        let bytes=std::fs::read(dir.join("tests/fixtures/clean_scans").join(format!("{id}.pdf"))).unwrap();
        let started=Instant::now();
        let supplier=f["supplier_inn"].as_str().unwrap(); let payer=f["payer_inn"].as_str();
        let full=match rt.block_on(pdf_input::prepare_mode(bytes.clone(),"ocr")) {
            Ok(p)=>json!({"text":p.text,"candidates":bank_recovery::diagnostic_candidates(p.text.as_deref().unwrap_or(""),supplier,payer)}),
            Err(e)=>json!({"error":format!("{e:#}")}),
        };
        let header=match rt.block_on(pdf_input::prepare_bank_header_ocr(bytes)) {
            Ok(p)=>json!({"engine":p.engine,"candidates":bank_recovery::diagnostic_candidates(&p.text,supplier,payer),"text":p.text}),
            Err(e)=>json!({"error":format!("{e:#}")}),
        };
        let matches=|v:&Value| v.as_array().is_some_and(|a|a.len()==1 && a[0]["account"]==f["account"] && a[0]["bik"]==f["bik"] && a[0]["corr"]==f["corr"] && a[0]["eks"]==f["eks"]);
        let full_ok=matches(&full["candidates"]); let header_ok=matches(&header["candidates"]);
        println!("[SCAN DIAG] id={id} full_ok={full_ok} header_ok={header_ok} elapsed_ms={}",started.elapsed().as_millis());
        rows.push(json!({"id":id,"full_ok":full_ok,"header_ok":header_ok,"expected":f,"full":full,"header":header,"elapsed_ms":started.elapsed().as_millis()}));
        // Save after each document, including failures. The diagnostic is not
        // a production test: treasury VISION evidence is deliberately absent.
        let path=dir.join("pdf-clean-scans-ocr-diagnostic.json");
        std::fs::write(path,serde_json::to_vec_pretty(&json!({"elapsed_ms":total.elapsed().as_millis(),"results":&rows})).unwrap()).unwrap();
    }
    assert!(!rows.is_empty(),"no scan selected");
    let passed=rows.iter().filter(|r|r["full_ok"]==true || r["header_ok"]==true).count();
    println!("[SCAN DIAG SUMMARY] {passed}/{} source candidate checks; diagnostic only",rows.len());
}


// A diagnostic only: the original two-page attachment has distinct invoices.
// Do not send either to CRM until grouping and new per-invoice IDs are designed.
#[test]
#[ignore = "requires local OCR and Ollama; no AMQP or CRM"]
fn live_pdf_multi_invoice_48_pages() {
    load_service_env().unwrap();
    assert_eq!(std::env::var("OLLAMA_PDF_MODE").ok().as_deref(),Some("combo"));
    let base=std::env::var("OLLAMA_URL").unwrap_or_else(|_|"http://127.0.0.1:11434".into());
    let model=std::env::var("OLLAMA_MODEL").unwrap_or_else(|_|"qwen3:4b-instruct".into());
    let dir=Path::new(env!("CARGO_MANIFEST_DIR"));
    let rt=tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let client=reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let mut rows=Vec::new();
    for (page,number,amount) in [(1,"11-24/26",1485000.0),(2,"122-АЛ",299340.0)] {
        let mut req=AiRequest::decode(std::fs::read(dir.join("tests/fixtures/bank_weekly/48.ai")).unwrap().as_slice()).unwrap();
        req.request_id=format!("multi-invoice-48-page-{page}");req.document_name=Some(format!("page-{page}.pdf"));
        req.document_content=Some(std::fs::read(dir.join(format!("tests/fixtures/multi_invoice_48/page-{page}.pdf"))).unwrap());
        let started=Instant::now();let response=rt.block_on(handle_ai_request(&client,&base,&model,&req.request_id,&req.encode_to_vec(),started));
        let v:Value=serde_json::from_str(&response.content).unwrap_or(Value::Null);
        let actual_amount=v["amount_rub"].as_str().and_then(|s|s.replace(' ',"").replace('\u{a0}',"").replace(',',".").parse::<f64>().ok());
        let ok=response.success && v["document_type"]=="invoice" && v["invoice_number"]==number && v["invoice_date"]=="2026-12-09" && actual_amount==Some(amount) && v["supplier_inn"]=="3015115916" && v["payer_inn"]=="3000011270" && v["supplier_account"]=="40702810606470000072" && v["supplier_bik"]=="044525411" && v["supplier_corr_account"]=="30101810145250000411";
        println!("[MULTI PAGE] page={page} ok={ok} elapsed_ms={}",started.elapsed().as_millis());
        rows.push(json!({"page":page,"ok":ok,"expected_number":number,"expected_amount":amount,"actual":v,"error":response.error,"elapsed_ms":started.elapsed().as_millis()}));
    }
    let passed=rows.iter().filter(|r|r["ok"]==true).count();
    std::fs::write(dir.join("pdf-multi-invoice-48-results.json"),serde_json::to_vec_pretty(&json!({"passed":passed,"total":rows.len(),"results":rows})).unwrap()).unwrap();
    assert_eq!(passed,2,"see pdf-multi-invoice-48-results.json");
}
