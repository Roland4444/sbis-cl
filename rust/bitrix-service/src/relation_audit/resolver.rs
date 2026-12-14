//! Pure matching over a verified read-only snapshot. No CRM codes or SPA IDs.
use super::*;
use model::{Process,Relation};
use schema::Schema;
use chrono::NaiveDate;

fn number(s:&str)->String{s.trim().trim_start_matches('№').split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()}
fn inn(s:&str)->bool{matches!(s.len(),10|12)&&s.bytes().all(|b|b.is_ascii_digit())}
fn pair(a:&str,b:&str)->Option<(String,String)>{if !inn(a)||!inn(b)||a==b{return None;}if a<b{Some((a.into(),b.into()))}else{Some((b.into(),a.into()))}}
fn date(s:&str)->Option<NaiveDate>{let p=s.get(..10)?;if s.len()!=10&&!s.get(10..).is_some_and(|t|t.starts_with('T')){return None;}NaiveDate::parse_from_str(p,"%Y-%m-%d").ok()}
fn rejected(v:&Value)->bool{scalar(&v["stageId"]).ends_with(":FAIL")}
fn read(v:&Value,k:&str)->String{scalar(&v[k])}
fn kind(p:&Process,m:&Schema,v:&Value)->Option<String>{p.kind_field.as_ref().and_then(|k|m.enum_by_id.get(&read(v,k))).cloned()}
fn tuple(v:&Value,keys:&[String;4])->[String;4]{std::array::from_fn(|i|read(v,&keys[i]))}
fn allowed(k:&Option<String>,r:&Relation)->bool{r.target_kinds.is_empty()||k.as_ref().is_some_and(|s|r.target_kinds.contains(s))}
fn status(s:&str)->Value{json!({"status":s})}

