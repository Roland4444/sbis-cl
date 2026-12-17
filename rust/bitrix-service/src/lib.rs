use anyhow::{bail, Context, Result};
use lapin::{
    options::*,
    publisher_confirm::Confirmation,
    types::{AMQPValue, FieldTable, LongString},
    BasicProperties, Channel, Connection, ConnectionProperties,
};
use tokio_amqp::*;

pub mod invoice {
    include!(concat!(env!("OUT_DIR"), "/relits.sbis.invoice.v1.rs"));
}
pub mod wire {
    include!(concat!(env!("OUT_DIR"), "/relits.integration.v1.rs"));
}
pub mod contract;
pub mod contract_mapping;
pub mod contract_wire {
    include!(concat!(env!("OUT_DIR"), "/relits.sbis.contract.v1.rs"));
}
pub mod bitrix;
pub(crate) mod dedup;
pub mod mapping;
pub const BQ: &str = "relits.test1134.bitrix.requests";
pub const BR: &str = "relits.test1134.bitrix.responses.sbis";
pub const AQ: &str = "relits.test1134.ai.requests";
pub const AR: &str = "relits.test1134.ai.responses.sbis";
pub const MAX_BODY: usize = 8 * 1024 * 1024;
pub fn env(name: &str) -> Result<String> {
    std::env::var(name).with_context(|| format!("missing {name}"))
}
pub fn sha(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(data))
}
pub async fn connect() -> Result<Connection> {
    let url = env("AMQP_URL")?;
    if !url.starts_with("amqps://") {
        bail!("AMQPS required");
    }
    Connection::connect(&url, ConnectionProperties::default())
        .await
        .map_err(|_| anyhow::anyhow!("AMQPS connection failed; check host, CA, credentials, vhost"))
}
pub async fn topology(ch: &Channel) -> Result<()> {
    let opts = QueueDeclareOptions {
        durable: true,
        ..Default::default()
    };
    for q in [BQ, BR] {
        let dead = format!("{q}.dead");
        ch.queue_declare(&dead, opts, FieldTable::default()).await?;
        let mut args = FieldTable::default();
        args.insert(
            "x-dead-letter-exchange".into(),
            AMQPValue::LongString(LongString::from("")),
        );
        args.insert(
            "x-dead-letter-routing-key".into(),
            AMQPValue::LongString(LongString::from(dead)),
        );
        ch.queue_declare(q, opts, args).await?;
    }
    Ok(())
}
pub async fn publisher(conn: &Connection) -> Result<Channel> {
    let ch = conn.create_channel().await?;
    ch.confirm_select(ConfirmSelectOptions::default()).await?;
    Ok(ch)
}
pub async fn send(ch: &Channel, q: &str, typ: &str, id: &str, body: &[u8]) -> Result<()> {
    let props = BasicProperties::default()
        .with_delivery_mode(2)
        .with_content_type("application/x-protobuf".into())
        .with_type(typ.into())
        .with_correlation_id(id.into())
        .with_message_id(id.into());
    let c = ch
        .basic_publish(
            "",
            q,
            BasicPublishOptions {
                mandatory: true,
                ..Default::default()
            },
            body,
            props,
        )
        .await?
        .await?;
    if !matches!(c, Confirmation::Ack(None)) {
        bail!("publish not confirmed/routed");
    }
    Ok(())
}
pub fn request_meta(
    d: &lapin::message::Delivery,
    expected_type: &str,
    expected_reply: &str,
) -> Result<String> {
    if d.data.len() > MAX_BODY {
        bail!("body too large");
    }
    if d.properties.kind().as_ref().map(|x| x.as_str()) != Some(expected_type) {
        bail!("wrong type");
    }
    if d.properties.content_type().as_ref().map(|x| x.as_str()) != Some("application/x-protobuf") {
        bail!("wrong content type");
    }
    if d.properties.reply_to().as_ref().map(|x| x.as_str()) != Some(expected_reply) {
        bail!("wrong reply queue");
    }
    let id = d
        .properties
        .correlation_id()
        .as_ref()
        .context("missing correlation id")?
        .as_str()
        .to_owned();
    if id.is_empty() || id.len() > 200 {
        bail!("invalid correlation id");
    }
    Ok(id)
}
