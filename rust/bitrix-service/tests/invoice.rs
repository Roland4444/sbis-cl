use bitrix_service::{invoice::InvoiceCreate, mapping};
use prost::Message;
const BODY: &[u8] = include_bytes!("../fixtures/energy_invoice.pb");
const DSL: &str = include_str!("../mapping/invoice.dsl");
#[test]
fn decode_and_map_golden_invoice() {
    let i = InvoiceCreate::decode(BODY).unwrap();
    mapping::validate(&i).unwrap();
    assert_eq!(i.invoice_number, "28/346044/04");
    assert_eq!(i.amount_kopecks, 1299660);
    assert_eq!(
        i.file_content.as_deref().unwrap(),
        include_bytes!("../fixtures/energy_invoice.pdf")
    );
    let fields = mapping::render(DSL, BODY, &i).unwrap();
    assert_eq!(fields["ufCrm50InvoiceAmount"], "12996.60|RUB");
    assert_eq!(fields["ufCrm50RecipientAccount"], "40702810110200000217");
    assert_eq!(
        fields["ufCrm50RecipientCorrAccount"],
        "30101810145250000411"
    );
    assert_eq!(fields["ufCrm50PayerInn"], "3000011270");
    assert!(!fields.contains_key("ufCrm50InDoc"));
    assert!(!fields.contains_key("ufCrm50StatedContractDate"));
}
#[test]
fn block_invalid_invoice() {
    let mut i = InvoiceCreate::decode(BODY).unwrap();
    i.source_xml_format = Some("АктСвер".into());
    assert!(mapping::validate(&i).is_err());
    i.source_xml_format = None;
    i.supplier_account = i.supplier_corr_account.clone();
    assert!(mapping::validate(&i).is_err());
}
#[test]
fn forbid_mapping_in_doc() {
    let i = InvoiceCreate::decode(BODY).unwrap();
    assert!(mapping::render(
        r#"(mapping (target 1134 72 "DT1134_72:NEW" 516) ("ufCrm50InDoc" (constant "1")))"#,
        BODY,
        &i
    )
    .is_err());
}
#[test]
fn target_is_locked_to_test_sp() {
    let t = mapping::target(DSL).unwrap();
    assert_eq!(t.entity_type_id, 1134);
    assert_eq!(t.category_id, 72);
    assert!(mapping::target(&DSL.replace("1134", "1084")).is_err());
}
#[test]
fn new_fields_and_lookup() {
    let i = InvoiceCreate::decode(BODY).unwrap();
    let fields = mapping::render(DSL, BODY, &i).unwrap();
    assert!(!fields.contains_key("ufCrm50Project"));
    let enabled = DSL.replace("; (\"ufCrm50Project\"", "(\"ufCrm50Project\"");
    let with_project = mapping::render(&enabled, BODY, &i).unwrap();
    assert_eq!(with_project["ufCrm50Project"], 680);
    assert_eq!(fields["ufCrm50DocDate"], "2026-11-01");
}
