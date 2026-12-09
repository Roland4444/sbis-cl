//! Invoice consensus. A missing/invalid field is an abstention, never a vote.
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const REQUIRED: &[&str] = &["document_type", "invoice_number", "invoice_date", "supplier_inn", "payer_inn", "amount_rub", "currency"];
const OPTIONAL: &[&str] = &["supplier_kpp", "supplier_account", "supplier_bik", "supplier_corr_account", "supplier_bank", "payment_purpose", "payment_description", "stated_contract_number", "stated_contract_date", "cost_article", "handwritten_note"];

fn digits(s: &str, n: usize) -> bool { s.len() == n && s.bytes().all(|b| b.is_ascii_digit()) }
fn valid_inn(s: &str) -> bool {
    if !(digits(s, 10) || digits(s, 12)) { return false; }
    let a: Vec<u32> = s.bytes().map(|b| (b-b'0') as u32).collect();
    let check = |w: &[u32]| a.iter().zip(w).map(|(d,w)| d*w).sum::<u32>() % 11 % 10;
    if a.len() == 10 { check(&[2,4,10,3,5,9,4,6,8]) == a[9] }
    else { check(&[7,2,4,10,3,5,9,4,6,8]) == a[10] && check(&[3,7,2,4,10,3,5,9,4,6,8]) == a[11] }
}
fn date(s: &str) -> Option<String> {
    let parts: Vec<&str> = if s.contains('.') { s.split('.').collect() } else { s.split('-').collect() };
    let [a,b,c] = parts.as_slice() else { return None; };
    let (y,m,d) = if digits(a,4) && digits(b,2) && digits(c,2) && !s.contains('.') { (*a,*b,*c) }
        else if digits(a,2) && digits(b,2) && digits(c,4) && s.contains('.') { (*c,*b,*a) } else { return None; };
    let (y,m,d) = (y.parse::<u32>().ok()?,m.parse::<u32>().ok()?,d.parse::<u32>().ok()?);
    if !(1900..=2100).contains(&y) { return None; }
    let max = match m { 1|3|5|7|8|10|12=>31,4|6|9|11=>30,2 if y%4==0 && (y%100!=0 || y%400==0)=>29,2=>28,_=>return None };
    if d == 0 || d > max { return None; }
    Some(format!("{y:04}-{m:02}-{d:02}"))
}
fn money(s: &str) -> Option<String> {
    // Reject malformed grouping instead of blindly concatenating digits.
    let s = s.trim().replace('\u{a0}', " ").replace('\u{202f}', " ");
    let parts: Vec<&str> = s.split([',','.']).collect();
    if parts.is_empty() || parts.len()>2 { return None; }
    let groups: Vec<&str> = parts[0].split(' ').collect();
    if groups.iter().any(|g| g.is_empty() || !g.bytes().all(|b| b.is_ascii_digit())) ||
        (groups.len()>1 && (groups[0].len()>3 || groups[1..].iter().any(|g| g.len()!=3))) { return None; }
    let whole = groups.concat().parse::<i64>().ok()?;
    let cents = if let Some(f) = parts.get(1) { match f.len() { 1 if digits(f,1)=>f.parse::<i64>().ok()?*10,2 if digits(f,2)=>f.parse::<i64>().ok()?,_=>return None } } else {0};
    let n = whole.checked_mul(100)?.checked_add(cents)?;
    if n <= 0 { return None; }
    Some(format!("{}.{:02}", n/100, n%100))
}
fn norm(k: &str, v: &Value) -> Option<String> {
    let s = v.as_str()?.trim();
    if s.is_empty() { return None; }
    match k {
        "document_type" => matches!(s,"invoice"|"unsupported").then(||s.to_owned()),
        "currency" => (s=="RUB").then(||s.to_owned()),
        "invoice_date"|"stated_contract_date" => date(s),
        "amount_rub" => money(s),
        "supplier_inn"|"payer_inn" => valid_inn(s).then(||s.to_owned()),
        "supplier_kpp"|"supplier_bik" => digits(s,9).then(||s.to_owned()),
        "supplier_account" => (digits(s,20)&&!s.starts_with("301")).then(||s.to_owned()),
        "supplier_corr_account" => (digits(s,20)&&s.starts_with("301")).then(||s.to_owned()),
        "invoice_number" => (s.chars().count()<=64).then(||s.to_owned()),
        _ => Some(s.to_owned()),
    }
}
fn unique(values: impl IntoIterator<Item=String>) -> Option<String> {
    let s: BTreeSet<_> = values.into_iter().collect();
    if s.len()==1 { s.into_iter().next() } else { None }
}
fn re(s: &str) -> Regex { Regex::new(s).expect("static regex") }
fn put(m: &mut Map<String,Value>, k: &str, v: Option<String>) { if let Some(v)=v { m.insert(k.into(),json!(v)); } }

