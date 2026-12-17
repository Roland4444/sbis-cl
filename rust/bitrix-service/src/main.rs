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

use anyhow::{bail, Result};
use bitrix_service::{
    bitrix::{reply, Bitrix},
    invoice::InvoiceCreate,
    *,
};
use futures_util::StreamExt;
use lapin::{options::*, types::FieldTable};
use prost::Message;
use serde_json::json;




// Print only service configuration; never dump the whole process environment.
fn log_env(name: &str, default: Option<&str>) {
    match std::env::var(name) {
        Ok(value) => {
            println!("[CONFIG] {name}={value:?} (.env)");
        }
        Err(_) => println!(
            "[CONFIG] {name}={} (default/unset)",
            default.unwrap_or("<unset>")
        ),
    }
}

// URLs may contain passwords, tokens, webhook paths or sensitive query parameters.
// Log only scheme, host and explicit port, not userinfo, path or query.
fn log_endpoint(name: &str, default: Option<&str>) {
    let configured = std::env::var(name).ok();
    let source = if configured.is_some() {
        ".env"
    } else {
        "default/unset"
    };
    let safe = configured
        .as_deref()
        .or(default)
        .map(|value| match reqwest::Url::parse(value) {
            Ok(url) => match url.host_str() {
                Some(host) => format!(
                    "{}://{}{} [credentials/path hidden]",
                    url.scheme(),
                    host,
                    url.port().map(|p| format!(":{p}")).unwrap_or_default()
                ),
                None => "<configured; host unavailable; hidden>".into(),
            },
            Err(_) => "<configured; invalid URL; hidden>".into(),
        })
        .unwrap_or_else(|| "<unset>".into());
    println!("[CONFIG] {name}={safe} ({source})");
}

