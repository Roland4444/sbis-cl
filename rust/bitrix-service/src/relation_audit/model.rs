//! Restricted, data-only S-expression DSL. No Lisp evaluation.
use super::*;
use lexpr::Value as L;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct Target { pub entity:u64, pub category:u64, pub stage:String, pub assignee:u64 }
#[derive(Debug, Clone)]
pub struct Relation {
    pub name:String, pub target:String, pub matching:Option<[String;4]>,
    pub writes:Vec<String>, pub when_kinds:Vec<String>, pub target_kinds:Vec<String>,
    pub skip_flag:Option<String>,
}
#[derive(Debug, Clone)]
pub struct Process {
    pub name:String, pub target:Target, pub identity:[String;4],
    pub kind_field:Option<String>, pub kinds:BTreeMap<String,String>, pub relations:Vec<Relation>,
}
fn list(v:&L)->Result<Vec<L>> {v.to_vec().context("expected proper list")}
fn atom(v:&L)->Result<String>{ Ok(v.as_symbol().or_else(||v.as_keyword()).context("expected symbol")?.trim_start_matches(':').to_owned()) }
fn string(v:&L)->Result<String>{let s=v.as_str().context("expected string")?;ensure!(!s.trim().is_empty(),"empty string");Ok(s.to_owned())}
fn head(v:&[L])->Result<String>{atom(v.first().context("empty form")?)}
fn id(v:&L)->Result<u64>{let n=v.as_i64().context("expected integer")?;ensure!(n>0,"ID must be positive");Ok(n as u64)}
fn target(v:&[L])->Result<Target>{ensure!(v.len()==5&&head(v)?=="target","expected (target entity category stage assignee)");let t=Target{entity:id(&v[1])?,category:v[2].as_i64().filter(|n|*n>=0).context("category must be nonnegative")? as u64,stage:string(&v[3])?,assignee:id(&v[4])?};ensure!(t.stage.strip_prefix(&format!("DT{}_{}:",t.entity,t.category)).is_some_and(|s|!s.is_empty()),"stage/target mismatch");Ok(t)}
fn four(v:&[L])->Result<[String;4]>{ensure!(v.len()==5,"expected four field names (number date party-a party-b)");Ok([string(&v[1])?,string(&v[2])?,string(&v[3])?,string(&v[4])?])}
fn atoms(v:&[L])->Result<Vec<String>>{ensure!(v.len()>1,"empty symbol list");let a=v[1..].iter().map(atom).collect::<Result<Vec<_>>>()?;ensure!(a.iter().collect::<BTreeSet<_>>().len()==a.len(),"duplicate symbol");Ok(a)}
fn relation(v:&[L])->Result<Relation>{
    ensure!(v.len()>=3,"incomplete relation");let name=atom(&v[1])?;
    let(mut dst,mut matching,mut writes,mut when,mut allowed,mut flag)=(None,None,None,Vec::new(),Vec::new(),None);
    let mut seen=BTreeSet::new();let mut existing_only=false;
    for x in &v[2..]{let a=list(x)?;let h=head(&a)?;ensure!(seen.insert(h.clone()),"duplicate relation clause {h}");match h.as_str(){
        "target"=>{ensure!(a.len()==2,"target arity");dst=Some(atom(&a[1])?);},
        "match-fields"=>matching=Some(four(&a)?),
        "existing-only"=>{ensure!(a.len()==1,"existing-only arity");existing_only=true;},
        "write-fields"=>{ensure!(a.len()>1,"empty write-fields");let w=a[1..].iter().map(string).collect::<Result<Vec<_>>>()?;ensure!(w.iter().collect::<BTreeSet<_>>().len()==w.len(),"duplicate link field");writes=Some(w);},
        "when-kinds"=>when=atoms(&a)?,"target-kinds"=>allowed=atoms(&a)?,
        "skip-flag"=>{ensure!(a.len()==2,"skip-flag arity");flag=Some(string(&a[1])?);},
        _=>bail!("unknown relation clause {h}"),
    }}
    ensure!(existing_only!=matching.is_some(),"choose exactly one of match-fields and existing-only");
    Ok(Relation{name,target:dst.context("missing relation target")?,matching,writes:writes.context("missing write-fields")?,when_kinds:when,target_kinds:allowed,skip_flag:flag})
}
pub fn parse(text:&str,dir:&Path)->Result<Process>{
    let root=list(&lexpr::from_str(text)?)?;ensure!(root.len()>=3&&head(&root)?=="process","expected (process :name ...)");
    let name=atom(&root[1])?;let(mut t,mut identity,mut kind_field)=(None,None,None);let mut kinds=BTreeMap::new();let mut relations=Vec::new();let mut seen=BTreeSet::new();
    for x in &root[2..]{let a=list(x)?;let h=head(&a)?;ensure!(seen.insert(h.clone()),"duplicate process clause {h}");match h.as_str(){
        "target"=>{ensure!(t.is_none(),"duplicate target");t=Some(target(&a)?);},
        "target-from"=>{ensure!(a.len()==2&&t.is_none(),"target-from requires one file and no target");let raw=fs::read_to_string(dir.join(string(&a[1])?))?;let m=list(&lexpr::from_str(&raw)?)?;ensure!(head(&m)?=="mapping","expected existing mapping file");t=Some(target(&list(m.get(1).context("mapping lacks target")?)?)?);},
        "identity"=>identity=Some(four(&a)?),
        "kind-field"=>{ensure!(a.len()==2,"kind-field arity");kind_field=Some(string(&a[1])?);},
        "document-kinds"=>{for v in &a[1..]{let k=list(v)?;ensure!(k.len()==2,"kind arity");ensure!(kinds.insert(atom(&k[0])?,string(&k[1])?).is_none(),"duplicate semantic kind");}},
        "relations"=>{for v in &a[1..]{let r=list(v)?;ensure!(head(&r)?=="relation","expected relation");relations.push(relation(&r)?);}},
        _=>bail!("unknown process clause {h}"),
    }}
    ensure!(kind_field.is_some()==!kinds.is_empty(),"kind-field and document-kinds must be used together");
    ensure!(relations.iter().map(|r|&r.name).collect::<BTreeSet<_>>().len()==relations.len(),"duplicate relation name");
    Ok(Process{name,target:t.context("missing target")?,identity:identity.context("missing identity")?,kind_field,kinds,relations})
}
pub fn registry(dir:&Path)->Result<BTreeMap<String,Process>>{
    let mut out=BTreeMap::new();let mut targets=BTreeSet::new();
    for e in fs::read_dir(dir)?{let p=e?.path();if p.extension().and_then(|s|s.to_str())!=Some("dsl"){continue;}let d=parse(&fs::read_to_string(&p)?,dir).with_context(||format!("DSL {}",p.display()))?;ensure!(targets.insert((d.target.entity,d.target.category)),"duplicate process target");ensure!(out.insert(d.name.clone(),d).is_none(),"duplicate process name");}
    ensure!(!out.is_empty(),"no process definitions");
    for p in out.values(){for r in &p.relations{let t=out.get(&r.target).with_context(||format!("unknown target :{}",r.target))?;for k in &r.when_kinds{ensure!(p.kinds.contains_key(k),"unknown source kind {k}");}for k in &r.target_kinds{ensure!(t.kinds.contains_key(k),"unknown target kind {k}");}}}Ok(out)
}
impl Process {
    pub fn fields(&self)->Vec<&str>{let mut a:BTreeSet<&str>=["id","categoryId","stageId"].into_iter().collect();a.extend(self.identity.iter().map(String::as_str));a.extend(self.kind_field.as_deref());for r in &self.relations{if let Some(m)=&r.matching{a.extend(m.iter().map(String::as_str));}a.extend(r.writes.iter().map(String::as_str));a.extend(r.skip_flag.as_deref());}a.into_iter().collect()}
}

