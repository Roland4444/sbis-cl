use bitrix_service::{contract::{validate, validate_dsl, render, source_id, dedup_key, authorize}, contract_mapping::Mapping, contract_wire::ContractCreate, sha};
use serde_json::{json, Map, Value};
const DSL:&str=include_str!("../mapping/contract.dsl");
fn fixture()->ContractCreate{
    let bytes=b"%PDF-1.4\nsynthetic unit test only\n".to_vec();
    ContractCreate{source_system:"sbis".into(),sbis_account:"resvnedr11".into(),sbis_document_id:"00000000-0000-4000-8000-000000000001".into(),sbis_attachment_name:"sample.pdf".into(),source_sha256:sha(&bytes),document_type:"contract".into(),own_number:"TEST-1".into(),own_date:"2026-12-01".into(),our_inn:"3000013051".into(),our_name:"Тестовая наша сторона".into(),counterparty_inn:"3023020560".into(),counterparty_name:"Тестовая вторая сторона".into(),file_name:"sample.pdf".into(),file_mime:"application/pdf".into(),file_content:bytes,..Default::default()}
}
fn complete()->ContractCreate{let mut c=fixture();c.subject=Some("Subject".into());c.amount_kopecks=Some(12345);c.currency=Some("RUB".into());c.valid_from=Some("2026-12-01".into());c.valid_to=Some("2027-12-01".into());c}
fn mock_meta(dsl:&str,c:&ContractCreate)->Value{
    let f=render(dsl,c,None).unwrap();let mut m=Map::new();
    for k in f.keys(){if ["categoryId","stageId","assignedById"].contains(&k.as_str()){continue;}let t=if k.ends_with("Files"){"file"}else if ["DocDate","ValidFrom","ValidTo"].iter().any(|x|k.ends_with(*x)){"date"}else if k.ends_with("Contractamount"){"money"}else{"string"};m.insert(k.clone(),json!({"type":t,"isMultiple":t=="file","isReadOnly":false}));}
    Value::Object(m)
}
#[test]
fn target_and_permissions(){
    let test=Mapping::parse(DSL).unwrap();assert!(authorize(&test,true,false,true,false).is_ok());assert!(authorize(&test,true,false,false,false).is_err());
    let prod_dsl=DSL.replace("1140 74","1078 38").replace("DT1140_74:NEW","DT1078_38:CLIENT").replace("ufCrm52","ufCrm24");
    let prod=Mapping::parse(&prod_dsl).unwrap();assert!(authorize(&prod,false,false,false,false).is_ok());assert!(authorize(&prod,true,false,true,true).is_err());assert!(authorize(&prod,true,true,true,false).is_err());assert!(authorize(&prod,true,true,true,true).is_ok());
    let example=Mapping::parse(include_str!("../mapping/contract-1078.example.dsl")).unwrap();assert!(authorize(&example,true,true,true,true).is_err());
    let f=prod.render(&fixture(),None).unwrap();assert_eq!(f["categoryId"],json!(38));assert_eq!(f["ufCrm24ContractNumber"],json!("TEST-1"));assert!(!f.contains_key("ufCrm52ContractNumber"));
    assert!(validate_dsl(&DSL.replace("DT1140_74:NEW","DT1140_0:NEW")).is_err());assert!(validate_dsl(&DSL.replace("1140 74","1134 72")).is_err());assert!(validate_dsl(&DSL.replace("ufCrm52PartyAInn","ufCrm50PayerInn")).is_err());
}
#[test]
fn runtime_dsl_change_controls_value_and_destination(){
    let changed=DSL.replace("ufCrm52Contractsubject","ufCrm52NewSubject").replace("(field \"subject\")","(constant \"new value\")").replace("ufCrm52SourceExternalId","ufCrm52NewSource").replace("ufCrm52DedupKey","ufCrm52NewDedup");
    let m=Mapping::parse(&changed).unwrap();let c=complete();let meta=mock_meta(&changed,&c);let f=m.render(&c,Some(&meta)).unwrap();
    assert_eq!(f["ufCrm52NewSubject"],json!("new value"));assert!(!f.contains_key("ufCrm52Contractsubject"));assert_eq!(m.source_field,"ufCrm52NewSource");assert_eq!(m.dedup_field,"ufCrm52NewDedup");
    let mut item=Value::Object(f.clone());item["ufCrm52Files"]=json!([{"id":42}]);item["ufCrm52DocDate"]=json!("2026-12-01T03:00:00+03:00");m.verify(&item,&f,&meta).unwrap();item["ufCrm52NewSubject"]=json!("wrong");assert!(m.verify(&item,&f,&meta).is_err());
}
#[test]
fn reject_unknown_operator_field_duplicate_and_missing_identity(){
    assert!(validate_dsl(&DSL.replace("(field \"own_number\")","(field \"misspelled\")")).is_err());
    assert!(validate_dsl(&DSL.replace("(field \"own_number\")","(eval \"own_number\")")).is_err());
    assert!(validate_dsl(&DSL.replace("ufCrm52PartyAInn","ufCrm52PartyBInn")).is_err());
    assert!(validate_dsl(&DSL.replace("(field \"our_inn\")","(constant \"bad\")")).is_err());
    assert!(validate_dsl(&DSL.replace("ufCrm52Contractsubject","ufCrm52Incoming")).is_err());
}
#[test]
fn framework_contract_has_no_fabricated_total(){let c=fixture();let f=render(DSL,&c,None).unwrap();assert_eq!(f["categoryId"],json!(74));assert_eq!(f["stageId"],json!("DT1140_74:NEW"));assert_eq!(f["ufCrm52PartyAInn"],json!("3000013051"));assert_eq!(f["ufCrm52PartyBInn"],json!("3023020560"));assert!(!f.contains_key("ufCrm52Contractamount"));assert!(!f.contains_key("ufCrm52Incoming"));assert!(!f.contains_key("ufCrm52ContractKind"));assert!(f["title"].as_str().unwrap().starts_with("[TEST-CONTRACT]"));}
#[test]
fn zero_is_not_missing(){let mut c=fixture();c.amount_kopecks=Some(0);c.currency=Some("RUB".into());assert_eq!(render(DSL,&c,None).unwrap()["ufCrm52Contractamount"],json!("0.00"));}
#[test]
fn wrong_classification_and_bad_hash_rejected(){let mut c=fixture();c.document_type="invoice".into();assert!(validate(&c).is_err());c.document_type="contract".into();c.file_content.push(0);assert!(validate(&c).is_err());}
#[test]
fn spec_does_not_duplicate_its_base_contract(){let c=fixture();let mut spec=c.clone();spec.document_type="specification".into();spec.base_number=Some(c.own_number.clone());spec.base_date=Some(c.own_date.clone());assert_ne!(dedup_key(&c),dedup_key(&spec));let mut rev=c.clone();rev.source_sha256="changed".into();assert_eq!(source_id(&c),source_id(&rev));}
#[test]
fn runtime_meta_checks_attachment_multiplicity_and_money(){let c=complete();let mut meta=mock_meta(DSL,&c);let f=render(DSL,&c,Some(&meta)).unwrap();assert_eq!(f["ufCrm52Contractamount"],json!("123.45|RUB"));assert_eq!(f["ufCrm52Files"][0][0].as_str(),Some("sample.pdf"));meta["ufCrm52Contractamount"]["type"]=json!("enumeration");assert!(render(DSL,&c,Some(&meta)).is_err());}
#[test]
fn lookup_is_in_dsl_and_validated_against_enum_catalog(){
    let d=DSL.replace("(field \"subject\")","(lookup \"document_type\" (\"contract\" 123) (\"specification\" 456))").replace("ufCrm52Contractsubject","ufCrm52ContractKind");let c=complete();let mut meta=mock_meta(&d,&c);meta["ufCrm52ContractKind"]=json!({"type":"enumeration","items":[{"ID":"123"},{"ID":"456"}]});assert_eq!(render(&d,&c,Some(&meta)).unwrap()["ufCrm52ContractKind"],json!(123));meta["ufCrm52ContractKind"]["items"]=json!([{"ID":"123"}]);assert!(render(&d,&c,Some(&meta)).is_err());
}
#[test]
fn optional_omitted_values_and_required_metadata(){let c=complete();let mut meta=mock_meta(DSL,&c);meta["ufCrm52Contractamount"]["isRequired"]=json!(true);assert!(render(DSL,&fixture(),Some(&meta)).is_err());meta["ufCrm52Contractamount"]["isRequired"]=json!(false);assert!(render(DSL,&fixture(),Some(&meta)).is_ok());meta["ufCrm52UnknownRequired"]=json!({"type":"string","isRequired":true});assert!(render(DSL,&c,Some(&meta)).is_err());}

#[test]
fn local_guid_attachment_formats() {
    // Signature-only checks, not complete Office/XML parsers.
    let formats: [(&str,&str,&[u8]);3] = [
        ("contract.xml","application/xml",b"<?xml version=\"1.0\"?><contract/>"),
        ("contract.xls","application/vnd.ms-excel",&[0xD0,0xCF,0x11,0xE0,0xA1,0xB1,0x1A,0xE1]),
        ("contract.xlsx","application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",b"PK\x03\x04sample"),
    ];
    for (name,mime,bytes) in formats {
        let mut c=fixture();
        c.file_name=name.into();c.sbis_attachment_name=name.into();c.file_mime=mime.into();
        c.file_content=bytes.to_vec();c.source_sha256=sha(&c.file_content);
        assert!(validate(&c).is_ok(),"{}",name);
        c.file_content=b"not a document".to_vec();c.source_sha256=sha(&c.file_content);
        assert!(validate(&c).is_err(),"{}",name);
    }
}
