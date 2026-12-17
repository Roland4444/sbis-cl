//! Native Office invoice text, prepared by the shared Lisp Office reader.
//! No PDF renderer, OCR, image input, or VISION model is involved.
use super::{bank_recovery, chat, document_prompt, AiRequest};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use regex::Regex;

fn source_has_number(text: &str, number: &str) -> bool {
    text.split(|c: char| !c.is_ascii_digit()).any(|s| s == number)
}

// Excel cell text is already machine-readable. Never ask a language model to
// reconstruct a date or truncate a compound document number from a clear title.
fn normalize_header_date(day: &str, month: &str, year: &str) -> Option<String> {
    let day: u32 = day.parse().ok()?;
    let month: u32 = match month.to_lowercase().as_str() {
        "января" => 1, "февраля" => 2, "марта" => 3, "апреля" => 4,
        "мая" => 5, "июня" => 6, "июля" => 7, "августа" => 8,
        "сентября" => 9, "октября" => 10, "ноября" => 11, "декабря" => 12,
        _ => month.parse().ok()?,
    };
    let mut y: u32 = year.parse().ok()?;
    // Incoming modern business invoices: two-digit years denote 2000..2099.
    if year.len() == 2 { y += 2000; }
    if !(1..=9999).contains(&y) { return None; }
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let max_day = match month {
        1|3|5|7|8|10|12 => 31, 4|6|9|11 => 30,
        2 if leap => 29, 2 => 28, _ => return None,
    };
    if !(1..=max_day).contains(&day) { return None; }
    Some(format!("{y:04}-{month:02}-{day:02}"))
}

fn invoice_header(text: &str) -> Option<(String, String)> {
    // Anchor to the beginning of a row; do not match references in payment
    // purposes, agreements, item descriptions or acts. Tabs separate cells.
    let title = Regex::new(r"(?i)^\s*сч[её]т(?:\s+на\s+оплату)?\s*(?:№|no\.?|nº|n\.?|#)\s*(?P<number>[0-9a-zа-яё][0-9a-zа-яё ._\-/–—]*?)\s+от\s+(?P<date>.+)$").expect("Excel title regex");
    let numeric = Regex::new(r"^(?P<d>[0-9]{1,2})\s*\.\s*(?P<m>[0-9]{1,2})\s*\.\s*(?P<y>[0-9]{4}|[0-9]{2})\b").expect("Excel numeric date regex");
    let verbal = Regex::new(r"(?i)^(?P<d>[0-9]{1,2})\s+(?P<m>января|февраля|марта|апреля|мая|июня|июля|августа|сентября|октября|ноября|декабря)\s+(?P<y>[0-9]{4}|[0-9]{2})\b").expect("Excel verbal date regex");
    let mut unique: Option<(String, String)> = None;
    for row in text.lines() {
        let Some(c) = title.captures(row.trim()) else { continue; };
        let number = c.name("number")?.as_str().trim();
        if !number.chars().any(|ch| ch.is_ascii_digit()) || number.chars().count() > 128 { return None; }
        let date_text = c.name("date")?.as_str().trim();
        let d = numeric.captures(date_text).or_else(|| verbal.captures(date_text))?;
        let date = normalize_header_date(d.name("d")?.as_str(), d.name("m")?.as_str(), d.name("y")?.as_str())?;
        let pair = (number.to_owned(), date);
        if unique.as_ref().is_some_and(|old| old != &pair) { return None; }
        unique = Some(pair);
    }
    unique
}

