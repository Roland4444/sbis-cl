//! Read-only contract matching audit. No registration service, AMQP or database.
use anyhow::{bail, ensure, Context, Result};
use chrono::NaiveDate;
use serde_json::{json, Map, Value};
use std::{collections::{BTreeMap, BTreeSet}, fs, path::Path, time::Duration};

const C_FIELDS: &[&str] = &["id","categoryId","stageId","ufCrm24ContractNumber","ufCrm24DocDate","ufCrm24ContractKind","ufCrm24PartyAInn","ufCrm24PartyBInn","ufCrm24ParentContract"];
const I_FIELDS: &[&str] = &["id","categoryId","stageId","ufCrm26StatedContractNumber","ufCrm26StatedContractDate","ufCrm26PayerInn","ufCrm26RecipientInn","ufCrm26ContractLink","parentId1078","ufCrm26ContractNotRequired"];
fn scalar(v: &Value) -> String { match v {Value::String(s)=>s.trim().to_owned(),Value::Number(n)=>n.to_string(),_=>String::new()} }
fn s(v:&Value,k:&str)->String { scalar(&v[k]) }
fn positive(v:&Value)->Option<u64> { scalar(v).parse::<u64>().ok().filter(|n|*n>0) }
fn number(s:&str)->String { s.trim().trim_start_matches('№').split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase() }
fn inn(s:&str)->bool { matches!(s.len(),10|12) && s.bytes().all(|b|b.is_ascii_digit()) }
fn pair(a:&str,b:&str)->Option<(String,String)> { if !inn(a)||!inn(b)||a==b {return None;} if a<b {Some((a.into(),b.into()))}else{Some((b.into(),a.into()))} }
fn date(s:&str)->Option<NaiveDate> { let p=s.get(..10)?; if s.len()!=10 && !s.get(10..).is_some_and(|t|t.starts_with('T')){return None;} NaiveDate::parse_from_str(p,"%Y-%m-%d").ok() }
fn rejected(c:&Value)->bool { s(c,"stageId").ends_with(":FAIL") }
#[derive(Clone,Debug)]
struct Kinds { main:BTreeSet<String>, child:BTreeSet<String>, other:BTreeSet<String> }
impl Kinds {
    fn dump()->Self { Self{main:["536","774"].into_iter().map(str::to_owned).collect(),child:["538","540","776","780"].into_iter().map(str::to_owned).collect(),other:BTreeSet::new()} }
    fn classify(&self,c:&Value)->&'static str {let k=s(c,"ufCrm24ContractKind");if self.main.contains(&k){"main"}else if self.child.contains(&k){"child"}else if self.other.contains(&k){"other"}else{"unknown"}}
    fn from_meta(m:&Value)->Result<Self>{
        let mut k=Self{main:BTreeSet::new(),child:BTreeSet::new(),other:BTreeSet::new()};
        let items=m["ufCrm24ContractKind"]["items"].as_array().context("missing ContractKind enum items")?;
        for x in items {let id=scalar(x.get("ID").or_else(||x.get("id")).unwrap_or(&Value::Null));let label=scalar(x.get("VALUE").or_else(||x.get("value")).unwrap_or(&Value::Null)).to_lowercase();ensure!(!id.is_empty()&&!label.is_empty(),"invalid enum metadata");
            if ["договор","договор-оферта","договор – оферта","договор - оферта","оферта"].contains(&label.as_str()){k.main.insert(id);}
            else if ["дополнительное соглашение","доп. соглашение","дс","приложение","спецификация","протокол","заказ"].contains(&label.as_str()){k.child.insert(id);}
            else{k.other.insert(id);}
        }
        ensure!(!k.main.is_empty(),"no recognized main contract enum labels; inspect metadata"); Ok(k)
    }
}
struct Resolver<'a>{index:BTreeMap<String,Vec<&'a Value>>,kinds:Kinds}
impl<'a> Resolver<'a>{
 fn new(cs:&'a [Value],kinds:Kinds)->Self{let mut index:BTreeMap<String,Vec<&Value>>=BTreeMap::new();for c in cs{let n=number(&s(c,"ufCrm24ContractNumber"));if !n.is_empty(){index.entry(n).or_default().push(c);}}Self{index,kinds}}
 fn resolve(&self,num:&str,dt:&str,a:&str,b:&str)->Value {
    let n=number(num); let p=pair(a,b); let d=date(dt);
    if n.is_empty(){return json!({"status":"MISSING_NUMBER"});}
    if p.is_none(){return json!({"status":"MISSING_OR_INVALID_PARTIES"});}
    if !dt.is_empty()&&d.is_none(){return json!({"status":"INVALID_DATE"});}
    let p=p.unwrap(); let mut ids=Vec::new();let mut uncertain=Vec::new();let mut rejected_ids=Vec::new(); let mut excluded=Vec::new();
    if let Some(cs)=self.index.get(&n){for c in cs{let id=positive(&c["id"]).expect("validated id");
        let kind=self.kinds.classify(c); if kind=="child"||kind=="other"{excluded.push(id);continue;}
        let ca=s(c,"ufCrm24PartyAInn");let cb=s(c,"ufCrm24PartyBInn");let cp=pair(&ca,&cb);
        // An explicitly different valid party or date disqualifies a candidate.
        if [ca.as_str(),cb.as_str()].iter().any(|v|inn(v)&&*v!=p.0.as_str()&&*v!=p.1.as_str()){continue;}
        if cp.as_ref().is_some_and(|x|x!=&p){continue;}
        let cd=date(&s(c,"ufCrm24DocDate")); if let (Some(w),Some(g))=(d,cd){if w!=g{continue;}}
        if rejected(c){rejected_ids.push(id);continue;}
        // Do not infer the missing party from titles, company IDs or recipient field.
        if cp.is_none()||kind!="main"||(d.is_some()&&cd.is_none()){uncertain.push(id);continue;}
        ids.push(id);
    }}
    for a in [&mut ids,&mut uncertain,&mut rejected_ids,&mut excluded]{a.sort_unstable();}
    let status=if ids.len()>1{"AMBIGUOUS"}else if !uncertain.is_empty(){"REVIEW_INCOMPLETE_CANDIDATES"}else if ids.len()==1{"FOUND"}else{"NOT_FOUND"};
    json!({"status":status,"contract_id":if status=="FOUND"{ids.first().copied()}else{None},"candidate_ids":ids,"incomplete_ids":uncertain,"excluded_fail_ids":rejected_ids,"excluded_non_main_ids":excluded})
 }
}
fn link_state(v:&Value,key:&str)->Value{let raw=&v[key];let id=positive(raw);let state=if id.is_some(){"NUMERIC"}else if raw.is_null()||scalar(raw).is_empty()&&(raw.is_string())||scalar(raw)=="0"{"EMPTY"}else{"INVALID"};json!({"id":id,"state":state})}
fn compare(r:&Value, link:&Value,parent:&Value)->&'static str{let a=positive(&link["id"]);let b=positive(&parent["id"]);let target=positive(&r["contract_id"]);if a.is_some()&&b.is_some()&&a!=b{return "LINK_CONFLICT";} if link["state"]=="INVALID"||parent["state"]=="INVALID"{return "INVALID_LINK";}
 match (target,a.or(b)){(Some(t),Some(x)) if t==x=>"MATCHES_RESOLVER",(Some(_),Some(_))=>"DIFFERS_FROM_RESOLVER",(Some(_),None)=>"UNLINKED_FOUND",(None,Some(_))=>"EXISTING_UNVERIFIED",_=>"NO_LINK_NO_TARGET"}}
