//! Contract route. Mapping and read-back use the parsed DSL.
use anyhow::{bail, ensure, Context, Result};
use chrono::NaiveDate;
use prost::Message;
use reqwest::Client;
use serde_json::{json, Map, Value};
use sqlx::{PgPool, Row};
use std::collections::HashSet;
use crate::{bitrix::reply, contract_wire::ContractCreate, contract_mapping::{Mapping,production}, env, sha, wire::BitrixResponse, MAX_BODY};
use crate::dedup::{Fingerprint, Ledger, CONTRACT_SUFFIX_TAG};

fn inn(s: &str) -> bool {
    if !s.bytes().all(|b| b.is_ascii_digit()) { return false; }
    let d: Vec<u32> = s.bytes().map(|b| (b-b'0') as u32).collect();
    let check=|w:&[u32]| d.iter().zip(w).map(|(a,b)|a*b).sum::<u32>()%11%10;
    match d.len() { 10=>check(&[2,4,10,3,5,9,4,6,8])==d[9], 12=>check(&[7,2,4,10,3,5,9,4,6,8])==d[10] && check(&[3,7,2,4,10,3,5,9,4,6,8])==d[11], _=>false }
}
fn guid(s:&str)->bool { s.len()==36 && s.bytes().enumerate().all(|(n,b)| if [8,13,18,23].contains(&n) {b==b'-'} else {b.is_ascii_hexdigit()}) }
fn date(s:&str)->Result<NaiveDate>{ensure!(s.len()==10,"expected ISO date");Ok(NaiveDate::parse_from_str(s,"%Y-%m-%d")?)}
fn present(s:&str)->bool{!s.trim().is_empty()}
pub fn validate(c:&ContractCreate)->Result<()> {
    ensure!(c.source_system=="sbis" && guid(&c.sbis_document_id),"invalid source identity");
    ensure!(present(&c.sbis_account) && c.sbis_account.len()<=100 && present(&c.sbis_attachment_name),"missing source profile/attachment");
    ensure!(matches!(c.document_type.as_str(),"contract"|"supplement"|"specification"),"not a contract document");
    ensure!(present(&c.own_number) && c.own_number.chars().count()<=200,"missing/long contract number");
    date(&c.own_date)?;
    ensure!(inn(&c.our_inn) && inn(&c.counterparty_inn) && c.our_inn!=c.counterparty_inn,"invalid contract parties");
    ensure!(present(&c.our_name) && present(&c.counterparty_name),"missing party name");
    if c.document_type!="contract" {ensure!(c.base_number.as_deref().is_some_and(present),"missing base contract number");}
    for d in [&c.base_date,&c.valid_from,&c.valid_to].into_iter().flatten(){date(d)?;}
    if let (Some(a),Some(b))=(&c.valid_from,&c.valid_to){ensure!(date(a)?<=date(b)?,"invalid validity range");}
    if let Some(n)=c.amount_kopecks {ensure!(n>=0 && c.currency.as_deref()==Some("RUB"),"fixed amount must be nonnegative RUB");}
    ensure!(!c.file_name.is_empty() && c.file_name.chars().count()<=250 && !c.file_name.chars().any(|x|x.is_control()||x=='/'||x=='\\'),"unsafe original filename");
    ensure!(!c.file_content.is_empty() && c.file_content.len()<MAX_BODY && sha(&c.file_content).eq_ignore_ascii_case(&c.source_sha256),"invalid attachment size/hash");
    let file=c.file_name.to_ascii_lowercase();
    let ok=match c.file_mime.as_str(){
        "application/pdf"=>file.ends_with(".pdf")&&c.file_content.starts_with(b"%PDF-"),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document"=>file.ends_with(".docx")&&c.file_content.starts_with(b"PK\x03\x04"),
        "application/msword"=>file.ends_with(".doc")&&c.file_content.starts_with(&[0xD0,0xCF,0x11,0xE0,0xA1,0xB1,0x1A,0xE1]),
        "application/vnd.ms-excel"=>file.ends_with(".xls")&&c.file_content.starts_with(&[0xD0,0xCF,0x11,0xE0,0xA1,0xB1,0x1A,0xE1]),
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"=>file.ends_with(".xlsx")&&c.file_content.starts_with(b"PK\x03\x04"),
        "application/xml"=>file.ends_with(".xml")&&{
            let b=c.file_content.strip_prefix(&[0xEF,0xBB,0xBF]).unwrap_or(&c.file_content);
            !b.contains(&0) && b.iter().find(|x|!x.is_ascii_whitespace())==Some(&b'<')
        },
        _=>false};
    ensure!(ok,"unsupported contract attachment type/signature");
    ensure!(c.source_text.as_ref().map_or(true,|x|x.len()<=65536),"recognition JSON too long");
    Ok(())
}
pub fn source_id(c:&ContractCreate)->String{format!("sbis-contract-test:{}",sha(json!([c.sbis_account.to_lowercase(),c.sbis_document_id.to_lowercase(),c.sbis_attachment_name.to_lowercase()]).to_string().as_bytes()))}
pub fn dedup_key(c:&ContractCreate)->String{sha(json!([c.document_type,c.our_inn,c.counterparty_inn,c.own_number.trim().to_uppercase(),c.own_date,if c.document_type=="contract"{None}else{c.base_number.as_ref()},if c.document_type=="contract"{None}else{c.base_date.as_ref()}]).to_string().as_bytes())}

