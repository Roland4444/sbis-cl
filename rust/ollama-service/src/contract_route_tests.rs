//! Offline end-to-end route tests. Real AiRequest protobuf -> handler -> fake HTTP Ollama.
use super::*;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

const HEADER: &str = "Договор № TEST-1 от 19.11.2026";
const SCHEMA: &str = r###"{"type":"object","additionalProperties":false,"properties":{"document_type":{"type":"string","enum":["contract","supplement","specification","invoice","act","other","unknown"]},"own_number":{"type":["string","null"]},"own_date":{"type":["string","null"]},"base_number":{"type":["string","null"]},"base_date":{"type":["string","null"]},"subject":{"type":["string","null"]},"amount_rub":{"type":["string","null"]},"currency":{"type":["string","null"]},"payment_terms":{"type":["string","null"]},"valid_from":{"type":["string","null"]},"valid_to":{"type":["string","null"]}},"required":["document_type","own_number","own_date","base_number","base_date","subject","amount_rub","currency","payment_terms","valid_from","valid_to"]}"###;

fn long_request() -> AiRequest {
    let text = format!("{HEADER}\nПредмет: услуги.\n{}Общая сумма договора составляет 100 рублей. Предоплата. Договор действует с момента подписания до 30.01.2027.\n{}", "Условия исполнения обязательств.\n".repeat(520), "Условия исполнения обязательств.\n".repeat(3000));
    assert!(text.chars().count() > 100_000);
    AiRequest {
        request_id: "contract-probe-route-regression".into(),
        prompt: format!("--- BEGIN UNTRUSTED DOCUMENT TEXT ---\n{text}\n--- END UNTRUSTED DOCUMENT TEXT ---"),
        system_prompt: "Извлеки реквизиты договора.".into(),
        json_schema: Some(SCHEMA.into()),
        timeout_seconds: Some(20),
        ..Default::default()
    }
}

async fn read_payload(stream: &mut BufReader<TcpStream>) -> Value {
    let mut line = String::new();
    stream.read_line(&mut line).await.unwrap();
    assert!(line.starts_with("POST /api/chat "));
    let mut len = None;
    loop {
        line.clear();
        assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" { break; }
        if let Some((key, val)) = line.split_once(':') {
            if key.eq_ignore_ascii_case("content-length") {
                len = Some(val.trim().parse::<usize>().unwrap());
            }
        }
    }
    let mut bytes = vec![0; len.expect("Content-Length missing")];
    stream.read_exact(&mut bytes).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}


fn fake_answer(payload: &Value, subject_mode: u8) -> Value {
    let props = payload["format"]["properties"].as_object().unwrap();
    let prompt = payload["messages"][1]["content"].as_str().unwrap();
    let financial = prompt.contains("Общая сумма договора составляет 100 рублей");
    assert!(!props.contains_key("evidence"));
    let mut data = serde_json::Map::new();
    for key in props.keys() {
        let v = match key.as_str() {
            "document_type" => json!("contract"),
            "own_number" => json!("TEST-1"),
            "own_date" => json!("2026-11-19"),
            "subject" if (subject_mode == 0 && prompt.contains(HEADER)) || (subject_mode == 1 && financial) => json!("Услуги"),
            "amount_rub" if financial => json!("100.00"),
            "amount_scope" => json!(if financial {"fixed"} else {"unknown"}),
            "currency" if financial => json!("RUB"),
            "payment_terms" if financial => json!("Предоплата"),
            "valid_from_scope" => json!(if financial {"noncalendar"} else {"unknown"}),
            "valid_to" if financial => json!("2027-01-30"),
            "valid_to_scope" => json!(if financial {"date"} else {"unknown"}),
            _ => Value::Null,
        };
        data.insert(key.clone(), v);
    }
    json!({"message":{"content":Value::Object(data).to_string()},
        "done":true,"done_reason":"stop","prompt_eval_count":100,"eval_count":50})
}

