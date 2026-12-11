use crate::{env, invoice::InvoiceCreate, mapping, sha, wire::BitrixResponse};
use anyhow::{bail, ensure, Context, Result};
use reqwest::Client;
use serde_json::{json, Map, Value};
use sqlx::{PgPool, Row};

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
        let fingerprint = sha(data);
        let inserted=sqlx::query("INSERT INTO invoice_test_1134_operations(op_key,body_hash,business_key,state) VALUES($1,$2,$3,'ACCEPTED') ON CONFLICT DO NOTHING").bind(&key).bind(&fingerprint).bind(&business).execute(&self.db).await?.rows_affected()==1;
        let row=sqlx::query("SELECT body_hash,state,item_id,op_key FROM invoice_test_1134_operations WHERE op_key=$1 OR business_key=$2").bind(&key).bind(&business).fetch_all(&self.db).await?;
        ensure!(row.len() == 1, "conflicting source/business keys");
        let row = &row[0];
        if row.get::<String, _>("op_key") != key || row.get::<String, _>("body_hash") != fingerprint
        {
            return Ok(reply(
                id,
                "RECONCILE",
                None,
                Some("business duplicate or changed payload; review required".into()),
                None,
            ));
        }
        if let Some(item) = row.get::<Option<i64>, _>("item_id") {
            return Ok(self.checked_reply(id, "EXISTING", item, &key, i).await);
        }
        // Existing remote source must be reconciled before any create.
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
        if !inserted && row.get::<String, _>("state") != "ACCEPTED" {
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
