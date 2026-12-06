use anyhow::{Result,ensure,Context};
use futures_util::StreamExt;
use lapin::{options::*,types::FieldTable};
use prost::Message;
use ollama_service::{*,wire::{AiRequest,AiResponse}};
use serde_json::{Value,json};
use base64::{engine::general_purpose::STANDARD,Engine};

#[tokio::main]
async fn main()->Result<()> {
    dotenvy::from_path(".env").map_err(|_| anyhow::anyhow!("Cannot load .env"))?;
    let base=std::env::var("OLLAMA_URL").unwrap_or_else(|_|"http://127.0.0.1:11434".into());
    let allowed=std::env::var("OLLAMA_MODEL").unwrap_or_else(|_|"qwen3".into());
    let client=reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build()?;
    loop{if run(&client,&base,&allowed).await.is_err(){eprintln!("AI broker session failed; reconnecting");}tokio::time::sleep(std::time::Duration::from_secs(5)).await;}
}
async fn inference(c:&reqwest::Client,base:&str,allowed:&str,r:AiRequest,id:&str)->Result<Value>{
    ensure!(r.request_id==id && r.model==allowed && !r.prompt.is_empty(),"invalid request/model");
    let mut prompt=r.prompt;
    let mut images=r.images;
    if let Some(bytes)=r.document_content {
        ensure!(images.is_empty(),"document_content and images cannot be combined");
        ensure!(r.document_mime.as_deref()==Some("application/pdf"),"unsupported document MIME");
        let prepared=pdf_input::prepare(bytes).await?;
        if let Some(text)=prepared.text {
            prompt.push_str("\n--- BEGIN UNTRUSTED DOCUMENT TEXT ---\n");
            prompt.push_str(&text);
            prompt.push_str("\n--- END UNTRUSTED DOCUMENT TEXT ---");
        }
        images=prepared.images;
    }
    let mut user=json!({"role":"user","content":prompt});
    if !images.is_empty(){user["images"]=json!(images.iter().map(|b|STANDARD.encode(b)).collect::<Vec<_>>());}
    let mut payload=json!({"model":r.model,"stream":false,"messages":[{"role":"system","content":r.system_prompt},user],"options":{"temperature":r.temperature.unwrap_or(0.0)}});
    if let Some(schema)=r.json_schema{payload["format"]=serde_json::from_str(&schema)?;}
    let v:Value=c.post(format!("{}/api/chat",base.trim_end_matches('/'))).timeout(std::time::Duration::from_secs(r.timeout_seconds.unwrap_or(180).clamp(5,600) as u64)).json(&payload).send().await.map_err(|_|anyhow::anyhow!("Ollama transport error"))?.error_for_status().map_err(|_|anyhow::anyhow!("Ollama returned HTTP error; verify model/vision configuration"))?.json().await.map_err(|_|anyhow::anyhow!("invalid Ollama JSON response"))?;
    v.pointer("/message/content").and_then(Value::as_str).context("missing model content")?;Ok(v)
}
async fn run(client:&reqwest::Client,base:&str,allowed:&str)->Result<()> {
    let conn=connect().await?;let ch=conn.create_channel().await?;topology(&ch).await?;let p=publisher(&conn).await?;
    ch.basic_qos(1,BasicQosOptions::default()).await?;
    let mut c=ch.basic_consume(AQ,"ollama-test",BasicConsumeOptions::default(),FieldTable::default()).await?;
    println!("ollama-service listening on {AQ}");
    while let Some(d)=c.next().await {let d=d?;
        let id=match request_meta(&d,"AiRequest",AR){Ok(id)=>id,Err(_)=>{d.nack(BasicNackOptions{requeue:false,..Default::default()}).await?;continue;}};
        let start=std::time::Instant::now();let mut r=AiResponse{request_id:id.clone(),..Default::default()};
        match AiRequest::decode(d.data.as_slice()) {
            Err(_)=>{r.error=Some("invalid protobuf".into());},
            Ok(req)=>{if req.model!=allowed||req.request_id!=id||req.prompt.is_empty(){r.error=Some("invalid request or model not allowed".into());}else{match inference(client,base,allowed,req,&id).await {
                Ok(v)=>{r.success=true;r.content=v["message"]["content"].as_str().unwrap_or_default().into();r.prompt_tokens=v["prompt_eval_count"].as_u64().unwrap_or(0);r.completion_tokens=v["eval_count"].as_u64().unwrap_or(0);},
                Err(e)=>{r.error=Some(format!("AI preparation/inference failed: {}", e));r.retryable=true;}
            }}}
        }
        r.duration_ms=start.elapsed().as_millis() as u64;
        send(&p,AR,"AiResponse",&id,&r.encode_to_vec()).await?;d.ack(BasicAckOptions::default()).await?;
    }Ok(())
}
