use crate::{dedup::{Fingerprint, Ledger, INVOICE_TITLE_TAG}, env, invoice::InvoiceCreate, mapping, wire::BitrixResponse};
use anyhow::{bail, ensure, Context, Result};
use reqwest::Client;
use serde_json::{json, Map, Value};
use sqlx::PgPool;

fn enum_id(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_str()?.parse().ok()).filter(|n| *n > 0)
}
fn vat_label_code(label: &str) -> Option<&'static str> {
    let compact: String = label.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase();
    match compact.as_str() {
        "0%" => Some("0%"), "5%" => Some("5%"), "7%" => Some("7%"),
        "10%" => Some("10%"), "20%" => Some("20%"), "22%" => Some("22%"),
        "безндс" => Some("exempt"), _ => None,
    }
}
fn vat_enum(meta: &Value, code: &str) -> Result<(String, i64)> {
    let fields = meta.as_object().context("missing CRM field metadata")?;
    let matching: Vec<_> = fields.iter().filter(|(_, m)| {
        ["title", "formLabel", "listLabel"].iter().any(|key| {
            m.get(*key).and_then(Value::as_str).is_some_and(|s| s.trim().to_uppercase() == "НДС")
        })
    }).collect();
    ensure!(matching.len() == 1, "CRM VAT field missing or ambiguous");
    let (name, m) = matching[0];
    ensure!(m["type"].as_str() == Some("enumeration") &&
            m["isMultiple"].as_bool() == Some(false) &&
            m["isReadOnly"].as_bool() == Some(false), "CRM VAT field not writable single enum");
    let items = m["items"].as_array().context("CRM VAT enum options missing")?;
    let choices: Vec<_> = items.iter().filter(|item| {
        item.get("VALUE").or_else(|| item.get("value")).and_then(Value::as_str)
            .and_then(vat_label_code) == Some(code)
    }).collect();
    ensure!(choices.len() == 1, "CRM VAT option missing or ambiguous");
    let id = choices[0].get("ID").or_else(|| choices[0].get("id"))
        .and_then(enum_id).context("CRM VAT option ID invalid")?;
    Ok((name.clone(), id))
}