#[cfg(test)] mod tests{
use super::*;
#[test]fn arbitrary_process_parses(){let p=parse(r#"(process :act (target 9999 123 "DT9999_123:NEW" 7) (identity "n" "d" "a" "b") (relations (relation :link (target :invoice) (match-fields "in" "dt" "a" "b") (write-fields "ref"))))"#,Path::new(".")).unwrap();assert_eq!(p.name,"act");assert_eq!(p.target.entity,9999);assert_eq!(p.relations[0].target,"invoice");}
#[test]fn unknown_operator_rejected(){assert!(parse(r#"(process :act (target 9999 123 "DT9999_123:NEW" 7) (identity "n" "d" "a" "b") (eval "no"))"#,Path::new(".")).is_err());}
#[test]fn wrong_stage_rejected(){assert!(parse(r#"(process :act (target 9999 123 "DT9999_124:NEW" 7) (identity "n" "d" "a" "b"))"#,Path::new(".")).is_err());}
#[test]fn profiles_load(){let base=Path::new(env!("CARGO_MANIFEST_DIR")).join("mapping/relation-audit");for name in ["production","test"]{let r=registry(&base.join(name)).unwrap();assert_eq!(r.len(),2);assert_eq!(r["invoice"].relations[0].target,"contract");assert_eq!(r["contract"].relations[0].target,"contract");}}
}