// Load service settings before starting the Tokio runtime.
// A missing setting cannot silently inherit a stale PowerShell value.
fn main() -> Result<()> {
    const SERVICE_KEYS: &[&str] = &[
        "AMQP_URL",
        "DATABASE_URL",
        "BITRIX_WEBHOOK",
        "BITRIX_MODE",
        "ALLOW_TEST_WRITE",
        "MAPPING_FILE",
        "BITRIX_TEST_CATEGORY_ID",
        "BITRIX_TEST_STAGE_ID",
        "BITRIX_ALLOWED_PAYER_INNS",
        "CONTRACT_MAPPING_FILE",
        "CONTRACT_ENABLED",
        "ALLOW_CONTRACT_WRITE",
        "ALLOW_CONTRACT_PRODUCTION_WRITE",
    ];
    let mut settings = std::collections::HashMap::new();
    let entries =
        dotenvy::from_path_iter(".env").map_err(|_| anyhow::anyhow!("Cannot open .env"))?;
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

// One service consumes both request types. Existing test-write + ALLOW_TEST_WRITE
// authorizes both test mappings unless explicitly disabled in .env.
// Production remains doubly opt-in; mapping changes alone can never enable it.
fn configured_switch(name: &str, value: Option<&str>, default: bool) -> Result<bool> {
    match value {
        None => Ok(default),
        Some("YES") => Ok(true),
        Some("NO") => Ok(false),
        Some(_) => bail!("{name} must be YES or NO"),
    }
}

fn contract_startup_flags(
    mode: &str, allow_test: bool, enabled: Option<&str>, allow_contract: Option<&str>,
    legacy_enable: bool, legacy_write: bool, production_write: bool,
) -> Result<(bool, bool, bool)> {
    let enabled = configured_switch("CONTRACT_ENABLED", enabled, true)?;
    let allowed = configured_switch("ALLOW_CONTRACT_WRITE", allow_contract, true)?;
    if !enabled && (legacy_enable || legacy_write || production_write) {
        bail!("contract command-line flags conflict with CONTRACT_ENABLED=NO");
    }
    if !allowed && (legacy_write || production_write) {
        bail!("contract write flags conflict with ALLOW_CONTRACT_WRITE=NO");
    }
    if production_write && !legacy_write {
        bail!("production requires explicit --allow-contract-write");
    }
    if legacy_write && (!enabled || mode != "test-write") {
        bail!("contract write requires CONTRACT_ENABLED=YES and BITRIX_MODE=test-write");
    }
    // A production mapping is still refused by contract::authorize unless
    // both the explicit production flag and ALLOW_CONTRACT_PRODUCTION_WRITE=YES are present.
    let write = enabled && allowed && mode == "test-write" && (allow_test || legacy_write);
    Ok((enabled, write, production_write))
}

#[tokio::main]
async fn start_service() -> Result<()> {
    println!(
        "[START] bitrix-service {} cwd={:?}",
        env!("CARGO_PKG_VERSION"),
        std::env::current_dir()?
    );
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
    let args: Vec<String> = std::env::args().skip(1).collect();
    let contract_path =
        std::env::var("CONTRACT_MAPPING_FILE").unwrap_or_else(|_| "mapping/contract.dsl".into());
    if args
        .iter()
        .any(|a| a == "--contract-check-mapping" || a == "--contract-inspect-schema")
    {
        if args
            .iter()
            .any(|a| a == "--allow-contract-write" || a == "--allow-contract-production-write")
        {
            bail!("read-only check cannot enable writes");
        }
        let dsl = std::fs::read_to_string(&contract_path)?;
        let report = if args.iter().any(|a| a == "--contract-inspect-schema") {
            contract::inspect_schema(&dsl).await?
        } else {
            contract::inspect(&dsl).await?
        };
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    let mode = std::env::var("BITRIX_MODE").unwrap_or_else(|_| "dry-run".into());
    if mode != "dry-run" && mode != "test-write" {
        bail!("only dry-run/test-write allowed");
    }
    let dsl = std::fs::read_to_string(
        std::env::var("MAPPING_FILE").unwrap_or_else(|_| "mapping/invoice.dsl".into()),
    )?;
    let target = mapping::target(&dsl)?;
    println!(
        "[CONFIG] target entity={} category={} stage={} assigned_by={}",
        target.entity_type_id, target.category_id, target.stage_id, target.assigned_by_id
    );
    println!(
        "[CONFIG] write_enabled={} ",
        mode == "test-write" && std::env::var("ALLOW_TEST_WRITE").as_deref() == Ok("YES")
    );
    let portal = if mode == "test-write" {
        Some(Bitrix::new(target.clone()).await?)
    } else {
        None
    };
    let (contracts_enabled, contract_write, production_write) = contract_startup_flags(
        &mode,
        std::env::var("ALLOW_TEST_WRITE").as_deref() == Ok("YES"),
        std::env::var("CONTRACT_ENABLED").ok().as_deref(),
        std::env::var("ALLOW_CONTRACT_WRITE").ok().as_deref(),
        args.iter().any(|a| a == "--contract-test"),
        args.iter().any(|a| a == "--allow-contract-write"),
        args.iter().any(|a| a == "--allow-contract-production-write"),
    )?;
    println!("[CONFIG] contract_route={contracts_enabled} contract_write_enabled={contract_write} production_write={production_write}");
    let contracts = if contracts_enabled {
        Some(
            contract::Route::new(
                &std::fs::read_to_string(&contract_path)?,
                contract_write,
                production_write,
            )
            .await?,
        )
    } else {
        None
    };
    loop {
        if run(&dsl, &target, portal.as_ref(), contracts.as_ref())
            .await
            .is_err()
        {
            eprintln!("broker session failed; reconnecting");
        }
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    }
}
async fn run(
    dsl: &str,
    target: &mapping::Target,
    portal: Option<&Bitrix>,
    contracts: Option<&contract::Route>,
) -> Result<()> {
    let conn = connect().await?;
    let ch = conn.create_channel().await?;
    topology(&ch).await?;
    let p = publisher(&conn).await?;
    ch.basic_qos(1, BasicQosOptions::default()).await?;
    let mut c = ch
        .basic_consume(
            BQ,
            "bitrix-test",
            BasicConsumeOptions::default(),
            FieldTable::default(),
        )
        .await?;
    println!("bitrix-service listening on {BQ}");
    while let Some(d) = c.next().await {
        let d = d?;
        if d.properties.kind().as_ref().map(|x| x.as_str()) == Some("ContractCreate") {
            let id = match request_meta(&d, "ContractCreate", BR) {
                Ok(id) => id,
                Err(_) => {
                    d.nack(BasicNackOptions {
                        requeue: false,
                        ..Default::default()
                    })
                    .await?;
                    continue;
                }
            };
            let started = std::time::Instant::now();
            transport_event("REQUEST_RECEIVED", &id, None, Some(d.data.len()));
            let r = if let Some(route) = contracts {
                route.handle(&id, &d.data).await
            } else {
                reply(
                    &id,
                    "REJECTED",
                    None,
                    Some("contract route not enabled".into()),
                    None,
                )
            };
            transport_event("PROCESS_END", &id, Some(started.elapsed().as_millis()), None);
            let publish_start = std::time::Instant::now();
            transport_event("RESPONSE_PUBLISH_BEGIN", &id, None, None);
            send(&p, BR, "BitrixResponse", &id, &r.encode_to_vec()).await?;
            transport_event("RESPONSE_PUBLISH_END", &id, Some(publish_start.elapsed().as_millis()), None);
            let ack_start = std::time::Instant::now();
            transport_event("REQUEST_ACK_BEGIN", &id, None, None);
            d.ack(BasicAckOptions::default()).await?;
            transport_event("REQUEST_ACK_END", &id, Some(ack_start.elapsed().as_millis()), None);
            println!("{id} {}", r.status);
            continue;
        }
        let id = match request_meta(&d, "InvoiceCreate", BR) {
            Ok(id) => id,
            Err(_) => {
                d.nack(BasicNackOptions {
                    requeue: false,
                    ..Default::default()
                })
                .await?;
                continue;
            }
        };
        let started = std::time::Instant::now();
        transport_event("REQUEST_RECEIVED", &id, None, Some(d.data.len()));
        let r = match InvoiceCreate::decode(d.data.as_slice())
            .map_err(anyhow::Error::from)
            .and_then(|i| {
                mapping::validate(&i)?;
                let f = mapping::render(dsl, &d.data, &i)?;
                Ok((i, f))
            }) {
            Err(e) => reply(&id, "REJECTED", None, Some(e.to_string()), None),
            Ok((i, mut f)) => {
                if let Some(b) = portal {
                    match b.register(&id, &i, &d.data, f).await {
                        Ok(r) => r,
                        Err(e) => reply(
                            &id,
                            "RETRY_REQUIRED",
                            None,
                            Some(format!(
                                "{}; inspect operation and resubmit identical request",
                                e
                            )),
                            None,
                        ),
                    }
                } else {
                    f.insert("categoryId".into(), json!(target.category_id));
                    f.insert("stageId".into(), json!(target.stage_id));
                    f.insert("assignedById".into(), json!(target.assigned_by_id));
                    f.insert(
                        "ufCrm50InvoiceFile".into(),
                        json!([
                            i.file_name,
                            format!(
                                "<{} original bytes>",
                                i.file_content.as_ref().map_or(0, Vec::len)
                            )
                        ]),
                    );
                    reply(
                        &id,
                        "DRY_RUN",
                        None,
                        None,
                        Some(json!({"entityTypeId":target.entity_type_id,"fields":f,"vat_code":i.vat_code,"vat_enum_resolution":"requires portal metadata"}).to_string()),
                    )
                }
            }
        };
        transport_event("PROCESS_END", &id, Some(started.elapsed().as_millis()), None);
        let publish_start = std::time::Instant::now();
        transport_event("RESPONSE_PUBLISH_BEGIN", &id, None, None);
        send(&p, BR, "BitrixResponse", &id, &r.encode_to_vec()).await?;
        transport_event("RESPONSE_PUBLISH_END", &id, Some(publish_start.elapsed().as_millis()), None);
        let ack_start = std::time::Instant::now();
        transport_event("REQUEST_ACK_BEGIN", &id, None, None);
        d.ack(BasicAckOptions::default()).await?;
        transport_event("REQUEST_ACK_END", &id, Some(ack_start.elapsed().as_millis()), None);
        println!("{id} {}", r.status);
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn unified_document_contract_startup() {
    assert_eq!(contract_startup_flags("test-write", true, None, None, false, false, false).unwrap(), (true,true,false));
    assert_eq!(contract_startup_flags("dry-run", true, None, None, false, false, false).unwrap(), (true,false,false));
    assert_eq!(contract_startup_flags("test-write", false, None, None, false, false, false).unwrap(), (true,false,false));
    assert_eq!(contract_startup_flags("test-write", true, Some("NO"), None, false, false, false).unwrap(), (false,false,false));
    assert_eq!(contract_startup_flags("test-write", true, None, Some("NO"), false, false, false).unwrap(), (true,false,false));
    assert!(contract_startup_flags("test-write", true, Some("NO"), None, true, true, false).is_err());
    assert!(contract_startup_flags("test-write", true, None, None, false, false, true).is_err());
}