/// Conservative baseline: only explicitly labelled candidates; ambiguous lines abstain.
/// No vendor-specific templates, no inference from SBIS hints.
pub fn extract(text: &str) -> Value {
    let text = text.replace('\u{a0}'," ").replace('\u{202f}'," ");
    let mut m = Map::new();
    let header = re(r"(?im)^\s*сч[её]т(?:[ -]оферта|[ ]+на[ ]+оплату)?[ ]*(?:№|N|No\.?)[ ]*([^\s,;]+)[ ]+от[ ]+(\d{2}\.\d{2}\.\d{4}|\d{4}-\d{2}-\d{2})\b");
    let headers: BTreeSet<_> = header.captures_iter(&text).filter_map(|c| Some((c[1].to_owned(),date(&c[2])?))).collect();
    if headers.len()==1 {
        let (number,date)=headers.into_iter().next().unwrap();
        m.insert("document_type".into(),json!("invoice"));
        m.insert("invoice_number".into(),json!(number));
        m.insert("invoice_date".into(),json!(date));
    }
    let inn = re(r"(?i)\bИНН\s*[:=]?\s*([0-9]{12}|[0-9]{10})\b");
    let buyer = re(r"(?im)^\s*(?:покупатель|плательщик|заказчик)\s*[:(]?.{0,240}$");
    let payer=unique(buyer.find_iter(&text).flat_map(|line| inn.captures_iter(line.as_str()).map(|c|c[1].to_owned())).filter(|v|valid_inn(v)));
    put(&mut m,"payer_inn",payer.clone());
    // Supplier: only explicitly labelled seller/payee lines. A bare INN is not a role.
    let seller = re(r"(?im)^\s*(?:поставщик|продавец|получатель платежа)\s*[:(]?.{0,240}$");
    put(&mut m,"supplier_inn",unique(seller.find_iter(&text).flat_map(|line| inn.captures_iter(line.as_str()).map(|c|c[1].to_owned())).filter(|v|valid_inn(v)&&Some(v)!=payer.as_ref())));
    let total = re(r"(?im)^\s*(?:всего[ ]+к[ ]+оплате|итого[ ]+к[ ]+оплате|итого(?:[ ]+с[ ]+ндс)?)[ ]*:[ ]*([^\r\n]*)$");
    let decimal = re(r"\b[0-9]+(?:[ ][0-9]{3})*[.,][0-9]{2}\b");
    let totals=total.captures_iter(&text).filter_map(|c| {
        let hits: Vec<_> = decimal.find_iter(c.get(1)?.as_str()).collect();
        if hits.len()!=1 { return None; }
        let line = c.get(1)?.as_str();
        let hit = hits[0];
        // Do not read a suffix of a malformed amount, a negative total, or a
        // table line containing other numeric columns as a payable total.
        let before = &line[..hit.start()];
        let after = &line[hit.end()..];
        if before.bytes().chain(after.bytes()).any(|b| b.is_ascii_digit()) || before.trim_end().ends_with('-') { return None; }
        money(hit.as_str())
    });
    put(&mut m,"amount_rub",unique(totals));
    if re(r"(?i)\bруб(?:\.|лей\b|ля\b|ль\b)|₽|\bRUB\b").is_match(&text) && !re(r"(?i)\b(?:USD|EUR|CNY)\b|[$€¥]").is_match(&text) { m.insert("currency".into(),json!("RUB")); }
    Value::Object(m)
}

