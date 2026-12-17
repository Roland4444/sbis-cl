use crate::{invoice::InvoiceCreate, sha};
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use prost_reflect::{DescriptorPool, DynamicMessage, Value as PV};
use serde_json::{json, Map, Value};

fn invoice_attachment_type(name: &str, mime: &str, bytes: &[u8]) -> bool {
    let name = name.to_ascii_lowercase();
    match mime {
        "application/pdf" => name.ends_with(".pdf") && bytes.starts_with(b"%PDF-"),
        "application/vnd.ms-excel" => name.ends_with(".xls") && bytes.starts_with(&[0xD0,0xCF,0x11,0xE0,0xA1,0xB1,0x1A,0xE1]),
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => name.ends_with(".xlsx") && bytes.starts_with(b"PK\x03\x04"),
        "application/msword" => name.ends_with(".doc") && bytes.starts_with(&[0xD0,0xCF,0x11,0xE0,0xA1,0xB1,0x1A,0xE1]),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => name.ends_with(".docx") && bytes.starts_with(b"PK\x03\x04"),
        _ => false,
    }
}

pub fn validate(i: &InvoiceCreate) -> Result<()> {
    ensure!(i.source_system == "sbis", "source_system must be sbis");
    if let Some(code) = i.vat_code.as_deref() {
        ensure!(matches!(code, "0%"|"5%"|"7%"|"10%"|"20%"|"22%"|"exempt"), "invalid invoice VAT code");
    }
    for (name, value) in [
        ("sbis_account", &i.sbis_account),
        ("sbis_document_id", &i.sbis_document_id),
        ("title", &i.title),
        ("invoice_number", &i.invoice_number),
        ("supplier_name", &i.supplier_name),
    ] {
        ensure!(!value.trim().is_empty(), "missing {name}");
    }
    ensure!(
        i.source_xml_format.as_deref() != Some("АктСвер"),
        "not an invoice"
    );
    ensure!(
        inn(&i.supplier_inn) && inn(&i.payer_inn) && i.supplier_inn != i.payer_inn,
        "invalid party INN"
    );
    chrono::NaiveDate::parse_from_str(&i.invoice_date, "%Y-%m-%d").context("invoice_date")?;
    ensure!(
        i.amount_kopecks > 0 && i.currency == "RUB",
        "positive RUB invoice required in MVP"
    );
    let f = i
        .file_content
        .as_deref()
        .context("embedded original required in MVP")?;
    ensure!(
        i.file_storage_key.is_none() && f.len() <= crate::MAX_BODY && !f.is_empty(),
        "invalid file storage/size"
    );
    ensure!(invoice_attachment_type(&i.file_name, &i.file_mime, f), "unsupported invoice attachment type/signature");
    ensure!(
        sha(f).eq_ignore_ascii_case(&i.source_sha256),
        "file hash mismatch"
    );
    ensure!(
        !i
                .file_name
                .chars()
                .any(|c| c.is_control() || c == '/' || c == '\\'),
        "invalid file name"
    );
    if let Some(a) = &i.supplier_account {
        ensure!(
            a.len() == 20 && a.bytes().all(|b| b.is_ascii_digit()) && !a.starts_with("301"),
            "invalid settlement account"
        );
    }
    if let (Some(a), Some(b)) = (&i.supplier_account, &i.supplier_corr_account) {
        ensure!(a != b, "settlement/correspondent account identical");
    }
    for (name, value, len) in [
        ("KPP", &i.supplier_kpp, 9),
        ("BIK", &i.supplier_bik, 9),
        ("correspondent account", &i.supplier_corr_account, 20),
    ] {
        if let Some(v) = value {
            ensure!(
                v.len() == len && v.bytes().all(|b| b.is_ascii_digit()),
                "invalid {name}"
            );
        }
    }
    Ok(())
}
fn inn(s: &str) -> bool {
    let d: Vec<u32> = s
        .bytes()
        .filter(|b| b.is_ascii_digit())
        .map(|b| (b - b'0') as u32)
        .collect();
    if d.len() != s.len() {
        return false;
    }
    let check = |w: &[u32]| d.iter().zip(w).map(|(a, b)| a * b).sum::<u32>() % 11 % 10;
    match d.len() {
        10 => check(&[2, 4, 10, 3, 5, 9, 4, 6, 8]) == d[9],
        12 => {
            check(&[7, 2, 4, 10, 3, 5, 9, 4, 6, 8]) == d[10]
                && check(&[3, 7, 2, 4, 10, 3, 5, 9, 4, 6, 8]) == d[11]
        }
        _ => false,
    }
}
pub fn source_id(i: &InvoiceCreate) -> String {
    // Preserve the v0.4 key where an attachment ID exists. If it is absent,
    // distinguish multiple unstructured files in the same package by PDF hash.
    let attachment = i
        .sbis_attachment_id
        .clone()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| format!("file:{}", i.source_sha256));
    format!(
        "sbis-test:{}",
        sha(json!([i.sbis_account, i.sbis_document_id, attachment])
            .to_string()
            .as_bytes())
    )
}
pub fn dedup_key(i: &InvoiceCreate) -> String {
    sha(json!([
        i.supplier_inn,
        i.payer_inn,
        i.invoice_number.trim(),
        i.invoice_date,
        i.amount_kopecks,
        i.currency
    ])
    .to_string()
    .as_bytes())
}
fn field(m: &DynamicMessage, n: &str) -> Result<Option<Value>> {
    let f = m
        .get_field_by_name(n)
        .with_context(|| format!("unknown protobuf field {n}"))?;
    if !m.has_field_by_name(n) {
        return Ok(None);
    }
    Ok(match f.as_ref() {
        PV::String(s) if !s.is_empty() => Some(json!(s)),
        PV::I64(n) => Some(json!(n)),
        PV::String(_) => None,
        _ => bail!("unsupported protobuf field type"),
    })
}
fn list(v: &lexpr::Value) -> Result<Vec<lexpr::Value>> {
    v.to_vec().context("expected proper list")
}
fn string(v: &lexpr::Value) -> Result<&str> {
    v.as_str().context("expected DSL string")
}
#[derive(Debug, Clone)]
pub struct Target {
    pub entity_type_id: i64,
    pub category_id: i64,
    pub stage_id: String,
    pub assigned_by_id: i64,
}
pub fn target(dsl: &str) -> Result<Target> {
    let root = list(&lexpr::from_str(dsl)?)?;
    ensure!(
        root.first().and_then(|v| v.as_symbol()) == Some("mapping"),
        "invalid mapping root"
    );
    let r = list(root.get(1).context("missing target")?)?;
    ensure!(
        r.len() == 5 && r[0].as_symbol() == Some("target"),
        "expected target entity category stage assignee"
    );
    let t = Target {
        entity_type_id: r[1].as_i64().context("entity type")?,
        category_id: r[2].as_i64().context("category")?,
        stage_id: string(&r[3])?.to_owned(),
        assigned_by_id: r[4].as_i64().context("assignee")?,
    };
    // Deliberate write barrier for this release. Production requires an explicit future change.
    ensure!(
        t.entity_type_id == 1134
            && t.category_id == 72
            && t.stage_id == "DT1134_72:NEW"
            && t.assigned_by_id == 516,
        "only approved test target 1134/72/NEW/516 allowed"
    );
    Ok(t)
}
pub fn render(dsl: &str, data: &[u8], i: &InvoiceCreate) -> Result<Map<String, Value>> {
    target(dsl)?;
    let pool =
        DescriptorPool::decode(include_bytes!(concat!(env!("OUT_DIR"), "/schema.bin")).as_slice())?;
    let desc = pool
        .get_message_by_name("relits.sbis.invoice.v1.InvoiceCreate")
        .context("missing descriptor")?;
    let m = DynamicMessage::decode(desc, data)?;
    let root = list(&lexpr::from_str(dsl)?)?;
    ensure!(
        root.first().and_then(|v| v.as_symbol()) == Some("mapping"),
        "invalid mapping root"
    );
    let mut fields = Map::new();
    for rule in root.iter().skip(2) {
        let r = list(rule)?;
        ensure!(r.len() == 2, "invalid rule");
        let target = string(&r[0])?;
        ensure!(
            target == "title" || target.starts_with("ufCrm50") || target.starts_with("ufCrm_50_"),
            "forbidden target"
        );
        ensure!(
            !target.to_ascii_lowercase().ends_with("indoc"),
            "IN_DOC forbidden"
        );
        let op = list(&r[1])?;
        let symbol = op
            .first()
            .and_then(|v| v.as_symbol())
            .context("expected operator")?;
        let out = match (symbol, op.len()) {
            ("field", 2) => field(&m, string(&op[1])?)?,
            ("constant", 2) => Some(json!(string(&op[1])?)),
            ("money", 3) => {
                let n = field(&m, string(&op[1])?)?
                    .and_then(|v| v.as_i64())
                    .context("invalid money")?;
                let c = field(&m, string(&op[2])?)?.context("missing currency")?;
                Some(json!(format!(
                    "{}.{:02}|{}",
                    n / 100,
                    n % 100,
                    c.as_str().context("currency must be string")?
                )))
            }
            ("lookup", n) if n >= 3 => {
                let key = field(&m, string(&op[1])?)?;
                let mut out = None;
                let mut seen = std::collections::HashSet::new();
                for pair in op.iter().skip(2) {
                    let p = list(pair)?;
                    ensure!(p.len() == 2, "lookup pair must be (string integer)");
                    let k = string(&p[0])?;
                    ensure!(seen.insert(k.to_owned()), "duplicate lookup key");
                    let value = p[1].as_i64().context("lookup value must be integer")?;
                    ensure!(value > 0, "lookup ID must be positive");
                    if key.as_ref().and_then(Value::as_str) == Some(k) {
                        out = Some(json!(value));
                    }
                }
                out
            }
            ("source-url", 1) => {
                let s = &i.sbis_document_id;
                let valid = s.len() == 36
                    && s.bytes().enumerate().all(|(n, b)| {
                        if [8, 13, 18, 23].contains(&n) {
                            b == b'-'
                        } else {
                            b.is_ascii_hexdigit()
                        }
                    });
                if valid {
                    Some(json!(format!("https://docs.saby.ru/opendoc.html?guid={s}")))
                } else {
                    None
                }
            }
            ("source-id", 1) => Some(json!(source_id(i))),
            ("dedup-key", 1) => Some(json!(dedup_key(i))),
            ("attachment", 3) => {
                ensure!(
                    string(&op[1])? == "file_name" && string(&op[2])? == "file_content",
                    "invalid attachment rule"
                );
                Some(json!([
                    i.file_name,
                    STANDARD.encode(i.file_content.as_deref().context("missing file")?)
                ]))
            }
            _ => bail!("unknown DSL operator or arity: {symbol}"),
        };
        if let Some(value) = out {
            ensure!(
                fields.insert(target.to_owned(), value).is_none(),
                "duplicate target {target}"
            );
        }
    }
    for k in [
        "title",
        "ufCrm50SourceExternalId",
        "ufCrm50DedupKey",
        "ufCrm50InvoiceFile",
        "ufCrm50InvoiceNumber",
        "ufCrm50InvoiceDate",
        "ufCrm50InvoiceAmount",
        "ufCrm50RecipientInn",
        "ufCrm50RecipientName",
        "ufCrm50PayerInn",
        "ufCrm50Currency",
    ] {
        ensure!(fields.contains_key(k), "required target {k} missing");
    }
    ensure!(
        fields.get("ufCrm50SourceExternalId") == Some(&json!(source_id(i))),
        "source-id mapping cannot be overridden"
    );
    ensure!(
        fields.get("ufCrm50DedupKey") == Some(&json!(dedup_key(i))),
        "dedup-key mapping cannot be overridden"
    );
    for (name, expected) in [
        ("ufCrm50InvoiceNumber", &i.invoice_number),
        ("ufCrm50InvoiceDate", &i.invoice_date),
        ("ufCrm50RecipientInn", &i.supplier_inn),
        ("ufCrm50RecipientName", &i.supplier_name),
        ("ufCrm50PayerInn", &i.payer_inn),
        ("ufCrm50Currency", &i.currency),
    ] {
        ensure!(
            fields.get(name).and_then(Value::as_str) == Some(expected.as_str()),
            "required mapping mismatch: {name}"
        );
    }
    let money = format!(
        "{}.{:02}|{}",
        i.amount_kopecks / 100,
        i.amount_kopecks % 100,
        i.currency
    );
    ensure!(
        fields.get("ufCrm50InvoiceAmount").and_then(Value::as_str) == Some(money.as_str()),
        "wrong amount mapping"
    );
    Ok(fields)
}

#[cfg(test)]
#[test]
fn invoice_native_excel_attachment_types() {
    assert!(invoice_attachment_type("source.XLS", "application/vnd.ms-excel", &[0xD0,0xCF,0x11,0xE0,0xA1,0xB1,0x1A,0xE1]));
    assert!(invoice_attachment_type("source.xlsx", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", b"PK\x03\x04"));
    assert!(!invoice_attachment_type("source.xls", "application/vnd.ms-excel", b"%PDF-"));
    assert!(invoice_attachment_type("source.pdf", "application/pdf", b"%PDF-"));
    assert!(!invoice_attachment_type("source.pdf", "application/vnd.ms-excel", b"%PDF-"));
}

#[cfg(test)]
#[test]
fn unified_document_word_attachments() {
    assert!(invoice_attachment_type("a.DOC", "application/msword", &[0xD0,0xCF,0x11,0xE0,0xA1,0xB1,0x1A,0xE1]));
    let mime = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
    assert!(invoice_attachment_type("a.docx", mime, b"PK\x03\x04"));
    assert!(!invoice_attachment_type("a.docx", mime, b"%PDF-"));
    assert!(!invoice_attachment_type("a.pdf", mime, b"PK\x03\x04"));
}