pub struct Index<'a>{p:&'a Process,m:&'a Schema,by_number:BTreeMap<String,Vec<&'a Value>>,by_id:BTreeMap<u64,&'a Value>}
impl<'a> Index<'a>{
    pub fn new(p:&'a Process,m:&'a Schema,rows:&'a [Value])->Self{
        let mut by_number:BTreeMap<String,Vec<&Value>>=BTreeMap::new();let mut by_id=BTreeMap::new();
        for v in rows{let n=number(&read(v,&p.identity[0]));if !n.is_empty(){by_number.entry(n).or_default().push(v);}if let Some(id)=positive(&v["id"]){by_id.insert(id,v);}}
        Self{p,m,by_number,by_id}
    }
    pub fn resolve(&self,r:&Relation,key:&[String;4],source_id:Option<u64>)->Value {
        let [num,dt,a,b]=key;let n=number(num);let d=date(dt);
        if n.is_empty(){return status("MISSING_NUMBER");}let Some(p)=pair(a,b) else{return status("MISSING_OR_INVALID_PARTIES");};
        if !dt.is_empty()&&d.is_none(){return status("INVALID_DATE");}
        let(mut ids,mut incomplete,mut fail,mut non_main)=(Vec::new(),Vec::new(),Vec::new(),Vec::new());
        if let Some(rows)=self.by_number.get(&n){for c in rows {
            let id=positive(&c["id"]).expect("validated item ID");if source_id==Some(id){continue;}
            let k=kind(self.p,self.m,c);
            if k.is_some()&&!allowed(&k,r){non_main.push(id);continue;}
            let [_,cd,ca,cb]=tuple(c,&self.p.identity);let cp=pair(&ca,&cb);
            if [ca.as_str(),cb.as_str()].iter().any(|v|inn(v)&&*v!=p.0.as_str()&&*v!=p.1.as_str()){continue;}
            if cp.as_ref().is_some_and(|v|v!=&p){continue;}
            let cd=date(&cd);if let (Some(w),Some(g))=(d,cd){if w!=g{continue;}}
            if rejected(c){fail.push(id);continue;}
            if cp.is_none()||!allowed(&k,r)||(d.is_some()&&cd.is_none()){incomplete.push(id);continue;}
            ids.push(id);
        }}
        for a in [&mut ids,&mut incomplete,&mut fail,&mut non_main]{a.sort_unstable();}
        let s=if ids.len()>1{"AMBIGUOUS"}else if !incomplete.is_empty(){"REVIEW_INCOMPLETE_CANDIDATES"}else if ids.len()==1{"FOUND"}else{"NOT_FOUND"};
        json!({"status":s,"target_item_id":if s=="FOUND"{ids.first().copied()}else{None},"candidate_ids":ids,"incomplete_ids":incomplete,"excluded_fail_ids":fail,"excluded_kind_ids":non_main})
    }
}
fn link(v:&Value,k:&str,index:&Index<'_>)->Value{let raw=&v[k];let id=positive(raw);let state=if id.is_some(){"NUMERIC"}else if raw.is_null()||raw.as_str().is_some_and(|s|s.trim().is_empty())||scalar(raw)=="0"{"EMPTY"}else{"INVALID"};json!({"field":k,"id":id,"state":state,"present_in_snapshot":id.map(|i|index.by_id.contains_key(&i))})}
fn comparison(result:&Value,links:&[Value])->&'static str{
    let ids:BTreeSet<_>=links.iter().filter_map(|v|positive(&v["id"])).collect();
    if ids.len()>1{return "LINK_CONFLICT";}
    if links.iter().any(|v|v["state"]=="INVALID"){return "INVALID_LINK";}
    match (positive(&result["target_item_id"]),ids.first().copied()){
        (Some(t),Some(x)) if t==x=>"MATCHES_RESOLVER",(Some(_),Some(_))=>"DIFFERS_FROM_RESOLVER",(Some(_),None)=>"UNLINKED_FOUND",(None,Some(_))=>"EXISTING_UNVERIFIED",_=>"NO_LINK_NO_TARGET"
    }
}
fn existing_only(p:&Process,r:&Relation,v:&Value,index:&Index<'_>,links:&[Value])->Value {
    let ids:BTreeSet<_>=links.iter().filter_map(|v|positive(&v["id"])).collect();
    if ids.len()>1{return status("LINK_CONFLICT");}if links.iter().any(|v|v["state"]=="INVALID"){return status("INVALID_PARENT_LINK");}
    let Some(id)=ids.first() else{return status("NO_PARENT");};
    if p.target.entity==index.p.target.entity&&positive(&v["id"])==Some(*id){return status("SELF_LINK");}
    let Some(parent)=index.by_id.get(id) else{return status("PARENT_NOT_IN_SNAPSHOT");};
    if rejected(parent)||!allowed(&kind(index.p,index.m,parent),r){return status("PARENT_TYPE_OR_STAGE_REVIEW");}
    let [_,_,a,b]=tuple(v,&p.identity);let [_,_,c,d]=tuple(parent,&index.p.identity);
    match (pair(&a,&b),pair(&c,&d)){(Some(a),Some(b)) if a!=b=>status("PARTY_MISMATCH"),(Some(_),Some(_))=>status("PARTIES_MATCH_REFERENCE_UNVERIFIED"),_=>status("PARTIES_INCOMPLETE")}
}
fn count(map:&mut BTreeMap<String,u64>,s:&str){*map.entry(s.to_owned()).or_default()+=1;}
pub fn audit(p:&Process,m:&Schema,r:&Relation,rows:&[Value],index:&Index<'_>)->Value {
    let(mut counts,mut comparisons,mut before_skip)=(BTreeMap::new(),BTreeMap::new(),BTreeMap::new());let mut output=Vec::new();
    for v in rows {
        let k=kind(p,m,v);if !r.when_kinds.is_empty()&&!k.as_ref().is_some_and(|s|r.when_kinds.contains(s)){continue;}
        let links:Vec<_>=r.writes.iter().map(|k|link(v,k,index)).collect();
        let flag=r.skip_flag.as_ref().map(|k|schema::flag(&v[k.as_str()])).unwrap_or(Some(false));
        let same_entity=p.target.entity==index.p.target.entity;
        let raw=if let Some(fields)=&r.matching{match flag{Some(true)=>status("NOT_REQUIRED"),None=>status("INVALID_SKIP_FLAG"),Some(false)=>index.resolve(r,&tuple(v,fields),if same_entity{positive(&v["id"])}else{None})}}else{existing_only(p,r,v,index,&links)};
        count(&mut before_skip,&scalar(&raw["status"]));
        let result=if rejected(v){status("SKIP_REJECTED")}else{raw};
        let s=scalar(&result["status"]);count(&mut counts,&s);
        let cmp=if s=="SKIP_REJECTED"{"SKIP_REJECTED"}else if r.matching.is_none(){"EXISTING_ONLY"}else{comparison(&result,&links)};count(&mut comparisons,cmp);
        output.push(json!({"source_item_id":v["id"],"source_stage":v["stageId"],"source_kind":k,"resolution":result,"comparison":cmp,"links":links}));
    }
    json!({"source":p.name,"relation":r.name,"target":index.p.name,"source_entity_type_id":p.target.entity,"target_entity_type_id":index.p.target.entity,"status_counts":counts,"before_rejected_source_filter":before_skip,"comparison_counts":comparisons,"rows":output})
}

