use anyhow::{Result,bail};
use futures_util::StreamExt;
use lapin::{options::*,types::FieldTable};
use prost::Message;
use bitrix_service::{*,bitrix::{Bitrix,reply},invoice::InvoiceCreate};
use serde_json::json;

#[tokio::main]
async fn main()->Result<()> {
    dotenvy::from_path(".env").map_err(|_| anyhow::anyhow!("Cannot load .env"))?;
    let mode=std::env::var("BITRIX_MODE").unwrap_or_else(|_|"dry-run".into());
    if mode!="dry-run"&&mode!="test-write" {bail!("only dry-run/test-write allowed");}
    let dsl=std::fs::read_to_string(std::env::var("MAPPING_FILE").unwrap_or_else(|_|"mapping/invoice.dsl".into()))?;
    let target=mapping::target(&dsl)?;
    let portal=if mode=="test-write"{Some(Bitrix::new(target.clone()).await?)}else{None};
    loop {if run(&dsl,&target,portal.as_ref()).await.is_err(){eprintln!("broker session failed; reconnecting");}tokio::time::sleep(std::time::Duration::from_secs(5)).await;}
}
async fn run(dsl:&str,target:&mapping::Target,portal:Option<&Bitrix>)->Result<()> {
    let conn=connect().await?;let ch=conn.create_channel().await?;topology(&ch).await?;
    let p=publisher(&conn).await?;ch.basic_qos(1,BasicQosOptions::default()).await?;
    let mut c=ch.basic_consume(BQ,"bitrix-test",BasicConsumeOptions::default(),FieldTable::default()).await?;
    println!("bitrix-service listening on {BQ}");
    while let Some(d)=c.next().await {let d=d?;
        let id=match request_meta(&d,"InvoiceCreate",BR){Ok(id)=>id,Err(_)=>{d.nack(BasicNackOptions{requeue:false,..Default::default()}).await?;continue;}};
        let r=match InvoiceCreate::decode(d.data.as_slice()).map_err(anyhow::Error::from).and_then(|i|{mapping::validate(&i)?;let f=mapping::render(dsl,&d.data,&i)?;Ok((i,f))}) {
            Err(e)=>reply(&id,"REJECTED",None,Some(e.to_string()),None),
            Ok((i,mut f))=>if let Some(b)=portal {match b.register(&id,&i,&d.data,f).await {Ok(r)=>r,Err(e)=>reply(&id,"RETRY_REQUIRED",None,Some(format!("{}; inspect operation and resubmit identical request",e)),None)}}else {
                f.insert("categoryId".into(),json!(target.category_id));
                f.insert("stageId".into(),json!(target.stage_id));
                f.insert("assignedById".into(),json!(target.assigned_by_id));
                f.insert("ufCrm50InvoiceFile".into(),json!([i.file_name,format!("<{} original bytes>",i.file_content.as_ref().map_or(0,Vec::len))]));
                reply(&id,"DRY_RUN",None,None,Some(json!({"entityTypeId":target.entity_type_id,"fields":f}).to_string()))
            }
        };
        send(&p,BR,"BitrixResponse",&id,&r.encode_to_vec()).await?;
        d.ack(BasicAckOptions::default()).await?;
        println!("{id} {}",r.status);
    }Ok(())
}