pub fn validate_dsl(dsl:&str)->Result<()>{Mapping::parse(dsl).map(|_|())}
pub fn render(dsl:&str,c:&ContractCreate,meta:Option<&Value>)->Result<Map<String,Value>>{Mapping::parse(dsl)?.render(c,meta)}
fn int(v:&Value)->Option<i64>{v.as_i64().or_else(||v.as_str()?.parse().ok())}
// Keep DSL keys stable; use the portal's exact original UF names on the REST wire.
fn is_custom(key:&str)->bool { key.starts_with("ufCrm") }
fn wire_name<'a>(meta:&'a Value,key:&'a str)->Result<&'a str>{
    if !is_custom(key){return Ok(key);}
    let name=meta.get(key).and_then(|v|v.get("upperName")).and_then(Value::as_str)
        .with_context(||format!("missing original CRM field name for {key}"))?;
    ensure!(name.starts_with("UF_CRM_")&&name.bytes().all(|b|b.is_ascii_uppercase()||b.is_ascii_digit()||b==b'_'),"invalid original CRM field name for {key}");
    Ok(name)
}
fn check_wire_names(meta:&Value)->Result<()> {
    let mut seen=HashSet::new();
    for key in meta.as_object().context("invalid CRM fields")?.keys(){
        if is_custom(key){ensure!(seen.insert(wire_name(meta,key)?),"duplicate original CRM field name for {key}");}
    }
    Ok(())
}
fn wire_fields(meta:&Value,f:Map<String,Value>)->Result<Map<String,Value>>{
    let mut out=Map::new();
    for (key,value) in f {
        let name=wire_name(meta,&key)?.to_owned();
        ensure!(out.insert(name,value).is_none(),"duplicate REST field for {key}");
    }
    Ok(out)
}
fn normalize_readback(meta:&Value,item:&Value)->Result<Value>{
    let mut out=item.as_object().context("invalid read-back item")?.clone();
    for key in meta.as_object().context("invalid CRM fields")?.keys(){
        if !is_custom(key){continue;}
        let name=wire_name(meta,key)?;
        // In original-name mode only the actual UF_CRM_* value is authoritative.
        ensure!(!out.contains_key(key),"unexpected camelCase read-back field {key}");
        if let Some(value)=out.remove(name){out.insert(key.clone(),value);}
    }
    Ok(Value::Object(out))
}
fn describe_wire(m:&Mapping,meta:&Value)->Result<Value>{
    let mut report=m.describe(meta)?;
    for row in report.get_mut("fields").and_then(Value::as_array_mut).context("missing mapping report fields")? {
        let key=row.get("field").and_then(Value::as_str).context("missing mapping field")?;
        let name=wire_name(meta,key)?.to_owned();
        row["restField"]=json!(name);
    }
    Ok(report)
}
struct Rest { client:Client, base:String }
impl Rest {
    fn new()->Result<Self>{
        let base=env("BITRIX_WEBHOOK")?;ensure!(base.starts_with("https://"),"HTTPS required");
        Ok(Self{client:Client::builder().timeout(std::time::Duration::from_secs(60)).redirect(reqwest::redirect::Policy::none()).build()?,base})
    }
    async fn call(&self,method:&str,body:Value)->Result<Value>{
        let r=self.client.post(format!("{}/{}.json",self.base.trim_end_matches('/'),method)).json(&body).send().await.map_err(|_|anyhow::anyhow!("{method}: transport error"))?;
        let status=r.status();let v:Value=r.json().await.map_err(|_|anyhow::anyhow!("{method}: invalid response"))?;
        if !status.is_success()||v.get("error").is_some(){let code=v.get("error").and_then(Value::as_str).filter(|s|s.len()<=80&&s.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'_'||b==b'-')).unwrap_or("REST_ERROR");bail!("{method}: {code} ({status})");}
        Ok(v.get("result").context("missing REST result")?.clone())
    }
    async fn schema(&self,m:&Mapping)->Result<Value>{
        let t=&m.target;
        let cat=self.call("crm.category.get",json!({"entityTypeId":t.entity_type_id,"id":t.category_id})).await?;
        ensure!(cat.pointer("/category/id").and_then(int)==Some(t.category_id),"contract category not verified");
        let stages=self.call("crm.status.list",json!({"filter":{"ENTITY_ID":format!("DYNAMIC_{}_STAGE_{}",t.entity_type_id,t.category_id)}})).await?;
        let fields=self.call("crm.item.fields",json!({"entityTypeId":t.entity_type_id})).await?;
        Ok(json!({"entityTypeId":t.entity_type_id,"categoryId":t.category_id,"category":cat,"stages":stages,"fields":fields.get("fields").context("missing field metadata")?}))
    }
    async fn metadata(&self,m:&Mapping)->Result<Value>{
        let schema=self.schema(m).await?;
        let t=&m.target;
        ensure!(schema["stages"].as_array().is_some_and(|a|a.iter().any(|v|v.get("STATUS_ID").and_then(Value::as_str)==Some(t.stage_id.as_str()))),"contract stage not verified; run --contract-inspect-schema");
        let meta=schema["fields"].clone();
        m.check_schema(&meta)?;
        check_wire_names(&meta)?;
        Ok(meta)
    }
}
/// Read-only commands: no database, no queues, no CRM writes.
pub async fn inspect(dsl:&str)->Result<Value>{let m=Mapping::parse(dsl)?;let meta=Rest::new()?.metadata(&m).await?;describe_wire(&m,&meta)}
pub async fn inspect_schema(dsl:&str)->Result<Value>{let m=Mapping::parse(dsl)?;Rest::new()?.schema(&m).await}

