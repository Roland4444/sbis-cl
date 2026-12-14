//! RelationResolver v0.1: independent READ ONLY diagnostic.
//! Existing registration parsers, queues, DB and MAIN are not modified.
use anyhow::{bail,ensure,Context,Result};
use serde_json::{json,Map,Value};
use std::{collections::{BTreeMap,BTreeSet},fs,path::{Path,PathBuf}};
#[path="../relation_audit/model.rs"] mod model;
#[path="../relation_audit/schema.rs"] mod schema;
#[path="../relation_audit/resolver.rs"] mod resolver;
#[path="../relation_audit/rest.rs"] mod rest;
fn scalar(v:&Value)->String{match v{Value::String(s)=>s.trim().to_owned(),Value::Number(n)=>n.to_string(),_=>String::new()}}
fn positive(v:&Value)->Option<u64>{scalar(v).parse::<u64>().ok().filter(|n|*n>0)}
fn read_json(p:&Path)->Result<Value>{let raw=fs::read(p).with_context(||format!("read {}",p.display()))?;Ok(serde_json::from_slice(raw.strip_prefix(&[0xef,0xbb,0xbf]).unwrap_or(&raw)).with_context(||format!("JSON {}",p.display()))?)}
fn offline_meta(v:&Value,e:u64)->Result<Value>{let a=v.as_array().context("schema must be array of entityTypeId/fields")?;let mut found=a.iter().filter(|m|positive(&m["entityTypeId"])==Some(e));let x=found.next().with_context(||format!("schema has no entity {e}"))?;ensure!(found.next().is_none(),"duplicate entity in schema");ensure!(x["fields"].is_object(),"invalid fields metadata");Ok(x["fields"].clone())}
fn dump_rows(path:&Path,p:&model::Process,m:&Value)->Result<Vec<Value>>{
    let v=read_json(path)?;let mut names=BTreeMap::new();for k in p.fields(){let f=m.get(k).with_context(||format!("missing field {k}"))?;let orig=if k.starts_with("ufCrm"){f["upperName"].as_str().context("missing upperName")?}else{k};names.insert(k,orig);}
    let a=v.as_array().context("expected array of CRM rows")?;let mut rows=Vec::new();let mut ids=BTreeSet::new();
    for item in a{let(row,_)=rest::project_live_row(item,p.target.entity,p.target.category,&names)?;let id=positive(&row["id"]).context("missing ID")?;ensure!(ids.insert(id),"duplicate ID {id}");rows.push(row);}Ok(rows)
}
struct Args {dir:PathBuf, schema:Option<PathBuf>, check:bool, live:bool, dumps:BTreeMap<String,PathBuf>, probes:Vec<(String,String,[String;4])>, out:PathBuf}
fn args()->Result<Args>{let a:Vec<String>=std::env::args().skip(1).collect();let(mut dir,mut schema,mut check,mut live,mut out)=(None,None,false,false,None);let mut dumps=BTreeMap::new();let mut probes=Vec::new();let mut i=0;
    while i<a.len(){let n=match a[i].as_str(){"--dsl-dir"|"--schema"|"--out"=>1,"--check"|"--live"=>0,"--dump"=>2,"--probe"=>6,_=>bail!("unknown argument {}",a[i])};ensure!(i+n<a.len(),"missing argument for {}",a[i]);match a[i].as_str(){
        "--dsl-dir"=>{ensure!(dir.replace(PathBuf::from(&a[i+1])).is_none(),"duplicate --dsl-dir");},"--schema"=>{ensure!(schema.replace(PathBuf::from(&a[i+1])).is_none(),"duplicate --schema");},"--out"=>{ensure!(out.replace(PathBuf::from(&a[i+1])).is_none(),"duplicate --out");},
        "--check"=>check=true,"--live"=>live=true,"--dump"=>{ensure!(dumps.insert(a[i+1].trim_start_matches(':').to_owned(),PathBuf::from(&a[i+2])).is_none(),"duplicate dump");},
        "--probe"=>probes.push((a[i+1].trim_start_matches(':').to_owned(),a[i+2].trim_start_matches(':').to_owned(),std::array::from_fn(|j|a[i+3+j].clone()))),_=>unreachable!(),}i+=n+1;}
    ensure!(live!=schema.is_some(),"choose --live or --schema FILE");ensure!(!live||dumps.is_empty(),"--dump is offline only");ensure!(!check||(dumps.is_empty()&&probes.is_empty()),"--check only validates metadata");
    Ok(Args{dir:dir.context("--dsl-dir required")?,schema,check,live,dumps,probes,out:out.unwrap_or_else(||PathBuf::from("relation-resolver-report.json"))})
}
#[tokio::main]
async fn main()->Result<()> {
    let a=args()?;let registry=model::registry(&a.dir)?;let offline=a.schema.as_deref().map(read_json).transpose()?;let api=if a.live{Some(rest::ReadRest::new()?)}else{None};
    let mut schemas=BTreeMap::new();let mut errors=Vec::new();
    for (name,p) in &registry{
        println!("[PROCESS] :{name} entity={} category={} stage={} assignee={}",p.target.entity,p.target.category,p.target.stage,p.target.assignee);
        let meta=match &api{Some(api)=>api.fields(p.target.entity).await?,None=>offline_meta(offline.as_ref().context("missing offline schema")?,p.target.entity)?};
        match schema::process(p,meta){Ok(m)=>{println!("[KINDS] :{name} {}",json!(m.enum_by_id));schemas.insert(name.clone(),m);},Err(e)=>errors.push(format!(":{name}: {e:#}")),}
    }
    for(name,p)in &registry{if let Some(m)=schemas.get(name){for r in &p.relations{match schema::links(p,r,&registry[&r.target],&m.meta){Ok(())=>println!("[SCHEMA OK] :{name}/:{} -> :{} fields={:?}",r.name,r.target,r.writes),Err(e)=>errors.push(format!(":{name}/:{}: {e:#}",r.name)),}}}}
    for e in &errors{eprintln!("[SCHEMA BLOCKED] {e}");}
    ensure!(errors.is_empty(),"schema validation failed: {} error(s); no item reads or writes",errors.len());
    if a.check{println!("[CHECK PASS] processes={} writes=false",registry.len());return Ok(());}
    if !a.live{ensure!(a.dumps.len()==registry.len()&&registry.keys().all(|n|a.dumps.contains_key(n)),"provide --dump :process FILE for every process");}
    let mut rows=BTreeMap::new();for(n,p)in &registry{let m=&schemas[n].meta;let items=if let Some(api)=&api{api.list(p.target.entity,p.target.category,&p.fields(),m).await?}else{dump_rows(&a.dumps[n],p,m)?};println!("[SNAPSHOT] :{n} rows={}",items.len());rows.insert(n.clone(),items);}
    let indexes:BTreeMap<_,_>=registry.iter().map(|(n,p)|(n.clone(),resolver::Index::new(p,&schemas[n],&rows[n]))).collect();
    let mut reports=Vec::new();for(n,p)in &registry{for r in &p.relations{let report=resolver::audit(p,&schemas[n],r,&rows[n],&indexes[&r.target]);println!("[AUDIT] :{n}/:{} status={} comparison={} before_rejected={}",r.name,report["status_counts"],report["comparison_counts"],report["before_rejected_source_filter"]);reports.push(report);}}
    let mut probes=Vec::new();for(n,r,key)in &a.probes{let p=registry.get(n).with_context(||format!("unknown probe process {n}"))?;let rel=p.relations.iter().find(|x|&x.name==r).context("unknown probe relation")?;ensure!(rel.matching.is_some(),"cannot probe existing-only relation");let x=indexes[&rel.target].resolve(rel,key,None);println!("[PROBE] :{n}/:{r} {} {}",key[0],x);probes.push(json!({"source":n,"relation":r,"number":key[0],"date":key[1],"resolution":x}));}
    let targets:Vec<_>=registry.iter().map(|(n,p)|json!({"process":n,"entityTypeId":p.target.entity,"categoryId":p.target.category,"rows":rows[n].len(),"enum_by_id":schemas[n].enum_by_id})).collect();
    let report=json!({"version":"0.1","mode":if a.live{"live"}else{"dump"},"writes":false,"targets":targets,"relations":reports,"probes":probes});
    // Never overwrite the old ContractResolver baseline. Require an unused report path.
    let mut f=fs::OpenOptions::new().write(true).create_new(true).open(&a.out).with_context(||format!("report exists or inaccessible: {}; choose a new --out",a.out.display()))?;
    serde_json::to_writer_pretty(&mut f,&report)?;println!("[READ ONLY] report={}",a.out.display());Ok(())
}
