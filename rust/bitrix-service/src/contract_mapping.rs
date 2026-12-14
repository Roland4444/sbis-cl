//! Runtime S-expression mapping for ContractCreate. No CRM field names are mapped in Rust.
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use prost::Message;
use prost_reflect::{DescriptorPool, DynamicMessage, Kind, MessageDescriptor, Value as PV};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use crate::{contract::{validate,source_id,dedup_key}, contract_wire::ContractCreate, mapping::Target};

#[derive(Debug, Clone)]
enum Op {
    Field(String), Constant(Value), Lookup(String, HashMap<String,i64>),
    Title(String), Money, Url, Source, Dedup, SourceText, Attachment,
}
#[derive(Debug, Clone)]
struct Rule { key:String, op:Op }
#[derive(Debug, Clone)]
pub struct Mapping { pub target:Target, rules:Vec<Rule>, pub source_field:String, pub dedup_field:String }
fn list(v:&lexpr::Value)->Result<Vec<lexpr::Value>>{v.to_vec().context("expected proper list")}
fn string(v:&lexpr::Value)->Result<&str>{v.as_str().context("expected string")}
fn descriptor()->Result<MessageDescriptor>{
    let p=DescriptorPool::decode(include_bytes!(concat!(env!("OUT_DIR"),"/schema.bin")).as_slice())?;
    p.get_message_by_name("relits.sbis.contract.v1.ContractCreate").context("missing ContractCreate descriptor")
}
fn field_kind(desc:&MessageDescriptor,n:&str)->Result<Kind>{Ok(desc.get_field_by_name(n).with_context(||format!("unknown ContractCreate field {n}"))?.kind())}
fn date_source(n:&str)->bool{matches!(n,"own_date"|"base_date"|"valid_from"|"valid_to")}
fn field(m:&DynamicMessage,n:&str)->Result<Option<Value>>{
    let v=m.get_field_by_name(n).with_context(||format!("unknown source field {n}"))?;
    if !m.has_field_by_name(n){return Ok(None);}
    Ok(match v.as_ref(){PV::String(s) if !s.trim().is_empty()=>Some(json!(s)),PV::String(_)=>None,PV::I64(n)=>Some(json!(n)),_=>bail!("unsupported scalar source {n}")})
}
pub fn flag(v:Option<&Value>)->bool{matches!(v,Some(Value::Bool(true)))||matches!(v.and_then(Value::as_str),Some("Y"|"true"|"1"))||v.and_then(Value::as_i64)==Some(1)}
fn typ<'a>(meta:&'a Value,k:&str)->Result<&'a str>{meta.get(k).and_then(|x|x.get("type")).and_then(Value::as_str).with_context(||format!("missing type of {k}"))}
fn integer(v:&Value)->Option<i64>{v.as_i64().or_else(||v.as_str()?.parse().ok())}
fn amount(n:i64)->String{format!("{}.{:02}",n/100,n%100)}
fn cents(v:&Value)->Result<(i64,Option<String>)>{
    let s=v.as_str().map(str::to_owned).unwrap_or_else(||v.to_string());
    let (n,c)=s.split_once('|').map(|(n,c)|(n,Some(c.to_owned()))).unwrap_or((&s,None));
    let (w,f)=n.split_once('.').unwrap_or((n,""));
    ensure!(!w.is_empty()&&w.bytes().all(|b|b.is_ascii_digit())&&f.len()<=2&&f.bytes().all(|b|b.is_ascii_digit()),"invalid money read-back");
    let frac=format!("{f}{}","0".repeat(2-f.len())).parse::<i64>()?;
    let n=w.parse::<i64>()?.checked_mul(100).and_then(|n|n.checked_add(frac)).context("money overflow")?;
    Ok((n,c))
}
fn empty(v:&Value)->bool{match v{Value::Null=>true,Value::String(s)=>s.trim().is_empty(),Value::Array(a)=>a.is_empty(),Value::Object(o)=>o.is_empty(),_=>false}}
fn absent_link(v:&Value)->bool{empty(v)||v.as_i64()==Some(0)||v.as_str()==Some("0")||v.as_bool()==Some(false)}
fn attachment_present(v:&Value)->bool{
    match v{
        Value::Array(a)=>!a.is_empty()&&a.iter().all(attachment_present),
        Value::Object(o)=>o.get("id").or_else(||o.get("ID")).and_then(integer).is_some_and(|id|id>0),
        _=>integer(v).is_some_and(|id|id>0),
    }
}

