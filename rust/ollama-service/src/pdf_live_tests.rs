//! Real PDF -> Protobuf -> production inference -> Protobuf response.
//! No RabbitMQ, Lisp, mock model, CRM or background service is started here.
use super::{handle_ai_request, load_service_env, combo_execution_mode};
use ollama_service::{local_ocr, wire::{AiRequest, AiResponse}};
use prost::Message;
use serde_json::{json, Value};
use std::{path::Path, sync::Mutex, time::Instant};

// A single GPU: no concurrent live requests, even if --test-threads is omitted.
static LIVE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy)]
enum Profile { Full, Basic }
impl Profile {
    fn files(self) -> (&'static str, &'static str, &'static str, u32, usize) {
        match self {
            Self::Full => (include_str!("../tests/fixtures/pdf_live/full.schema.json"),
                include_str!("../tests/fixtures/pdf_live/full.system.txt"),
                include_str!("../tests/fixtures/pdf_live/full.prompt.txt"), 600, 31),
            Self::Basic => (include_str!("../tests/fixtures/pdf_live/basic.schema.json"),
                include_str!("../tests/fixtures/pdf_live/basic.system.txt"),
                include_str!("../tests/fixtures/pdf_live/basic.prompt.txt"), 300, 18),
        }
    }
}

fn assert_fields(v: &Value, expected: &[(&str, Value)], failures: &mut Vec<String>) {
    for (field, want) in expected {
        if v.get(*field) != Some(want) {
            failures.push(format!("{field}: expected {want}, actual {:?}", v.get(*field)));
        }
    }
}
// Formatting differences in quotations, case and whitespace are immaterial.
// This helper is ONLY for assertions, never used to repair a model result.
fn canonical(s: &str) -> String {
    s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect()
}
fn assert_name(v: &Value, key: &str, want: &str, failures: &mut Vec<String>) {
    let expected = canonical(want);
    if v[key].as_str().map(canonical).as_deref() != Some(expected.as_str()) {
        failures.push(format!("{key}: expected {want}, actual {}", v[key]));
    }
}
fn assert_contains(v: &Value, key: &str, parts: &[&str], failures: &mut Vec<String>) {
    let actual = v[key].as_str().unwrap_or_default().to_lowercase();
    for part in parts {
        if !actual.contains(part.to_lowercase().as_str()) {
            failures.push(format!("{key}: missing {part:?}, actual {}", v[key]));
        }
    }
}

// Include preparation, inference, Protobuf roundtrip and assertions.
// Drop also runs during assertion unwinding, so failures retain their timing.
struct TestTimer<'a> {
    file: &'a str,
    profile: &'static str,
    started: Instant,
    mode: String,
}
impl Drop for TestTimer<'_> {
    fn drop(&mut self) {
        println!("[TEST TIME] file={} profile={} mode={} status={} elapsed_ms={} elapsed_sec={:.3}",
            self.file, self.profile, self.mode,
            if std::thread::panicking() { "FAILED" } else { "OK" },
            self.started.elapsed().as_millis(), self.started.elapsed().as_secs_f64());
        match process_peak_rss_bytes() {
            Some(n) => println!("[TEST MEMORY] file={} profile={} mode={} process_peak_rss_mib={:.1} scope=process_lifetime", self.file,self.profile,self.mode,n as f64/1048576.0),
            None => println!("[TEST MEMORY] process_peak_rss_mib=unavailable"),
        }
    }
}

// Windows peak working set of the current Rust test process, not GPU or Ollama.
#[cfg(windows)]
fn process_peak_rss_bytes() -> Option<u64> {
    #[repr(C)]
    struct Counters {
        cb: u32, page_fault_count: u32, peak_working_set_size: usize,
        working_set_size: usize, quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize, quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize, pagefile_usage: usize, peak_pagefile_usage: usize,
    }
    #[link(name="kernel32")]
    extern "system" { fn GetCurrentProcess() -> *mut std::ffi::c_void; }
    #[link(name="psapi")]
    extern "system" { fn GetProcessMemoryInfo(process: *mut std::ffi::c_void, counters: *mut Counters, cb: u32) -> i32; }
    let mut counters: Counters = unsafe { std::mem::zeroed() };
    counters.cb = std::mem::size_of::<Counters>() as u32;
    let size = counters.cb;
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) };
    if ok != 0 { Some(counters.peak_working_set_size as u64) } else { None }
}
#[cfg(target_os="linux")]
fn process_peak_rss_bytes() -> Option<u64> {
    let s = std::fs::read_to_string("/proc/self/status").ok()?;
    s.lines().find(|l| l.starts_with("VmHWM:"))?.split_whitespace().nth(1)?.parse::<u64>().ok()?.checked_mul(1024)
}
#[cfg(not(any(windows, target_os="linux")))]
fn process_peak_rss_bytes() -> Option<u64> { None }

