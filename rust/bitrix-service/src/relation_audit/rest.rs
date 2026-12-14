//! REST transport reused from the successful read-only audit.
use super::*;
use std::time::Duration;
fn validate_rows(rows:&[Value],category:u64)->Result<()> {let mut ids=BTreeSet::new();for v in rows{let id=positive(&v["id"]).context("missing positive item id")?;ensure!(scalar(&v["categoryId"]).parse::<u64>().ok()==Some(category),"unexpected category for item {id}");ensure!(ids.insert(id),"duplicate item ID {id}");}Ok(())}

// List responses may omit categoryId despite selecting it. Never trust the
// filter alone: the actual stage must identify the expected SPA and category.
pub fn project_live_row(item:&Value,e:u64,cat:u64,names:&BTreeMap<&str,&str>)->Result<(Value,bool)> {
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
                Some(v)=>{ensure!(scalar(v).parse::<u64>().ok()==Some(cat),"unexpected category for entity {e}, item {id}");out.insert(key.to_owned(),v.clone());}
                None=>{derived=true;out.insert(key.to_owned(),json!(cat));}
            }
        } else {
            let val=value.with_context(||format!("selected field not returned: {e}/{key}; item={id}; expected wire key={orig}; returned keys={:?}",item.as_object().map(|m|m.keys().collect::<Vec<_>>()).unwrap_or_default()))?;
            out.insert(key.to_owned(),val.clone());
        }
    }
    Ok((Value::Object(out),derived))
}
pub struct ReadRest{base:String,client:reqwest::Client}
impl ReadRest{
 pub fn new()->Result<Self>{let mut base=None;for e in dotenvy::from_path_iter(".env").map_err(|_|anyhow::anyhow!("cannot open .env"))?{let(k,v)=e.map_err(|_|anyhow::anyhow!("invalid .env syntax"))?;if k=="BITRIX_WEBHOOK"{ensure!(base.replace(v).is_none(),"duplicate BITRIX_WEBHOOK");}}
 let base=base.context("BITRIX_WEBHOOK missing")?;let url=reqwest::Url::parse(&base).map_err(|_|anyhow::anyhow!("invalid webhook URL"))?;ensure!(url.scheme()=="https"&&url.host_str().is_some()&&url.query().is_none()&&url.fragment().is_none(),"HTTPS webhook required");Ok(Self{base,client:reqwest::Client::builder().timeout(Duration::from_secs(60)).redirect(reqwest::redirect::Policy::none()).build()?})}
 async fn call(&self,m:&str,b:Value)->Result<Value>{ensure!(["crm.item.fields","crm.item.list"].contains(&m),"method not allowed in audit");let r=self.client.post(format!("{}/{}.json",self.base.trim_end_matches('/'),m)).json(&b).send().await.map_err(|_|anyhow::anyhow!("{m}: transport error"))?;let status=r.status();let v:Value=r.json().await.map_err(|_|anyhow::anyhow!("{m}: invalid JSON"))?;ensure!(status.is_success()&&v.get("error").is_none(),"{m}: REST error ({status})");Ok(v)}
 pub async fn fields(&self,e:u64)->Result<Value>{Ok(self.call("crm.item.fields",json!({"entityTypeId":e})).await?.pointer("/result/fields").context("missing metadata")?.clone())}
 pub async fn list(&self,e:u64,cat:u64,keys:&[&str],meta:&Value)->Result<Vec<Value>>{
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

#[cfg(test)] mod tests{
use super::*;
#[test]fn projection_checks_category_and_fields(){let names=BTreeMap::from([("id","id"),("categoryId","categoryId"),("stageId","stageId"),("ufCrmX","UF_CRM_X")]);let mut v=json!({"id":9,"stageId":"DT9999_123:NEW","UF_CRM_X":null});let (out,derived)=project_live_row(&v,9999,123,&names).unwrap();assert!(derived);assert_eq!(out["categoryId"],123);v["categoryId"]=json!(124);assert!(project_live_row(&v,9999,123,&names).is_err());v["categoryId"]=json!(123);v.as_object_mut().unwrap().remove("UF_CRM_X");assert!(project_live_row(&v,9999,123,&names).is_err());}
}