async fn run_mock(subject_mode: u8) -> (Value, Vec<(usize, Vec<String>)>) {
    let req = long_request();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::<(usize, Vec<String>)>::new()));
    let recorded = Arc::clone(&seen);
    let server = tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let payload = read_payload(&mut socket).await;
            let prompt = payload["messages"][1]["content"].as_str().unwrap();
            let text = prompt.strip_prefix("--- BEGIN UNTRUSTED DOCUMENT TEXT ---\n")
                .unwrap().strip_suffix("\n--- END UNTRUSTED DOCUMENT TEXT ---").unwrap();
            let count = text.chars().count();
            let fields = payload["format"]["properties"].as_object().unwrap().keys().cloned().collect();
            recorded.lock().unwrap().push((count, fields));
            assert!(count <= 16_000);
            assert_eq!(payload["options"]["num_ctx"].as_u64(), Some(21_000));
            assert_eq!(payload["options"]["num_predict"].as_u64(), Some(2_048));
            let body = fake_answer(&payload, subject_mode).to_string();
            let response = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
            socket.get_mut().write_all(response.as_bytes()).await.unwrap();
            socket.get_mut().shutdown().await.unwrap();
        }
    });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let reply = handle_ai_request(&client, &base, "mock", &req.request_id,
        &req.encode_to_vec(), Instant::now()).await;
    server.abort();
    assert!(reply.success, "{:?}", reply.error);
    assert_eq!(reply.request_id, req.request_id);
    let counts = seen.lock().unwrap().clone();
    assert!(counts.iter().all(|(n,_)| *n <= 16_000));
    assert_eq!(reply.prompt_tokens, 100 * counts.len() as u64);
    let content: Value = serde_json::from_str(&reply.content).unwrap();
    assert_eq!(content["own_number"], "TEST-1");
    assert_eq!(content["own_date"], "2026-11-19");
    assert_eq!(content["document_type"], "contract");
    (content, counts)
}

#[tokio::test]
async fn long_protobuf_request_stops_after_two_chunks_when_full() {
    let (content, seen) = run_mock(1).await;
    assert_eq!(seen.len(), 2, "expected exactly two HTTP calls: {seen:?}");
    assert!(seen[0].1.iter().any(|k| k=="own_number"));
    assert!(!seen[1].1.iter().any(|k| k=="own_number" || k=="document_type" || k=="base_number"));
    assert_eq!(content["amount_rub"], "100.00");
    assert_eq!(content["valid_to"], "2027-01-30");
    assert!(content["valid_from"].is_null());
}

#[tokio::test]
async fn optional_missing_fields_stop_after_first_chunk() {
    let (content, seen) = run_mock(0).await;
    assert_eq!(seen.len(), 1);
    assert!(content["amount_rub"].is_null());
    assert!(content["payment_terms"].is_null());
    assert!(content["valid_to"].is_null());
}

#[tokio::test]
async fn unresolved_required_fields_continue_until_all_chunks_exhausted() {
    let (content, seen) = run_mock(2).await;
    assert!(seen.len() >= 5, "expected full scan: {seen:?}");
    assert!(content["subject"].is_null());
    assert!(seen[1..].iter().all(|(_, fields)| !fields.iter().any(|k| k=="own_number")));
}

#[tokio::test]
async fn direct_chat_cannot_send_full_long_contract() {
    let req = long_request();
    let client = reqwest::Client::new();
    let err = chat(&client, "http://127.0.0.1:1", "mock", &req, &req.request_id,
        req.prompt.clone(), vec![]).await.unwrap_err();
    assert!(err.to_string().contains("direct HTTP guard"));
}

#[tokio::test]
async fn contract_with_document_bytes_cannot_fall_through_to_invoice() {
    let mut req = long_request();
    req.document_content = Some(Vec::new());
    let client = reqwest::Client::new();
    let reply = handle_ai_request(&client, "http://127.0.0.1:1", "mock",
        &req.request_id, &req.encode_to_vec(), Instant::now()).await;
    assert!(!reply.success);
    assert!(!reply.retryable);
    assert!(reply.error.unwrap().contains("contract text route requires"));
}