fn run_pdf(file: &str, profile: Profile, etm: bool, two_pages: bool) {
    // Lock before timing: exclude waiting for another live test to finish.
    let _guard = LIVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut timer = TestTimer {
        file, profile: match profile { Profile::Full => "FULL", Profile::Basic => "BASIC" },
        started: Instant::now(), mode: "unconfigured".into(),
    };
    println!("[TEST VERSION] ollama-service={} file={file}", env!("CARGO_PKG_VERSION"));
    // Load the same .env with override semantics, before creating the runtime.
    // No broker connection is opened (AMQP_URL can be absent).
    load_service_env().expect("load ollama-service/.env");
    // This override is read by the test only; production .env remains authoritative.
    if let Ok(mode) = std::env::var("PDF_TEST_EXECUTION_MODE") {
        assert!(matches!(mode.as_str(), "sequential" | "parallel_prepare"), "invalid test execution mode");
        std::env::set_var("COMBO_EXECUTION_MODE", mode);
    }
    timer.mode = combo_execution_mode().expect("valid execution mode");
    println!("[TEST MODE] file={file} mode={} OCR_WORKERS={}", timer.mode, std::env::var("OCR_WORKERS").unwrap_or_else(|_| "2".into()));
    assert_eq!(std::env::var("OLLAMA_PDF_MODE").ok().as_deref(), Some("combo"),
        "live invoice regressions require OLLAMA_PDF_MODE=combo in .env");
    let base = std::env::var("OLLAMA_URL").unwrap_or_else(|_| "http://127.0.0.1:11434".into());
    let model = std::env::var("OLLAMA_MODEL").unwrap_or_else(|_| "qwen3:4b-instruct".into());
    let ocr_dir = std::path::PathBuf::from(std::env::var("OCR_MODEL_DIR").unwrap_or_else(|_| "models/ocr".into()));
    local_ocr::ensure_models(&ocr_dir).expect("OCR models unavailable");
    let (schema, system, prompt, timeout, field_count) = profile.files();
    let schema_json: Value = serde_json::from_str(schema).expect("valid Lisp schema snapshot");
    let properties = schema_json["properties"].as_object().expect("schema properties");
    assert_eq!(properties.len(), field_count);
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pdf_live").join(file);
    let pdf = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert!(pdf.starts_with(b"%PDF-"), "not an original PDF: {}", path.display());
    let id = format!("direct-{file}-{field_count}");
    // The prompts contain no correct answers, no expected INNs, and no hints
    // beyond the unknown metadata of the original standalone Lisp test.
    let request = AiRequest {
        request_id: id.clone(), system_prompt: system.into(), prompt: prompt.into(),
        json_schema: Some(schema.into()), timeout_seconds: Some(timeout),
        document_content: Some(pdf), document_mime: Some("application/pdf".into()),
        document_name: Some(file.into()), ..Default::default()
    };
    let body = request.encode_to_vec();
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let response = runtime.block_on(async {
        let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
        let start = Instant::now();
        let r = handle_ai_request(&client, &base, &model, &id, &body, start).await;
        let response_bytes = r.encode_to_vec();
        let decoded = AiResponse::decode(response_bytes.as_slice()).expect("valid response protobuf");
        println!("[DIRECT TEST] {file} fields={field_count} request_bytes={} response_bytes={} duration_ms={} roundtrip_ms={} (no AMQP)",
            body.len(), response_bytes.len(), decoded.duration_ms, start.elapsed().as_millis());
        decoded
    });
    save_response(&id, &timer.mode, &response);
    assert_eq!(response.request_id, id);
    assert!(response.success, "inference failed: {:?}", response.error);
    assert!(response.error.is_none());
    let v: Value = serde_json::from_str(&response.content).expect("valid invoice JSON");
    println!("[DIRECT RESULT] {file}\n{}", serde_json::to_string_pretty(&v).unwrap());
    verify_invoice(file, profile, etm, two_pages, &v);
}