/// Only fixed table names are selected; no DSL text is interpolated into SQL identifiers.
fn table(m:&Mapping)->&'static str{if production(&m.target){"contract_prod_1078_operations"}else{"contract_test_1140_operations"}}
struct Portal { rest:Rest, db:PgPool, meta:Value }
impl Portal {
    async fn new(m:&Mapping)->Result<Self>{
        let rest=Rest::new()?;let meta=rest.metadata(m).await?;
        println!("[CONTRACT MAPPING] {}",describe_wire(m,&meta)?);
        let db=PgPool::connect(&env("DATABASE_URL")?).await.map_err(|_|anyhow::anyhow!("database connection failed"))?;
        let sql=format!("CREATE TABLE IF NOT EXISTS {} (op_key TEXT PRIMARY KEY, body_hash TEXT NOT NULL, business_key TEXT NOT NULL UNIQUE, state TEXT NOT NULL, item_id BIGINT, updated_at TIMESTAMPTZ NOT NULL DEFAULT now())",table(m));
        sqlx::query(&sql).execute(&db).await?;
        if !production(&m.target) { Ledger::Contract.migrate(&db).await?; }
        Ok(Self{rest,db,meta})
    }
    async fn find(&self,m:&Mapping,key:&str,business:bool)->Result<Option<i64>>{
        let t=&m.target;let name=if business{&m.dedup_field}else{&m.source_field};
        let name=wire_name(&self.meta,name)?;
        let mut filter=Map::new();filter.insert("categoryId".into(),json!(t.category_id));filter.insert(format!("={name}"),json!(key));
        let r=self.rest.call("crm.item.list",json!({"entityTypeId":t.entity_type_id,"filter":filter,"select":["id","categoryId",name],"start":0,"useOriginalUfNames":"Y"})).await?;
        let a=r.get("items").and_then(Value::as_array).context("missing items")?;ensure!(a.len()<=1,"multiple matching contract cards");
        if let Some(v)=a.first(){ensure!(v.get("categoryId").and_then(int)==Some(t.category_id),"wrong category");ensure!(v.get(name).and_then(Value::as_str)==Some(key),"contract lookup returned wrong identity");Ok(Some(v.get("id").and_then(int).context("missing id")?))}else{Ok(None)}
    }
    async fn finish(&self,m:&Mapping,key:&str,item:i64)->Result<()>{let q=format!("UPDATE {} SET state='CREATED',item_id=$2,updated_at=now() WHERE op_key=$1",table(m));sqlx::query(&q).bind(key).bind(item).execute(&self.db).await?;Ok(())}
    async fn legacy_contract_title(&self,m:&Mapping,item:i64,key:&str,business:&str)->Result<Option<String>> {
        let r=self.rest.call("crm.item.get",json!({"entityTypeId":m.target.entity_type_id,"id":item,"useOriginalUfNames":"Y"})).await?;
        let v=normalize_readback(&self.meta,r.get("item").context("missing legacy contract")?)?;
        if v.get("id").and_then(int)!=Some(item)
            || v.get("categoryId").and_then(int)!=Some(m.target.category_id)
            || v.get(m.source_field.as_str()).and_then(Value::as_str)!=Some(key)
            || v.get(m.dedup_field.as_str()).and_then(Value::as_str)!=Some(business) {
            return Ok(None);
        }
        Ok(v.get("title").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned))
    }
    async fn checked(&self,m:&Mapping,id:&str,status:&str,item:i64,f:&Map<String,Value>)->BitrixResponse{
        let check=async{
            let r=self.rest.call("crm.item.get",json!({"entityTypeId":m.target.entity_type_id,"id":item,"useOriginalUfNames":"Y"})).await?;
            let item=normalize_readback(&self.meta,r.get("item").context("missing item")?)?;
            // The test marker is not a substantive CRM field. An existing
            // card keeps its original title; verify every other mapped field.
            // New cards and the production route retain full verification.
            if status=="EXISTING" && !production(&m.target) {
                let mut expected=f.clone();
                expected.remove("title");
                m.verify(&item,&expected,&self.meta)
            } else {
                m.verify(&item,f,&self.meta)
            }
        }.await;
        match check{Ok(())=>reply(id,status,Some(item),None,None),Err(e)=>reply(id,"RECONCILE",Some(item),Some(e.to_string()),None)}
    }
    async fn register(&self,m:&Mapping,id:&str,c:&ContractCreate,data:&[u8],f:Map<String,Value>)->Result<BitrixResponse>{
        ensure!(!c.sbis_document_id.starts_with("00000000-0000-4000-8000-"),"synthetic fixtures cannot create CRM items");
        let key=source_id(c);
        let business=dedup_key(c);
        let t=table(m);
        let (inserted,state,item_id)=if production(&m.target) {
            // Keep the 1078 production journal and raw-hash policy unchanged.
            let hash=sha(data);
            let q=format!("INSERT INTO {t}(op_key,body_hash,business_key,state) VALUES($1,$2,$3,'ACCEPTED') ON CONFLICT DO NOTHING");
            let inserted=sqlx::query(&q).bind(&key).bind(&hash).bind(&business).execute(&self.db).await?.rows_affected()==1;
            let q=format!("SELECT op_key,body_hash,state,item_id FROM {t} WHERE op_key=$1 OR business_key=$2");
            let rows=sqlx::query(&q).bind(&key).bind(&business).fetch_all(&self.db).await?;
            ensure!(rows.len()==1,"conflicting contract source/business keys");
            let row=&rows[0];
            if row.get::<String,_>("op_key")!=key||row.get::<String,_>("body_hash")!=hash {
                return Ok(reply(id,"RECONCILE",None,Some("contract duplicate or changed payload; review required".into()),None));
            }
            (inserted,row.get::<String,_>("state"),row.get::<Option<i64>,_>("item_id"))
        } else {
            let hash=Fingerprint::new(data,CONTRACT_SUFFIX_TAG)?;
            let ledger=Ledger::Contract;
            let Some(op)=ledger.lookup(&self.db,&key,&business,&hash).await? else {
                return Ok(reply(id,"RECONCILE",None,Some("contract source/business identity conflict; review required".into()),None));
            };
            let matches=if let Some(stored)=op.neutral.as_deref() {
                stored==hash.neutral.as_str()
            } else {
                let proven=if op.raw==hash.raw {
                    true
                } else if let Some(item)=op.item_id.filter(|_| op.state=="CREATED") {
                    let title=self.legacy_contract_title(m,item,&key,&business).await?;
                    title.as_deref().is_some_and(|title| {
                        // Test titles append one space plus the opaque marker.
                        // Test all allowed trailing candidates, including no
                        // marker, but trust ONLY an exact old wire digest.
                        let mut candidates=vec![None,Some("")];
                        for (pos,_) in title.match_indices(' ') {
                            let suffix=&title[pos+1..];
                            if !suffix.is_empty() && suffix.chars().count()<=100
                                && !suffix.chars().any(|c|c.is_control()) {
                                candidates.push(Some(suffix));
                            }
                        }
                        hash.proves_legacy(&op.raw,candidates)
                    })
                } else {
                    false
                };
                proven && ledger.adopt(&self.db,&key,&business,&op,&hash).await?
            };
            if !matches {
                return Ok(reply(id,"RECONCILE",None,Some("contract payload differs beyond test title suffix or legacy digest cannot be proved; review required".into()),None));
            }
            (op.inserted,op.state,op.item_id)
        };
        if let Some(item)=item_id{return Ok(self.checked(m,id,"EXISTING",item,&f).await);}
        if let Some(item)=self.find(m,&key,false).await?{self.finish(m,&key,item).await?;return Ok(self.checked(m,id,"EXISTING",item,&f).await);}
        if self.find(m,&business,true).await?.is_some(){return Ok(reply(id,"RECONCILE",None,Some("CRM contract business duplicate".into()),None));}
        if !inserted&&state!="ACCEPTED"{return Ok(reply(id,"RECONCILE",None,Some("previous add may have succeeded; no automatic retry".into()),None));}
        let rest_fields=wire_fields(&self.meta,f.clone())?;
        let q=format!("UPDATE {t} SET state='CREATING',updated_at=now() WHERE op_key=$1 AND state='ACCEPTED'");
        let won=sqlx::query(&q).bind(&key).execute(&self.db).await?.rows_affected()==1;
        if !won{return Ok(reply(id,"RECONCILE",None,Some("another attempt owns operation".into()),None));}
        let add=self.rest.call("crm.item.add",json!({"entityTypeId":m.target.entity_type_id,"useOriginalUfNames":"Y","fields":rest_fields})).await;
        match add{Ok(v)=>{let item=v.pointer("/item/id").and_then(int).context("ambiguous create response")?;self.finish(m,&key,item).await?;Ok(self.checked(m,id,"CREATED",item,&f).await)},Err(_)=>{let q=format!("UPDATE {t} SET state='RECONCILE',updated_at=now() WHERE op_key=$1");sqlx::query(&q).bind(&key).execute(&self.db).await?;Ok(reply(id,"RECONCILE",None,Some("create result uncertain; search before any retry".into()),None))}}
    }
}
/// Independent write barrier; switching the DSL alone never grants production permission.
pub fn authorize(m:&Mapping,write:bool,production_write:bool,allow_test:bool,allow_prod:bool)->Result<()>{
    if !write{ensure!(!production_write,"production write flag requires contract write");return Ok(());}
    if production(&m.target){ensure!(m.target.stage_id!="DT1078_38:VERIFY_STAGE","replace production stage placeholder first");ensure!(production_write&&allow_prod,"production contract writes require explicit production flag and ALLOW_CONTRACT_PRODUCTION_WRITE=YES");}
    else{ensure!(!production_write&&allow_test,"test contract writes require ALLOW_TEST_WRITE=YES, without production flag");}
    Ok(())
}
pub struct Route{mapping:Mapping,portal:Option<Portal>,allowed:HashSet<String>}
impl Route{
    pub async fn new(dsl:&str,write:bool,production_write:bool)->Result<Self>{
        let mapping=Mapping::parse(dsl)?;
        authorize(&mapping,write,production_write,std::env::var("ALLOW_TEST_WRITE").as_deref()==Ok("YES"),std::env::var("ALLOW_CONTRACT_PRODUCTION_WRITE").as_deref()==Ok("YES"))?;
        let allowed:HashSet<String>=env("BITRIX_ALLOWED_PAYER_INNS")?.split(',').map(str::trim).filter(|s|!s.is_empty()).map(str::to_owned).collect();ensure!(!allowed.is_empty()&&allowed.iter().all(|s|inn(s)),"invalid allowed our INNs");
        let portal=if write{Some(Portal::new(&mapping).await?)}else{None};
        println!("[CONTRACT] target={:?} write_enabled={write}",mapping.target);
        Ok(Self{mapping,portal,allowed})
    }
    pub async fn handle(&self,id:&str,data:&[u8])->BitrixResponse{
        let parsed=(||->Result<_>{let c=ContractCreate::decode(data)?;validate(&c)?;ensure!(self.allowed.contains(&c.our_inn),"our INN not allowed");let f=self.mapping.render(&c,self.portal.as_ref().map(|p|&p.meta))?;Ok((c,f))})();
        match parsed{Err(e)=>reply(id,"REJECTED",None,Some(e.to_string()),None),Ok((c,f))=>if let Some(p)=&self.portal{match p.register(&self.mapping,id,&c,data,f).await{Ok(r)=>r,Err(e)=>reply(id,"RETRY_REQUIRED",None,Some(format!("{e}; inspect state and replay identical request")),None)}}else{reply(id,"DRY_RUN",None,None,Some(json!({"entityTypeId":self.mapping.target.entity_type_id,"fields":f,"schema_verified":false}).to_string()))}}
    }
}