fn validate_rows(rows:&[Value],category:u64)->Result<()> {let mut ids=BTreeSet::new();for v in rows{let id=positive(&v["id"]).context("missing positive item id")?;ensure!(positive(&v["categoryId"])==Some(category),"unexpected category for item {id}");ensure!(ids.insert(id),"duplicate item ID {id}");}Ok(())}
fn load(p:&str)->Result<Vec<Value>>{let v:Value=serde_json::from_slice(&fs::read(p)?)?;v.as_array().cloned().context("expected JSON array of CRM items")}
// List responses may omit categoryId despite selecting it. Never trust the
// filter alone: the actual stage must identify the expected SPA and category.
fn project_live_row(item:&Value,e:u64,cat:u64,names:&BTreeMap<&str,&str>)->Result<(Value,bool)> {
    let id=positive(&item["id"]).context("missing positive live item id")?;
    let stage=item.get("stageId").and_then(Value::as_str).context("missing live stageId")?;
    let prefix=format!("DT{e}_{cat}:");
    ensure!(stage.strip_prefix(&prefix).is_some_and(|s|!s.is_empty()),
        "unexpected stage for entity {e}, item {id}: {stage}");
    let mut out=Map::new();
    let mut derived=false;
    for (&key,&orig) in names {
        let value=item.get(orig).or_else(||item.get(key));
        if key=="categoryId" {
            match value {
                Some(v)=>{ensure!(positive(v)==Some(cat),"unexpected category for entity {e}, item {id}");out.insert(key.to_owned(),v.clone());}
                None=>{derived=true;out.insert(key.to_owned(),json!(cat));}
            }
        } else {
            let val=value.with_context(||format!("selected field not returned: {e}/{key}; item={id}; expected wire key={orig}; returned keys={:?}",item.as_object().map(|m|m.keys().collect::<Vec<_>>()).unwrap_or_default()))?;
            out.insert(key.to_owned(),val.clone());
        }
    }
    Ok((Value::Object(out),derived))
}
struct ReadRest{base:String,client:reqwest::Client}
impl ReadRest{
 fn new()->Result<Self>{let mut base=None;for e in dotenvy::from_path_iter(".env").map_err(|_|anyhow::anyhow!("cannot open .env"))?{let(k,v)=e.map_err(|_|anyhow::anyhow!("invalid .env syntax"))?;if k=="BITRIX_WEBHOOK"{ensure!(base.replace(v).is_none(),"duplicate BITRIX_WEBHOOK");}}
 let base=base.context("BITRIX_WEBHOOK missing")?;let url=reqwest::Url::parse(&base).map_err(|_|anyhow::anyhow!("invalid webhook URL"))?;ensure!(url.scheme()=="https"&&url.host_str().is_some()&&url.query().is_none()&&url.fragment().is_none(),"HTTPS webhook required");Ok(Self{base,client:reqwest::Client::builder().timeout(Duration::from_secs(60)).redirect(reqwest::redirect::Policy::none()).build()?})}
 async fn call(&self,m:&str,b:Value)->Result<Value>{ensure!(["crm.item.fields","crm.item.list","crm.item.get"].contains(&m),"method not allowed in audit");let r=self.client.post(format!("{}/{}.json",self.base.trim_end_matches('/'),m)).json(&b).send().await.map_err(|_|anyhow::anyhow!("{m}: transport error"))?;let status=r.status();let v:Value=r.json().await.map_err(|_|anyhow::anyhow!("{m}: invalid JSON"))?;ensure!(status.is_success()&&v.get("error").is_none(),"{m}: REST error ({status})");Ok(v)}
 async fn fields(&self,e:u64)->Result<Value>{Ok(self.call("crm.item.fields",json!({"entityTypeId":e})).await?.pointer("/result/fields").context("missing metadata")?.clone())}
 async fn list(&self,e:u64,cat:u64,keys:&[&str],meta:&Value)->Result<Vec<Value>>{
   let mut names=BTreeMap::new();for &k in keys{let f=meta.get(k).with_context(||format!("missing field {e}/{k}"))?;let original=if k.starts_with("ufCrm"){f["upperName"].as_str().filter(|x|x.starts_with("UF_CRM_")).with_context(||format!("missing upperName for {k}"))?}else{k};names.insert(k,original);}
   let select:Vec<_>=names.values().copied().collect();let mut start=0u64;let mut rows=Vec::new();let mut seen=BTreeSet::new();let mut total=None;
   let mut wildcard=false;let mut derived_count=0usize;
   loop {
     ensure!(seen.insert(start),"pagination loop");
     let mut v=self.call("crm.item.list",json!({"entityTypeId":e,"useOriginalUfNames":"Y","filter":{"categoryId":cat},"order":{"id":"ASC"},"select":if wildcard{vec!["*"]}else{select.clone()},"start":start})).await?;
     let page=v.pointer("/result/items").and_then(Value::as_array).context("missing items")?;
     // Retry the same page once with all fields if explicit projection omitted any.
     if !wildcard && page.iter().any(|item|names.iter().any(|(&key,&orig)|item.get(orig).or_else(||item.get(key)).is_none())) {
       println!("[READ FALLBACK] entity={e} start={start} select=*; explicit projection omitted fields");
       let prior_total=v["total"].as_u64();
       tokio::time::sleep(Duration::from_millis(300)).await;
       v=self.call("crm.item.list",json!({"entityTypeId":e,"useOriginalUfNames":"Y","filter":{"categoryId":cat},"order":{"id":"ASC"},"select":["*"],"start":start})).await?;
       if let (Some(a),Some(b))=(prior_total,v["total"].as_u64()){ensure!(a==b,"dataset changed during projection retry");}
       wildcard=true;
     }
     if let Some(t)=v["total"].as_u64(){if let Some(old)=total{ensure!(old==t,"dataset changed during pagination");}total=Some(t);}
     let page=v.pointer("/result/items").and_then(Value::as_array).context("missing items")?;
     for item in page {let (out,derived)=project_live_row(item,e,cat,&names)?;if derived{derived_count+=1;}rows.push(out);}
     println!("[READ] entity={e} rows={} category_from_stage={derived_count}",rows.len());
     match v.get("next"){None|Some(Value::Null)=>break,Some(n)=>{let next=positive(n).context("invalid next cursor")?;ensure!(next>start,"non-increasing next cursor");start=next;}}
     tokio::time::sleep(Duration::from_millis(300)).await;
   }
   if let Some(t)=total{ensure!(t==rows.len() as u64,"incomplete pagination");}
   validate_rows(&rows,cat)?;println!("[READ COMPLETE] entity={e} rows={} category_from_stage={derived_count} wildcard={wildcard}",rows.len());Ok(rows)
 }
}
fn audit(cs:&[Value],invs:&[Value],kinds:Kinds,probes:&[String],mode:&str)->Result<Value>{
 validate_rows(cs,38)?;validate_rows(invs,48)?;let res=Resolver::new(cs,kinds.clone());let mut statuses=BTreeMap::<String,u64>::new();let mut links=BTreeMap::<String,u64>::new();let mut results=Vec::new();let all:BTreeSet<_>=cs.iter().filter_map(|x|positive(&x["id"])).collect();
 for i in invs {let r=if s(i,"ufCrm26ContractNotRequired")=="Y"{json!({"status":"NOT_REQUIRED"})}else{res.resolve(&s(i,"ufCrm26StatedContractNumber"),&s(i,"ufCrm26StatedContractDate"),&s(i,"ufCrm26PayerInn"),&s(i,"ufCrm26RecipientInn"))};let a=link_state(i,"ufCrm26ContractLink");let b=link_state(i,"parentId1078");let cmp=compare(&r,&a,&b);*statuses.entry(s(&r,"status")).or_default()+=1;*links.entry(cmp.into()).or_default()+=1;results.push(json!({"invoice_id":i["id"],"stage":i["stageId"],"resolution":r,"contract_link":a,"parent_link":b,"comparison":cmp,"contract_link_present_in_snapshot":positive(&a["id"]).map(|id|all.contains(&id)),"parent_link_present_in_snapshot":positive(&b["id"]).map(|id|all.contains(&id))}));}
 // ContractBasis is not interpreted as a number: its semantic type is not established.
 let children:Vec<_>=cs.iter().filter(|c|kinds.classify(c)=="child").map(|c|{let a=link_state(c,"ufCrm24ParentContract");let p=positive(&a["id"]).and_then(|id|cs.iter().find(|x|positive(&x["id"])==Some(id)));let pp=p.and_then(|v|pair(&s(v,"ufCrm24PartyAInn"),&s(v,"ufCrm24PartyBInn")));let cp=pair(&s(c,"ufCrm24PartyAInn"),&s(c,"ufCrm24PartyBInn"));let state=match p{None if a["state"]=="INVALID"=>"INVALID_PARENT_LINK",None if positive(&a["id"]).is_some()=>"PARENT_NOT_IN_SNAPSHOT",None=>"NO_PARENT",Some(v) if rejected(v)||kinds.classify(v)!="main"=>"PARENT_TYPE_OR_STAGE_REVIEW",Some(_) if cp.is_some()&&pp.is_some()&&cp!=pp=>"PARTY_MISMATCH",Some(_) if cp.is_some()&&cp==pp=>"PARTIES_MATCH_REFERENCE_UNVERIFIED",Some(_)=>"PARTIES_INCOMPLETE"};json!({"child_id":c["id"],"parent_link":a,"status":state})}).collect();
 let mut child_counts=BTreeMap::<String,u64>::new();for c in &children{*child_counts.entry(s(c,"status")).or_default()+=1;}
 ensure!(probes.len()%4==0,"probe requires NUMBER DATE INN_A INN_B");let checks:Vec<_>=probes.chunks_exact(4).map(|p|json!({"number":p[0],"date":p[1],"resolution":res.resolve(&p[0],&p[1],&p[2],&p[3])})).collect();
 Ok(json!({"mode":mode,"writes":false,"contracts":cs.len(),"invoices":invs.len(),"main_kind_ids":kinds.main,"child_kind_ids":kinds.child,"policy":"strict number (case/space/leading № only), both PartyA/B INNs, optional exact date, exclude :FAIL, no guesses, no writes","invoice_status_counts":statuses,"existing_link_counts":links,"child_status_counts":child_counts,"probes":checks,"invoice_rows":results,"child_rows":children}))
}
#[tokio::main]
async fn main()->Result<()> {let args:Vec<String>=std::env::args().skip(1).collect();let mode=args.first().map(String::as_str).unwrap_or("");
 if mode=="--card14" {ensure!(args.len()==1,"--card14 takes no arguments");let rest=ReadRest::new()?;let meta=rest.fields(1140).await?;let original=meta["ufCrm52Contractamount"]["upperName"].as_str().context("missing amount upperName")?;let r=rest.call("crm.item.get",json!({"entityTypeId":1140,"id":14,"useOriginalUfNames":"Y"})).await?;let i=r.pointer("/result/item").context("missing item")?;ensure!(positive(&i["id"])==Some(14)&&positive(&i["categoryId"])==Some(74),"unexpected card");let amount=i.get(original).or_else(||i.get("ufCrm52Contractamount")).context("amount not returned; inspect schema")?;println!("[CARD14] {}",json!({"id":14,"amount":amount}));return Ok(());}
 let (c,i,k,rest)=match mode{"--dump"=>{ensure!(args.len()>=3,"--dump CONTRACTS.json INVOICES.json [--probe NUMBER DATE INN_A INN_B ...]");(load(&args[1])?,load(&args[2])?,Kinds::dump(),&args[3..])},"--live"=>{let r=ReadRest::new()?;let cm=r.fields(1078).await?;let im=r.fields(1084).await?;let k=Kinds::from_meta(&cm)?;(r.list(1078,38,C_FIELDS,&cm).await?,r.list(1084,48,I_FIELDS,&im).await?,k,&args[1..])},_=>bail!("usage: --dump CONTRACTS.json INVOICES.json | --live | --card14; optional --probe NUMBER DATE INN_A INN_B")};
 let mut probes=Vec::new();for p in rest.chunks(5){ensure!(p.len()==5&&p[0]=="--probe","expected --probe NUMBER DATE INN_A INN_B");probes.extend_from_slice(&p[1..]);}
 let report=audit(&c,&i,k,&probes,mode)?;let path=Path::new("contract-resolver-report.json");fs::write(path,serde_json::to_vec_pretty(&report)?)?;for key in ["contracts","invoices","invoice_status_counts","existing_link_counts","child_status_counts","probes"]{println!("[AUDIT] {key}={}",report[key]);}println!("[READ ONLY] report={}",path.display());Ok(())}