fn verify_invoice(file: &str, profile: Profile, etm: bool, two_pages: bool, v: &Value) {
    let (schema, _, _, _, field_count) = profile.files();
    let schema_json: Value = serde_json::from_str(schema).expect("valid Lisp schema snapshot");
    let properties = schema_json["properties"].as_object().expect("schema properties");
    let mut failures = Vec::new();
    let required = schema_json["required"].as_array().expect("schema required");
    assert_eq!(required.len(), if matches!(profile, Profile::Full) {31} else {7});
    for key in required {
        let field = key.as_str().expect("required key");
        if v.get(field).is_none() { failures.push(format!("missing required schema key: {field}")); }
    }
    if matches!(profile, Profile::Basic) {
        let absent: Vec<_> = properties.keys().filter(|k| v.get(k.as_str()).map_or(true, Value::is_null)).collect();
        println!("[BASIC COVERAGE] available={}/{} absent_or_null={:?}", properties.len()-absent.len(),properties.len(),absent);
    }
    for field in v.as_object().expect("invoice object").keys() {
        if field != "_combo" && !properties.contains_key(field) { failures.push(format!("unexpected schema key: {field}")); }
    }
    let (number,date,amount,supplier,payer,account,bik,corr,kpp) = if etm {
        ("326/3332282520","2026-12-03","94495.10","7842224734","3000011270","40702810432000006277","044030786","30101810600000000786",json!("784201001"))
    } else {
        ("НФ-299","2026-12-01","122000.00","300902659079","3000013051","40802810410200000875","044525411","30101810145250000411",Value::Null)
    };
    assert_fields(&v, &[("document_type",json!("invoice")),("invoice_number",json!(number)),
        ("invoice_date",json!(date)),("amount_rub",json!(amount)),("currency",json!("RUB")),
        ("supplier_inn",json!(supplier)),("payer_inn",json!(payer))], &mut failures);
    // Both BASIC and FULL require the known bank numbers for these invoices.
    // Other BASIC optional fields may still be missing.
    let optional = [("supplier_account",json!(account)),("supplier_bik",json!(bik)),
        ("supplier_corr_account",json!(corr)),("supplier_kpp",kpp),
        ("cost_article",Value::Null),("handwritten_note",Value::Null)];
    for (field, want) in optional {
        if matches!(profile, Profile::Full) || matches!(field,"supplier_account"|"supplier_bik"|"supplier_corr_account") || v.get(field).is_some_and(|x| !x.is_null()) {
            assert_fields(&v, &[(field,want)], &mut failures);
        }
    }
    if v["_combo"]["classification"] != "invoice" {
        failures.push(format!("missing/incorrect classification: {}",v["_combo"]["classification"]));
    }
    let decision = v["_combo"]["decision"].as_str();
    if !matches!(decision, Some("accepted_with_warnings" | "consensus")) || v["_combo"]["unresolved"] != json!([]) {
        failures.push(format!("COMBO did not accept invoice: decision={decision:?}, unresolved={}",v["_combo"]["unresolved"]));
    }
    if v["_combo"]["regex_source"] != "text" { failures.push("REGEX did not use original native text".into()); }
    for method in ["text","ocr","vision","regex"] {
        if !v["_combo"]["methods"][method].is_object() {
            failures.push(format!("method {method} missing: {}",v["_combo"]["errors"][method]));
        }
    }
    if v["_combo"]["errors"] != json!({}) { failures.push(format!("method errors: {}",v["_combo"]["errors"])); }
    if two_pages {
        if v["_combo"]["native_missing_pages"] != json!([2]) { failures.push("expected only page 2 to lack usable native text".into()); }
    } else if v["_combo"]["native_missing_pages"].as_array().is_some_and(|p| !p.is_empty()) {
        failures.push("unexpected page without usable native text".into());
    }
    if matches!(profile, Profile::Full) {
        assert_fields(&v, &[("net_amount_rub",json!(if etm {"77455.00"} else {"122000.00"})),
            ("vat_amount_rub",json!(if etm {"17040.10"} else {"0.00"})),
            ("vat_rate",if etm {json!("22%")} else {Value::Null}),
            ("vat_status",json!(if etm {"taxable"} else {"exempt"})),
            ("payer_kpp",if etm {Value::Null} else {json!("300001001")}),
            ("payer_account",Value::Null),("payer_bik",Value::Null),
            ("payer_corr_account",Value::Null),("payer_bank",Value::Null),
            ("stated_contract_number",json!(if etm {"202/ЮАст1/4700-2025"} else {"38/26"})),
            ("stated_contract_date",json!(if etm {"2025-11-26"} else {"2026-09-01"}))], &mut failures);
        if etm {
            assert_name(&v,"supplier_name","АО ТД Электротехмонтаж",&mut failures);
            assert_name(&v,"payer_name","ООО СЗ РЭС-НАХИМОВА",&mut failures);
            assert_contains(&v,"supplier_bank",&["санкт-петербургский","альфа-банк"],&mut failures);
            assert_contains(&v,"supplier_address",&["191144","смольнинское","советская","44","6-н"],&mut failures);
            assert_contains(&v,"payer_address",&["414000","набережная 1 мая","121","5"],&mut failures);
            assert_contains(&v,"payment_purpose",&["326/3332282520","03.12.2026","970182963"],&mut failures);
            assert_contains(&v,"payment_description",&["прожектор","клемм","провод"],&mut failures);
        } else {
            assert_name(&v,"supplier_name","ИП Шишкин Кирилл Петрович",&mut failures);
            assert_name(&v,"payer_name","ООО СЗ РЭС-ЗВЕЗДНАЯ",&mut failures);
            assert_contains(&v,"supplier_bank",&["центральный","втб"],&mut failures);
            assert_contains(&v,"supplier_address",&["безжонова","76","151"],&mut failures);
            assert_contains(&v,"payer_address",&["414000","набережная 1 мая","121","5"],&mut failures);
            assert_fields(&v,&[("payment_purpose",Value::Null)],&mut failures);
            assert_contains(&v,"payment_description",&["размещение рекламы в декабре"],&mut failures);
        }
    }
    assert!(failures.is_empty(), "{file} ({field_count} fields): {} mismatches\n{}", failures.len(), failures.join("\n"));
}