pub struct Bitrix {
    client: Client,
    base: String,
    category: i64,
    stage: String,
    target: mapping::Target,
    meta: Value,
    db: PgPool,
    allowed_payers: std::collections::HashSet<String>,
}
impl Bitrix {
    async fn call(&self, method: &str, body: Value) -> Result<Value> {
        // Never expose reqwest errors (their URL contains webhook credentials).
        let response = self
            .client
            .post(format!(
                "{}/{}.json",
                self.base.trim_end_matches('/'),
                method
            ))
            .json(&body)
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("{method}: transport error"))?;
        let status = response.status();
        let v: Value = response
            .json()
            .await
            .map_err(|_| anyhow::anyhow!("{method}: invalid response"))?;
        if !status.is_success() || v.get("error").is_some() {
            let code = v
                .get("error")
                .and_then(Value::as_str)
                .filter(|s| {
                    s.len() <= 80
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                })
                .unwrap_or("REST_ERROR");
            bail!("{method}: {code} ({status})");
        }
        Ok(v.get("result").context("missing result")?.clone())
    }
    pub async fn new(target: mapping::Target) -> Result<Self> {
        ensure!(
            env("ALLOW_TEST_WRITE")? == "YES",
            "explicit test permission required"
        );
        let category: i64 = env("BITRIX_TEST_CATEGORY_ID")?.parse()?;
        ensure!(
            category == target.category_id,
            "production/invalid category prohibited"
        );
        let stage = env("BITRIX_TEST_STAGE_ID")?;
        ensure!(
            stage == target.stage_id,
            "stage does not belong to test category"
        );
        let base = env("BITRIX_WEBHOOK")?;
        ensure!(base.starts_with("https://"), "HTTPS required");
        let db = PgPool::connect(&env("DATABASE_URL")?)
            .await
            .map_err(|_| anyhow::anyhow!("database connection failed"))?;
        sqlx::query("CREATE TABLE IF NOT EXISTS invoice_test_1134_operations (op_key TEXT PRIMARY KEY, body_hash TEXT NOT NULL, business_key TEXT NOT NULL UNIQUE, state TEXT NOT NULL, item_id BIGINT, updated_at TIMESTAMPTZ NOT NULL DEFAULT now())").execute(&db).await?;
        Ledger::Invoice.migrate(&db).await?;
        let allowed_payers: std::collections::HashSet<String> = env("BITRIX_ALLOWED_PAYER_INNS")?
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        ensure!(
            !allowed_payers.is_empty()
                && allowed_payers
                    .iter()
                    .all(|s| matches!(s.len(), 10 | 12) && s.bytes().all(|b| b.is_ascii_digit())),
            "configure allowed payer INNs"
        );
        let mut s = Self {
            client: Client::builder()
                .timeout(std::time::Duration::from_secs(60))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            base,
            category,
            stage,
            target,
            meta: Value::Null,
            db,
            allowed_payers,
        };
        let cat = s
            .call(
                "crm.category.get",
                json!({"entityTypeId":s.target.entity_type_id,"id":category}),
            )
            .await?;
        ensure!(
            cat.pointer("/category/id")
                .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()))
                == Some(category),
            "test category not verified"
        );
        let fields = s
            .call(
                "crm.item.fields",
                json!({"entityTypeId":s.target.entity_type_id}),
            )
            .await?;
        s.meta = fields
            .get("fields")
            .context("missing field metadata")?
            .clone();
        let statuses=s.call("crm.status.list",json!({"filter":{"ENTITY_ID":format!("DYNAMIC_{}_STAGE_{category}",s.target.entity_type_id),"STATUS_ID":s.stage}})).await?;
        ensure!(
            statuses.as_array().is_some_and(|a| a
                .iter()
                .any(|v| v.get("STATUS_ID").and_then(Value::as_str) == Some(s.stage.as_str()))),
            "test stage not verified"
        );
        Ok(s)
    }
    async fn find(&self, key: &str, business: bool) -> Result<Option<i64>> {
        let k = if business {
            "=ufCrm50DedupKey"
        } else {
            "=ufCrm50SourceExternalId"
        };
        let mut filter = Map::new();
        filter.insert("categoryId".into(), json!(self.category));
        filter.insert(k.into(), json!(key));
        let v=self.call("crm.item.list",json!({"entityTypeId":self.target.entity_type_id,"filter":filter,"select":["id","categoryId"],"start":0})).await?;
        let rows = v
            .get("items")
            .and_then(Value::as_array)
            .context("missing items")?;
        ensure!(rows.len() <= 1, "multiple matching cards; manual review");
        if let Some(r) = rows.first() {
            ensure!(
                r.get("categoryId")
                    .and_then(|x| x.as_i64().or_else(|| x.as_str()?.parse().ok()))
                    == Some(self.category),
                "search returned wrong category"
            );
            let id = r
                .get("id")
                .and_then(|x| x.as_i64().or_else(|| x.as_str()?.parse().ok()))
                .context("missing item id")?;
            Ok(Some(id))
        } else {
            Ok(None)
        }
    }
    pub async fn register(
        &self,
        id: &str,
        i: &InvoiceCreate,
        data: &[u8],
        mut f: Map<String, Value>,
    ) -> Result<BitrixResponse> {
        if i.sbis_document_id.starts_with("00000000-0000-4000-8000-") {
            return Ok(reply(
                id,
                "REJECTED",
                None,
                Some("synthetic TDD fixture cannot create CRM items".into()),
                None,
            ));
        }
        if !self.allowed_payers.contains(&i.payer_inn) {
            return Ok(reply(
                id,
                "REJECTED",
                None,
                Some("payer INN not allowed for test".into()),
                None,
            ));
        }
        let vat = match i.vat_code.as_deref().map(|code| vat_enum(&self.meta, code)) {
            Some(Ok(v)) => v,
            Some(Err(e)) => return Ok(reply(id, "REJECTED", None, Some(e.to_string()), None)),
            None => return Ok(reply(id, "REJECTED", None, Some("Invoice VAT missing, mixed or unverified; manual review required".into()), None)),
        };
        println!("[INVOICE VAT MAP] id={id} code={} field={} enum_id={}", i.vat_code.as_deref().unwrap_or(""), vat.0, vat.1);
        f.insert(vat.0, json!(vat.1));
        // Validate targets against portal metadata; use actual multiplicity, not naming heuristic.
        for (k, v) in f.iter_mut() {
            let m = self
                .meta
                .get(k)
                .with_context(|| format!("unknown CRM field {k}"))?;
            ensure!(
                m.get("isReadOnly").and_then(Value::as_bool) != Some(true),
                "read-only field {k}"
            );
            if k == "ufCrm50InvoiceFile" {
                ensure!(
                    m.get("type").and_then(Value::as_str) == Some("file"),
                    "unexpected file field type"
                );
                if m.get("isMultiple").and_then(Value::as_bool) == Some(true) {
                    *v = json!([v.clone()]);
                }
            }
        }
        f.insert("assignedById".into(), json!(self.target.assigned_by_id));
        f.insert("categoryId".into(), json!(self.category));
        f.insert("stageId".into(), json!(self.stage));
        let key = mapping::source_id(i);
        let business = mapping::dedup_key(i);
        let fingerprint = Fingerprint::new(data, INVOICE_TITLE_TAG)?;
        let ledger = Ledger::Invoice;
        let Some(op) = ledger.lookup(&self.db, &key, &business, &fingerprint).await? else {
            return Ok(reply(id, "RECONCILE", None,
                Some("invoice source/business identity conflict; review required".into()), None));
        };
        let matches = if let Some(stored) = op.neutral.as_deref() {
            stored == fingerprint.neutral.as_str()
        } else {
            // Old rows stored the full wire hash including title. Do not
            // accept changed money/VAT/requisites based on the key alone.
            let proven = if op.raw == fingerprint.raw {
                true
            } else if let Some(item) = op.item_id.filter(|_| op.state == "CREATED") {
                let old_title = self.legacy_invoice_title(item, &key, &business).await?;
                old_title.as_deref().is_some_and(|title|
                    fingerprint.proves_legacy(&op.raw, [Some(title)]))
            } else {
                false
            };
            proven && ledger.adopt(&self.db, &key, &business, &op, &fingerprint).await?
        };
        if !matches {
            return Ok(reply(id, "RECONCILE", None,
                Some("invoice payload differs beyond title or legacy digest cannot be proved; review required".into()), None));
        }
        if let Some(item) = op.item_id {
            return Ok(self.checked_reply(id, "EXISTING", item, &key, i).await);
        }
        if let Some(item) = self.find(&key, false).await? {
            self.finish(&key, item).await?;
            return Ok(self.checked_reply(id, "EXISTING", item, &key, i).await);
        }
        if self.find(&business, true).await?.is_some() {
            return Ok(reply(
                id,
                "RECONCILE",
                None,
                Some("CRM business duplicate; review required".into()),
                None,
            ));
        }
        if !op.inserted && op.state != "ACCEPTED" {
            return Ok(reply(
                id,
                "RECONCILE",
                None,
                Some("previous add may have succeeded; no automatic second add".into()),
                None,
            ));
        }
        let won=sqlx::query("UPDATE invoice_test_1134_operations SET state='CREATING',updated_at=now() WHERE op_key=$1 AND state='ACCEPTED'").bind(&key).execute(&self.db).await?.rows_affected()==1;
        if !won {
            return Ok(reply(
                id,
                "RECONCILE",
                None,
                Some("another attempt owns operation".into()),
                None,
            ));
        }
        let add = self
            .call(
                "crm.item.add",
                json!({"entityTypeId":self.target.entity_type_id,"fields":f}),
            )
            .await;
        match add {
            Ok(v) => {
                let item = v
                    .pointer("/item/id")
                    .and_then(|x| x.as_i64().or_else(|| x.as_str()?.parse().ok()))
                    .context("ambiguous create response")?;
                self.finish(&key, item).await?;
                Ok(self.checked_reply(id, "CREATED", item, &key, i).await)
            }
            Err(_) => {
                sqlx::query("UPDATE invoice_test_1134_operations SET state='RECONCILE',updated_at=now() WHERE op_key=$1").bind(&key).execute(&self.db).await?;
                Ok(reply(id,"RECONCILE",None,Some("create result uncertain; resubmit same payload to search, never add again automatically".into()),None))
            }
        }
    }
    /// The CRM title is used only to reconstruct the old raw digest, not
    /// as proof that financial values are unchanged. Require exact identity.
    async fn legacy_invoice_title(&self, item: i64, key: &str, business: &str) -> Result<Option<String>> {
        let r = self.call("crm.item.get",
            json!({"entityTypeId":self.target.entity_type_id,"id":item})).await?;
        let v = r.get("item").context("missing legacy read-back item")?;
        if v.get("id").and_then(enum_id) != Some(item)
            || v.get("categoryId").and_then(enum_id) != Some(self.category)
            || v.get("ufCrm50SourceExternalId").and_then(Value::as_str) != Some(key)
            || v.get("ufCrm50DedupKey").and_then(Value::as_str) != Some(business)
        {
            return Ok(None);
        }
        Ok(v.get("title").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned))
    }
    async fn checked_reply(
        &self,
        id: &str,
        status: &str,
        item: i64,
        key: &str,
        i: &InvoiceCreate,
    ) -> BitrixResponse {
        let check = async {
            let r = self
                .call(
                    "crm.item.get",
                    json!({"entityTypeId":self.target.entity_type_id,"id":item}),
                )
                .await?;
            let v = r.get("item").context("missing read-back item")?;
            let (field, expected) = vat_enum(&self.meta, i.vat_code.as_deref().context("missing invoice VAT code")?)?;
            ensure!(v.get(&field).and_then(enum_id) == Some(expected), "VAT read-back mismatch");
            println!("[INVOICE VAT VERIFIED] id={id} item={item} enum_id={expected}");
            let cat = v
                .get("categoryId")
                .and_then(|x| x.as_i64().or_else(|| x.as_str()?.parse().ok()));
            ensure!(cat == Some(self.category), "wrong category on read-back");
            ensure!(
                v.get("stageId").and_then(Value::as_str) == Some(self.stage.as_str()),
                "stage changed; verify robots"
            );
            ensure!(
                v.get("ufCrm50SourceExternalId").and_then(Value::as_str) == Some(key),
                "source ID not saved"
            );
            for (name, expected) in [
                ("ufCrm50InvoiceNumber", i.invoice_number.as_str()),
                ("ufCrm50RecipientInn", i.supplier_inn.as_str()),
                ("ufCrm50PayerInn", i.payer_inn.as_str()),
                ("ufCrm50Currency", i.currency.as_str()),
            ] {
                ensure!(
                    v.get(name).and_then(Value::as_str) == Some(expected),
                    "read-back mismatch: {name}"
                );
            }
            ensure!(
                v.get("ufCrm50InvoiceDate")
                    .and_then(Value::as_str)
                    .is_some_and(|x| x.starts_with(&i.invoice_date)),
                "invoice date mismatch"
            );
            let amount = v
                .get("ufCrm50InvoiceAmount")
                .and_then(Value::as_str)
                .context("missing invoice amount")?;
            let (n, c) = amount.split_once('|').context("unexpected money format")?;
            let (whole, frac) = n.split_once('.').unwrap_or((n, ""));
            ensure!(
                frac.len() <= 2 && c == i.currency.as_str(),
                "money currency/precision mismatch"
            );
            let cents = if frac.is_empty() {
                0
            } else {
                frac.parse::<i64>()? * if frac.len() == 1 { 10 } else { 1 }
            };
            ensure!(
                whole
                    .parse::<i64>()?
                    .checked_mul(100)
                    .and_then(|n| n.checked_add(cents))
                    == Some(i.amount_kopecks),
                "invoice amount mismatch"
            );
            for (name, expected) in [
                ("ufCrm50RecipientAccount", i.supplier_account.as_deref()),
                (
                    "ufCrm50RecipientCorrAccount",
                    i.supplier_corr_account.as_deref(),
                ),
            ] {
                if let Some(expected) = expected {
                    ensure!(
                        v.get(name).and_then(Value::as_str) == Some(expected),
                        "read-back mismatch: {name}"
                    );
                }
            }
            let empty = |x: Option<&Value>| match x {
                None | Some(Value::Null) => true,
                Some(Value::String(s)) => s.is_empty() || s == "0",
                Some(Value::Number(n)) => n.as_i64() == Some(0),
                Some(Value::Array(a)) => a.is_empty(),
                Some(Value::Object(o)) => o.is_empty(),
                Some(Value::Bool(b)) => !*b,
            };
            ensure!(!empty(v.get("ufCrm50InvoiceFile")), "file not saved");
            ensure!(empty(v.get("ufCrm50InDoc")), "IN_DOC unexpectedly filled");
            Ok::<(), anyhow::Error>(())
        }
        .await;
        match check {
            Ok(()) => reply(id, status, Some(item), None, None),
            Err(e) => reply(id, "RECONCILE", Some(item), Some(e.to_string()), None),
        }
    }
    async fn finish(&self, key: &str, item: i64) -> Result<()> {
        sqlx::query("UPDATE invoice_test_1134_operations SET state='CREATED',item_id=$2,updated_at=now() WHERE op_key=$1").bind(key).bind(item).execute(&self.db).await?;
        Ok(())
    }
}
pub fn reply(
    id: &str,
    status: &str,
    item_id: Option<i64>,
    error: Option<String>,
    preview_json: Option<String>,
) -> BitrixResponse {
    BitrixResponse {
        request_id: id.into(),
        status: status.into(),
        item_id,
        error,
        preview_json,
    }
}

