use anyhow::{Result,bail};
use futures_util::StreamExt;
use lapin::{options::*,types::FieldTable};
use prost::Message;
use bitrix_service::{*,bitrix::{Bitrix,reply},invoice::InvoiceCreate};
use serde_json::json;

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
fn main() -> Result<()> {
    const SERVICE_KEYS: &[&str] = &["AMQP_URL", "DATABASE_URL", "BITRIX_WEBHOOK", "BITRIX_MODE", "ALLOW_TEST_WRITE", "MAPPING_FILE", "BITRIX_TEST_CATEGORY_ID", "BITRIX_TEST_STAGE_ID", "BITRIX_ALLOWED_PAYER_INNS"];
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
    start_service()
}

#[tokio::main]
async fn start_service() -> Result<()> {
    println!("[START] bitrix-service {} cwd={:?}", env!("CARGO_PKG_VERSION"), std::env::current_dir()?);
    log_endpoint("AMQP_URL", None);
    log_endpoint("DATABASE_URL", None);
    log_endpoint("BITRIX_WEBHOOK", None);
    log_env("BITRIX_MODE", Some("dry-run"));
    log_env("ALLOW_TEST_WRITE", None);
    log_env("MAPPING_FILE", Some("mapping/invoice.dsl"));
    log_env("BITRIX_TEST_CATEGORY_ID", None);
    log_env("BITRIX_TEST_STAGE_ID", None);
    log_env("BITRIX_ALLOWED_PAYER_INNS", None);
    println!("[CONFIG] request_queue={BQ} response_queue={BR} prefetch=1");
    let mode=std::env::var("BITRIX_MODE").unwrap_or_else(|_|"dry-run".into());
    if mode!="dry-run"&&mode!="test-write" {bail!("only dry-run/test-write allowed");}
    let dsl=std::fs::read_to_string(std::env::var("MAPPING_FILE").unwrap_or_else(|_|"mapping/invoice.dsl".into()))?;
    let target=mapping::target(&dsl)?;
    println!("[CONFIG] target entity={} category={} stage={} assigned_by={}", target.entity_type_id, target.category_id, target.stage_id, target.assigned_by_id);
    println!("[CONFIG] write_enabled={} ", mode == "test-write" && std::env::var("ALLOW_TEST_WRITE").as_deref() == Ok("YES"));
    let portal=if mode=="test-write"{Some(Bitrix::new(target.clone()).await?)}else{None};
    loop {if run(&dsl,&target,portal.as_ref()).await.is_err(){eprintln!("broker session failed; reconnecting");}tokio::time::sleep(std::time::Duration::from_secs(5)).await;}
}
async fn run(dsl:&str,target:&mapping::Target,portal:Option<&Bitrix>)->Result<()> {
    let conn=connect().await?;let ch=conn.create_channel().await?;topology(&ch).await?;
    let p=publisher(&conn).await?;ch.basic_qos(1,BasicQosOptions::default()).await?;
    let mut c=ch.basic_consume(BQ,"bitrix-test",BasicConsumeOptions::default(),FieldTable::default()).await?;
    println!("bitrix-service listening on {BQ}");
    while let Some(d)=c.next().await {let d=d?;
        let id=match request_meta(&d,"InvoiceCreate",BR){Ok(id)=>id,Err(_)=>{d.nack(BasicNackOptions{requeue:false,..Default::default()}).await?;continue;}};
        let r=match InvoiceCreate::decode(d.data.as_slice()).map_err(anyhow::Error::from).and_then(|i|{mapping::validate(&i)?;let f=mapping::render(dsl,&d.data,&i)?;Ok((i,f))}) {
            Err(e)=>reply(&id,"REJECTED",None,Some(e.to_string()),None),
            Ok((i,mut f))=>if let Some(b)=portal {match b.register(&id,&i,&d.data,f).await {Ok(r)=>r,Err(e)=>reply(&id,"RETRY_REQUIRED",None,Some(format!("{}; inspect operation and resubmit identical request",e)),None)}}else {
                f.insert("categoryId".into(),json!(target.category_id));
                f.insert("stageId".into(),json!(target.stage_id));
                f.insert("assignedById".into(),json!(target.assigned_by_id));
                f.insert("ufCrm50InvoiceFile".into(),json!([i.file_name,format!("<{} original bytes>",i.file_content.as_ref().map_or(0,Vec::len))]));
                reply(&id,"DRY_RUN",None,None,Some(json!({"entityTypeId":target.entity_type_id,"fields":f}).to_string()))
            }
        };
        send(&p,BR,"BitrixResponse",&id,&r.encode_to_vec()).await?;
        d.ack(BasicAckOptions::default()).await?;
        println!("{id} {}",r.status);
    }Ok(())
}