// Live regressions are opt-in: cargo test never unexpectedly loads GPU models.
#[test]
#[ignore = "requires real local Ollama and OCR models; no RabbitMQ"]
fn live_pdf_etm_one_page_full() { run_pdf("file-128616-page1.pdf", Profile::Full, true, false); }
#[test]
#[ignore = "requires real local Ollama and OCR models; no RabbitMQ"]
fn live_pdf_etm_two_pages_full() { run_pdf("file-128616.pdf", Profile::Full, true, true); }
#[test]
#[ignore = "requires real local Ollama and OCR models; no RabbitMQ"]
fn live_pdf_nf299_full() { run_pdf("file-129640.pdf", Profile::Full, false, false); }
#[test]
#[ignore = "requires real local Ollama and OCR models; no RabbitMQ"]
fn live_pdf_etm_two_pages_basic() { run_pdf("file-128616.pdf", Profile::Basic, true, true); }
#[test]
#[ignore = "requires real local Ollama and OCR models; no RabbitMQ"]
fn live_pdf_nf299_basic() { run_pdf("file-129640.pdf", Profile::Basic, false, false); }

// Fast negative tests: malformed data and mismatched correlation ID must
// never reach the Ollama endpoint, even if the request contains a PDF.
#[tokio::test]
async fn direct_invalid_protobuf() {
    let c = reqwest::Client::new();
    let r = handle_ai_request(&c,"http://127.0.0.1:1","unused","bad-wire",&[0xff],Instant::now()).await;
    assert_eq!(r.request_id,"bad-wire");
    assert!(!r.success && !r.retryable && r.content.is_empty());
    assert_eq!(r.error.as_deref(),Some("invalid protobuf"));
}
#[tokio::test]
async fn direct_correlation_id_mismatch() {
    let c = reqwest::Client::new();
    let req = AiRequest { request_id:"wrong-id".into(), prompt:"test".into(), ..Default::default() };
    let r = handle_ai_request(&c,"http://127.0.0.1:1","unused","expected-id",&req.encode_to_vec(),Instant::now()).await;
    assert_eq!(r.request_id,"expected-id");
    assert!(!r.success && !r.retryable && r.content.is_empty());
    assert_eq!(r.error.as_deref(),Some("invalid request"));
}