#[cfg(test)]
mod original_uf_tests {
    use super::*;
    #[test]
    fn original_uf_wire_roundtrip_preserves_values_and_system_keys(){
        let meta=json!({"ufCrm52PartyAInn":{"upperName":"UF_CRM_52_PARTY_A_INN"},"ufCrm52PartyBInn":{"upperName":"UF_CRM_52_PARTY_B_INN"},"ufCrm52Files":{"upperName":"UF_CRM_52_FILES"},"ufCrm52SourceExternalId":{"upperName":"UF_CRM_52_SOURCE_EXTERNAL_ID"},"ufCrm52Incoming":{"upperName":"UF_CRM_52_INCOMING"}});
        check_wire_names(&meta).unwrap();
        let expected=json!({"ufCrm52PartyAInn":"3000013051","ufCrm52PartyBInn":"3023020560","ufCrm52Files":[["original.pdf","base64"]],"categoryId":74,"stageId":"DT1140_74:NEW","assignedById":516});
        let wire=wire_fields(&meta,expected.as_object().unwrap().clone()).unwrap();
        assert_eq!(wire["UF_CRM_52_PARTY_A_INN"],json!("3000013051"));
        assert_eq!(wire["UF_CRM_52_PARTY_B_INN"],json!("3023020560"));
        assert!(!wire.contains_key("ufCrm52PartyAInn"));
        assert_eq!(wire["categoryId"],json!(74));
        assert_eq!(wire_name(&meta,"ufCrm52SourceExternalId").unwrap(),"UF_CRM_52_SOURCE_EXTERNAL_ID");
        assert_eq!(normalize_readback(&meta,&Value::Object(wire)).unwrap(),expected);
        let item=json!({"UF_CRM_52_PARTY_A_INN":"","UF_CRM_52_INCOMING":123});
        let normal=normalize_readback(&meta,&item).unwrap();
        assert_eq!(normal["ufCrm52PartyAInn"],json!(""));
        assert_eq!(normal["ufCrm52Incoming"],json!(123));
    }
    #[test]
    fn missing_or_ambiguous_names_fail_closed(){
        let meta=json!({"ufCrm52PartyAInn":{}});
        assert!(check_wire_names(&meta).is_err());
        let meta=json!({"ufCrm52PartyAInn":{"upperName":"UF_CRM_52_PARTY_A_INN"},"ufCrm52Other":{"upperName":"UF_CRM_52_PARTY_A_INN"}});
        assert!(check_wire_names(&meta).is_err());
        let meta=json!({"ufCrm52PartyAInn":{"upperName":"UF_CRM_52_PARTY_A_INN"}});
        assert!(normalize_readback(&meta,&json!({"ufCrm52PartyAInn":"3000013051"})).is_err());
    }
}
