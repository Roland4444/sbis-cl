use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::StreamExt;
use lapin::{options::*, types::FieldTable};
use ollama_service::{wire::{AiRequest, AiResponse}, *};
use prost::Message;
use serde_json::{json, Value};
use std::time::{Duration, Instant};
mod combo;
mod bank_recovery;
mod pdf_split;
mod excel_invoice;
mod contract_chunk;

// Shared inference policy. Invoice/vision settings remain unchanged.
const INVOICE_NUM_CTX: u32 = 8_192;
const CONTRACT_NUM_CTX: u32 = 21_000;
const INVOICE_NUM_PREDICT: u32 = 2_048;
const CONTRACT_NUM_PREDICT: u32 = 2_048;
const CONTRACT_CHUNK_NUM_PREDICT: u32 = 2_048;
const OLLAMA_REPEAT_PENALTY: f64 = 1.15;
const OLLAMA_REPEAT_LAST_N: u32 = 128;
const OLLAMA_DEFAULT_TIMEOUT: u32 = 180;
const OLLAMA_MIN_TIMEOUT: u32 = 5;
const OLLAMA_MAX_TIMEOUT: u32 = 600;
const CONTRACT_REQUEST_PREFIX: &str = "contract-probe-";
const CONTRACT_PDF_TEXT_PREFIX: &str = "contract-pdf-text-";
const CONTRACT_CHUNK_REQUEST_MARKER: &str = "-chunk-";
const CONTRACT_TOTAL_TIMEOUT_MAX: u32 = 7_200;
const SERVICE_BUILD_TAG: &str = "v0.6.4-unified-document-text";

// Print only service configuration; never dump the whole process environment.
fn log_env(name: &str, default: Option<&str>) {
    match std::env::var(name) {
        Ok(value) => {
            println!("[CONFIG] {name}={value:?} (.env)");
        }
        Err(_) => println!("[CONFIG] {name}={} (default/unset)", default.unwrap_or("<unset>")),
    }
}

// URLs may contain passwords, tokens, webhook paths or sensitive query parameters.
// Log only scheme, host and explicit port, not userinfo, path or query.
fn log_endpoint(name: &str, default: Option<&str>) {
    let configured = std::env::var(name).ok();
    let source = if configured.is_some() { ".env" } else { "default/unset" };
    let safe = configured.as_deref().or(default)
        .map(|value| match reqwest::Url::parse(value) {
            Ok(url) => match url.host_str() {
                Some(host) => format!("{}://{}{} [credentials/path hidden]", url.scheme(), host,
                    url.port().map(|p| format!(":{p}")).unwrap_or_default()),
                None => "<configured; host unavailable; hidden>".into(),
            },
            Err(_) => "<configured; invalid URL; hidden>".into(),
        }).unwrap_or_else(|| "<unset>".into());
    println!("[CONFIG] {name}={safe} ({source})");
}