// Compare the exact VISION input bytes. Requires local OCR models, no Ollama.
#[test]
#[ignore = "requires real OCR models; no Ollama or RabbitMQ"]
fn v063_shared_render_matches_sequential() {
    let _guard = LIVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    load_service_env().unwrap();
    let path=Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pdf_live/file-128616.pdf");
    let bytes=std::fs::read(path).unwrap();
    let rt=tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let expected=ollama_service::pdf_input::prepare_mode(bytes.clone(), "vision").await.unwrap();
        let (ocr,vision)=ollama_service::pdf_input::prepare_ocr_vision(bytes,"v063-cache-test").await;
        assert!(ocr.unwrap().text.is_some());
        let actual=vision.unwrap();
        assert_eq!(expected.images.len(),2);
        assert!(actual.images==expected.images,"shared VISION pixels/PNG differ from independent rendering");
    });
}

// Real responses from the previous local run. Do not replay old REGEX or
// final merged output: derive them again from the actual original PDF bytes.
#[tokio::test]
async fn replay_pdf_previous_model_results() {
    let cases: Value = serde_json::from_str(include_str!("../tests/fixtures/pdf_live/previous-model-results.json")).unwrap();
    assert_eq!(cases.as_array().expect("replay cases").len(), 5);
    println!("[TEST VERSION] ollama-service={} mode=offline",env!("CARGO_PKG_VERSION"));
    let mut failures = Vec::new();
    for case in cases.as_array().unwrap() {
        let file = case["file"].as_str().unwrap();
        let profile = if case["profile"] == "full" { Profile::Full } else { Profile::Basic };
        let started=Instant::now();
        let bytes = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pdf_live").join(file)).unwrap();
        let prepared = ollama_service::pdf_input::prepare_mode(bytes, "combo-text").await.unwrap();
        let schema: Value=serde_json::from_str(profile.files().0).unwrap();
        let requested=super::combo::requested_fields(Some(&schema));
        let regex=super::requested_regex(prepared.text.as_deref().unwrap(), &requested);
        println!("[REPLAY NATIVE] {file}\n{}\n[REPLAY REGEX] {}",prepared.text.as_deref().unwrap(),regex);
        let mut methods: Vec<_>=["text","ocr","vision"].into_iter().map(|m|(m.to_owned(),case["methods"][m].clone())).collect();
        methods.push(("regex".into(),regex));
        let mut merged=super::combo::merge_requested_context(&methods,&serde_json::Map::new(),&requested,true, |_| {});
        merged["_combo"]["regex_source"]=json!("text");
        if !prepared.native_missing_pages.is_empty() {
            let warning=json!({"method":"text","reasons":["partial_native_text"],"pages":prepared.native_missing_pages});
            merged["_combo"]["native_missing_pages"]=warning["pages"].clone();
            if let Some(warnings)=merged["_combo"]["warnings"].as_array_mut() { warnings.push(warning); }
            if merged["_combo"]["decision"] == "consensus" { merged["_combo"]["decision"]=json!("accepted_with_warnings"); }
        }
        if matches!(profile, Profile::Basic) {
            super::bank_recovery::apply(&mut merged, prepared.text.as_deref(), None);
        }
        println!("[REPLAY RESULT] {file}\n{}",serde_json::to_string_pretty(&merged).unwrap());
        let ok=std::panic::catch_unwind(||verify_invoice(file,profile,file.contains("128616"),file=="file-128616.pdf",&merged)).is_ok();
        if !ok { failures.push(format!("{file}/{}",case["profile"])); }
        println!("[TEST TIME] file={file} profile={} mode=offline status={} elapsed_ms={}",case["profile"],if ok {"OK"} else {"FAILED"},started.elapsed().as_millis());
    }
    assert!(failures.is_empty(),"replay mismatches: {}",failures.join(", "));
}