/// One vote per method, with a fixed quorum (not reduced when a method fails).
/// Keep raw per-method results and candidate counts for manual review.
pub fn merge(results: &[(String,Value)], errors: &Map<String,Value>) -> Value {
    let mut output=Map::new(); let mut votes=Map::new(); let mut unresolved=Vec::new();
    for &k in REQUIRED.iter().chain(OPTIONAL.iter()) {
        let required=REQUIRED.contains(&k);
        let mut counts: BTreeMap<String,Vec<String>>=BTreeMap::new();
        let mut seen=BTreeSet::new();
        for (method,value) in results {
            if !seen.insert(method.as_str()) { continue; }
            if k != "document_type" && method != "regex" && value["document_type"].as_str()!=Some("invoice") { continue; }
            if let Some(v)=norm(k,&value[k]) { counts.entry(v).or_default().push(method.clone()); }
        }
        let mut ranked: Vec<_>=counts.iter().collect();
        ranked.sort_by(|a,b| b.1.len().cmp(&a.1.len()).then_with(||a.0.cmp(b.0)));
        // Critical fields require three agreeing methods. Optional fields need two
        // agreeing methods and no competing non-null value.
        // An explicit contradictory regex candidate is a veto for a critical
        // field: do not let three correlated model outputs override it.
        let accepted=ranked.first().filter(|(candidate,methods)| {
            let regex_conflict = ranked.iter().any(|(other,sources)| other != candidate && sources.iter().any(|s|s=="regex"));
            if required { methods.len()>=3 && !regex_conflict } else { methods.len()>=2 && ranked.len()==1 }
        });
        if let Some((v,_))=accepted {output.insert(k.into(),json!(v));}
        else if required { output.insert(k.into(),Value::Null); unresolved.push(k); }
        let leader = ranked.first().and_then(|(v,sources)| {
            if ranked.get(1).map_or(true, |(_,next)| sources.len()>next.len()) { Some(*v) } else { None }
        });
        votes.insert(k.into(),json!({"candidates":&counts,"leader":leader,"accepted":output.get(k)}));
    }
    // Never mark an ambiguous/non-invoice as ready. The existing Lisp handler
    // maps unknown to MANUAL_REVIEW and will not queue an invoice.
    let ready=unresolved.is_empty() && output.get("document_type").and_then(Value::as_str)==Some("invoice");
    if !ready { output.insert("document_type".into(),json!("unknown")); }
    let raw: Map<String,Value>=results.iter().cloned().collect();
    output.insert("_combo".into(),json!({"decision":if ready {"consensus"} else {"manual_review"},"quorum":3,"regex_conflict_veto":true,"unresolved":unresolved,"methods":raw,"errors":errors,"votes":votes}));
    Value::Object(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn normalization() {
        assert_eq!(money("122 000,00").as_deref(),Some("122000.00"));
        assert_eq!(money("22 00"),None); assert_eq!(money("0.00"),None);
        assert_eq!(date("01.12.2026").as_deref(),Some("2026-12-01"));
        assert_eq!(date("0112-20-20"),None); assert_eq!(date("2026-02-29"),None);
        assert!(valid_inn("300902659079")); assert!(valid_inn("3000013051"));
    }
    #[test] fn regex_header_not_sent_date() {
        let r=extract("СЧЕТ № НФ-299 от 01.12.2026\nПокупатель: ООО, ИНН 3000013051\nПоставщик: ИП, ИНН 300902659079\nИтого: без НДС 122 000.00\nруб.\nОТПРАВЛЕНО 04.12.26");
        assert_eq!(r["invoice_date"],"2026-12-01"); assert_eq!(r["amount_rub"],"122000.00"); assert_eq!(r["payer_inn"],"3000013051");
        assert!(extract("Итого: 10.00 2.00 12.00")["amount_rub"].is_null());
    }
    #[test] fn actual_observed_disagreements() {
        let methods = vec![
            ("text".into(),json!({"document_type":"invoice","invoice_number":"НФ-299","invoice_date":"2026-12-01","amount_rub":"22 000.00","payer_inn":null,"supplier_inn":"300902659079","currency":"RUB"})),
            ("ocr".into(),json!({"document_type":"invoice","invoice_number":"HФ-299","invoice_date":"2026-12-04","amount_rub":"122 000.00","payer_inn":null,"supplier_inn":"300902659079","currency":"RUB"})),
            ("vision".into(),json!({"document_type":"invoice","invoice_number":"НФ-299","invoice_date":"0112-20-20","amount_rub":"122 000.00","payer_inn":"3000013051","supplier_inn":"300902659079","currency":"RUB"})),
            // Hypothetical regex result from a synthetic labelled text fixture.
            ("regex".into(),json!({"document_type":"invoice","invoice_number":"НФ-299","invoice_date":"2026-12-01","amount_rub":"122000.00","payer_inn":"3000013051"})),
        ];
        let r=merge(&methods,&Map::new());
        assert_eq!(r["document_type"],"unknown");
        assert_eq!(r["amount_rub"],"122000.00");
        assert!(r["invoice_date"].is_null()); assert!(r["payer_inn"].is_null());
    }
    #[test] fn regex_veto() {
        let a=json!({"document_type":"invoice","amount_rub":"22000.00"});
        let r=merge(&[("text".into(),a.clone()),("ocr".into(),a.clone()),("vision".into(),a),("regex".into(),json!({"amount_rub":"122000.00"}))],&Map::new());
        assert!(r["amount_rub"].is_null());
    }
    #[test] fn quorum_and_conflict() {
        let a=json!({"document_type":"invoice","invoice_number":"НФ-299","invoice_date":"2026-12-01","supplier_inn":"300902659079","payer_inn":"3000013051","amount_rub":"122 000,00","currency":"RUB"});
        let mut b=a.clone(); b["amount_rub"]=json!("22000.00");
        let mut c=a.clone(); c["amount_rub"]=json!("122000.00");
        let mut methods=vec![("text".into(),b),("ocr".into(),a.clone()),("vision".into(),c)];
        assert_eq!(merge(&methods,&Map::new())["document_type"],"unknown");
        methods.push(("regex".into(),a));
        let r=merge(&methods,&Map::new()); assert_eq!(r["document_type"],"invoice");assert_eq!(r["amount_rub"],"122000.00");
    }
}
