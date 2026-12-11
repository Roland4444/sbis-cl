//! Offline TDD: decode the real Lisp protobuf and apply the same DSL without RabbitMQ/CRM.
use anyhow::{Context, Result};
use bitrix_service::{invoice::InvoiceCreate, mapping};
use prost::Message;
use serde_json::json;
fn main() -> Result<()> {
    let path = std::env::args()
        .nth(1)
        .context("usage: map_invoice PATH [DSL]")?;
    let dsl_path = std::env::args()
        .nth(2)
        .unwrap_or_else(|| "mapping/invoice.dsl".into());
    let data = std::fs::read(path)?;
    let dsl = std::fs::read_to_string(dsl_path)?;
    let i = InvoiceCreate::decode(data.as_slice())?;
    mapping::validate(&i)?;
    let mut fields = mapping::render(&dsl, &data, &i)?;
    let target = mapping::target(&dsl)?;
    fields.insert("categoryId".into(), json!(target.category_id));
    fields.insert("stageId".into(), json!(target.stage_id));
    fields.insert("assignedById".into(), json!(target.assigned_by_id));
    fields.insert(
        "ufCrm50InvoiceFile".into(),
        json!([
            i.file_name,
            format!(
                "<{} PDF bytes>",
                i.file_content.as_ref().map_or(0, Vec::len)
            )
        ]),
    );
    println!(
        "{}",
        serde_json::to_string_pretty(
            &json!({"entityTypeId":target.entity_type_id,"fields":fields})
        )?
    );
    Ok(())
}
