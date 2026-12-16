use bitrix_service::{contract::{source_id,dedup_key},contract_mapping::Mapping,contract_wire::ContractCreate,sha};
use prost::Message;
const DSL:&str=include_str!("../mapping/contract.enriched.dsl");
fn fixture()->ContractCreate{
    let b=b"%PDF-1.4\nsynthetic unit test only\n".to_vec();
    ContractCreate{source_system:"sbis".into(),sbis_account:"resvnedr".into(),
        sbis_document_id:"00000000-0000-4000-8000-000000000001".into(),
        sbis_attachment_name:"sample.pdf".into(),source_sha256:sha(&b),
        document_type:"contract".into(),own_number:"TEST-1".into(),own_date:"2026-10-12".into(),
        our_inn:"3000011270".into(),our_name:"РЭС-Нахимова".into(),
        counterparty_inn:"2373023276".into(),counterparty_name:"Дрим Комфорт".into(),
        file_name:"sample.pdf".into(),file_mime:"application/pdf".into(),file_content:b,..Default::default()}
}
#[test]
fn legacy_request_without_suffix_unchanged(){
    let c=fixture();
    let m=Mapping::parse(DSL).unwrap();
    let f=m.render(&c,None).unwrap();
    assert_eq!(f["title"].as_str(),Some("[TEST-CONTRACT] Договор №TEST-1 — Дрим Комфорт"));
}
#[test]
fn suffix_wire_roundtrip_and_identity_unchanged(){
    let a=fixture();
    let mut b=a.clone(); b.test_title_suffix=Some("[TEST-07.12]".into());
    let b=ContractCreate::decode(b.encode_to_vec().as_slice()).unwrap();
    assert_eq!(source_id(&a),source_id(&b)); assert_eq!(dedup_key(&a),dedup_key(&b));
    let f=Mapping::parse(DSL).unwrap().render(&b,None).unwrap();
    assert_eq!(f["title"].as_str(),Some("[TEST-CONTRACT] Договор №TEST-1 — Дрим Комфорт [TEST-07.12]"));
}
#[test]
fn long_title_keeps_suffix(){
    let mut c=fixture(); c.counterparty_name="Очень длинное наименование ".repeat(30);
    c.test_title_suffix=Some("[TEST-11.12]".into());
    let f=Mapping::parse(DSL).unwrap().render(&c,None).unwrap();
    let s=f["title"].as_str().unwrap();
    assert!(s.ends_with(" [TEST-11.12]"));assert_eq!(s.chars().count(),240);
}
#[test]
fn invalid_and_production_suffix_rejected(){
    let m=Mapping::parse(DSL).unwrap();let mut c=fixture();
    for x in ["[LIVE]", "[TEST-32.12]", "[TEST-07.13]", "[TEST-7.12]", "[TRANSPORT-TEST]", "Проверка 1"] {
        c.test_title_suffix=Some(x.into());
        let fields=m.render(&c,None).unwrap();
        assert!(fields["title"].as_str().unwrap().ends_with(format!(" {x}").as_str()));
        assert_eq!(source_id(&c),source_id(&fixture()));
        assert_eq!(dedup_key(&c),dedup_key(&fixture()));
    }
    c.test_title_suffix=Some(String::new());
    assert_eq!(m.render(&c,None).unwrap()["title"],m.render(&fixture(),None).unwrap()["title"]);
    for x in ["bad\nline".to_owned(), "x".repeat(101)] {
        c.test_title_suffix=Some(x);assert!(m.render(&c,None).is_err());
    }
    let prod=DSL.replace("1140 74","1078 38").replace("DT1140_74:NEW","DT1078_38:NEW").replace("ufCrm52","ufCrm24");
    c.test_title_suffix=Some("[TEST-07.12]".into());
    assert!(Mapping::parse(&prod).unwrap().render(&c,None).is_err());
}