#[cfg(test)] mod tests{use super::*;
 fn c(id:u64,kind:u64,n:&str,d:&str,a:&str,b:&str)->Value{json!({"id":id,"ufCrm24ContractKind":kind,"ufCrm24ContractNumber":n,"ufCrm24DocDate":d,"ufCrm24PartyAInn":a,"ufCrm24PartyBInn":b,"stageId":"DT1078_38:SUCCESS"})}
 const A:&str="3000013051";const B:&str="2311340074";
 #[test]fn exact_and_reversed(){let cs=[c(1,536,"№ 0202-26","2026-02-02T03:00:00+03:00",B,A)];let r=Resolver::new(&cs,Kinds::dump());assert_eq!(r.resolve("0202-26","2026-02-02",A,B)["contract_id"],1);assert_eq!(r.resolve("020226","",A,B)["status"],"NOT_FOUND");assert_eq!(r.resolve("0202-26","2026-02-03",A,B)["status"],"NOT_FOUND");}
 #[test]fn duplicate_not_latest(){let cs=[c(1,536,"1","2025-01-01",A,B),c(2,536,"1","2026-01-01",A,B)];let r=Resolver::new(&cs,Kinds::dump());assert_eq!(r.resolve("1","",A,B)["status"],"AMBIGUOUS");assert_eq!(r.resolve("1","2026-01-01",A,B)["contract_id"],2);}
 #[test]fn no_children_no_fail(){let mut cs=[c(1,538,"1","2026-01-01",A,B),c(2,536,"1","2026-01-01",A,B)];cs[1]["stageId"]=json!("DT1078_38:FAIL");assert_eq!(Resolver::new(&cs,Kinds::dump()).resolve("1","",A,B)["status"],"NOT_FOUND");}
 #[test]fn incomplete_blocks(){let cs=[c(1,536,"1","2026-01-01",A,B),c(2,536,"1","2026-01-01",A,"")];assert_eq!(Resolver::new(&cs,Kinds::dump()).resolve("1","",A,B)["status"],"REVIEW_INCOMPLETE_CANDIDATES");}
 #[test]fn invalid_inputs(){let cs=[];let r=Resolver::new(&cs,Kinds::dump());assert_eq!(r.resolve("1","2026-02-30",A,B)["status"],"INVALID_DATE");assert_eq!(r.resolve("1","",A,A)["status"],"MISSING_OR_INVALID_PARTIES");assert_eq!(r.resolve("","",A,B)["status"],"MISSING_NUMBER");}
 #[test]fn conflict(){let r=json!({"contract_id":1});assert_eq!(compare(&r,&json!({"id":1}),&json!({"id":2})),"LINK_CONFLICT");assert_eq!(link_state(&json!({"a":"="}),"a")["state"],"INVALID");}
 #[test]fn live_projection_category_from_stage(){
    let names=BTreeMap::from([("id","id"),("categoryId","categoryId"),("stageId","stageId"),("ufCrm24ContractNumber","UF_CRM_24_CONTRACT_NUMBER")]);
    let item=json!({"id":2422,"stageId":"DT1078_38:SUCCESS","UF_CRM_24_CONTRACT_NUMBER":"0202-26"});
    let (row,derived)=project_live_row(&item,1078,38,&names).unwrap();
    assert!(derived);assert_eq!(row["categoryId"],38);assert_eq!(row["ufCrm24ContractNumber"],"0202-26");
    validate_rows(&[row],38).unwrap();
    let mut explicit=item.clone();explicit["categoryId"]=json!(38);
    assert!(!project_live_row(&explicit,1078,38,&names).unwrap().1);
 }
 #[test]fn live_projection_rejects_wrong_category_or_stage(){
    let names=BTreeMap::from([("id","id"),("categoryId","categoryId"),("stageId","stageId")]);
    for item in [json!({"id":1,"stageId":"DT1078_380:NEW"}),json!({"id":1,"stageId":"DT1084_38:NEW"}),json!({"id":1,"stageId":"DT1078_38:"}),json!({"id":1,"stageId":"DT1078_38:NEW","categoryId":48}),json!({"id":1,"stageId":"DT1078_38:NEW","categoryId":null}),json!({"id":1})]{
        assert!(project_live_row(&item,1078,38,&names).is_err());
    }
 }
 #[test]fn live_projection_does_not_invent_missing_uf(){
    let names=BTreeMap::from([("id","id"),("categoryId","categoryId"),("stageId","stageId"),("ufCrm24PartyAInn","UF_CRM_24_PARTY_A_INN")]);
    let mut item=json!({"id":1,"stageId":"DT1078_38:NEW"});
    assert!(project_live_row(&item,1078,38,&names).is_err());
    item["UF_CRM_24_PARTY_A_INN"]=Value::Null;
    assert!(project_live_row(&item,1078,38,&names).is_ok());
 }
}
