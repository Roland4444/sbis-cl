//! Isolated AMQPS probe, using the existing ollama-service Lapin helpers.
use anyhow::{ensure, Context, Result};
use futures_util::StreamExt;
use lapin::{options::*, types::FieldTable};
use ollama_service::{publisher, request_meta, send};
use prost::Message;
use serde_json::json;
use std::{fs::OpenOptions, io::Write, time::{Duration, Instant, SystemTime, UNIX_EPOCH}};
use tokio::task::JoinSet;

const MODES: [&str; 4] = ["split-burst", "split-idle", "shared-burst", "shared-idle"];
#[derive(Clone, PartialEq, Message)]
struct Probe {
    #[prost(string, tag="1")]
    id: String,
    #[prost(uint32, tag="2")]
    delay_sec: u32,
    #[prost(bytes="vec", tag="3")]
    payload: Vec<u8>,
    #[prost(uint64, tag="4")]
    rust_received_wall_ms: u64,
    #[prost(uint64, tag="5")]
    rust_publish_wall_ms: u64,
    #[prost(uint64, tag="6")]
    rust_work_ms: u64,
}
fn wall_ms() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64 }
fn log(path: &std::path::Path, value: serde_json::Value) -> Result<()> {
    // One writer lock across all async cases; never log URLs or message contents.
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().map_err(|_| anyhow::anyhow!("log lock poisoned"))?;
    let mut f = OpenOptions::new().append(true).create(true).open(path)?;
    writeln!(f, "{}", value)?; f.flush()?; Ok(())
}
fn load_amqp() -> Result<()> {
    let mut url = None;
    for item in dotenvy::from_path_iter(".env").map_err(|_| anyhow::anyhow!("Cannot open .env"))? {
        let (key, value) = item.map_err(|_| anyhow::anyhow!("Invalid .env syntax"))?;
        if key == "AMQP_URL" { ensure!(url.is_none(), "Duplicate AMQP_URL"); url = Some(value); }
    }
    std::env::set_var("AMQP_URL", url.context("Missing AMQP_URL in .env")?);
    Ok(())
}
#[tokio::main]
async fn main() -> Result<()> {
    let run = std::env::args().nth(1).context("Usage: transport-probe RUN_ID")?;
    ensure!(!run.is_empty() && run.len() <= 32 && run.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'), "Invalid run ID");
    load_amqp()?;
    let root = std::path::PathBuf::from(format!("transport-probe/{run}"));
    std::fs::create_dir_all(&root)?;
    let logpath = root.join("rust.jsonl");
    OpenOptions::new().write(true).create_new(true).open(&logpath).context("Run ID already used or log unavailable")?;
    let prefix = format!("relits.test1134.transport.probe.{run}");
    let queue = format!("{prefix}.requests");
    let url = std::env::var("AMQP_URL")?; ensure!(url.starts_with("amqps://"), "AMQPS required"); let conn = lapin::Connection::connect(&url, lapin::ConnectionProperties::default()).await.map_err(|_| anyhow::anyhow!("AMQPS connection failed"))?;
    let ch = conn.create_channel().await?;
    ch.queue_declare(&queue, QueueDeclareOptions { exclusive: true, auto_delete: true, durable: false, ..Default::default() }, FieldTable::default()).await?;
    ch.basic_qos(4, BasicQosOptions::default()).await?;
    let mut publishers = Vec::new();
    for _ in MODES { publishers.push(publisher(&conn).await?); }
    let mut c = ch.basic_consume(&queue, "transport-probe", BasicConsumeOptions::default(), FieldTable::default()).await?;
    println!("[PROBE READY] queue={queue} log={}", logpath.display());
    let mut tasks = JoinSet::new();
    let mut seen = std::collections::HashSet::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(480);
    // All four cases can progress independently; one outstanding request per case.
    for _ in 0..12 {
        let d = tokio::time::timeout_at(deadline, c.next()).await.context("Probe receive deadline")?.context("Probe consumer closed")??;
        let started = Instant::now(); let received = wall_ms();
        let p = Probe::decode(d.data.as_slice())?;
        let (mode_index, mode, index) = MODES.iter().enumerate().find_map(|(mi, mode)| {
            (1..=3).find(|i| p.id == format!("{run}-probe-{mode}-{i}")).map(|i| (mi, *mode, i))
        }).context("Unexpected probe ID")?;
        let reply = format!("{prefix}.reply.{mode}");
        ensure!(request_meta(&d, "TransportProbeRequest", &reply)? == p.id, "Correlation ID mismatch");
        let expected = if mode.ends_with("idle") { [5,11,7][index-1] } else { 0 };
        ensure!(p.delay_sec == expected && p.payload.is_empty() && seen.insert(p.id.clone()), "Unexpected or duplicate probe request");
        log(&logpath, json!({"event":"REQUEST_RECEIVED","id":p.id,"unix_ms":received,"mode":mode,"delay_sec":expected}))?;
        let publisher = publishers[mode_index].clone(); let path = logpath.clone();
        tasks.spawn(async move {
            tokio::time::sleep(Duration::from_secs(u64::from(expected))).await;
            let mut r = Probe { payload: vec![90;4096], rust_received_wall_ms: received, ..p };
            r.rust_publish_wall_ms = wall_ms(); r.rust_work_ms = started.elapsed().as_millis() as u64;
            let pub_start = Instant::now();
            log(&path, json!({"event":"RESPONSE_PUBLISH_BEGIN","id":r.id,"unix_ms":r.rust_publish_wall_ms,"rust_work_ms":r.rust_work_ms}))?;
            send(&publisher, &reply, "TransportProbeResponse", &r.id, &r.encode_to_vec()).await?;
            log(&path, json!({"event":"RESPONSE_PUBLISH_END","id":r.id,"unix_ms":wall_ms(),"elapsed_ms":pub_start.elapsed().as_millis()}))?;
            d.ack(BasicAckOptions::default()).await?;
            log(&path, json!({"event":"REQUEST_ACK_END","id":r.id,"unix_ms":wall_ms()}))?;
            println!("[PROBE SENT] {}", r.id);
            Ok::<(), anyhow::Error>(())
        });
    }
    while let Some(result) = tokio::time::timeout_at(deadline, tasks.join_next()).await.context("Probe publish deadline")? { result??; }
    conn.close(200,"probe done").await?;
    println!("[PROBE DONE] 12/12 published and acknowledged; {}", logpath.display());
    Ok(())
}
