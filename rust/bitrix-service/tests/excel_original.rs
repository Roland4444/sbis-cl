use bitrix_service::{invoice::InvoiceCreate,mapping,sha};
use base64::{engine::general_purpose::STANDARD,Engine};
use prost::Message;
const DSL:&str=include_str!("../mapping/invoice.dsl");
const BODY:&[u8]=include_bytes!("../fixtures/energy_invoice.pb");
#[test]
fn invoice_native_excel_original_bytes() {
    for (filename,mime,bytes) in [
        ("счет 316.xls","application/vnd.ms-excel",include_bytes!("../fixtures/excel_original/316.xls").as_slice()),
        ("Счет №78.xlsx","application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",include_bytes!("../fixtures/excel_original/78.xlsx").as_slice()),
    ] {
        let mut i=InvoiceCreate::decode(BODY).unwrap();
        i.file_name=filename.into();i.file_mime=mime.into();i.file_content=Some(bytes.to_vec());i.source_sha256=sha(bytes);
        mapping::validate(&i).unwrap();
        let encoded=i.encode_to_vec();let decoded=InvoiceCreate::decode(encoded.as_slice()).unwrap();
        let fields=mapping::render(DSL,&encoded,&decoded).unwrap();
        assert_eq!(fields["ufCrm50InvoiceFile"][0],filename);
        assert_eq!(STANDARD.decode(fields["ufCrm50InvoiceFile"][1].as_str().unwrap()).unwrap().as_slice(),bytes);
        let key=mapping::source_id(&i);let business=mapping::dedup_key(&i);
        assert_eq!(key,mapping::source_id(&decoded));assert_eq!(business,mapping::dedup_key(&decoded));
        let mut changed=i.clone();changed.supplier_bank=Some("Updated bank name".into());
        assert_eq!(mapping::source_id(&changed),key);assert_eq!(mapping::dedup_key(&changed),business);
        assert_ne!(sha(&changed.encode_to_vec()),sha(&encoded));
        let mut corrupted=i.clone();corrupted.file_content.as_mut().unwrap().push(0);
        assert!(mapping::validate(&corrupted).is_err());
        let mut mislabeled=i.clone();mislabeled.file_mime="application/pdf".into();
        assert!(mapping::validate(&mislabeled).is_err());
        println!("[EXCEL ATTACHMENT] {filename}: {} original bytes, exact base64 and hash verified",bytes.len());
    }
}

// Consume exactly the bytes exported by the real Lisp queue-invoice test.
// This is an inter-service wire test, no broker/CRM access.
#[test]
#[ignore = "requires wire directory from Lisp test, no network"]
fn invoice_native_excel_lisp_wire() {
    let root=std::path::PathBuf::from(std::env::var("EXCEL_LISP_WIRE_DIR").expect("set EXCEL_LISP_WIRE_DIR to wire/ from Lisp report"));
    for (ext,number,date,amount,supplier,account,bik,bank,original) in [
        ("xls","00316-Декабрь/26","2026-12-07",893617,"301600044049","40802810326390000672","046015207","АЛЬФА-БАНК",include_bytes!("../fixtures/excel_original/316.xls").as_slice()),
        ("xlsx","78","2026-12-10",5500000,"3016046133","40702810430000079711","040349602","СБЕРБАНК",include_bytes!("../fixtures/excel_original/78.xlsx").as_slice()),
    ] {
        let body=std::fs::read(root.join(format!("{ext}.invoice"))).unwrap();let i=InvoiceCreate::decode(body.as_slice()).unwrap();
        mapping::validate(&i).unwrap();
        assert_eq!(i.invoice_number,number);assert_eq!(i.invoice_date,date);assert_eq!(i.amount_kopecks,amount);assert_eq!(i.supplier_inn,supplier);assert_eq!(i.payer_inn,"3000011640");
        assert_eq!(i.supplier_account.as_deref(),Some(account));assert_eq!(i.supplier_bik.as_deref(),Some(bik));assert!(i.supplier_bank.as_deref().unwrap_or("").contains(bank));
        assert_eq!(i.file_content.as_deref(),Some(original));assert_eq!(i.source_sha256,sha(original));
        let fields=mapping::render(DSL,&body,&i).unwrap();assert_eq!(fields["ufCrm50InvoiceFile"][0].as_str(),Some(i.file_name.as_str()));assert_eq!(STANDARD.decode(fields["ufCrm50InvoiceFile"][1].as_str().unwrap()).unwrap().as_slice(),original);
        println!("[LISP WIRE] {ext}: {number}, exact original and bank mapping verified");
    }
}