fn apply_office_header(fields: &mut Value, text: &str, word: bool) {
    let key = if word { "word_header" } else { "excel_header" };
    let source = if word { "word_text" } else { "excel_cells" };
    if let Some((number, date)) = invoice_header(text) {
        let old_number = fields["invoice_number"].clone();
        let old_date = fields["invoice_date"].clone();
        fields["invoice_number"] = json!(number);
        fields["invoice_date"] = json!(date);
        let corrected = old_number != fields["invoice_number"] || old_date != fields["invoice_date"];
        fields["_combo"][key] = json!({"status":"verified","source":source,"number":fields["invoice_number"],"date":fields["invoice_date"],"model_number":old_number,"model_date":old_date,"corrected":corrected});
        if corrected {
            if let Some(warnings) = fields["_combo"]["warnings"].as_array_mut() {
                let reason = if word { "source_verified_word_header" } else { "source_verified_excel_header" };
                warnings.push(json!({"reasons":[reason],"fields":["invoice_number","invoice_date"]}));
            }
        }
    } else {
        // Do not publish a model-generated date/number when no unique,
        // valid source title has been identified. Preserve diagnostics.
        fields["_combo"][key] = json!({"status":"unverified","reason":"missing_invalid_or_conflicting_invoice_header","model_number":fields["invoice_number"],"model_date":fields["invoice_date"]});
        fields["invoice_number"] = Value::Null;
        fields["invoice_date"] = Value::Null;
        fields["document_type"] = json!("unknown");
        fields["_combo"]["decision"] = json!("manual_review");
        if !fields["_combo"]["unresolved"].is_array() { fields["_combo"]["unresolved"] = json!([]); }
        if let Some(unresolved) = fields["_combo"]["unresolved"].as_array_mut() {
            for k in ["invoice_number", "invoice_date"] {
                if !unresolved.iter().any(|v| v.as_str()==Some(k)) { unresolved.push(json!(k)); }
            }
        }
    }
}

fn finalize_office(fields: &mut Value, text: &str, word: bool) {
    if fields["document_type"] != "invoice" { return; }
    let roles_present = ["supplier_inn", "payer_inn"].iter().all(|key| {
        fields[*key].as_str().is_some_and(|s| matches!(s.len(),10|12) && source_has_number(text,s))
    }) && fields["supplier_inn"] != fields["payer_inn"];
    if !roles_present {
        fields["document_type"] = json!("unknown");
        fields["_combo"] = json!({"classification":"invoice","decision":"manual_review","unresolved":["payer_inn","supplier_inn"],"warnings":[{"reasons":["party_inn_missing_or_conflicting_in_cells"]}]});
        return;
    }
    bank_recovery::apply(fields, Some(text), None);
    apply_office_header(fields, text, word);
}

#[cfg(test)]
fn finalize(fields: &mut Value, text: &str) {
    finalize_office(fields, text, false);
}
#[cfg(test)]
fn apply_excel_header(fields: &mut Value, text: &str) {
    apply_office_header(fields, text, false);
}

fn office_invoice_word(name: &str) -> Option<bool> {
    let name = name.to_ascii_lowercase();
    if name.ends_with(".doc") || name.ends_with(".docx") { Some(true) }
    else if name.ends_with(".xls") || name.ends_with(".xlsx") { Some(false) }
    else { None }
}

