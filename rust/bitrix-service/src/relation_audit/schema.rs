//! Validate CRM metadata and resolve semantic document kinds to local enum IDs.
use super::*;
use model::{Process,Relation};

#[derive(Debug)]
pub struct Schema { pub meta:Value, pub enum_by_id:BTreeMap<String,String> }
fn field<'a>(m:&'a Value,k:&str)->Result<&'a Value>{m.get(k).with_context(||format!("missing field {k}"))}
fn boolean(v:&Value)->Option<bool>{match v{Value::Bool(b)=>Some(*b),Value::Number(n)=>match n.as_i64(){Some(0)=>Some(false),Some(1)=>Some(true),_=>None},Value::String(s)=>match s.as_str(){"Y"|"1"|"true"=>Some(true),"N"|"0"|"false"=>Some(false),_=>None},_=>None}}
fn check(m:&Value,k:&str,types:&[&str],write:bool)->Result<()> {
    let f=field(m,k)?;let typ=f["type"].as_str().context("missing field type")?;
    ensure!(types.contains(&typ),"field {k}: incompatible type {typ}, expected {types:?}");
    ensure!(boolean(&f["isMultiple"])==Some(false),"field {k}: must be scalar");
    if write {ensure!(boolean(&f["isReadOnly"])==Some(false)&&boolean(&f["isImmutable"])==Some(false),"field {k}: read-only or immutable");}
    if k.starts_with("ufCrm"){ensure!(f["upperName"].as_str().is_some_and(|s|s.starts_with("UF_CRM_")),"field {k}: missing original name");}
    Ok(())
}
fn tuple(m:&Value,fields:&[String;4])->Result<()> {
    check(m,&fields[0],&["string"],false)?;check(m,&fields[1],&["date","datetime"],false)?;
    for k in &fields[2..]{check(m,k,&["string"],false)?;}Ok(())
}
fn label(s:&str)->String{s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()}
pub fn process(p:&Process,m:Value)->Result<Schema>{
    check(&m,"id",&["integer"],false)?;check(&m,"categoryId",&["crm_category"],false)?;check(&m,"stageId",&["crm_status"],false)?;
    tuple(&m,&p.identity)?;let mut enum_by_id=BTreeMap::new();
    if let Some(k)=&p.kind_field{
        check(&m,k,&["enumeration"],false)?;
        let items=m[k.as_str()]["items"].as_array().context("missing enum items")?;
        let mut labels:BTreeMap<String,String>=BTreeMap::new();let mut ids=BTreeSet::new();
        for i in items{let id=scalar(i.get("ID").or_else(||i.get("id")).unwrap_or(&Value::Null));let name=scalar(i.get("VALUE").or_else(||i.get("value")).unwrap_or(&Value::Null));ensure!(positive(&json!(id)).is_some()&&!name.is_empty()&&ids.insert(id.clone()),"invalid/duplicate enum ID or label");ensure!(labels.insert(label(&name),id).is_none(),"ambiguous enum label: {name}");}
        for (semantic,display) in &p.kinds{let id=labels.get(&label(display)).with_context(||format!("missing enum label {display}"))?;ensure!(enum_by_id.insert(id.clone(),semantic.clone()).is_none(),"duplicate semantic enum mapping");}
    }
    for r in &p.relations{if let Some(f)=&r.matching{tuple(&m,f)?;}if let Some(f)=&r.skip_flag{check(&m,f,&["boolean"],false)?;}}
    Ok(Schema{meta:m,enum_by_id})
}
fn link_field(p:&Process,r:&Relation,t:&Process,m:&Value,k:&str)->Result<()> {
    check(m,k,&["crm","crm_entity"],true)?;
    let f=&m[k];let set=&f["settings"];
    let wanted=format!("DYNAMIC_{}",t.target.entity);
    let valid=if f["type"]=="crm_entity"{positive(&set["parentEntityTypeId"])==Some(t.target.entity)}else{boolean(&set[wanted.as_str()])==Some(true)};
    ensure!(valid,":{} / :{} field {} does not allow target :{} entity {}; settings={}",p.name,r.name,k,t.name,t.target.entity,set);
    // A bare numeric link is unambiguous only for a single CRM target type.
    if f["type"]=="crm" {let enabled:Vec<_>=set.as_object().context("missing CRM settings")?.iter().filter(|(_,v)|boolean(v)==Some(true)).map(|(k,_)|k.as_str()).collect();ensure!(enabled==vec![wanted.as_str()],"field {k}: multiple/unsupported target types {enabled:?}");}
    Ok(())
}
pub fn links(p:&Process,r:&Relation,t:&Process,m:&Value)->Result<()> {
    ensure!(t.kind_field.is_none()||!r.target_kinds.is_empty(),"typed target requires target-kinds");
    let errors:Vec<_>=r.writes.iter().filter_map(|k|link_field(p,r,t,m,k).err().map(|e|format!("{k}: {e:#}"))).collect();
    ensure!(errors.is_empty(),"{}",errors.join("; "));Ok(())
}
pub fn flag(v:&Value)->Option<bool>{if v.is_null()||v.as_str()==Some(""){Some(false)}else{boolean(v)}}

#[cfg(test)] mod tests{
use super::*;
fn p(name:&str,e:u64)->Process{Process{name:name.into(),target:model::Target{entity:e,category:1,stage:format!("DT{e}_1:NEW"),assignee:1},identity:["n","d","a","b"].map(str::to_owned),kind_field:None,kinds:BTreeMap::new(),relations:vec![]}}
fn r()->Relation{Relation{name:"link".into(),target:"contract".into(),matching:None,writes:vec!["ref".into()],when_kinds:vec![],target_kinds:vec![],skip_flag:None}}
fn f(e:u64)->Value{let mut v=json!({"ref":{"type":"crm","isMultiple":false,"isReadOnly":false,"isImmutable":false,"settings":{"LEAD":"N"}}});let k=format!("DYNAMIC_{e}");v["ref"]["settings"][k.as_str()]=json!("Y");v}
#[test]fn destination_validated(){let s=p("invoice",9001);let t=p("contract",9002);assert!(links(&s,&r(),&t,&f(9002)).is_ok());assert!(links(&s,&r(),&t,&f(9003)).is_err());}
#[test]fn missing_native_link_blocks(){let s=p("invoice",9001);let t=p("contract",9002);let mut r=r();r.writes.push("parentId9002".into());assert!(links(&s,&r,&t,&f(9002)).is_err());}
#[test]fn immutable_or_multiple_link_blocks(){let s=p("invoice",9001);let t=p("contract",9002);for k in ["isMultiple","isReadOnly","isImmutable"]{let mut f=f(9002);f["ref"][k]=json!(true);assert!(links(&s,&r(),&t,&f).is_err());}}
}
