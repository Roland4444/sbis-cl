use bitrix_service::{contract_mapping::Mapping, contract_wire::ContractCreate, invoice::InvoiceCreate, mapping, sha};
use prost::Message;
use serde_json::{json, Value};
const CD: &str = include_str!("../mapping/contract.enriched.dsl");
const ID: &str = include_str!("../mapping/invoice.enriched.dsl");
fn fixture() -> ContractCreate {
    let bytes = b"%PDF-1.4\nsynthetic unit test only\n".to_vec();
    ContractCreate { source_system:"sbis".into(), sbis_account:"resvnedr11".into(),
        sbis_document_id:"00000000-0000-4000-8000-000000000001".into(), sbis_attachment_name:"sample.pdf".into(),
        source_sha256:sha(&bytes), document_type:"contract".into(), own_number:"TEST-1".into(), own_date:"2026-12-01".into(),
        our_inn:"3000013051".into(), our_name:"Тестовая наша сторона".into(), counterparty_inn:"3023020560".into(),
        counterparty_name:"Тестовая вторая сторона".into(), file_name:"sample.pdf".into(), file_mime:"application/pdf".into(),
        file_content:bytes, ..Default::default() }
}
#[test]
fn actual_schema_and_contract_mapping() {
    let meta:Value=serde_json::from_str(include_str!("../fixtures/schema-enrichment-1140.json")).unwrap();
    let m=Mapping::parse(CD).unwrap();
    m.check_schema(&meta).unwrap();
    let f=m.render(&fixture(),Some(&meta)).unwrap();
    assert_eq!(f["ufCrm52ContractKind"],json!(1104));
    assert_eq!(f["ufCrm52DocType"],json!(1152));
    assert_eq!(f["ufCrm52Source"],json!(1214));
    assert_eq!(f["ufCrm52LegalEntity"],json!(1176));
    for key in ["ufCrm52Project","ufCrm52Department","ufCrm52ParentContract","ufCrm52ApprovalChain","ufCrm52Contractamount"] { assert!(!f.contains_key(key)); }
    let mut item=Value::Object(f.clone()); item["ufCrm52Files"]=json!([{"id":42}]);
    m.verify(&item,&f,&meta).unwrap(); item["ufCrm52LegalEntity"]=json!(1180); assert!(m.verify(&item,&f,&meta).is_err());
}
#[test]
fn supplements_and_specifications_are_not_main_contracts() {
    let m=Mapping::parse(CD).unwrap();
    let mut c=fixture(); c.base_number=Some("BASE-1".into()); c.base_date=Some("2026-11-01".into());
    c.document_type="supplement".into(); let f=m.render(&c,None).unwrap();
    assert_eq!(f["ufCrm52ContractKind"],json!(1106)); assert_eq!(f["ufCrm52DocType"],json!(1154));
    c.document_type="specification".into(); let f=m.render(&c,None).unwrap();
    assert_eq!(f["ufCrm52ContractKind"],json!(1112)); assert!(!f.contains_key("ufCrm52DocType"));
}
#[test]
fn invoice_source_uses_test_enum_only() {
    let body=include_bytes!("../fixtures/energy_invoice.pb");
    let i=InvoiceCreate::decode(body.as_slice()).unwrap();
    let f=mapping::render(ID,body,&i).unwrap();
    assert_eq!(f["ufCrm50Source"],json!(1078));
    let meta:Value=serde_json::from_str(include_str!("../fixtures/schema-enrichment-1134.json")).unwrap();
    assert!(meta["ufCrm50Source"]["items"].as_array().unwrap().iter().any(|v|v["ID"]=="1078"&&v["VALUE"]=="ЭДО"));
    assert!(!f.contains_key("ufCrm50ContractLink"));
}
#[test]
fn invalid_enum_is_rejected() {
    let meta:Value=serde_json::from_str(include_str!("../fixtures/schema-enrichment-1140.json")).unwrap();
    let m=Mapping::parse(&CD.replace("1104","999999")).unwrap();
    assert!(m.check_schema(&meta).is_err());
}