pub(super) async fn recognize(c: &reqwest::Client, base: &str, model: &str, r: &mut AiRequest, id: &str) -> Result<Value> {
    ensure!(r.images.is_empty(), "Office input must not contain images");
    let name = r.document_name.as_deref().context("missing Office filename")?;
    let word = office_invoice_word(name).context("text/plain invoice route requires DOC/DOCX/XLS/XLSX")?;
    let bytes = r.document_content.as_ref().context("missing Office text")?;
    let text = std::str::from_utf8(bytes).context("Office text is not UTF-8")?.to_owned();
    ensure!(!text.trim().is_empty() && text.chars().count() <= 10000, "Office text empty or exceeds context budget");
    let mut schema: Value = serde_json::from_str(r.json_schema.as_deref().context("missing invoice schema")?)?;
    ensure!(bank_recovery::basic_invoice(&schema), "Office route requires basic invoice schema");
    bank_recovery::strengthen(&mut schema,&mut r.system_prompt);
    r.system_prompt.push_str(if word {
        "\nИсточник — текст оригинала Word, включая абзацы и таблицы. Это не OCR. Читай весь документ."
    } else {
        "\nИсточник — значения ячеек Excel, строки и табуляция разделяют ячейки. Это не OCR. Читай все листы."
    });
    r.system_prompt.push_str(" Номер счета бери из заголовка; если год указан двумя цифрами, нормализуй дату в YYYY-MM-DD только когда век однозначен из документа. Для итоговой суммы используй числовую сумму к оплате рядом с суммой прописью, а не отдельную строку товара или НДС. Если документ содержит акт, УПД или договор, а не счет на оплату, верни unsupported. Не подставляй реквизиты из имени файла или манифеста.");
    r.json_schema = Some(serde_json::to_string(&schema)?);
    let prompt = document_prompt(r, Some(&text));
    println!("[OFFICE TEXT] id={id} word={word} chars={} images=0 OCR=false VISION=false",text.chars().count());
    let mut response = chat(c,base,model,r,id,prompt,Vec::new()).await?;
    let raw = response.pointer("/message/content").and_then(Value::as_str).context("missing Office model output")?;
    let mut fields: Value = serde_json::from_str(raw).context("invalid Office invoice JSON")?;
    ensure!(fields.is_object(), "Office invoice result must be JSON object");
    finalize_office(&mut fields,&text,word);
    response["message"]["content"] = json!(serde_json::to_string(&fields)?);
    println!("[OFFICE BANK] id={id} word={word} status={} document_type={}",fields["_combo"]["bank_recovery"]["status"],fields["document_type"]);
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message;
    use std::{path::Path, time::Instant};
    fn fixtures() -> Value { serde_json::from_str(include_str!("../tests/fixtures/excel_native/expected.json")).unwrap() }
    fn path(name: &str) -> std::path::PathBuf { Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/excel_native").join(name) }
    #[test]
    fn basic_excel_native_bank_replay() {
        for f in fixtures().as_array().unwrap().iter().filter(|f| f["kind"]=="invoice") {
            let text = std::fs::read_to_string(path(f["text_file"].as_str().unwrap())).unwrap();
            let mut r = json!({"document_type":"invoice","supplier_inn":f["supplier_inn"],"payer_inn":f["payer_inn"],"supplier_account":null});
            finalize(&mut r,&text);
            assert_eq!(r["_combo"]["bank_recovery"]["status"],"verified","{}: {r}",f["text_file"]);
            assert_eq!(r["supplier_account"],f["account"]);
            assert_eq!(r["supplier_bik"],f["bik"]);
            assert_eq!(r["supplier_corr_account"],f["corr"]);
            r["payer_inn"]=json!("9999999999");
            finalize(&mut r,&text);
            assert_eq!(r["document_type"],"unknown");
        }
        let mut act=json!({"document_type":"unsupported"});
        finalize(&mut act,"Акт оказания услуг");
        assert_eq!(act["document_type"],"unsupported");
    }
    #[test]
    fn basic_excel_native_header_replay() {
        for f in fixtures().as_array().unwrap().iter().filter(|f| f["kind"]=="invoice") {
            let text = std::fs::read_to_string(path(f["text_file"].as_str().unwrap())).unwrap();
            let mut r = json!({"document_type":"invoice","supplier_inn":f["supplier_inn"],"payer_inn":f["payer_inn"],"invoice_number":"00316","invoice_date":"0712-26-00","supplier_account":f["account"],"supplier_bik":f["bik"],"supplier_corr_account":f["corr"]});
            finalize(&mut r, &text);
            assert_eq!(r["document_type"], "invoice", "{r}");
            assert_eq!(r["invoice_number"], f["number"]);
            assert_eq!(r["invoice_date"], f["date"]);
            assert_eq!(r["_combo"]["excel_header"]["status"], "verified");
            assert_eq!(r["_combo"]["bank_recovery"]["status"], "verified");
            assert_eq!(r["supplier_account"], f["account"]);
            assert_eq!(r["supplier_bik"], f["bik"]);
            assert_eq!(r["supplier_corr_account"], f["corr"]);
        }
        let original = "Счет No 00316-Декабрь/26 от 07.12.26 действителен до 14.12.26";
        assert_eq!(invoice_header(original), Some(("00316-Декабрь/26".into(), "2026-12-07".into())));
        assert_eq!(invoice_header("Счёт на оплату\t№\t78\tот\t10 декабря 2026 г."), Some(("78".into(), "2026-12-10".into())));
        assert!(invoice_header(&format!("{original}\n{original}")).is_some());
        assert!(invoice_header(&format!("{original}\nСчет № 79 от 08.12.26")).is_none());
        assert!(invoice_header("Счет № 7 от 31.02.26").is_none());
        assert!(invoice_header("Счет № 7 от 29.02.2024").is_some());
        assert!(invoice_header("Счет № 7 от 29.02.2026").is_none());
        assert!(invoice_header("Оплата по счету № 7 от 07.12.26").is_none());
        for f in fixtures().as_array().unwrap().iter().filter(|f| f["kind"]!="invoice") {
            let text = std::fs::read_to_string(path(f["text_file"].as_str().unwrap())).unwrap();
            assert!(invoice_header(&text).is_none());
            let mut r=json!({"document_type":"unsupported"});
            finalize(&mut r,&text);
            assert_eq!(r["document_type"],"unsupported");
        }
        let mut r = json!({"document_type":"invoice","invoice_number":"7","invoice_date":"2026-02-31","_combo":{"decision":"accepted_with_warnings","unresolved":[]}});
        apply_excel_header(&mut r,"Счет № 7 от 31.02.26");
        assert_eq!(r["document_type"],"unknown");
        assert_eq!(r["_combo"]["decision"],"manual_review");
    }
    #[test]
    #[ignore = "requires local Ollama; no OCR, AMQP or Bitrix"]
    fn live_excel_native_weekly() {
        super::super::load_service_env().unwrap();
        let base=std::env::var("OLLAMA_URL").unwrap_or_else(|_|"http://127.0.0.1:11434".into());
        let model=std::env::var("OLLAMA_MODEL").unwrap_or_else(|_|"qwen3:4b-instruct".into());
        let rt=tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let client=reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
        let dir=Path::new(env!("CARGO_MANIFEST_DIR"));
        // Reuse the exact invoice schema/system prompt shipped in the existing bank regression fixtures.
        let old=std::fs::read(dir.join("tests/fixtures/bank_weekly/10.ai")).unwrap();
        let base_req=AiRequest::decode(old.as_slice()).unwrap();
        let start=Instant::now(); let mut rows=Vec::new();
        for (i,f) in fixtures().as_array().unwrap().iter().enumerate() {
            let mut req=base_req.clone();
            req.request_id=format!("excel-native-test-{i}");
            req.document_name=Some(f["filename"].as_str().unwrap().into());
            req.document_mime=Some("text/plain".into());
            req.document_content=Some(std::fs::read(path(f["text_file"].as_str().unwrap())).unwrap());
            req.images.clear();
            req.prompt="Extract one logical invoice from Excel cell values. Classify acts as unsupported. Return JSON only.".into();
            let t=Instant::now();
            let result=rt.block_on(super::super::handle_ai_request(&client,&base,&model,&req.request_id,&req.encode_to_vec(),t));
            let v:Value=serde_json::from_str(&result.content).unwrap_or(Value::Null);
            let amount_ok=if f["kind"]=="invoice" { v["amount_rub"].as_str().map(|x|x.replace(' ',"").replace('\u{a0}',"").replace('\u{202f}',"").replace(',',".").parse::<f64>().ok()==f["amount"].as_f64()).unwrap_or(false) } else { true };
            let ok=result.success && if f["kind"]=="invoice" {
                v["document_type"]=="invoice" && v["invoice_number"]==f["number"] && v["invoice_date"]==f["date"] && amount_ok && v["supplier_inn"]==f["supplier_inn"] && v["payer_inn"]==f["payer_inn"] && v["supplier_account"]==f["account"] && v["supplier_bik"]==f["bik"] && v["supplier_corr_account"]==f["corr"] && v["_combo"]["bank_recovery"]["status"]=="verified"
            } else { v["document_type"]=="unsupported" };
            rows.push(json!({"ok":ok,"elapsed_ms":t.elapsed().as_millis(),"expected":f,"actual":v,"error":result.error}));
        }
        let passed=rows.iter().filter(|r|r["ok"]==true).count();
        let path=dir.join("excel-native-results.json");
        std::fs::write(&path,serde_json::to_vec_pretty(&json!({"passed":passed,"total":rows.len(),"elapsed_ms":start.elapsed().as_millis(),"results":rows})).unwrap()).unwrap();
        println!("[EXCEL SUMMARY] {passed}/{} {}",rows.len(),path.display());
        assert_eq!(passed,rows.len(),"see excel-native-results.json");
    }
}

#[cfg(test)]
#[test]
fn unified_document_word_header() {
    assert_eq!(office_invoice_word("a.DOC"), Some(true));
    assert_eq!(office_invoice_word("a.docx"), Some(true));
    assert_eq!(office_invoice_word("a.xlsx"), Some(false));
    assert_eq!(office_invoice_word("a.pdf"), None);
    let mut fields = json!({"document_type":"invoice","invoice_number":"999","invoice_date":"2020-01-01","_combo":{"warnings":[]}});
    apply_office_header(&mut fields, "Счет № 7 от 17.12.2026\n", true);
    assert_eq!(fields["invoice_number"], "7");
    assert_eq!(fields["invoice_date"], "2026-12-17");
    assert_eq!(fields["_combo"]["word_header"]["status"], "verified");
    apply_office_header(&mut fields, "Договор № 7 от 17.12.2026", true);
    assert_eq!(fields["document_type"], "unknown");
}