fn save_response(id: &str, mode: &str, response: &AiResponse) {
    let safe: String=id.chars().take(100).map(|c|if c.is_alphanumeric() || matches!(c,'-'|'_'|'.') {c} else {'_'}).collect();
    let dir=Path::new(env!("CARGO_MANIFEST_DIR")).join("pdf-test-output");
    std::fs::create_dir_all(&dir).expect("create report directory");
    let data=json!({"request_id":response.request_id,"success":response.success,"error":response.error,
        "duration_ms":response.duration_ms,"prompt_tokens":response.prompt_tokens,"completion_tokens":response.completion_tokens,
        "retryable":response.retryable,"content":serde_json::from_str::<Value>(&response.content).unwrap_or_else(|_|json!(response.content))});
    let path=dir.join(format!("result-{mode}-{safe}.json"));
    std::fs::write(&path,serde_json::to_vec_pretty(&data).unwrap()).expect("write result JSON");
    println!("[TEST FILE] {}",path.display());
}

// Standalone probe, not included in the five ground-truth regressions.
// Supports the exact serialized request exported by Lisp as well as a local PDF.
#[test]
#[ignore = "requires real local Ollama; invoke via run-pdf-test.sh --file or --request"]
fn direct_pdf_file() {
    let _guard=LIVE_LOCK.lock().unwrap_or_else(|e|e.into_inner());
    load_service_env().expect("load ollama-service/.env");
    let base=std::env::var("OLLAMA_URL").unwrap_or_else(|_|"http://127.0.0.1:11434".into());
    let model=std::env::var("OLLAMA_MODEL").unwrap_or_else(|_|"qwen3:4b-instruct".into());
    let (id,body,file,profile) = if let Ok(path)=std::env::var("DIRECT_PDF_REQUEST") {
        let body=std::fs::read(path).expect("read Lisp request protobuf");
        let r=AiRequest::decode(body.as_slice()).expect("decode exact Lisp AiRequest");
        (r.request_id,body,r.document_name.unwrap_or_else(||"Lisp AiRequest".into()),"WIRE")
    } else {
        let path=std::env::var("DIRECT_PDF_FILE").expect("set DIRECT_PDF_FILE");
        let name=Path::new(&path).file_name().unwrap().to_string_lossy().into_owned();
        let (p,label)=match std::env::var("DIRECT_PDF_PROFILE").as_deref() {Ok("basic")=>(Profile::Basic,"BASIC"),_=>(Profile::Full,"FULL")};
        let (schema,system,prompt,timeout,_)=p.files();
        let id=format!("direct-{name}-{label}");
        let r=AiRequest {request_id:id.clone(),system_prompt:system.into(),prompt:prompt.into(),json_schema:Some(schema.into()),timeout_seconds:Some(timeout),document_content:Some(std::fs::read(path).expect("read PDF")),document_mime:Some("application/pdf".into()),document_name:Some(name.clone()),..Default::default()};
        (id,r.encode_to_vec(),name,label)
    };
    if let Ok(mode) = std::env::var("PDF_TEST_EXECUTION_MODE") { std::env::set_var("COMBO_EXECUTION_MODE", mode); }
    let mode=combo_execution_mode().expect("valid execution mode");
    println!("[TEST VERSION] ollama-service={} file={file}",env!("CARGO_PKG_VERSION"));
    println!("[TEST MODE] file={file} mode={mode}");
    let _timer=TestTimer {file:&file,profile,started:Instant::now(),mode:mode.clone()};
    assert!(body.len()<=ollama_service::MAX_BODY,"AiRequest exceeds AMQP body limit");
    let runtime=tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let response=runtime.block_on(async {
        let client=reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
        let r=handle_ai_request(&client,&base,&model,&id,&body,Instant::now()).await;
        AiResponse::decode(r.encode_to_vec().as_slice()).expect("response protobuf roundtrip")
    });
    save_response(&id,&mode,&response);
    assert_eq!(response.request_id,id);
    assert!(response.success,"inference failed: {:?}",response.error);
    let v:Value=serde_json::from_str(&response.content).expect("JSON response");
    assert!(v.is_object());
    println!("[DIRECT RESULT] {file}\n{}",serde_json::to_string_pretty(&v).unwrap());
    println!("[DIRECT PROBE] no expected values; decision={}",v["_combo"]["decision"]);
}