/// Separate target policy: parsing a production DSL does not authorize writes.
pub fn production(t:&Target)->bool{t.entity_type_id==1078}
fn guard(t:&Target)->Result<()>{
    ensure!(t.assigned_by_id>0,"invalid assignee");
    match (t.entity_type_id,t.category_id){
        (1140,74)=>ensure!(t.stage_id=="DT1140_74:NEW","invalid contract test stage"),
        (1078,38)=>ensure!(t.stage_id.starts_with("DT1078_38:")&&t.stage_id.len()>10&&t.stage_id.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'_'||b==b':'),"invalid production contract stage"),
        _=>bail!("only contract targets 1140/74 or 1078/38 allowed"),
    }
    Ok(())
}
fn allowed_key(t:&Target,k:&str)->bool{
    if k=="title"{return true;}
    let id=if production(t){"24"}else{"52"};
    let namespace=k.starts_with(format!("ufCrm{id}").as_str())||k.starts_with(format!("ufCrm_{id}_").as_str());
    let l=k.to_ascii_lowercase();
    namespace && k.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'_') && !l.ends_with("incoming") && !l.contains("approval") && !l.contains("_appr_") && !l.ends_with("parentcontract")
}
// Reserve room for the test marker; never allow it on a production target.
fn contract_test_suffix(c:&ContractCreate,t:&Target)->Result<String>{
    let Some(s)=c.test_title_suffix.as_deref() else {return Ok(String::new())};
    ensure!(t.entity_type_id==1140 && t.category_id==74,"test title suffix forbidden outside 1140/74");
    let d=s.strip_prefix("[TEST-").and_then(|v|v.strip_suffix(']')).context("invalid test title suffix")?;
    ensure!(d.len()==5 && d.bytes().enumerate().all(|(i,b)|if i==2 {b==b'.'} else {b.is_ascii_digit()}),"invalid test title suffix");
    chrono::NaiveDate::parse_from_str(&format!("{d}.2000"),"%d.%m.%Y").context("invalid test title suffix date")?;
    Ok(format!(" {s}"))
}
impl Mapping {
    pub fn parse(dsl:&str)->Result<Self>{
        let root=list(&lexpr::from_str(dsl)?)?;
        ensure!(root.first().and_then(|v|v.as_symbol())==Some("mapping"),"bad mapping root");
        let r=list(root.get(1).context("missing target")?)?;
        ensure!(r.len()==5&&r[0].as_symbol()==Some("target"),"target entity category stage assignee required");
        let target=Target{entity_type_id:r[1].as_i64().context("entity")?,category_id:r[2].as_i64().context("category")?,stage_id:string(&r[3])?.into(),assigned_by_id:r[4].as_i64().context("assignee")?};
        guard(&target)?;
        let desc=descriptor()?;
        let mut rules=Vec::new();let mut seen=HashSet::new();let mut mapped=HashSet::new();
        let(mut src,mut dedup,mut attachment,mut title)=(None,None,0,0);
        for r in root.iter().skip(2){
            let r=list(r)?;ensure!(r.len()==2,"bad rule");let key=string(&r[0])?.to_owned();
            ensure!(allowed_key(&target,&key)&&seen.insert(key.clone()),"forbidden/duplicate target {key}");
            let e=list(&r[1])?;let sym=e.first().and_then(|v|v.as_symbol()).context("expected operator")?;
            let op=match(sym,e.len()){
                ("field",2)=>{let n=string(&e[1])?.to_owned();ensure!(matches!(field_kind(&desc,&n)?,Kind::String|Kind::Int64),"unsupported field {n}");mapped.insert(n.clone());Op::Field(n)},
                ("constant",2)=>Op::Constant(if let Some(s)=e[1].as_str(){json!(s)}else if let Some(n)=e[1].as_i64(){json!(n)}else{bail!("constant must be string or integer")}),
                ("lookup",n) if n>=3=>{let name=string(&e[1])?.to_owned();ensure!(matches!(field_kind(&desc,&name)?,Kind::String),"lookup source must be string");let mut pairs=HashMap::new();for p in &e[2..]{let p=list(p)?;ensure!(p.len()==2,"lookup pair expected");let k=string(&p[0])?.to_owned();let id=p[1].as_i64().context("lookup ID")?;ensure!(id>0&&pairs.insert(k,id).is_none(),"invalid lookup ID or duplicate key");}Op::Lookup(name,pairs)},
                ("contract-title",1|2)=>{ensure!(key=="title","contract-title requires title");title+=1;let p=if e.len()==2{string(&e[1])?.to_owned()}else{String::new()};Op::Title(p)},
                ("contract-money",1)=>Op::Money,
                ("source-url",1)=>Op::Url,
                ("source-id",1)=>{ensure!(src.replace(key.clone()).is_none(),"exactly one source-id rule");Op::Source},
                ("dedup-key",1)=>{ensure!(dedup.replace(key.clone()).is_none(),"exactly one dedup-key rule");Op::Dedup},
                ("source-text",1)=>Op::SourceText,
                ("attachment",3)=>{ensure!(string(&e[1])?=="file_name"&&string(&e[2])?=="file_content","invalid attachment arguments");attachment+=1;Op::Attachment},
                _=>bail!("unknown operator or arity {sym}"),
            };
            ensure!(key!="title"||matches!(&op,Op::Title(_)),"title must use contract-title");
            rules.push(Rule{key,op});
        }
        // Domain invariants, not CRM column names: a contract must retain its own identity and parties.
        for name in ["own_number","own_date","our_inn","our_name","counterparty_inn","counterparty_name","sbis_document_id"]{ensure!(mapped.contains(name),"missing semantic mapping for {name}");}
        ensure!(attachment==1&&title==1,"exactly one title and attachment rule required");
        Ok(Self{target,rules,source_field:src.context("missing source-id mapping")?,dedup_field:dedup.context("missing dedup-key mapping")?})
    }
    pub fn check_schema(&self,m:&Value)->Result<()>{
        for r in &self.rules{
            let k=&r.key;let info=m.get(k).with_context(||format!("unknown CRM field {k}"))?;
            ensure!(!flag(info.get("isReadOnly"))&&!flag(info.get("isImmutable")),"read-only/immutable field {k}");
            let t=typ(m,k)?;let multiple=flag(info.get("isMultiple"));
            let ok=match &r.op{
                Op::Attachment=>t=="file",
                Op::Money=>!multiple&&matches!(t,"string"|"text"|"money"|"double"),
                Op::Field(n) if date_source(n)=>!multiple&&matches!(t,"date"|"datetime"),
                Op::Field(n) if n=="amount_kopecks"=>!multiple&&t=="integer",
                Op::Url=>!multiple&&matches!(t,"url"|"string"|"text"),
                Op::Lookup(_,pairs)=>!multiple&&t=="enumeration"&&pairs.values().all(|id|enum_has(info,*id)),
                Op::Constant(v) if v.is_i64()=>!multiple&&(t=="integer"||(t=="enumeration"&&v.as_i64().is_some_and(|id|enum_has(info,id)))),
                _=>!multiple&&matches!(t,"string"|"text"),
            };
            ensure!(ok,"incompatible CRM field/operator {k}: {t}");
        }
        // Every required writable custom field must have a rule; per-document presence checked below.
        for(k,v)in m.as_object().context("invalid CRM fields")?{
            if k.starts_with("ufCrm")||k.starts_with("ufCrm_"){ensure!(!flag(v.get("isRequired"))||flag(v.get("isReadOnly"))||self.rules.iter().any(|r|&r.key==k),"unmapped required CRM field {k}");}
        }
        Ok(())
    }
    pub fn describe(&self,m:&Value)->Result<Value>{
        self.check_schema(m)?;
        Ok(json!({"entityTypeId":self.target.entity_type_id,"categoryId":self.target.category_id,"stageId":self.target.stage_id,"fields":self.rules.iter().map(|r|json!({"field":r.key,"operator":format!("{:?}",r.op),"type":m[r.key.as_str()]["type"],"multiple":m[r.key.as_str()]["isMultiple"]})).collect::<Vec<_>>()}))
    }
    pub fn render(&self,c:&ContractCreate,meta:Option<&Value>)->Result<Map<String,Value>>{
        validate(c)?;
        if let Some(m)=meta{self.check_schema(m)?;}
        let m=DynamicMessage::decode(descriptor()?,c.encode_to_vec().as_slice())?;
        let mut f=Map::new();
        for r in &self.rules{
            let k=&r.key;
            let v=match &r.op{
                Op::Field(n)=>field(&m,n)?,
                Op::Constant(v)=>Some(v.clone()),
                Op::Lookup(n,p)=>field(&m,n)?.and_then(|v|v.as_str().and_then(|s|p.get(s)).map(|id|json!(id))),
                Op::Title(p)=>{
                    let label=match c.document_type.as_str(){"contract"=>"Договор","supplement"=>"ДС",_=>"Спецификация"};
                    let base=format!("{p} {label} №{} — {}",c.own_number,c.counterparty_name);
                    let suffix=contract_test_suffix(c,&self.target)?;
                    let title=base.trim().chars().take(240-suffix.chars().count()).collect::<String>();
                    Some(json!(format!("{title}{suffix}")))
                },
                Op::Money=>if let Some(n)=c.amount_kopecks{let a=amount(n);Some(match meta.map(|m|typ(m,k)).transpose()?.unwrap_or("string"){"money"=>json!(format!("{a}|RUB")),"double"=>{ensure!(n<=9_000_000_000_000_000,"amount exceeds safe precision");serde_json::from_str(&a)?},_=>json!(a)})}else{None},
                Op::Url=>Some(json!(format!("https://docs.saby.ru/opendoc.html?guid={}",c.sbis_document_id))),
                Op::Source=>Some(json!(source_id(c))),Op::Dedup=>Some(json!(dedup_key(c))),
                Op::SourceText=>Some(json!(json!({"document_type":c.document_type,"base_number":c.base_number,"base_date":c.base_date,"payment_terms":c.payment_terms,"source_sha256":c.source_sha256,"recognition":c.source_text.as_ref().and_then(|s|serde_json::from_str::<Value>(s).ok())}).to_string())),
                Op::Attachment=>Some(match meta{Some(m)=>{let v=json!([c.file_name,STANDARD.encode(&c.file_content)]);if flag(m[k.as_str()].get("isMultiple")){json!([v])}else{v}},None=>json!([c.file_name,format!("<{} original bytes>",c.file_content.len())])}),
            };
            if let Some(v)=v{f.insert(k.clone(),v);}
        }
        if let Some(m)=meta{for(k,v)in m.as_object().context("invalid CRM fields")?{if (k.starts_with("ufCrm")||k.starts_with("ufCrm_"))&&flag(v.get("isRequired"))&&!flag(v.get("isReadOnly")){ensure!(f.get(k).is_some_and(|v|!empty(v)),"required field value missing {k}");}}}
        f.insert("categoryId".into(),json!(self.target.category_id));f.insert("stageId".into(),json!(self.target.stage_id));f.insert("assignedById".into(),json!(self.target.assigned_by_id));
        Ok(f)
    }
    /// Verification also follows the parsed rules, never a separate table of CRM fields.
    pub fn verify(&self,item:&Value,f:&Map<String,Value>,meta:&Value)->Result<()>{
        ensure!(item.get("categoryId").and_then(integer)==Some(self.target.category_id)&&item.get("stageId").and_then(Value::as_str)==Some(self.target.stage_id.as_str())&&item.get("assignedById").and_then(integer)==Some(self.target.assigned_by_id),"target read-back mismatch; check robots");
        for r in &self.rules{
            let Some(expected)=f.get(&r.key)else{continue};
            let actual=item.get(&r.key).with_context(||format!("missing read-back {}",r.key))?;
            let ok=match &r.op{
                Op::Attachment=>attachment_present(actual),
                Op::Money=>{let(a,cur)=cents(actual)?;let(e,_)=cents(expected)?;a==e&&if typ(meta,&r.key)?=="money"{cur.as_deref()==Some("RUB")}else{cur.as_deref().map_or(true,|s|s=="RUB")}},
                Op::Field(n) if date_source(n)=>actual.as_str().zip(expected.as_str()).is_some_and(|(a,e)|a.get(..10)==Some(e)),
                Op::Lookup(..)=>integer(actual)==integer(expected),
                Op::Field(n) if n=="amount_kopecks"=>integer(actual)==integer(expected),
                Op::Constant(v) if v.is_i64()=>integer(actual)==integer(expected),
                _=>actual==expected,
            };
            ensure!(ok,"read-back mismatch {}",r.key);
        }
        // Integration never populates the old incoming-document reference.
        for (k,v) in item.as_object().context("invalid read-back item")? {
            if k.to_ascii_lowercase().starts_with("ufcrm")&&k.to_ascii_lowercase().ends_with("incoming") {ensure!(absent_link(v),"incoming reference unexpectedly populated: {k}");}
        }
        Ok(())
    }
}
fn enum_has(info:&Value,id:i64)->bool{info.get("items").and_then(Value::as_array).is_some_and(|a|a.iter().any(|v|v.get("ID").or_else(||v.get("id")).and_then(integer)==Some(id)))}