#[cfg(test)] mod tests{
use super::*;
fn p()->Process{Process{name:"arbitrary".into(),target:model::Target{entity:9999,category:123,stage:"DT9999_123:NEW".into(),assignee:1},identity:["n","d","a","b"].map(str::to_owned),kind_field:Some("k".into()),kinds:BTreeMap::new(),relations:vec![]}}
fn m()->Schema{Schema{meta:Value::Null,enum_by_id:BTreeMap::from([("17".into(),"contract".into()),("18".into(),"annex".into())])}}
fn r()->Relation{Relation{name:"link".into(),target:"arbitrary".into(),matching:Some(["n","d","a","b"].map(str::to_owned)),writes:vec!["ref".into()],when_kinds:vec![],target_kinds:vec!["contract".into()],skip_flag:None}}
const A:&str="3000013051";const B:&str="2311340074";
fn row(id:u64,k:u64,a:&str,b:&str)->Value{json!({"id":id,"n":"№ 0202-26","d":"2026-02-02T03:00:00+03:00","a":a,"b":b,"k":k,"stageId":"DT9999_123:NEW","ref":null})}
fn key()->[String;4]{["0202-26","2026-02-02",A,B].map(str::to_owned)}
#[test]fn arbitrary_target_and_reversed_parties(){let(p,m,r)=(p(),m(),r());let rows=[row(1,17,B,A),row(2,18,A,B)];let i=Index::new(&p,&m,&rows);assert_eq!(i.resolve(&r,&key(),None)["target_item_id"],1);}
#[test]fn ambiguity_is_not_latest(){let(p,m,r)=(p(),m(),r());let rows=[row(1,17,A,B),row(2,17,A,B)];assert_eq!(Index::new(&p,&m,&rows).resolve(&r,&key(),None)["status"],"AMBIGUOUS");}
#[test]fn incomplete_blocks_exact(){let(p,m,r)=(p(),m(),r());let rows=[row(1,17,A,B),row(2,17,A,"")];assert_eq!(Index::new(&p,&m,&rows).resolve(&r,&key(),None)["status"],"REVIEW_INCOMPLETE_CANDIDATES");}
#[test]fn rejected_target_and_self_excluded(){let(p,m,r)=(p(),m(),r());let mut rows=[row(1,17,A,B),row(2,17,A,B)];rows[1]["stageId"]=json!("DT9999_123:FAIL");assert_eq!(Index::new(&p,&m,&rows).resolve(&r,&key(),Some(1))["status"],"NOT_FOUND");}
#[test]fn rejected_source_skipped(){let(p,m,r)=(p(),m(),r());let rows=[row(1,17,A,B)];let mut src=row(2,17,A,B);src["stageId"]=json!("DT9999_123:FAIL");let a=audit(&p,&m,&r,&[src],&Index::new(&p,&m,&rows));assert_eq!(a["status_counts"]["SKIP_REJECTED"],1);assert_eq!(a["before_rejected_source_filter"]["FOUND"],1);}
#[test]fn conflict_preserved(){let(p,m,mut r)=(p(),m(),r());r.writes.push("ref2".into());let rows=[row(1,17,A,B)];let mut src=row(2,17,A,B);src["ref"]=json!(1);src["ref2"]=json!(3);let a=audit(&p,&m,&r,&[src],&Index::new(&p,&m,&rows));assert_eq!(a["comparison_counts"]["LINK_CONFLICT"],1);}
#[test]fn not_required_boolean(){let(p,m,mut r)=(p(),m(),r());r.skip_flag=Some("skip".into());let rows=[row(1,17,A,B)];let mut src=row(2,17,A,B);src["skip"]=json!(true);let a=audit(&p,&m,&r,&[src],&Index::new(&p,&m,&rows));assert_eq!(a["status_counts"]["NOT_REQUIRED"],1);}
}