#[cfg(test)]
mod vat_tests {
    use super::*;
    fn fields() -> Value {
        json!({"ufCrmTestTax":{"title":"НДС","type":"enumeration","isReadOnly":false,"isMultiple":false,
          "items":[{"ID":"101","VALUE":"0 %"},{"ID":102,"VALUE":"Без НДС"},
                   {"ID":"103","VALUE":"5%"},{"ID":"104","VALUE":"7%"},
                   {"ID":"105","VALUE":"10 %"},{"ID":"106","VALUE":"20 %"},{"ID":"107","VALUE":"22 %"}]}})
    }
    #[test]
    fn resolves_real_ids_and_distinguishes_exempt() {
        let m=fields();
        for (code,id) in [("0%",101),("exempt",102),("5%",103),("7%",104),("10%",105),("20%",106),("22%",107)] {
            assert_eq!(vat_enum(&m,code).unwrap(),("ufCrmTestTax".to_owned(),id));
        }
        assert!(vat_enum(&m,"mixed").is_err());
        assert!(vat_enum(&m,"").is_err());
    }
    #[test]
    fn rejects_missing_duplicate_or_unwritable_enum() {
        let mut m=fields();
        m["ufCrmTestTax"]["items"].as_array_mut().unwrap().push(json!({"ID":"999","VALUE":"22%"}));
        assert!(vat_enum(&m,"22%").is_err());
        let mut m=fields();
        m["ufCrmTestTax"]["isMultiple"]=json!(true);
        assert!(vat_enum(&m,"0%").is_err());
        let mut m=fields();
        m["ufCrmTestTax"]["isReadOnly"]=json!(true);
        assert!(vat_enum(&m,"0%").is_err());
        assert!(vat_enum(&json!({}),"22%").is_err());
    }
}