// Load service settings before starting the Tokio runtime.
// A missing setting cannot silently inherit a stale PowerShell value.
fn load_service_env() -> Result<()> {
    const SERVICE_KEYS: &[&str] = &["AMQP_URL", "OLLAMA_URL", "OLLAMA_MODEL", "OLLAMA_VISION_MODEL", "OLLAMA_PDF_MODE", "OCR_MODEL_DIR", "OCR_WORKERS", "COMBO_EXECUTION_MODE"];
    let mut settings = std::collections::HashMap::new();
    let entries = dotenvy::from_path_iter(".env")
        .map_err(|_| anyhow::anyhow!("Cannot open .env"))?;
    for entry in entries {
        let (key, value) = entry.map_err(|_| anyhow::anyhow!("Invalid .env syntax"))?;
        if settings.insert(key.clone(), value).is_some() {
            anyhow::bail!("Duplicate .env key: {key}");
        }
    }
    // Apply the parsed .env values with override semantics, only for this service.
    for &key in SERVICE_KEYS {
        match settings.get(key) {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }
    Ok(())
}

fn combo_execution_mode() -> Result<String> {
    let mode = std::env::var("COMBO_EXECUTION_MODE").unwrap_or_else(|_| "sequential".into());
    ensure!(matches!(mode.as_str(), "sequential" | "parallel_prepare"), "invalid COMBO_EXECUTION_MODE");
    Ok(mode)
}

fn main() -> Result<()> {
    load_service_env()?;
    start_service()
}

#[tokio::main]
async fn start_service() -> Result<()> {
    println!("[START] ollama-service {} cwd={:?}", env!("CARGO_PKG_VERSION"), std::env::current_dir()?);
    println!("[BUILD] tag={SERVICE_BUILD_TAG} pid={} exe={:?}",
        std::process::id(), std::env::current_exe()?);
    log_endpoint("AMQP_URL", None);
    log_endpoint("OLLAMA_URL", Some("http://127.0.0.1:11434"));
    log_env("OLLAMA_MODEL", Some("qwen3:4b-instruct"));
    log_env("OLLAMA_VISION_MODEL", Some("qwen3-vl:4b-instruct"));
    log_env("OLLAMA_PDF_MODE", Some("auto"));
    log_env("OCR_MODEL_DIR", Some("models/ocr"));
    log_env("OCR_WORKERS", Some("2"));
    log_env("COMBO_EXECUTION_MODE", Some("sequential"));
    combo_execution_mode()?;
    println!("[CONFIG] think=false stream=false invoice_num_ctx={INVOICE_NUM_CTX} contract_num_ctx={CONTRACT_NUM_CTX} invoice_num_predict={INVOICE_NUM_PREDICT} contract_num_predict={CONTRACT_NUM_PREDICT} chunk_num_predict={CONTRACT_CHUNK_NUM_PREDICT} repeat_penalty={OLLAMA_REPEAT_PENALTY} repeat_last_n={OLLAMA_REPEAT_LAST_N}");
    contract_chunk::log_config();
    let (aq, ar) = weekly_ai_queues()?;
    println!("[CONFIG] request_queue={aq} response_queue={ar} prefetch=1");
    let base = std::env::var("OLLAMA_URL")
        .unwrap_or_else(|_| "http://127.0.0.1:11434".into());
    let text_model = std::env::var("OLLAMA_MODEL")
        .unwrap_or_else(|_| "qwen3:4b-instruct".into());
    let mode = std::env::var("OLLAMA_PDF_MODE").unwrap_or_else(|_| "auto".into());
    ensure!(matches!(mode.as_str(), "auto" | "text" | "ocr" | "vision" | "combo"), "invalid OLLAMA_PDF_MODE");
    if matches!(mode.as_str(), "auto" | "ocr" | "combo") {
        let dir = std::path::PathBuf::from(
            std::env::var("OCR_MODEL_DIR").unwrap_or_else(|_| "models/ocr".into()),
        );
        local_ocr::ensure_models(&dir)?;
    }
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    println!("[START] text_model={text_model} pdf_mode={mode}");
    loop {
        if let Err(e) = run(&client, &base, &text_model).await {
            eprintln!("[AMQP ERROR] {e:#}; reconnecting");
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

async fn inference(c: &reqwest::Client, base: &str, text_model: &str, mut r: AiRequest, id: &str) -> Result<Value> {
    ensure!(r.request_id == id && !r.prompt.is_empty(), "invalid request");
    if id.starts_with(CONTRACT_PDF_TEXT_PREFIX) {
        ensure!(r.prompt == "extract-document-text" && r.json_schema.is_none()
            && r.document_mime.as_deref() == Some("application/pdf")
            && r.images.is_empty()
            && r.document_name.as_deref().is_some_and(|name| name.to_ascii_lowercase().ends_with(".pdf")),
            "invalid contract PDF extraction request");
        let bytes = r.document_content.take().context("missing contract PDF bytes")?;
        let started = Instant::now();
        let seconds = r.timeout_seconds.unwrap_or(1800).clamp(OLLAMA_MIN_TIMEOUT, CONTRACT_TOTAL_TIMEOUT_MAX);
        println!("[CONTRACT PDF TEXT START] id={id} bytes={} timeout_s={seconds}", bytes.len());
        // Await the bounded blocking worker instead of detaching it on timeout.
        // On expiry the producer stops rendering, joins its existing OCR workers.
        let text = pdf_input::prepare_contract_text(bytes, Duration::from_secs(u64::from(seconds))).await?;
        println!("[CONTRACT PDF TEXT DONE] id={id} chars={} elapsed_ms={}", text.chars().count(), started.elapsed().as_millis());
        transport_event("CONTRACT_PDF_TEXT_DONE", id, Some(started.elapsed().as_millis()), None);
        return Ok(json!({"message":{"content":text},"prompt_eval_count":0,"eval_count":0}));
    }
    // Contract probes carry full text. Never fall through to invoice/vision
    // routes if a contract request has incompatible fields.
    if id.starts_with(CONTRACT_REQUEST_PREFIX) {
        println!("[CONTRACT ROUTE] build={SERVICE_BUILD_TAG} pid={} id={id} prompt_chars={} document_content_bytes={:?} images={}",
            std::process::id(), r.prompt.chars().count(),
            r.document_content.as_ref().map(Vec::len), r.images.len());
        ensure!(r.document_content.is_none() && r.images.is_empty(),
            "[CONTRACT REVIEW] contract text route requires no document_content or images");
        ensure!(!id.contains(CONTRACT_CHUNK_REQUEST_MARKER),
            "[CONTRACT REVIEW] chunk IDs are internal to the service");
        let seconds = r.timeout_seconds.unwrap_or(OLLAMA_DEFAULT_TIMEOUT)
            .clamp(OLLAMA_MIN_TIMEOUT, CONTRACT_TOTAL_TIMEOUT_MAX);
        return tokio::time::timeout(
            Duration::from_secs(u64::from(seconds)),
            contract_chunk::recognize(c, base, text_model, &r, id),
        ).await.context("contract total request timeout")?;
    }
    if r.document_mime.as_deref() == Some("text/plain") {
        return excel_invoice::recognize(c, base, text_model, &mut r, id).await;
    }
    let mut basic_bank = false;
    if r.document_content.is_some() && r.document_mime.as_deref() == Some("application/pdf") {
        if let Some(raw) = r.json_schema.as_deref() {
            let mut schema: Value = serde_json::from_str(raw).context("invalid PDF schema")?;
            basic_bank = bank_recovery::basic_invoice(&schema);
            if basic_bank {
                bank_recovery::strengthen(&mut schema, &mut r.system_prompt);
                r.json_schema = Some(serde_json::to_string(&schema)?);
            }
        }
    }
    let mode = std::env::var("OLLAMA_PDF_MODE").unwrap_or_else(|_| "auto".into());
    if mode == "combo" && r.document_content.is_some() {
        let timeout = Duration::from_secs(r.timeout_seconds.unwrap_or(180).clamp(5,600) as u64);
        return tokio::time::timeout(timeout, combo_inference(c, base, text_model, &r, id))
            .await.context("combo total request timeout")?;
    }
    let mut prompt = r.prompt.clone();
    let mut images = r.images.clone();
    let mut bank_text = None;
    let mut bank_native = None;
    if let Some(bytes) = r.document_content.clone() {
        ensure!(images.is_empty(), "document_content and images cannot be combined");
        ensure!(r.document_mime.as_deref() == Some("application/pdf"), "unsupported document MIME");
        let prep_start = Instant::now();
        println!("[PDF START] id={id} file={:?} bytes={}", r.document_name.as_deref().unwrap_or(""), bytes.len());
        if basic_bank && mode != "text" {
            // Single-mode auto/vision can still have trustworthy native text.
            bank_native = pdf_input::prepare_mode(bytes.clone(), "combo-text").await.ok().and_then(|p| p.text);
        }
        let prepared = pdf_input::prepare(bytes).await?;
        let text_chars = prepared.text.as_ref().map_or(0, |t| t.chars().count());
        println!("[PDF DONE] id={id} elapsed_ms={} text_chars={} images={}",
            prep_start.elapsed().as_millis(), text_chars, prepared.images.len());
        if basic_bank { bank_text = prepared.text.clone(); }
        if let Some(text) = prepared.text {
            prompt.push_str("\n--- BEGIN UNTRUSTED DOCUMENT TEXT ---\n");
            prompt.push_str(&text);
            prompt.push_str("\n--- END UNTRUSTED DOCUMENT TEXT ---");
        }
        images = prepared.images;
    }
    let mut response = chat(c, base, text_model, &r, id, prompt, images).await?;
    if basic_bank {
        let content = response.pointer("/message/content").and_then(Value::as_str).context("missing invoice JSON")?;
        let mut fields: Value = serde_json::from_str(content).context("invalid invoice JSON")?;
        ensure!(fields.is_object(), "invoice result must be JSON object");
        // In auto mode some pages may have been OCR'ed: treat evidence as OCR
        // conservatively. Vision-only has no textual proof and goes to review.
        if mode == "text" { bank_recovery::apply(&mut fields, bank_text.as_deref(), None); }
        else if let Some(bytes)=r.document_content.as_ref() { recover_pdf_bank(&mut fields,bytes,bank_native.as_deref(),bank_text.as_deref(),id).await; }
        if r.document_content.is_some() {
            bank_recovery::guard_pdf_multiple_titles(&mut fields,bank_native.as_deref(),bank_text.as_deref());
            if let Some(bytes)=r.document_content.as_ref(){pdf_split::attach(&mut fields,bytes);}
        }
        response["message"]["content"] = json!(serde_json::to_string(&fields)?);
    }
    // Single-mode full requests use exactly the caller's schema keys. Missing
    // fields are explicit nulls; retain observed values for diagnostic output.
    if let Some(schema) = r.json_schema.as_deref() {
        let schema: Value = serde_json::from_str(schema).context("invalid request JSON Schema")?;
        let fields = combo::requested_fields(Some(&schema));
        if fields.iter().any(|k| k=="payer_name" || k=="supplier_name" || k=="vat_amount_rub") {
            let content = response.pointer("/message/content").and_then(Value::as_str).context("missing content")?;
            let value: Value = serde_json::from_str(content).context("invalid full invoice JSON")?;
            ensure!(value.is_object(), "invoice result must be JSON object");
            let result: serde_json::Map<String,Value> = fields.into_iter().map(|k| {
                let v = value.get(&k).cloned().unwrap_or(Value::Null);
                (k,v)
            }).collect();
            response["message"]["content"] = json!(serde_json::to_string(&result)?);
        }
    }
    Ok(response)
}

fn document_prompt(r: &AiRequest, text: Option<&str>) -> String {
    let mut prompt = r.prompt.clone();
    if let Some(text) = text {
        prompt.push_str("\n--- BEGIN UNTRUSTED DOCUMENT TEXT ---\n");
        prompt.push_str(text);
        prompt.push_str("\n--- END UNTRUSTED DOCUMENT TEXT ---");
    }
    prompt
}

fn requested_regex(text: &str, requested: &[String]) -> Value {
    let mut fields = combo::extract_full(text);
    if let Some(m) = fields.as_object_mut() { m.retain(|k,_| requested.contains(k)); }
    fields
}

// Recovery is deliberately separate from COMBO voting. Retry only on an
// actual scan with no verified source candidate; never undo another unresolved field.
async fn recover_pdf_bank(fields: &mut Value, bytes: &[u8], native: Option<&str>, ocr: Option<&str>, id: &str) {
    let debug=std::env::var("BANK_OCR_DEBUG").as_deref()==Ok("1");
    let before=if bank_recovery::should_retry_scan(fields,native,ocr) { Some(fields.clone()) } else { None };
    bank_recovery::apply(fields,native,ocr);
    if debug && native.is_none() && fields["_combo"]["bank_recovery"].is_object() { fields["_combo"]["bank_recovery"]["initial_ocr_text"]=json!(ocr); }
    if fields["_combo"]["bank_recovery"]["status"]!="unverified" { return; }
    let Some(mut retry)=before else { return; };
    let started=Instant::now();
    match pdf_input::prepare_bank_header_ocr(bytes.to_vec()).await {
        Ok(header)=> {
            bank_recovery::apply_header_retry(&mut retry,&header.text);
            let verified=retry["_combo"]["bank_recovery"]["status"]=="verified";
            if verified { *fields=retry; }
            fields["_combo"]["bank_recovery"]["header_retry"]=json!({"status":if verified {"verified"} else {"unverified"},"engine":header.engine,"elapsed_ms":started.elapsed().as_millis()});
            if debug { fields["_combo"]["bank_recovery"]["header_retry"]["text"]=json!(header.text); }
        },
        Err(e)=> fields["_combo"]["bank_recovery"]["header_retry"]=json!({"status":"error","error":format!("{e:#}"),"elapsed_ms":started.elapsed().as_millis()}),
    }
    if debug { fields["_combo"]["bank_recovery"]["initial_ocr_text"]=json!(ocr); }
    println!("[BANK HEADER RETRY] id={id} status={} elapsed_ms={}",fields["_combo"]["bank_recovery"]["status"],started.elapsed().as_millis());
}

async fn combo_inference(c: &reqwest::Client, base: &str, text_model: &str, r: &AiRequest, id: &str) -> Result<Value> {
    ensure!(r.images.is_empty(), "document_content and images cannot be combined");
    ensure!(r.document_mime.as_deref() == Some("application/pdf"), "unsupported document MIME");
    let bytes = r.document_content.as_ref().context("missing PDF")?;
    let schema: Option<Value> = r.json_schema.as_deref().map(serde_json::from_str).transpose().context("invalid request JSON Schema")?;
    let requested = combo::requested_fields(schema.as_ref());
    let full = requested.iter().any(|k| k=="payer_name" || k=="supplier_name" || k=="vat_amount_rub");
    println!("[COMBO SCHEMA] id={id} fields={} full={full}", requested.len());
    let mut results = Vec::new();
    let mut errors = serde_json::Map::new();
    let mut native_text = None;
    let mut native_missing_pages = Vec::new();
    let mut ocr_text = None;
    let mut prompt_tokens = 0u64;
    let mut completion_tokens = 0u64;
    let wall = Instant::now();
    let execution_mode = combo_execution_mode()?;
    println!("[COMBO EXECUTION] id={id} mode={execution_mode}");
    let parallel = execution_mode == "parallel_prepare";
    let mut cached_ocr = None;
    let mut cached_vision = None;
    // One GPU: TEXT -> OCR -> VISION HTTP calls stay sequential in both modes.
    // In parallel_prepare, only the CPU OCR/render pipeline overlaps TEXT.
    for method in ["text", "ocr", "vision"] {
        let branch_id = format!("{id}/{method}");
        let started = Instant::now();
        println!("[COMBO START] id={id} method={method}");
        let cached = match method {
            "ocr" => cached_ocr.take(),
            "vision" => cached_vision.take(),
            _ => None,
        };
        let branch = async {
            let outcome: Result<Value> = async {
            let prepared = match cached {
                Some(result) => result?,
                None => {
                    let prep_start = Instant::now();
                    let prepare_mode = if method == "text" { "combo-text" } else { method };
                    let result = pdf_input::prepare_mode(bytes.clone(), prepare_mode).await;
                    println!("[COMBO PREP] id={id} method={method} elapsed_ms={} success={}", prep_start.elapsed().as_millis(), result.is_ok());
                    result?
                }
            };
            if method == "text" {
                native_text = prepared.text.clone();
                native_missing_pages = prepared.native_missing_pages.clone();
            }
            if method == "ocr" { ocr_text = prepared.text.clone(); }
            let prompt = document_prompt(r, prepared.text.as_deref());
            let v = chat(c, base, text_model, r, &branch_id, prompt, prepared.images).await?;
            prompt_tokens = prompt_tokens.saturating_add(v["prompt_eval_count"].as_u64().unwrap_or(0));
            completion_tokens = completion_tokens.saturating_add(v["eval_count"].as_u64().unwrap_or(0));
            let content = v.pointer("/message/content").and_then(Value::as_str).context("missing content")?;
            let fields: Value = serde_json::from_str(content).context("invalid model JSON")?;
            ensure!(fields.is_object(), "invoice result must be JSON object");
            Ok(fields)
            }.await;
            println!("[COMBO DONE] id={id} method={method} elapsed_ms={} success={}", started.elapsed().as_millis(), outcome.is_ok());
            outcome
        };
        let outcome = if parallel && method == "text" {
            // join! polls both futures. prepare_mode and prepare_ocr_vision
            // execute their CPU work via spawn_blocking. No extra Qwen call.
            let (result, (ocr, vision)) = tokio::join!(branch, pdf_input::prepare_ocr_vision(bytes.clone(), id));
            cached_ocr = Some(ocr);
            cached_vision = Some(vision);
            result
        } else { branch.await };
        match outcome {
            Ok(fields) => { results.push((method.to_owned(), fields)); }
            Err(e) => { errors.insert(method.to_owned(), json!(format!("{e:#}"))); }
        }
    }
    // Regex is exactly one vote. Prefer native text; on a scan use OCR text.
    // Never count regex(text) and regex(ocr) as two votes.
    let regex_started = Instant::now();
    if let Some(text) = native_text.as_deref().or(ocr_text.as_deref()) {
        let fields = requested_regex(text, &requested);
        results.push(("regex".to_owned(), fields));
    } else { errors.insert("regex".into(), json!("no usable text")); }
    println!("[COMBO REGEX] id={id} elapsed_ms={}", regex_started.elapsed().as_millis());
    let mut merged = combo::merge_requested_context(&results, &errors, &requested, native_text.is_some(), |warning| {
        eprintln!("[COMBO WARNING] id={id} {warning}");
    });
    merged["_combo"]["regex_source"] = json!(if native_text.is_some() { "text" } else if ocr_text.is_some() { "ocr" } else { "none" });
    if !native_missing_pages.is_empty() {
        let warning = json!({
            "method": "text",
            "reasons": ["partial_native_text"],
            "pages": &native_missing_pages
        });
        eprintln!("[COMBO WARNING] id={id} {warning}");
        merged["_combo"]["native_missing_pages"] = json!(&native_missing_pages);
        if let Some(warnings) = merged["_combo"]["warnings"].as_array_mut() {
            warnings.push(warning);
        }
        if merged["_combo"]["decision"].as_str() == Some("consensus") {
            merged["_combo"]["decision"] = json!("accepted_with_warnings");
        }
    }
    if schema.as_ref().is_some_and(bank_recovery::basic_invoice) {
        recover_pdf_bank(&mut merged,bytes,native_text.as_deref(),ocr_text.as_deref(),id).await;
        bank_recovery::guard_pdf_multiple_titles(&mut merged,native_text.as_deref(),ocr_text.as_deref());
        println!("[BANK RECOVERY] id={id} status={} source={}", merged["_combo"]["bank_recovery"]["status"], merged["_combo"]["bank_recovery"]["source"]);
    }
    println!("[COMBO PIPELINE DONE] id={id} mode={execution_mode} elapsed_ms={}", wall.elapsed().as_millis());
    // Never print the base64 PDFs to the console.
    println!("[COMBO RESULT] id={id} {}", serde_json::to_string(&merged)?);
    pdf_split::attach(&mut merged,bytes);
    if merged["_combo"]["multi_invoice"]["split_status"].is_string(){
        println!("[PDF SPLIT] id={id} status={}",merged["_combo"]["multi_invoice"]["split_status"]);
    }
    Ok(json!({"message":{"content":serde_json::to_string(&merged)?},"prompt_eval_count":prompt_tokens,"eval_count":completion_tokens,"done":true,"done_reason":"stop"}))
}

async fn chat(
    c: &reqwest::Client,
    base: &str,
    text_model: &str,
    r: &AiRequest,
    id: &str,
    prompt: String,
    images: Vec<Vec<u8>>,
) -> Result<Value> {
    let prompt_chars = prompt.chars().count();
    let system_chars = r.system_prompt.chars().count();
    let image_count = images.len();
    let schema_chars = r.json_schema.as_ref().map_or(0, |s| s.chars().count());
    let is_contract = id.starts_with(CONTRACT_REQUEST_PREFIX);
    let is_chunk = is_contract && id.contains(CONTRACT_CHUNK_REQUEST_MARKER);
    if is_contract {
        ensure!(images.is_empty(), "[CONTRACT REVIEW] contract text chat does not accept images");
        contract_chunk::validate_chat_prompt(&prompt, is_chunk)?;
    }
    let (num_ctx, num_predict) = if is_chunk {
        (CONTRACT_NUM_CTX, CONTRACT_CHUNK_NUM_PREDICT)
    } else if is_contract {
        (CONTRACT_NUM_CTX, CONTRACT_NUM_PREDICT)
    } else {
        (INVOICE_NUM_CTX, INVOICE_NUM_PREDICT)
    };
    let document_mode = if is_chunk { "CONTRACT_CHUNK" } else if is_contract { "CONTRACT" } else { "INVOICE" };
    let mut user = json!({"role":"user","content":prompt});
    if !images.is_empty() {
        user["images"] = json!(images.iter().map(|b| STANDARD.encode(b)).collect::<Vec<_>>());
    }
    let inference_model = if images.is_empty() {
        text_model.to_owned()
    } else {
        std::env::var("OLLAMA_VISION_MODEL").unwrap_or_else(|_| "qwen3-vl:4b-instruct".into())
    };
    let timeout_secs = r.timeout_seconds.unwrap_or(OLLAMA_DEFAULT_TIMEOUT)
        .clamp(OLLAMA_MIN_TIMEOUT, OLLAMA_MAX_TIMEOUT) as u64;
    let mut payload = json!({
        "model": inference_model, "think": false, "stream": false,
        "messages": [{"role":"system","content":r.system_prompt},user],
        "options": {
            "temperature": r.temperature.unwrap_or(0.0),
            "num_ctx": num_ctx, "num_predict": num_predict,
            "repeat_penalty": OLLAMA_REPEAT_PENALTY, "repeat_last_n": OLLAMA_REPEAT_LAST_N
        }
    });
    if let Some(schema) = &r.json_schema {
        payload["format"] = serde_json::from_str(schema).context("invalid request JSON Schema")?;
    }
    println!("[OLLAMA START] id={id} mode={document_mode} model={} timeout_s={timeout_secs} prompt_chars={prompt_chars} system_chars={system_chars} schema_chars={schema_chars} images={image_count} think=false num_ctx={num_ctx} num_predict={num_predict} repeat_penalty={OLLAMA_REPEAT_PENALTY} repeat_last_n={OLLAMA_REPEAT_LAST_N}", payload["model"]);
    let http_start = Instant::now();
    let response = c.post(format!("{}/api/chat", base.trim_end_matches('/')))
        .timeout(Duration::from_secs(timeout_secs))
        .json(&payload).send().await
        .with_context(|| format!("Ollama transport error after {} ms", http_start.elapsed().as_millis()))?;
    let status = response.status();
    println!("[OLLAMA HTTP] id={id} status={status} elapsed_ms={}", http_start.elapsed().as_millis());
    if !status.is_success() {
        let error_body = response.text().await.unwrap_or_else(|_| "Unable to read Ollama error body".to_owned());
        eprintln!("[OLLAMA ERROR] id={id} mode={document_mode} status={status} num_ctx={num_ctx} prompt_chars={prompt_chars} elapsed_ms={} body={error_body}", http_start.elapsed().as_millis());
        anyhow::bail!("Ollama HTTP error: status={status}; num_ctx={num_ctx}; body={error_body}");
    }
    let v: Value = response.json().await.context("invalid Ollama JSON response")?;
    let content = v.pointer("/message/content").and_then(Value::as_str).context("missing model content")?;
    let prompt_tokens = v["prompt_eval_count"].as_u64().unwrap_or(0);
    let completion_tokens = v["eval_count"].as_u64().unwrap_or(0);
    let total_tokens = prompt_tokens.saturating_add(completion_tokens);
    let remaining_tokens = (num_ctx as u64).saturating_sub(total_tokens);
    let context_usage = total_tokens as f64 / num_ctx as f64 * 100.0;
    println!("[OLLAMA DONE] id={id} mode={document_mode} elapsed_ms={} prompt_tokens={prompt_tokens} completion_tokens={completion_tokens} total_tokens={total_tokens} num_ctx={num_ctx} remaining_tokens={remaining_tokens} context_usage={context_usage:.2}% done={} done_reason={}",
        http_start.elapsed().as_millis(), v["done"], v["done_reason"]);
    println!("[OLLAMA RESULT] id={id}\n{content}\n[OLLAMA RESULT END] id={id}");
    ensure!(v["done"].as_bool() == Some(true), "Ollama response did not complete");
    ensure!(v["done_reason"].as_str() != Some("length"), "Ollama generation reached token limit; result may be incomplete");
    ensure!(!content.trim().is_empty(), "Ollama returned empty content");
    Ok(v)
}

// Shared transport-independent request handler. RabbitMQ and direct tests
// execute the same protobuf decoding, validation, inference and response code.
async fn handle_ai_request(client: &reqwest::Client, base: &str, text_model: &str,
                           id: &str, body: &[u8], start: Instant) -> AiResponse {
    let mut r = AiResponse { request_id: id.to_owned(), ..Default::default() };
    match AiRequest::decode(body) {
        Err(_) => { r.error = Some("invalid protobuf".into()); }
        Ok(req) => {
            if req.request_id != id || req.prompt.is_empty() {
                r.error = Some("invalid request".into());
            } else {
                match inference(client, base, text_model, req, id).await {
                    Ok(v) => {
                        r.success = true;
                        r.content = v["message"]["content"].as_str().unwrap_or_default().into();
                        r.prompt_tokens = v["prompt_eval_count"].as_u64().unwrap_or(0);
                        r.completion_tokens = v["eval_count"].as_u64().unwrap_or(0);
                    }
                    Err(e) => {
                        r.error = Some(format!("AI preparation/inference failed: {e:#}"));
                        let reason = format!("{e:#}");
                        r.retryable = !(id.starts_with(CONTRACT_REQUEST_PREFIX) && reason.contains("[CONTRACT REVIEW]")
                            || id.starts_with(CONTRACT_PDF_TEXT_PREFIX) && reason.contains("manual review"));
                    }
                }
            }
        }
    }
    r.duration_ms = start.elapsed().as_millis() as u64;
    if r.encoded_len()>MAX_BODY && r.success {
        if let Ok(mut v)=serde_json::from_str::<Value>(&r.content){
            if let Some(m)=v["_combo"]["multi_invoice"].as_object_mut(){
                if m.remove("split_payload").is_some(){
                    m.insert("split_status".into(),json!("manual_review"));
                    m.insert("split_error".into(),json!("AiResponse exceeds transport limit"));
                    r.content=v.to_string();
                }
            }
        }
    }
    if let Some(error) = &r.error {
        eprintln!("[AI ERROR] id={id} elapsed_ms={} {error}", r.duration_ms);
    }
    println!("[AI DONE] id={id} success={} elapsed_ms={}", r.success, r.duration_ms);
    r
}

// Explicit replay mode uses a new AI-only queue pair. Normal queues unchanged.
fn weekly_ai_queues() -> Result<(String, String)> {
    match std::env::var("SBIS_WEEKLY_REPLAY_ID") {
        Err(std::env::VarError::NotPresent) => Ok((AQ.into(), AR.into())),
        Err(e) => Err(e.into()),
        Ok(id) => {
            ensure!(!id.is_empty() && id.len() <= 40 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'), "invalid replay ID");
            Ok((format!("relits.test1134.replay.{id}.ai.requests"), format!("relits.test1134.replay.{id}.ai.responses")))
        }
    }
}
async fn weekly_ai_topology(ch: &lapin::Channel, aq: &str, ar: &str) -> Result<()> {
    if aq == AQ && ar == AR { return topology(ch).await; }
    let opts = QueueDeclareOptions { durable: true, ..Default::default() };
    for q in [aq, ar] {
        let dead = format!("{q}.dead");
        ch.queue_declare(&dead, opts, FieldTable::default()).await?;
        let mut args = FieldTable::default();
        args.insert("x-dead-letter-exchange".into(), lapin::types::AMQPValue::LongString(lapin::types::LongString::from("")));
        args.insert("x-dead-letter-routing-key".into(), lapin::types::AMQPValue::LongString(lapin::types::LongString::from(dead)));
        ch.queue_declare(q, opts, args).await?;
    }
    Ok(())
}

// Transport-test timing: metadata only, no payloads or credentials.
fn transport_event(event: &str, id: &str, elapsed_ms: Option<u128>, bytes: Option<usize>) {
    use std::{io::Write, time::{SystemTime, UNIX_EPOCH}};
    let Ok(path) = std::env::var("SBIS_TRANSPORT_LOG") else { return; };
    let unix_ms = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
    let id = if id.len() <= 200 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') { id } else { "-" };
    let row = serde_json::json!({"unix_ms": unix_ms, "event": event, "id": id,
        "elapsed_ms": elapsed_ms, "bytes": bytes, "pid": std::process::id()});
    let result = std::fs::OpenOptions::new().create(true).append(true).open(path)
        .and_then(|mut file| file.write_all(format!("{row}\n").as_bytes()));
    if result.is_err() { eprintln!("[TRANSPORT] diagnostic write failed"); }
}

async fn run(client: &reqwest::Client, base: &str, text_model: &str) -> Result<()> {
    let conn = connect().await?;
    let ch = conn.create_channel().await?;
    let (aq, ar) = weekly_ai_queues()?;
    weekly_ai_topology(&ch, &aq, &ar).await?;
    let p = publisher(&conn).await?;
    ch.basic_qos(1, BasicQosOptions::default()).await?;
    let consumer_tag = format!("ollama-test-{}", std::process::id());
    let mut c = ch.basic_consume(&aq, &consumer_tag, BasicConsumeOptions::default(), FieldTable::default()).await?;
    println!("ollama-service listening on {aq} consumer={consumer_tag} build={SERVICE_BUILD_TAG}");
    while let Some(d) = c.next().await {
        let d = d?;
        let id = match request_meta(&d, "AiRequest", &ar) {
            Ok(id) => id,
            Err(e) => {
                eprintln!("[AMQP REJECT] {e:#}");
                d.nack(BasicNackOptions { requeue: false, ..Default::default() }).await?;
                continue;
            }
        };
        let start = Instant::now();
        println!("[AI RECEIVED] id={id} bytes={} redelivered={}", d.data.len(), d.redelivered);
        transport_event("REQUEST_RECEIVED", &id, None, Some(d.data.len()));
        let r = handle_ai_request(client, base, text_model, &id, &d.data, start).await;
        transport_event("PROCESS_END", &id, Some(start.elapsed().as_millis()), None);
        let publish_start = Instant::now();
        transport_event("RESPONSE_PUBLISH_BEGIN", &id, None, None);
        send(&p, &ar, "AiResponse", &id, &r.encode_to_vec()).await
            .with_context(|| format!("AI response publish failed id={id}"))?;
        transport_event("RESPONSE_PUBLISH_END", &id, Some(publish_start.elapsed().as_millis()), None);
        println!("[AMQP PUBLISHED] id={id} queue={ar} confirmed=true");
        let ack_start = Instant::now();
        transport_event("REQUEST_ACK_BEGIN", &id, None, None);
        d.ack(BasicAckOptions::default()).await
            .with_context(|| format!("AI request ACK failed id={id}"))?;
        transport_event("REQUEST_ACK_END", &id, Some(ack_start.elapsed().as_millis()), None);
        println!("[AMQP ACK] id={id}");
    }
    Ok(())
}

#[cfg(test)]
mod pdf_live_tests;

#[cfg(test)]
mod contract_route_tests;

#[cfg(test)]
mod clean_scan_tests;

#[cfg(test)]
mod unified_document_tests;
