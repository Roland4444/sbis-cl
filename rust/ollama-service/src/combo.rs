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
fn money_allow_zero(s: &str, allow_zero: bool) -> Option<String> {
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
    if n < 0 || (!allow_zero && n == 0) { return None; }
    Some(format!("{}.{:02}", n/100, n%100))
}
fn money(s: &str) -> Option<String> { money_allow_zero(s, false) }
fn norm(k: &str, v: &Value) -> Option<String> {
    let s = v.as_str()?.trim();
    if s.is_empty() { return None; }
    match k {
        "document_type" => matches!(s,"invoice"|"unsupported").then(||s.to_owned()),
        "currency" => (s=="RUB").then(||s.to_owned()),
        "invoice_date"|"stated_contract_date" => date(s),
        "amount_rub" => money(s),
        "net_amount_rub"|"vat_amount_rub" => money_allow_zero(s,true),
        "vat_status" => matches!(s,"taxable"|"exempt"|"mixed").then(||s.to_owned()),
        "vat_rate" => {
            if s=="mixed" { return Some(s.to_owned()); }
            let raw=s.strip_suffix('%')?.replace(',', ".");
            if !re(r"^[0-9]{1,2}(?:\.[0-9]{1,2})?$").is_match(&raw) { return None; }
            let value=money_allow_zero(&raw,true)?;
            Some(format!("{}%",value.trim_end_matches('0').trim_end_matches('.')))
        },
        "supplier_inn"|"payer_inn" => valid_inn(s).then(||s.to_owned()),
        "supplier_kpp"|"supplier_bik"|"payer_kpp"|"payer_bik" => digits(s,9).then(||s.to_owned()),
        "supplier_account"|"payer_account" => (digits(s,20)&&!s.starts_with("301")).then(||s.to_owned()),
        "supplier_corr_account"|"payer_corr_account" => (digits(s,20)&&s.starts_with("301")).then(||s.to_owned()),
        "invoice_number"|"stated_contract_number" => (s.chars().count()<=64).then(||s.to_owned()),
        "supplier_name"|"payer_name"|"supplier_address"|"payer_address" => (s.chars().count()<=240).then(||s.to_owned()),
        "supplier_bank"|"payer_bank" => (s.chars().count()<=160 && s.chars().any(char::is_alphabetic)).then(||s.to_owned()),
        _ => Some(s.to_owned()),
    }
}

/// Compare organization names without changing the source text returned to Lisp.
/// Quotes and spacing are formatting; legal forms and mixed-script OCR tokens
/// get a narrowly scoped homoglyph correction. Do not equate unrelated names,
/// transliterate Latin brands, remove legal forms, or use fuzzy edit distance.
fn organization_name_key(s: &str) -> String {
    fn cyrillic_lookalike(c: char) -> char {
        match c {
            'a' => 'а', 'b' => 'в', 'c' => 'с', 'e' => 'е', 'h' => 'н',
            'k' => 'к', 'm' => 'м', 'o' => 'о', 'p' => 'р', 't' => 'т',
            'x' => 'х', 'y' => 'у', _ => c,
        }
    }
    // JSON decoding has already happened, but OCR/model output can contain
    // literal backslashes before quotes (double-escaped source text). Remove
    // only runs of backslashes immediately preceding quotation marks.
    // Preserve other backslashes and do not unescape arbitrary JSON sequences.
    let unescaped = re(r#"\\+(["«»„“”‟])"#).replace_all(s, "$1");
    let separated: String = unescaped.to_lowercase().chars().map(|c| match c {
        '"' | '«' | '»' | '„' | '“' | '”' | '‟' => ' ',
        '\u{2010}' | '\u{2011}' | '\u{2013}' | '\u{2014}' => '-',
        _ => c,
    }).collect();
    separated.split_whitespace().enumerate().map(|(i, word)| {
        let mixed = word.chars().any(|c| ('а'..='я').contains(&c) || c == 'ё')
            && word.chars().any(|c| c.is_ascii_alphabetic());
        if i == 0 {
            let form: String = word.chars().map(cyrillic_lookalike).collect();
            if matches!(form.as_str(), "ао" | "ооо" | "оао" | "зао" | "пао" | "ип") {
                return form;
            }
        }
        if mixed { word.chars().map(cyrillic_lookalike).collect() }
        else { word.to_owned() }
    }).collect::<Vec<_>>().join(" ")
}

// Normalize presentation only, never discard house/room/postal digits or
// transliterate address tokens. Keep the actual source spelling in the result.
fn address_key(s: &str) -> String {
    let lower=s.to_lowercase();
    let separated: String=lower.chars().map(|c| match c {',' | '.' | ';' | ':' => ' ', '\u{2010}' | '\u{2011}' | '\u{2013}' | '\u{2014}' => '-', _=>c}).collect();
    separated.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn organization_name_field(k: &str) -> bool {
    matches!(k, "supplier_name" | "payer_name")
}

/// Prefer the original native-text spelling within an equivalent-name group.
/// Keep a real candidate, not an invented official name. Deterministic tie break.
fn name_source_priority(method: &str) -> u8 {
    match method { "text" => 0, "regex" => 1, "ocr" => 2, "vision" => 3, _ => 4 }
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

/// Return the keys requested by the caller, not by a fixed Rust invoice schema.
/// JSON Schema "required" means a key must be present, not that it must be non-null.
pub fn requested_fields(schema: Option<&Value>) -> Vec<String> {
    match schema.and_then(|s| s.get("properties")).and_then(Value::as_object) {
        Some(p) => p.keys().filter(|k| k.as_str()!="_combo").cloned().collect(),
        None => REQUIRED.iter().chain(OPTIONAL.iter()).map(|k| (*k).to_owned()).collect(),
    }
}
fn capture_unique(text: &str, pattern: &str) -> Option<String> {
    unique(re(pattern).captures_iter(text).filter_map(|c| {
        let value=c.get(1)?.as_str().trim();
        (!value.is_empty()).then(||value.to_owned())
    }))
}
fn put_normalized(m: &mut Map<String,Value>, key: &str, raw: Option<String>) {
    if let Some(raw)=raw { put(m,key,norm(key,&json!(raw))); }
}

// All amounts here are normalized decimal ruble strings; use integer arithmetic.
fn minor_units(s: &str) -> Option<i64> {
    let normalized = money_allow_zero(s, true)?;
    let (a,b) = normalized.split_once('.')?;
    a.parse::<i64>().ok()?.checked_mul(100)?.checked_add(b.parse::<i64>().ok()?)
}

// A role-labelled block is evidence, unlike a bare INN or an arbitrary model vote.
// The two supported forms below are generic: recipient block and explicit
// supplier/payee label immediately following a name/INN block.
fn role_context(text: &str, m: &mut Map<String,Value>) {
    let payer_block = re(r"(?im)^[ \t]*(?:покупатель|плательщик|заказчик)[ \t]*:[ \t]*\r?\n[ \t]*сч[её]т[^\r\n]*\r?\n[ \t]*((?:ООО|АО|ПАО|ЗАО|ОАО|ИП)[ \t]+[^\r\n]{1,240})$");
    if let Some(line)=capture_unique(text,payer_block.as_str()) {
        let inn=capture_unique(&line,r"(?i)\bИНН[ \t]*[:=]?[ \t]*([0-9]{12}|[0-9]{10})\b").filter(|v|valid_inn(v));
        if let Some(inn)=inn.filter(|v|m.get("payer_inn").and_then(Value::as_str).map_or(true,|old|old==v.as_str())) {
            put(m,"payer_inn",Some(inn));
            put_normalized(m,"payer_name",capture_unique(&line,r"(?i)^((?:ООО|АО|ПАО|ЗАО|ОАО|ИП)[ \t]+[^,;\r\n]{1,230}?)[ \t]*\(?ИНН\b"));
        }
    }
    let block=re(r"(?is)образец\s+заполнения\s+плат[её]жного\s+поручения(.{1,1600}?)назначение\s+платежа");
    if let Some(b)=capture_unique(text,block.as_str()) {
        if capture_unique(&b,r"(?i)\bИНН[ \t]*[:=]?[ \t]*([0-9]{12}|[0-9]{10})\b").as_deref().zip(m.get("supplier_inn").and_then(Value::as_str)).is_some_and(|(x,y)|x==y) {
            put_normalized(m,"supplier_name",capture_unique(&b,r"(?im)^[ \t]*получатель[ \t]*:?[ \t]*\r?\n[ \t]*((?:ООО|АО|ПАО|ЗАО|ОАО|ИП)[ \t]+[^\r\n]{1,230}?)(?:[ \t]+сч\.?[ \t]*№[^\r\n]*|[ \t]*$)"));
            put_normalized(m,"supplier_bank",capture_unique(&b,r"(?im)^[ \t]*банк[ \t]+получателя[^\r\n]*\r?\n[ \t]*((?:в[ \t]+)?(?:филиал|банк|АО|ПАО|ООО)[^\r\n]{1,150}?)(?:[ \t]+БИК[ \t]*[:=]?[ \t]*[0-9]{9}|[ \t]*$)"));
        }
    }
    let header=re(r"(?im)^[ \t]*ИНН[ \t]*[:=]?[ \t]*([0-9]{12}|[0-9]{10})\b[^\r\n]*\r?\n[ \t]*((?:ООО|АО|ПАО|ЗАО|ОАО|ИП)[ \t]+[^\r\n]{1,230})\r?\n[ \t]*поставщик[ \t]*\(получатель[ \t]+платежа\)[ \t]*$");
    let identities:BTreeSet<_>=header.captures_iter(text).filter_map(|c| {
        let inn=c[1].to_owned();
        let name=c[2].trim().to_owned();
        (valid_inn(&inn) && m.get("payer_inn").and_then(Value::as_str)!=Some(inn.as_str())).then_some((inn,name,c.get(0)?.as_str().to_owned()))
    }).collect();
    if identities.len()==1 {
        let (inn,name,header_text)=identities.into_iter().next().unwrap();
        if m.get("supplier_inn").and_then(Value::as_str).map_or(true,|old|old==inn.as_str()) {
            put(m,"supplier_inn",Some(inn)); put_normalized(m,"supplier_name",Some(name));
            // Limit the bank extraction to the pre-invoice header with an explicit payee marker.
            if let Some(b)=capture_unique(text,r"(?is)поставщик[ \t]*\(получатель[ \t]+платежа\)(.{1,600}?)назначение[ \t]+платежа") {
                put_normalized(m,"supplier_bik",capture_unique(&b,r"(?i)\bБИК[ \t]*[:=]?[ \t]*([0-9]{9})\b"));
                put_normalized(m,"supplier_corr_account",capture_unique(&b,r"(?i)корр\.?[ \t]*сч[её]т[ \t]*[:№=]?[ \t]*([0-9]{20})\b"));
                if let Some(bank)=capture_unique(&b,r"(?im)^[ \t]*((?:филиал|банк|АО|ПАО)[^\r\n]{1,150}?)[ \t]+БИК[ \t]*[:=]?[ \t]*[0-9]{9}[ \t]*$") {
                    let suffix=capture_unique(&b,r"(?im)^[ \t]*(\((?:ПАО|АО|ООО)\))[ \t]*$");
                    let bank=if let Some(suffix)=suffix {format!("{bank} {suffix}")} else {bank};
                    put_normalized(m,"supplier_bank",Some(bank));
                }
            }
            put_normalized(m,"supplier_account",capture_unique(&header_text,r"(?im)^[ \t]*ИНН[ \t]*[:=]?[ \t]*[0-9]{10,12}\b[^\r\n]*?р/с(?:ч[её]т)?[ \t]*[:№=]?[ \t]*([0-9]{20})\b"));
        }
    }
}

// Some PDF producers emit blank lines or put each bank cell on its own
// line. Associate the entire bounded header with a uniquely labelled payee,
// never with a bare INN elsewhere in the document (e.g. signature metadata).
fn payee_header_context(text: &str, m: &mut Map<String,Value>) {
    if m.get("document_type").and_then(Value::as_str)!=Some("invoice") {return;}
    let marker=re(r"(?im)^[ \t]*поставщик[ \t]*\([ \t]*получатель[ \t]+платежа[ \t]*\)[ \t]*$");
    let invoice=re(r"(?im)^[ \t]*сч[её]т(?:[ -]оферта|[ ]+на[ ]+оплату)?[ \t]*(?:№|N|No\.?)");
    let inn_re=re(r"(?i)\bИНН[ \t\r\n]*[:=]?[ \t\r\n]*([0-9]{12}|[0-9]{10})\b");
    for page in re(r"(?m)^--- PAGE [0-9]+ ---[ \t]*$").split(text) {
        let (Some(mark),Some(head))=(marker.find(page),invoice.find(page)) else {continue;};
        if mark.end()>=head.start() || mark.start()>2000 || head.start()-mark.end()>2000 {continue;}
        let before=&page[..mark.start()];
        if re(r"(?im)^[ \t]*(?:покупатель|плательщик|заказчик|продавец)[ \t]*:").is_match(before) {continue;}
        let Some(inn)=unique(inn_re.captures_iter(before).map(|c|c[1].to_owned()).filter(|v|valid_inn(v))) else {continue;};
        if m.get("payer_inn").and_then(Value::as_str)==Some(inn.as_str()) || m.get("supplier_inn").and_then(Value::as_str).is_some_and(|v|v!=inn.as_str()) {continue;}
        let after=&page[mark.end()..head.start()];
        let Some(end)=re(r"(?i)назначение[ \t\r\n]+платежа").find(after) else {continue;};
        let bank=&after[..end.start()];
        let account=capture_unique(before,r"(?i)р[ \t]*/[ \t]*с(?:ч[её]т)?[ \t\r\n]*[:№=]?[ \t\r\n]*([0-9]{20})\b");
        let bik=capture_unique(bank,r"(?i)\bБИК[ \t\r\n]*[:=]?[ \t\r\n]*([0-9]{9})\b");
        let corr=capture_unique(bank,r"(?i)корр\.?[ \t]*сч[её]т[ \t\r\n]*[:№=]?[ \t\r\n]*([0-9]{20})\b");
        // A bank checksum binds account digits to the explicitly printed BIK.
        let (Some(bik),Some(account))=(bik,account) else {continue;};
        if !account_checksum(&bik,&account,false) {continue;}
        let name=capture_unique(before,r"(?im)^[ \t]*((?:ООО|АО|ПАО|ЗАО|ОАО|ИП)[ \t]+[^\r\n]{1,230})$");
        for (k,v) in [("supplier_inn",Some(inn)),("supplier_name",name),("supplier_account",Some(account)),("supplier_bik",Some(bik.clone())),("supplier_corr_account",corr.filter(|v|account_checksum(&bik,v,true)))] {
            if !m.contains_key(k) {put_normalized(m,k,v);}
        }
        break;
    }
}

// Russian bank account check digit: 7/1/3 over the bank prefix and 20 digits.
fn account_checksum(bik: &str, account: &str, corr: bool) -> bool {
    if !digits(bik,9) || !digits(account,20) {return false;}
    let prefix=if corr {format!("0{}",&bik[4..6])} else {bik[6..9].to_owned()};
    let weights=[7u32,1,3];
    prefix.bytes().chain(account.bytes()).enumerate().map(|(i,b)|u32::from(b-b'0')*weights[i%3]).sum::<u32>()%10==0
}

fn structured_totals(text: &str, m: &mut Map<String,Value>) {
    // Only a table with explicitly named VAT and gross columns is eligible.
    if m.get("document_type").and_then(Value::as_str)!=Some("invoice") { return; }
    if re(r"(?i)\bсумма[ \t]+НДС\b").is_match(text) && re(r"(?i)\bвсего[ \t]+с[ \t]+НДС\b").is_match(text) {
        let amount=r"([0-9]+(?:[ ][0-9]{3})*[.,][0-9]{2})";
        let pattern=format!(r"(?im)^[ \t]*итого[ \t]*:[ \t]*{amount}[ \t]+(?:0[ \t]+)?{amount}[ \t]+{amount}[ \t]*$");
        let rows:BTreeSet<_>=re(&pattern).captures_iter(text).filter_map(|c| {
            let (n,v,g)=(money_allow_zero(&c[1],true)?,money_allow_zero(&c[2],true)?,money(&c[3])?);
            (minor_units(&n)?.checked_add(minor_units(&v)?)?==minor_units(&g)?).then_some((n,v,g))
        }).collect();
        if rows.len()==1 {
            let (n,v,g)=rows.into_iter().next().unwrap();
            if [("amount_rub",&g),("vat_amount_rub",&v),("net_amount_rub",&n)].iter().all(|(k,x)|m.get(*k).and_then(Value::as_str).map_or(true,|old|old==x.as_str())) {
                put(m,"net_amount_rub",Some(n));put(m,"vat_amount_rub",Some(v));put(m,"amount_rub",Some(g));
            }
        }
    }
    // This is a deterministic derived value only when the document explicitly says no VAT.
    if m.get("vat_status").and_then(Value::as_str)==Some("exempt") {
        if let Some(g)=m.get("amount_rub").and_then(Value::as_str).map(str::to_owned) {
            m.entry("net_amount_rub").or_insert(json!(g));
            m.entry("vat_amount_rub").or_insert(json!("0.00"));
        }
    }
}


// Rate evidence must come from actual VAT columns, not from gross/net ratio.
// A complete set of row amounts must reconcile with the document totals.
// Whitespace may include line breaks in PDF extraction.
fn verified_table_vat(text: &str, m: &Map<String,Value>) -> Option<String> {
    let target=(minor_units(m.get("net_amount_rub")?.as_str()?)?,
                minor_units(m.get("vat_amount_rub")?.as_str()?)?,
                minor_units(m.get("amount_rub")?.as_str()?)?);
    if target.0.checked_add(target.1)!=Some(target.2) {return None;}
    let pages=re(r"(?m)^--- PAGE [0-9]+ ---[ \t]*$");
    let header=re(r"(?i)\bвсего[ \t]+с[ \t]+НДС\b");
    let total=re(r"(?im)^[ \t]*итого[ \t]*:");
    let amount=r"([0-9]+(?: [0-9]{3})*[.,][0-9]{2})";
    let row=re(&format!(r"\b{amount}\s+(?:0\s+)?([0-9]{{1,2}}(?:[.,][0-9]{{1,2}})?)\s*%\s+{amount}\s+{amount}\b"));
    let percent=re(r"\b[0-9]{1,2}(?:[.,][0-9]{1,2})?\s*%");
    let mut verified=Vec::new();
    for page in pages.split(text) {
        if !re(r"(?i)\bсумма[ \t]+НДС\b").is_match(page) {continue;}
        for h in header.find_iter(page) {
            let after=&page[h.end()..];
            let Some(t)=total.find(after) else {continue;};
            let block=&after[..t.start()];
            let mut rates=BTreeSet::new();
            let mut sums=(0i64,0i64,0i64);
            let mut count=0usize;
            for c in row.captures_iter(block) {
                let (n,v,g)=(minor_units(&c[1])?,minor_units(&c[3])?,minor_units(&c[4])?);
                let rate=minor_units(&c[2])?; // hundredths of a percent
                let expected=(i128::from(n)*i128::from(rate)+5000)/10000;
                if n.checked_add(v)!=Some(g) || (expected-i128::from(v)).abs()>1 {return None;}
                sums=(sums.0.checked_add(n)?,sums.1.checked_add(v)?,sums.2.checked_add(g)?);
                rates.insert(norm("vat_rate",&json!(format!("{}%",&c[2])))?);
                count+=1;
            }
            // Every percentage in the bounded table must have been accounted for.
            if count>0 && count==percent.find_iter(block).count() && sums==target {
                verified.push(if rates.len()>1 {"mixed".to_owned()} else {rates.into_iter().next()?});
            }
        }
    }
    unique(verified)
}

// Only the address label, never office addresses, phones or other party fields.
fn labelled_address(block: &str) -> Option<String> {
    let value=capture_unique(block,r"(?im)^[ \t]*адрес[ \t]*:[ \t]*([^\r\n]{1,320})$")?;
    let stop=re(r"(?i)[ \t]+(?:тел\.?|телефон|факс|e-?mail)[ \t]*:");
    let value=stop.split(&value).next()?.trim().trim_end_matches([',',';']).trim();
    norm("payer_address",&json!(value))
}

// A single explicit role block may extend over the following address line.
// Stop at the next role, invoice, table or page; do not infer missing addresses.
fn additional_context(text: &str, m: &mut Map<String,Value>) {
    if m.get("document_type").and_then(Value::as_str)!=Some("invoice") {return;}
    let supplier=m.get("supplier_inn").and_then(Value::as_str).map(str::to_owned);
    let payer=m.get("payer_inn").and_then(Value::as_str).map(str::to_owned);
    let invoice_number=m.get("invoice_number").and_then(Value::as_str).map(str::to_owned);
    let invoice_date=m.get("invoice_date").and_then(Value::as_str).map(str::to_owned);
    let pages=re(r"(?m)^--- PAGE [0-9]+ ---[ \t]*$");
    let buyer=re(r"(?im)^[ \t]*(?:покупатель|плательщик|заказчик)[ \t]*:[ \t]*([^\r\n]*)(?:\r?\n[ \t]*сч[её]т[^\r\n]*\r?\n[ \t]*([^\r\n]+))?");
    let boundary=re(r"(?im)^[ \t]*(?:поставщик\b|продавец\b|получатель\b|покупатель\b|плательщик\b|заказчик\b|сч[её]т\b|основание\b|лист[ \t]*:|№[ \t]+наименование|N[ \t]+код|итого\b|всего\b|руководитель\b)");
    let inn_re=re(r"(?i)\bИНН[ \t]*[:=]?[ \t]*([0-9]{12}|[0-9]{10})\b");
    let invoice_header=re(r"(?im)^[ \t]*сч[её]т(?:[ -]оферта|[ ]+на[ ]+оплату)?[ \t]*(?:№|N|No\.?)");
    let sample=re(r"(?i)образец\s+заполнения\s+плат[её]жного\s+поручения");
    let payee=re(r"(?im)^[ \t]*поставщик[ \t]*\(получатель[ \t]+платежа\)[ \t]*$");
    let purpose_label=re(r"(?im)^[ \t]*назначение[ \t]+платежа[ \t]+для[ \t]+[^\r\n]+\r?\n[ \t]*([^\r\n]{1,320})$");
    let purpose_reference=re(r"(?i)\bсч(?:[её]т)?\.?[ \t]*(?:№|N|No\.?)?[ \t]*([^\s,;]+)[ \t]+от[ \t]+(\d{2}\.\d{2}\.\d{4}|\d{4}-\d{2}-\d{2})\b");
    let mut buyer_addresses=Vec::new();let mut supplier_addresses=Vec::new();let mut purposes=Vec::new();let mut banks=Vec::new();let mut descriptions=Vec::new();let mut articles=Vec::new();
    for page in pages.split(text) {
        // A matched buyer heading is not enough: the same INN must be present.
        for c in buyer.captures_iter(page) {
            let whole=c.get(0).unwrap();
            if !inn_re.captures_iter(whole.as_str()).any(|i|payer.as_deref()==Some(&i[1])) {continue;}
            let tail=&page[whole.end()..];
            let tail=&tail[..boundary.find(tail).map_or(tail.len(),|x|x.start())];
            let tail=tail.lines().take(8).collect::<Vec<_>>().join("\n");
            if let Some(addr)=labelled_address(&tail) {buyer_addresses.push(addr);}
        }
        // A recipient/payment block anchors a single supplier on this page.
        if let Some(marker)=sample.find(page) {
            let tail=&page[marker.end()..];
            let block=tail;
            let end=re(r"(?i)назначение\s+платежа").find(block).map(|x|x.start());
            if let Some(end)=end.filter(|n|*n<=4000) {
                let block=&block[..end];
                if unique(inn_re.captures_iter(block).map(|i|i[1].to_owned())).as_deref().zip(supplier.as_deref()).is_some_and(|(x,y)|x==y) && re(r"(?i)\bполучатель\b").is_match(block) {
                    // The single labelled address in the pre-payment letterhead
                    // belongs to the confirmed payee only if no other role is present.
                    let head=&page[..marker.start()];
                    if !re(r"(?im)^[ \t]*(?:покупатель|плательщик|заказчик|поставщик|продавец)[ \t]*:").is_match(head) {
                        if let Some(addr)=labelled_address(head) {supplier_addresses.push(addr);}
                    }
                    // Some PDF producers put bank name and BIK on different lines.
                    let bik=m.get("supplier_bik").and_then(Value::as_str);
                    if let Some(bik)=bik {
                        let bank_line=re(r"(?im)^[ \t]*((?:в[ \t]+)?(?:филиал|банк|АО|ПАО|ООО)[^\r\n]{1,155})$");
                        let label=re(r"(?i)[ \t]+БИК[ \t]*[:=]?[ \t]*[0-9]{9}\b");
                        for line in bank_line.captures_iter(block) {
                            let raw=line[1].trim();
                            let name=label.split(raw).next().unwrap_or(raw).trim();
                            let name=name.strip_prefix("в ").or_else(||name.strip_prefix("В ")).unwrap_or(name);
                            if re(r"(?i)^(?:банк[ \t]+получателя|получатель)\b").is_match(name) || re(r"\b[0-9]{10,}\b").is_match(name) {continue;}
                            if !re(r"(?i)\b(?:банк\w*|филиал)\b").is_match(name) && !name.to_lowercase().contains("банк") {continue;}
                            if let Some(v)=norm("supplier_bank",&json!(name)) {
                                if re(r"(?i)\bБИК[ \t]*[:=]?[ \t]*([0-9]{9})\b").captures_iter(block).any(|c|&c[1]==bik) {banks.push(v);}
                            }
                        }
                    }
                }
            }
        }
        // The invoice with a separately labelled supplier immediately below its INN.
        if let (Some(marker),Some(header))=(payee.find(page),invoice_header.find(page)) {
            if marker.end()<header.start() && inn_re.captures_iter(&page[..marker.start()]).any(|i|supplier.as_deref()==Some(&i[1])) {
                let block=&page[marker.end()..header.start()];
                if let Some(addr)=labelled_address(block) {supplier_addresses.push(addr);}
            }
        }
        for c in purpose_label.captures_iter(page) {
            let raw=c[1].trim();
            if purpose_reference.captures_iter(raw).any(|r|invoice_number.as_deref()==Some(&r[1]) && date(&r[2])==invoice_date) {
                purposes.push(raw.to_owned());
            }
        }
        if invoice_header.is_match(page) {if let Some(v)=table_description(page) {descriptions.push(v);}}
        if invoice_header.is_match(page) {if let Some(v)=capture_unique(page,r"(?im)^[ \t]*статья[ \t]+затрат[ \t]*:[ \t]*([^\r\n]{1,80})$") {articles.push(v);}}
    }
    for (key,values) in [("payer_address",buyer_addresses),("supplier_address",supplier_addresses),("supplier_bank",banks),("payment_purpose",purposes),("payment_description",descriptions),("cost_article",articles)] {
        if let Some(v)=unique(values) {
            // Do not replace an already extracted incompatible candidate. The
            // supplementary parser is deliberately narrower than the models.
            if !m.contains_key(key) || (key=="supplier_bank" && m.get(key).and_then(Value::as_str).is_some_and(|old|re(r"(?i)\bБИК\b|\b[0-9]{9,}\b").is_match(old) || old.strip_prefix("в ")==Some(v.as_str()) || old.strip_prefix("В ")==Some(v.as_str()))) {put_normalized(m,key,Some(v));}
        }
    }
}

// Extract descriptions only from an explicitly labelled table with identifiable
// row/column boundaries. No arbitrary text between header and totals. For
// compact tables, use the quantity/unit boundary. Code/name/article tables
// require explicit columns, a type/unit boundary and identifiable wrapped rows.
// If a row is ambiguous, abstain; arbitrary layouts are not inferred.
fn table_description(page: &str) -> Option<String> {
    let header=re(r"(?im)^[^\r\n]*\bнаименование(?:[ \t]+товара[^\r\n]*)?[^\r\n]*$");
    let total=re(r"(?im)^[ \t]*(?:итого|всего)[ \t]*:");
    let row=re(r"^[ \t]*([0-9]{1,3})[ \t]+(.+)$");
    let qty=re(r"[ \t]+[0-9]+(?:[.,][0-9]+)?[ \t]+(?:шт\.?|усл\.?|м2|м3|м|кг|компл\.?|ед\.?)\s+[0-9]");
    let mut tables=Vec::new();
    for h in header.find_iter(page) {
        let line=h.as_str();
        let lower=line.to_lowercase();
        let after=&page[h.end()..];
        let Some(end)=total.find(after) else {continue;};
        let block=&after[..end.start()];
        if !lower.contains("цен") && !lower.contains("товара") && !lower.contains("сумм") {continue;}
        let mut names:Vec<String>=Vec::new();let mut bad=false;let mut expected=1usize;
        let nearby=page[..h.start()].lines().rev().take(2).collect::<Vec<_>>().join(" ") + " " + &lower + " " + &block.lines().take(2).collect::<Vec<_>>().join(" ");
        let nearby=nearby.to_lowercase();
        let code_table=nearby.contains("наименование товара") && nearby.contains("произв-ль") && nearby.contains("изм.");
        if !code_table && (lower.contains("артикул") || lower.contains("код товара")) {continue;}
        let coded_row=re(r"(?i)^[ \t]*[0-9]{1,3}[ \t]+[\p{L}0-9_-]+[ \t]+(.+?)[ \t]+[^\s]+[ \t]+[A-ZА-Я][ \t]*(?:шт\.?|м2|м3|м|кг|компл\.?|ед\.?)[ \t]+[0-9]+(?:[.,][0-9]*)?[ \t]+[0-9]");
        let continuation=re(r"^[ \t]{3,}([^\r\n]+?)[ \t]{2,}[^\s]+[ \t]*$");
        let compact_continuation=re(r"^[ \t]*(\p{L}[ \t]+[^\r\n]+?)[ \t]+-[A-Za-z0-9_-]+[ \t]*$");
        let numeric_continuation=re(r"^[ \t]*([0-9]{1,3})[ \t]+[0-9]{1,3}[ \t]*$");
        // Native pdf-extract may not preserve column geometry.
        for line in block.lines() {
            if line.trim().is_empty() {continue;}
            // Wrapped names in a code/name/article table have a separate
            // indented article continuation. Do not mistake a numeric fragment
            // of a name for a new numbered row.
            if code_table && !names.is_empty() && !coded_row.is_match(line) {
                if let Some(c)=continuation.captures(line).or_else(||compact_continuation.captures(line)).or_else(|| {
                    names.last().filter(|v|v.as_bytes().last().is_some_and(|b|b.is_ascii_digit())).and_then(|_|numeric_continuation.captures(line))
                }) {
                    let fragment=c[1].trim();
                    // A continuation is allowed only after a previously parsed
                    // row; keep source tokens and rejoin obvious split words.
                    let previous=names.last_mut().unwrap();
                    let first=fragment.split_whitespace().next().unwrap_or("");
                    let split_word=first.chars().count()==1 && first.chars().all(char::is_alphabetic) && previous.chars().last().is_some_and(char::is_alphabetic);
                    let split_number=fragment.bytes().all(|b|b.is_ascii_digit()) && previous.as_bytes().last().is_some_and(|b|b.is_ascii_digit());
                    if !split_word && !split_number {previous.push(' ');}
                    previous.push_str(fragment);continue;
                }
            }
            if let Some(c)=row.captures(line) {
                // Skip a numbered header row (all numeric column indices).
                if c[2].split_whitespace().all(|w|w.bytes().all(|b|b.is_ascii_digit())) {continue;}
                let Some(n)=c[1].parse::<usize>().ok() else {bad=true;break;};
                if n!=expected {bad=true;break;}
                let value=if code_table {coded_row.captures(line).map(|r|r[1].trim().to_owned())}
                    else {qty.find(&c[2]).map(|q|c[2][..q.start()].trim().to_owned())};
                let Some(value)=value.filter(|v|!v.is_empty()&&v.chars().any(char::is_alphabetic)) else {bad=true;break;};
                names.push(value);expected+=1;
            } else if !names.is_empty() {
                // A wrapped item is not reliably reconstructable without real
                // column geometry. Do not truncate or invent its description.
                bad=true;break;
            }
        }
        if !bad && !names.is_empty() {
            let mut seen=BTreeSet::new();names.retain(|v|seen.insert(v.clone()));
            let joined=names.join("; ");
            if joined.chars().count()<=320 {tables.push(joined);}
        }
    }
    unique(tables)
}

/// Additional deterministic candidates for full standalone invoices. Only
/// explicitly associated roles/labels are used. Missing/ambiguous data abstains.
/// No vendor-specific templates, no guessing names from bare INNs.
pub fn extract_full(text: &str) -> Value {
    let mut m=extract(text).as_object().cloned().unwrap_or_default();
    let text=text.replace('\u{a0}'," ").replace('\u{202f}'," ");
    for (role,prefix) in [("(?:поставщик|продавец|получатель платежа)","supplier"),("(?:покупатель|плательщик|заказчик)","payer")] {
        let pattern=format!(r"(?im)^[ \t]*{role}[ \t]*:[ \t]*([^\r\n]{{1,500}})$");
        let lines: Vec<String>=re(&pattern).captures_iter(&text).filter_map(|c|c.get(1).map(|v|v.as_str().to_owned())).collect();
        let context=lines.join("\n");
        // A name before a comma or explicitly marked INN. Do not copy a full
        // address / bank block into the name. Unlabelled names are left to AI.
        put_normalized(&mut m,&format!("{prefix}_name"),capture_unique(&context,r"(?im)^\s*((?:ООО|АО|ПАО|ЗАО|ОАО|ИП)\s+[^,;\r\n]{1,230}?)(?:,|;|\s+\(?ИНН\b|$)"));
        for (suffix,pattern) in [
            ("kpp",r"(?i)\bКПП\s*[:=]?\s*([0-9]{9})\b"),
            ("bik",r"(?i)\bБИК\s*[:=]?\s*([0-9]{9})\b"),
            ("account",r"(?i)(?:р/с(?:ч[её]т)?|расч[её]тный\s+сч[её]т)\s*[:№=]?\s*([0-9]{20})\b"),
            ("corr_account",r"(?i)(?:к/с(?:ч[её]т)?|корр\.?\s*сч[её]т|корреспондентский\s+сч[её]т)\s*[:№=]?\s*([0-9]{20})\b"),
            ("bank",r"(?i)\bбанк\s*:\s*([^,;\r\n]{1,128})(?:[,;]|$)"),
            ("address",r"(?i)\bадрес\s*:\s*([^;\r\n]{1,240})(?:;|$)"),
        ] { put_normalized(&mut m,&format!("{prefix}_{suffix}"),capture_unique(&context,pattern)); }
    }
    // Explicit sample payment-order section: the recipient, not the buyer.
    // Only the bounded block before payment purpose is considered.
    let payment=re(r"(?is)образец\s+заполнения\s+плат[её]жного\s+поручения(.{1,1600}?)назначение\s+платежа");
    if let Some(block)=capture_unique(&text,payment.as_str()) {
        if re(r"(?i)\bполучатель\b").is_match(&block) {
            let inn=capture_unique(&block,r"(?i)\bИНН\s*[:=]?\s*([0-9]{12}|[0-9]{10})\b").filter(|v|valid_inn(v));
            if let Some(inn)=inn.filter(|v|m.get("payer_inn").and_then(Value::as_str)!=Some(v.as_str()) && m.get("supplier_inn").and_then(Value::as_str).map_or(true,|old|old==v.as_str())) {
                m.insert("supplier_inn".into(),json!(inn));
                put_normalized(&mut m,"supplier_kpp",capture_unique(&block,r"(?i)\bКПП\s*[:=]?\s*([0-9]{9})\b"));
                put_normalized(&mut m,"supplier_bik",capture_unique(&block,r"(?i)\bБИК\s*[:=]?\s*([0-9]{9})\b"));
                let accounts=re(r"\b[0-9]{20}\b");
                put_normalized(&mut m,"supplier_account",unique(accounts.find_iter(&block).map(|v|v.as_str().to_owned()).filter(|v|!v.starts_with("301"))));
                put_normalized(&mut m,"supplier_corr_account",unique(accounts.find_iter(&block).map(|v|v.as_str().to_owned()).filter(|v|v.starts_with("301"))));
            }
        }
    }
    // Require a contract number and date in the same explicitly labelled phrase.
    let contracts=re(r"(?i)\bдог(?:овор[ау]?)?\.?\s*(?:№|N|No\.?)\s*([^\s,;()]+)\s+от\s+(\d{2}\.\d{2}\.\d{4}|\d{4}-\d{2}-\d{2})\b");
    let pairs: BTreeSet<_>=contracts.captures_iter(&text).filter_map(|c|Some((c[1].to_owned(),date(&c[2])?))).collect();
    if pairs.len()==1 { let (n,d)=pairs.into_iter().next().unwrap(); put_normalized(&mut m,"stated_contract_number",Some(n));put_normalized(&mut m,"stated_contract_date",Some(d)); }
    put_normalized(&mut m,"payment_purpose",capture_unique(&text,r"(?im)^\s*назначение\s+платежа\s*:[ \t]*([^\r\n]{1,320})$"));
    // Do not infer net or VAT by subtracting or adding totals; only labelled values.
    put_normalized(&mut m,"net_amount_rub",capture_unique(&text,r"(?im)^\s*(?:итого|всего)\s+без\s+НДС\s*:\s*([0-9]+(?: [0-9]{3})*[.,][0-9]{1,2})\s*(?:руб\.?|₽)?[ \t]*$"));
    let vat_re=re(r"(?i)(?:\bсумма\s+НДС|\bв\s*т\.?\s*ч\.?\s*НДС|\bв\s+том\s+числе\s+НДС)\s*[:=-]?\s*([0-9]+(?: [0-9]{3})*[.,][0-9]{1,2})\s*(?:руб\.?|₽)");
    put(&mut m,"vat_amount_rub",unique(vat_re.captures_iter(&text).filter_map(|c|money_allow_zero(&c[1],true))));
    let rates: BTreeSet<_>=re(r"(?i)\bНДС\s*[:=]?\s*([0-9]{1,2}(?:[.,][0-9]{1,2})?\s*%)").captures_iter(&text).filter_map(|c|norm("vat_rate",&json!(c[1].replace(' ',"")))).collect();
    if rates.len()>1 { m.insert("vat_rate".into(),json!("mixed")); }
    else if let Some(rate)=rates.into_iter().next() { m.insert("vat_rate".into(),json!(rate)); }
    let exempt=re(r"(?im)^\s*(?:в\s+том\s+числе\s+НДС\s*:\s*без\s+НДС|НДС\s+не\s+облагается|без\s+НДС)\s*$").is_match(&text);
    if exempt && !m.contains_key("vat_rate") && m.get("vat_amount_rub").and_then(Value::as_str).map_or(true,|v|v=="0.00") { m.insert("vat_status".into(),json!("exempt")); }
    else if !exempt && m.get("vat_rate").is_some() { m.insert("vat_status".into(),json!("taxable")); }
    role_context(&text, &mut m);
    payee_header_context(&text, &mut m);
    structured_totals(&text, &mut m);
    if let Some(rate)=verified_table_vat(&text,&m) {
        // If a separately labelled rate disagrees, abstain rather than
        // concealing contradictory native evidence. Positive tax is not exempt.
        if m.get("vat_rate").and_then(Value::as_str).map_or(true,|old|old==rate.as_str()) &&
            m.get("vat_status").and_then(Value::as_str)!=Some("exempt") {
            m.insert("vat_rate".into(),json!(rate));
            m.insert("vat_status".into(),json!("taxable"));
        }
    }
    additional_context(&text, &mut m);
    Value::Object(m)
}

/// Choose the most frequent valid non-null candidate. One source is enough.
/// A contextual regex breaks a tie only among equally frequent candidates.
/// Warnings are both retained in the response and delivered to the callback.
#[cfg(test)]
pub fn merge(results: &[(String,Value)], errors: &Map<String,Value>, on_warning: impl FnMut(&Value)) -> Value {
    merge_requested(results, errors, &requested_fields(None), on_warning)
}
#[cfg(test)]
pub fn merge_requested(results: &[(String,Value)], errors: &Map<String,Value>, fields: &[String], on_warning: impl FnMut(&Value)) -> Value {
    merge_requested_context(results, errors, fields, false, on_warning)
}
pub fn merge_requested_context(results: &[(String,Value)], errors: &Map<String,Value>, fields: &[String], native_regex: bool, mut on_warning: impl FnMut(&Value)) -> Value {
    let mut output=Map::new(); let mut votes=Map::new(); let mut unresolved=Vec::new();
    let mut warnings=Vec::new();
    let full=fields.iter().any(|k| !REQUIRED.contains(&k.as_str()) && !OPTIONAL.contains(&k.as_str()));
    // Unknown classification is an abstention. When the explicit invoice
    // header is recognized by regex, independently validate fields from
    // unknown-classified methods. Never admit explicit unsupported responses.
    let regex_invoice = results.iter().any(|(method, value)|
        method == "regex" && value["document_type"].as_str() == Some("invoice"));
    let explicit_unsupported = results.iter().any(|(_, value)|
        value["document_type"].as_str() == Some("unsupported"));
    let allow_unknown = regex_invoice && !explicit_unsupported;
    // Only native text plus an explicit single invoice header can anchor role
    // decisions. OCR regex remains an ordinary vote. Basic SBIS schema retains
    // its original voting policy (except the final contradictory-INN guard).
    let anchor = if full && native_regex && allow_unknown {
        results.iter().find(|(method,_)|method=="regex").map(|(_,value)|value)
    } else { None };

    if allow_unknown {
        let sources: BTreeSet<_> = results.iter().filter(|(method, value)|
            method != "regex" && value["document_type"].as_str() == Some("unknown"))
            .map(|(method, _)| method.clone()).collect();
        if !sources.is_empty() {
            let warning = json!({"field":"document_type", "accepted":"invoice",
                "reasons":["classification_unknown_used"], "sources":sources,
                "classification_source":"regex"});
            on_warning(&warning);
            warnings.push(warning);
        }
    }

    for k in fields.iter().map(String::as_str) {
        let required=REQUIRED.contains(&k);
        let mut counts: BTreeMap<String,Vec<String>>=BTreeMap::new();
        let mut seen=BTreeSet::new();
        let mut invalid=Vec::new();
        let mut rejected_role=Vec::new();
        let is_name=organization_name_field(k);
        let is_address=full && matches!(k,"supplier_address"|"payer_address");
        let mut name_groups: BTreeMap<String,Vec<(String,String)>>=BTreeMap::new();
        let mut normalized_variants=Map::new();
        for (method,value) in results {
            if !seen.insert(method.as_str()) { continue; }
            if k != "document_type" && method != "regex" {
                let classification = value["document_type"].as_str();
                if classification != Some("invoice")
                    && !(allow_unknown && classification == Some("unknown")) { continue; }
            }
            // Reject candidates whose own party identity contradicts an
            // explicitly labelled native-text identity. Never move a field
            // automatically to the opposite party.
            if method != "regex" && !value[k].is_null() {
                if let (Some(a),Some(prefix))=(anchor,if k.starts_with("payer_") {Some("payer")} else if k.starts_with("supplier_") {Some("supplier")} else {None}) {
                    let inn_key=format!("{prefix}_inn");
                    let name_key=format!("{prefix}_name");
                    let expected=a[inn_key.as_str()].as_str().filter(|v|valid_inn(v));
                    let actual=value[inn_key.as_str()].as_str().filter(|v|valid_inn(v));
                    let other=if prefix=="payer" {"supplier"} else {"payer"};
                    let other_inn_key=format!("{other}_inn");
                    let other_name_key=format!("{other}_name");
                    let opposite_name=a[other_name_key.as_str()].as_str().or_else(||value[other_name_key.as_str()].as_str());
                    let role_name=value[name_key.as_str()].as_str();
                    let name_wrong=expected.is_some() && actual.is_none() && opposite_name.zip(role_name).is_some_and(|(x,y)| {
                        let x=organization_name_key(x);let y=organization_name_key(y);
                        x.strip_prefix("ип ").unwrap_or(&x)==y.strip_prefix("ип ").unwrap_or(&y)
                    });
                    let identity_wrong=expected.zip(actual).is_some_and(|(x,y)|x!=y) || actual.zip(a[other_inn_key.as_str()].as_str()).is_some_and(|(x,y)|x==y) || (expected.is_some() && !value[inn_key.as_str()].is_null() && actual.is_none());
                    // Keep the conflicting INN/name itself in the vote audit;
                    // subordinate fields of a misidentified party cannot vote.
                    if (identity_wrong || name_wrong) && k!=inn_key.as_str() && k!=name_key.as_str() {
                        rejected_role.push(method.clone());continue;
                    }
                }
            }
            if full && matches!(k,"payment_purpose"|"payment_description") && value[k].as_str().is_some_and(|v| {
                matches!(v.trim().to_lowercase().as_str(),"оплата в приложении банка"|"назначение платежа")
            }) { rejected_role.push(method.clone());continue; }
            // Cost articles are corporate accounting fields, not item codes.
            // In FULL mode accept only explicit labelled evidence from REGEX.
            if full && k=="cost_article" && !value[k].is_null() && method!="regex" &&
                !results.iter().any(|(m,r)|m=="regex" && r[k].as_str().zip(value[k].as_str()).is_some_and(|(a,b)|a.trim()==b.trim())) {
                rejected_role.push(method.clone());continue;
            }
            if let Some(v)=norm(k,&value[k]) {
                if is_name || is_address {
                    let mut key=if is_address {address_key(&v)} else {organization_name_key(&v)};
                    // Only a checksum-valid 12-digit identity permits merging
                    // the explicit ИП prefix with an otherwise identical name.
                    let inn_key=if k=="supplier_name" {"supplier_inn"} else {"payer_inn"};
                    if let Some(inn)=value[inn_key].as_str().filter(|v|is_name && v.len()==12 && valid_inn(v)) {
                        key=format!("{}:{}",inn,key.strip_prefix("ип ").unwrap_or(&key));
                    }
                    if key.chars().any(char::is_alphanumeric) {
                        name_groups.entry(key).or_default().push((method.clone(),v));
                    } else { invalid.push(method.clone()); }
                } else { counts.entry(v).or_default().push(method.clone()); }
            } else if !value[k].is_null() { invalid.push(method.clone()); }
        }
        // Re-key votes with the chosen readable spelling so existing Lisp
        // diagnostics can still look up candidates[accepted] unchanged.
        for group in name_groups.values() {
            let Some((_,representative))=group.iter().min_by(|a,b| {
                if is_address {
                    let priority=|m:&str| if m=="regex" {0} else {1+name_source_priority(m)};
                    return priority(&a.0).cmp(&priority(&b.0)).then_with(||a.1.cmp(&b.1));
                }
                let a_ip=organization_name_key(&a.1).starts_with("ип ");
                let b_ip=organization_name_key(&b.1).starts_with("ип ");
                b_ip.cmp(&a_ip).then_with(|| name_source_priority(&a.0).cmp(&name_source_priority(&b.0)))
                    .then_with(|| a.1.cmp(&b.1)).then_with(||a.0.cmp(&b.0))
            }) else { continue; };
            let mut variants: BTreeMap<String,Vec<String>>=BTreeMap::new();
            for (method,raw) in group {
                counts.entry(representative.clone()).or_default().push(method.clone());
                variants.entry(raw.clone()).or_default().push(method.clone());
            }
            if variants.len()>1 { normalized_variants.insert(representative.clone(),json!(variants)); }
        }
        let mut ranked: Vec<_>=counts.iter().collect();
        ranked.sort_by(|a,b| b.1.len().cmp(&a.1.len()).then_with(||a.0.cmp(b.0)));
        let tied = ranked.first().zip(ranked.get(1)).map_or(false, |(a,b)| a.1.len()==b.1.len());
        let majority=ranked.first().copied().and_then(|first| {
            if !tied { Some(first) }
            else { ranked.iter().copied().find(|(_,sources)| sources.len()==first.1.len() && sources.iter().any(|s|s=="regex")) }
        });
        let role_anchor=anchor.and_then(|a| {
            if !(k.starts_with("payer_") || k.starts_with("supplier_")) {return None;}
            let prefix=if k.starts_with("payer_") {"payer"} else {"supplier"};
            let inn_key=format!("{prefix}_inn");
            if !a[inn_key.as_str()].as_str().is_some_and(valid_inn) {return None;}
            ranked.iter().copied().find(|(_,sources)|sources.iter().any(|s|s=="regex"))
        });
        // These additional candidates are extracted from explicit labels or a
        // validated table, not a free-text model guess. Native text can anchor
        // them, but OCR-only regex is still a normal vote.
        let labelled_anchor=anchor.and_then(|a| {
            if !matches!(k,"payment_purpose"|"payment_description"|"cost_article"|"vat_status"|"vat_rate") || a[k].as_str().is_none() {return None;}
            if k=="vat_rate" {
                let (n,v,g)=(a["net_amount_rub"].as_str().and_then(minor_units),a["vat_amount_rub"].as_str().and_then(minor_units),a["amount_rub"].as_str().and_then(minor_units));
                if !n.zip(v).zip(g).is_some_and(|((n,v),g)|n.checked_add(v)==Some(g)) {return None;}
            }
            ranked.iter().copied().find(|(_,sources)|sources.iter().any(|s|s=="regex"))
        });
        let accepted=role_anchor.or(labelled_anchor).or(majority);
        let anchor_override=role_anchor.or(labelled_anchor).is_some() && majority.map(|(v,_)|v)!=role_anchor.or(labelled_anchor).map(|(v,_)|v);
        let mut reasons=Vec::new();
        if anchor_override { reasons.push(if role_anchor.is_some() {"native_role_anchor"} else {"native_label_anchor"}); }
        if !rejected_role.is_empty() { reasons.push(if full && k=="cost_article" {"cost_article_unconfirmed"} else {"context_candidate_rejected"}); }
        if let Some((v,sources))=accepted {
            output.insert(k.into(),json!(v));
            if sources.len()==1 { reasons.push("single_source"); }
            else if sources.len()==2 { reasons.push("low_agreement"); }
            if ranked.len()>1 { reasons.push("conflicting_values"); }
            if tied && !anchor_override { reasons.push("tie_resolved_by_regex"); }
        } else {
            if required || full { output.insert(k.into(),Value::Null); }
            if required { unresolved.push(k); }
            if tied { reasons.push("unresolved_tie"); }
            else if required { reasons.push("missing_valid_value"); }
        }
        if !invalid.is_empty() { reasons.push("invalid_candidates"); }
        if !normalized_variants.is_empty() { reasons.push(if is_address {"normalized_address_variants"} else {"normalized_name_variants"}); }
        let leader=accepted.map(|(v,_)|v);
        let mut vote=json!({"candidates":&counts,"leader":leader,"accepted":output.get(k)});
        if !normalized_variants.is_empty() { vote["normalized_variants"]=json!(&normalized_variants); }
        if !rejected_role.is_empty() { vote["context_rejected_sources"]=json!(&rejected_role); }
        votes.insert(k.into(),vote);
        if !reasons.is_empty() {
            let mut warning=json!({"field":k,"reasons":reasons,"accepted":output.get(k),
                "sources":accepted.map(|(_,sources)|sources),"candidates":&counts,"invalid_sources":invalid});
            if !normalized_variants.is_empty() { warning["normalized_variants"]=json!(&normalized_variants); }
            if !rejected_role.is_empty() { warning["context_rejected_sources"]=json!(&rejected_role); }
            on_warning(&warning);
            warnings.push(warning);
        }
    }
    for (method,error) in errors {
        let warning=json!({"method":method,"reasons":["method_failed"],"error":error});
        on_warning(&warning);
        warnings.push(warning);
    }
    // Two different parties cannot share the same INN in this invoice workflow.
    // No unsafe fallback to a guessed second identity.
    if output.get("supplier_inn").and_then(Value::as_str).zip(output.get("payer_inn").and_then(Value::as_str)).is_some_and(|(a,b)|a==b) {
        for k in ["supplier_inn","payer_inn"] {
            if !unresolved.contains(&k) { unresolved.push(k); }
        }
        let warning=json!({"field":"payer_inn","reasons":["same_party_inn"],"accepted":output.get("payer_inn")});
        on_warning(&warning);warnings.push(warning);
    }
    if full {
        // Clear only demonstrably copied account groups. Same bank/BIC alone
        // is not evidence that two organizations are the same customer.
        let copied_account=output.get("supplier_account").and_then(Value::as_str).zip(output.get("payer_account").and_then(Value::as_str)).is_some_and(|(a,b)|a==b);
        let copied_address=output.get("supplier_address").and_then(Value::as_str).zip(output.get("payer_address").and_then(Value::as_str)).is_some_and(|(a,b)|a==b);
        let mut clear=Vec::new();
        if copied_account {
            let supplier_confirmed=anchor.is_some_and(|a|a["supplier_account"].as_str().zip(output.get("supplier_account").and_then(Value::as_str)).is_some_and(|(x,y)|x==y));
            let payer_confirmed=anchor.is_some_and(|a|a["payer_account"].as_str().zip(output.get("payer_account").and_then(Value::as_str)).is_some_and(|(x,y)|x==y));
            if !payer_confirmed { clear.extend(["payer_account","payer_bik","payer_corr_account","payer_bank"]); }
            if !supplier_confirmed { clear.extend(["supplier_account","supplier_bik","supplier_corr_account","supplier_bank"]); }
            if supplier_confirmed==payer_confirmed {
                if !unresolved.contains(&"supplier_account") { unresolved.push("supplier_account"); }
                let warning=json!({"field":"supplier_account","reasons":["ambiguous_account_owner"],"accepted":output.get("supplier_account")});
                on_warning(&warning);warnings.push(warning);
            }
        }
        // An identical address may be legitimate. Clear it only if the account
        // is also copied and no native role evidence confirms that address.
        if copied_account && copied_address { clear.push("payer_address"); }
        for k in clear {
            if output.get(k).is_some_and(|v|!v.is_null()) && !anchor.is_some_and(|a|a[k].as_str().is_some()) {
                let old=output.insert(k.into(),Value::Null);
                if let Some(vote)=votes.get_mut(k) {vote["accepted"]=Value::Null;}
                let warning=json!({"field":k,"reasons":["copied_supplier_requisites"],"accepted":null,"rejected":old});
                on_warning(&warning);warnings.push(warning);
            }
        }
        for (prefix,bik_key,account_key,corr_key) in [("supplier","supplier_bik","supplier_account","supplier_corr_account"),("payer","payer_bik","payer_account","payer_corr_account")] {
            let bik=output.get(bik_key).and_then(Value::as_str).map(str::to_owned);
            if let Some(bik)=bik {
                for (k,corr) in [(account_key,false),(corr_key,true)] {
                    if output.get(k).and_then(Value::as_str).is_some_and(|a|!account_checksum(&bik,a,corr)) {
                        let old=output.insert(k.into(),Value::Null);
                        if let Some(vote)=votes.get_mut(k) {vote["accepted"]=Value::Null;}
                        if prefix=="supplier" && !unresolved.contains(&k) { unresolved.push(k); }
                        let warning=json!({"field":k,"reasons":["bank_checksum_failed"],"accepted":null,"rejected":old,"bik":bik});
                        on_warning(&warning);warnings.push(warning);
                    }
                }
            }
        }
        // "Без НДС" is neither a zero-rate VAT invoice nor mixed rates.
        // Remove a spurious mixed label, but do not silently repair a genuine
        // contradictory amount or explicit rate. Preserve the original votes.
        if output.get("vat_status").and_then(Value::as_str)==Some("exempt") {
            let rate=output.get("vat_rate").and_then(Value::as_str).map(str::to_owned);
            let vat=output.get("vat_amount_rub").and_then(Value::as_str).and_then(minor_units);
            let net=output.get("net_amount_rub").and_then(Value::as_str).and_then(minor_units);
            let gross=output.get("amount_rub").and_then(Value::as_str).and_then(minor_units);
            let exempt_evidence=results.iter().any(|(m,r)|m=="regex" && r["vat_status"].as_str()==Some("exempt") && r["vat_rate"].is_null());
            let verified_zero=vat==Some(0) && net.zip(gross).is_some_and(|(n,g)|n==g);
            let conflict=vat.is_some_and(|v|v!=0) || net.zip(gross).is_some_and(|(n,g)|n!=g) || rate.as_deref().is_some_and(|r|r!="mixed") || anchor.is_some_and(|a|a["vat_rate"].as_str().is_some()) || (rate.as_deref()==Some("mixed") && !exempt_evidence && !verified_zero);
            if conflict {
                if !unresolved.contains(&"vat_status") {unresolved.push("vat_status");}
                let warning=json!({"field":"vat_status","reasons":["inconsistent_vat_status"],"accepted":output.get("vat_status"),"vat_rate":rate,"vat_amount_rub":output.get("vat_amount_rub")});
                on_warning(&warning);warnings.push(warning);
            } else if rate.as_deref()==Some("mixed") {
                output.insert("vat_rate".into(),Value::Null);
                if let Some(vote)=votes.get_mut("vat_rate") {vote["accepted"]=Value::Null;}
                let warning=json!({"field":"vat_rate","reasons":["exempt_has_no_rate"],"accepted":null,"rejected":rate});
                on_warning(&warning);warnings.push(warning);
            }
        }
        if let (Some(n),Some(v),Some(g))=(output.get("net_amount_rub").and_then(Value::as_str).and_then(minor_units),output.get("vat_amount_rub").and_then(Value::as_str).and_then(minor_units),output.get("amount_rub").and_then(Value::as_str).and_then(minor_units)) {
            if n.checked_add(v)!=Some(g) {
                if !unresolved.contains(&"amount_rub") { unresolved.push("amount_rub"); }
                let warning=json!({"field":"amount_rub","reasons":["inconsistent_financial_totals"],"accepted":output.get("amount_rub")});
                on_warning(&warning);warnings.push(warning);
            }
        }
    }
    // Preserve the existing safety gate: missing/invalid required fields,
    // unresolved ties and non-invoices never become automatic invoice jobs.
    let ready=unresolved.is_empty() && REQUIRED.iter().all(|k|output.get(*k).is_some_and(|v|!v.is_null())) && output.get("document_type").and_then(Value::as_str)==Some("invoice");
    let classification=output.get("document_type").cloned().unwrap_or(json!("unknown"));
    if !ready { output.insert("document_type".into(),json!("unknown")); }
    let raw: Map<String,Value>=results.iter().cloned().collect();
    let decision=if !ready { "manual_review" } else if warnings.is_empty() { "consensus" } else { "accepted_with_warnings" };
    output.insert("_combo".into(),json!({"decision":decision,"classification":classification,"quorum":1,"regex_conflict_veto":false,"native_role_anchor":anchor.is_some(),"tie_breaker":"regex","unresolved":unresolved,"methods":raw,"errors":errors,"votes":votes,"warnings":warnings}));
    Value::Object(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn merge(results: &[(String,Value)], errors: &Map<String,Value>) -> Value { super::merge(results,errors, |_| {}) }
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
            ("vision".into(),json!({"document_type":"invoice","invoice_number":"НФ-299","invoice_date":"0112-20-26","amount_rub":"122 000.00","payer_inn":null,"supplier_inn":"300902659079","currency":"RUB"})),
            // Observed regex result on invoice NF-299.
            ("regex".into(),json!({"document_type":"invoice","invoice_number":"НФ-299","invoice_date":"2026-12-01","amount_rub":"122000.00","payer_inn":"3000013051"})),
        ];
        let r=merge(&methods,&Map::new());
        assert_eq!(r["document_type"],"invoice");
        assert_eq!(r["amount_rub"],"122000.00");
        assert_eq!(r["invoice_date"],"2026-12-01"); assert_eq!(r["payer_inn"],"3000013051");
        assert_eq!(r["_combo"]["decision"],"accepted_with_warnings");
        assert_eq!(r["_combo"]["unresolved"],json!([]));
        assert!(r["_combo"]["warnings"].as_array().unwrap().iter().any(|w| w["field"]=="payer_inn" && w["reasons"]==json!(["single_source"])));
    }
    #[test] fn majority_with_regex_conflict_warns() {
        let a=json!({"document_type":"invoice","amount_rub":"22000.00"});
        let r=merge(&[("text".into(),a.clone()),("ocr".into(),a.clone()),("vision".into(),a),("regex".into(),json!({"amount_rub":"122000.00"}))],&Map::new());
        assert_eq!(r["amount_rub"],"22000.00");
        assert!(r["_combo"]["warnings"].as_array().unwrap().iter().any(|w| w["field"]=="amount_rub" && w["reasons"]==json!(["conflicting_values"])));
    }
    #[test] fn quorum_and_conflict() {
        let a=json!({"document_type":"invoice","invoice_number":"НФ-299","invoice_date":"2026-12-01","supplier_inn":"300902659079","payer_inn":"3000013051","amount_rub":"122 000,00","currency":"RUB"});
        let mut b=a.clone(); b["amount_rub"]=json!("22000.00");
        let mut c=a.clone(); c["amount_rub"]=json!("122000.00");
        let mut methods=vec![("text".into(),b),("ocr".into(),a.clone()),("vision".into(),c)];
        assert_eq!(merge(&methods,&Map::new())["document_type"],"invoice");
        methods.push(("regex".into(),a));
        let r=merge(&methods,&Map::new()); assert_eq!(r["document_type"],"invoice");assert_eq!(r["amount_rub"],"122000.00");
    }
    #[test] fn single_source_and_callback() {
        let a=json!({"document_type":"invoice","invoice_number":"НФ-299","invoice_date":"2026-12-01","supplier_inn":"300902659079","payer_inn":"3000013051","amount_rub":"122000.00","currency":"RUB"});
        let mut notified=Vec::new();
        let r=super::merge(&[("regex".into(),a)],&Map::new(), |w| notified.push(w.clone()));
        assert_eq!(r["document_type"],"invoice");
        assert_eq!(r["_combo"]["decision"],"accepted_with_warnings");
        assert_eq!(notified.len(),7);
        assert_eq!(r["_combo"]["warnings"],json!(notified));
    }
    #[test] fn tie_uses_regex_or_abstains() {
        let a=json!({"document_type":"invoice","amount_rub":"22000.00"});
        let b=json!({"document_type":"invoice","amount_rub":"122000.00"});
        let r=merge(&[("text".into(),a.clone()),("ocr".into(),b.clone())],&Map::new());
        assert!(r["amount_rub"].is_null());
        let r=merge(&[("text".into(),a),("regex".into(),b)],&Map::new());
        assert_eq!(r["amount_rub"],"122000.00");
    }
    #[test] fn invalid_single_source_still_rejected() {
        let r=merge(&[("regex".into(),json!({"invoice_date":"0112-20-26","payer_inn":"1234567890","amount_rub":"0.00"}))],&Map::new());
        assert!(r["invoice_date"].is_null()); assert!(r["payer_inn"].is_null()); assert!(r["amount_rub"].is_null());
        assert_eq!(r["_combo"]["decision"],"manual_review");
    }

    #[test] fn full_schema_drives_fields_and_optional_nulls() {
        let schema=json!({"properties":{"document_type":{},"invoice_number":{},"invoice_date":{},"amount_rub":{},"currency":{},"supplier_inn":{},"payer_inn":{},"payer_name":{},"payer_kpp":{},"vat_amount_rub":{},"vat_rate":{},"supplier_name":{},"payer_account":{}},"required":["payer_kpp","payer_account"]});
        let fields=requested_fields(Some(&schema));
        let a=json!({"document_type":"invoice","invoice_number":"1","invoice_date":"2026-12-01","amount_rub":"122000.00","currency":"RUB","supplier_inn":"300902659079","payer_inn":"3000013051","payer_name":"ООО Покупатель","payer_kpp":"300001001","vat_amount_rub":"0.00","vat_rate":"0%","supplier_name":"ИП Поставщик","payer_account":null,"unexpected":"must not leak"});
        let r=merge_requested(&[("text".into(),a)],&Map::new(),&fields, |_| {});
        assert_eq!(r["payer_name"],"ООО Покупатель"); assert_eq!(r["payer_kpp"],"300001001");
        assert_eq!(r["vat_amount_rub"],"0.00"); assert_eq!(r["vat_rate"],"0%");
        assert!(r.get("payer_account").unwrap().is_null()); assert!(r.get("unexpected").is_none());
        assert_eq!(r["_combo"]["unresolved"],json!([])); assert_eq!(r["_combo"]["decision"],"accepted_with_warnings");
    }
    #[test] fn full_regex_roles_and_vat() {
        let r=extract_full("СЧЕТ № 1 от 01.12.2026\nПокупатель: ООО Покупатель, ИНН 3000013051, КПП 300001001\nПоставщик: ИП Поставщик, ИНН 300902659079, БИК 044525411, р/с 40802810410200000875\nИтого: 122000.00 руб.\nВ т.ч. НДС - 22000.00 руб.\nНДС 22%\nОснование: договор № 38/26 от 01.09.2026");
        assert_eq!(r["payer_name"],"ООО Покупатель");assert_eq!(r["payer_kpp"],"300001001");
        assert_eq!(r["supplier_name"],"ИП Поставщик");assert_eq!(r["supplier_bik"],"044525411");
        assert!(r["supplier_kpp"].is_null());assert!(r["payer_bik"].is_null());
        assert_eq!(r["vat_amount_rub"],"22000.00");assert_eq!(r["vat_rate"],"22%");
        assert_eq!(r["stated_contract_number"],"38/26");assert_eq!(r["stated_contract_date"],"2026-09-01");
    }
    #[test] fn basic_schema_does_not_add_unrequested_fields() {
        let fields=requested_fields(None);
        assert_eq!(fields.len(),18);assert!(!fields.iter().any(|k|k=="payer_name"));
    }


    #[test] fn organization_name_normalization() {
        assert_eq!(organization_name_key("АО \"ТД \"Электротехмонтаж\""),
                   organization_name_key("AO\"ТД\"Электротехмонтаж"));
        assert_eq!(organization_name_key("ООО «СЗ РЭС-НАХИМОВА»"),
                   organization_name_key("OOO  \"СЗ РЭC–Нахимова\""));
        assert_ne!(organization_name_key("ООО Альянс"),organization_name_key("АО Альянс"));
        assert_ne!(organization_name_key("АО Электротехмонтаж"),organization_name_key("ЭТМ"));
        assert_ne!(organization_name_key("АО Альфа"),organization_name_key("АО Alfa"));
        assert_ne!(organization_name_key("ООО РЭС-НАХИМОВА"),organization_name_key("ООО РЭС-ЗВЕЗДНАЯ"));
    }
    #[test] fn name_votes_use_original_text_spelling_and_warn() {
        let a=json!({"document_type":"invoice","supplier_name":"АО \"ТД \"Электротехмонтаж\"","payer_name":"ООО «СЗ РЭС-НАХИМОВА»"});
        let b=json!({"document_type":"invoice","supplier_name":"AO\"ТД\"Электротехмонтаж","payer_name":"OOO \"СЗ РЭC-Нахимова\""});
        let c=json!({"document_type":"invoice","supplier_name":"ЭТМ"});
        let fields=vec!["supplier_name".to_owned(),"payer_name".to_owned()];
        let mut warnings=Vec::new();
        let r=merge_requested(&[("text".into(),a.clone()),("ocr".into(),b.clone()),("vision".into(),c)],&Map::new(),&fields,|w|warnings.push(w.clone()));
        assert_eq!(r["supplier_name"],a["supplier_name"]);
        assert_eq!(r["payer_name"],a["payer_name"]);
        let name=a["supplier_name"].as_str().unwrap();
        assert_eq!(r["_combo"]["votes"]["supplier_name"]["candidates"][name],json!(["text","ocr"]));
        assert_eq!(r["_combo"]["methods"]["ocr"],b);
        assert!(warnings.iter().any(|w| w["field"]=="supplier_name" && w["reasons"].as_array().unwrap().iter().any(|v|v=="normalized_name_variants")));
    }
    #[test] fn genuinely_different_names_not_merged_by_shared_inn() {
        let fields=vec!["supplier_name".to_owned(),"supplier_inn".to_owned()];
        let r=merge_requested(&[("text".into(),json!({"document_type":"invoice","supplier_name":"ООО Альянс","supplier_inn":"7842224734"})),("ocr".into(),json!({"document_type":"invoice","supplier_name":"ООО Рубин","supplier_inn":"7842224734"}))],&Map::new(),&fields, |_| {});
        assert!(r["supplier_name"].is_null());
        assert_eq!(r["supplier_inn"],"7842224734");
    }


    #[test] fn replay_etm_unknown_classification_preserves_names() {
        let methods = vec![
            ("text".into(),json!({"amount_rub":null,"currency":"RUB","document_type":"unknown","invoice_date":"2026-12-03","invoice_number":"326/3332282520","payer_inn":"3000011270","payer_name":"ООО \"СЗ \"РЭС-НАХИМОВА\"","supplier_inn":"7842224734","supplier_name":"АО \"ТД \"Электротехмонтаж\""})),
            ("ocr".into(),json!({"amount_rub":null,"currency":"RUB","document_type":"unknown","invoice_date":"2026-12-03","invoice_number":"326/3332282520","payer_inn":"3000011270","payer_name":"ООО \"СЗ\"РЭС-НАХИМОВА\"","supplier_inn":"7842224734","supplier_name":"AO\"ТД\"Электротехмонтаж\""})),
            ("vision".into(),json!({"amount_rub":null,"currency":null,"document_type":"unknown","invoice_date":"2026-12-03","invoice_number":"326/3332282520","payer_inn":"3000011270","payer_name":"ООО \"СЗ \"РЭС-НАХИМОВА\"","supplier_inn":"784224734000","supplier_name":"ЭТМ"})),
            ("regex".into(),json!({"currency":"RUB","document_type":"invoice","invoice_date":"2026-12-03","invoice_number":"326/3332282520","payer_inn":"3000011270","payer_name":"ООО \"СЗ \"РЭС-НАХИМОВА\"","supplier_inn":"7842224734"}))
        ];
        let fields = vec!["document_type", "invoice_number", "invoice_date", "amount_rub",
            "currency", "supplier_inn", "payer_inn", "supplier_name", "payer_name"]
            .into_iter().map(str::to_owned).collect::<Vec<_>>();
        let r = merge_requested(&methods,&Map::new(),&fields, |_| {});
        assert_eq!(r["supplier_name"], methods[0].1["supplier_name"]);
        let name = methods[0].1["supplier_name"].as_str().unwrap();
        assert_eq!(r["_combo"]["votes"]["supplier_name"]["candidates"][name], json!(["text","ocr"]));
        assert_eq!(r["_combo"]["votes"]["supplier_inn"]["candidates"]["7842224734"], json!(["text","ocr","regex"]));
        assert!(r["amount_rub"].is_null());
        assert_eq!(r["_combo"]["unresolved"],json!(["amount_rub"]));
        assert_eq!(r["_combo"]["decision"],"manual_review");
        assert!(r["_combo"]["warnings"].as_array().unwrap().iter().any(|w|
            w["reasons"] == json!(["classification_unknown_used"])));
    }
    #[test] fn escaped_organization_quotes_normalize_without_touching_other_slashes() {
        let expected = r#"АО "ТД "Электротехмонтаж""#;
        let actual = r#"AO\"ТД\"Электротехмонтаж""#;
        assert_eq!(organization_name_key(expected), organization_name_key(actual));
        assert_eq!(organization_name_key(expected), organization_name_key(r#"AO\\"ТД\\"Электротехмонтаж""#));
        assert_ne!(organization_name_key(r"ООО А\Б"), organization_name_key("ООО АБ"));
        assert_ne!(organization_name_key(actual), organization_name_key("ЭТМ"));
    }
    #[test] fn replay_mixed_pdf_escaped_supplier_name() {
        let text_name = r#"АО "ТД "Электротехмонтаж""#;
        let ocr_name = r#"AO\"ТД\"Электротехмонтаж""#;
        let methods = vec![
            ("text".into(), json!({"document_type":"unknown","supplier_name":text_name,"supplier_inn":"7842224734"})),
            ("ocr".into(), json!({"document_type":"unknown","supplier_name":ocr_name,"supplier_inn":"7842224734"})),
            ("vision".into(), json!({"document_type":"unknown","supplier_name":"ЭТМ","supplier_inn":"191144000000"})),
            ("regex".into(), json!({"document_type":"invoice","supplier_inn":"7842224734"}))
        ];
        let fields = vec!["document_type".to_owned(), "supplier_name".to_owned(), "supplier_inn".to_owned()];
        let mut warnings = Vec::new();
        let r = merge_requested(&methods, &Map::new(), &fields, |w| warnings.push(w.clone()));
        assert_eq!(r["supplier_name"], text_name);
        assert_eq!(r["_combo"]["votes"]["supplier_name"]["candidates"][text_name], json!(["text","ocr"]));
        assert_eq!(r["_combo"]["methods"]["ocr"]["supplier_name"], ocr_name);
        assert!(warnings.iter().any(|w| w["field"] == "supplier_name" &&
            w["reasons"].as_array().unwrap().iter().any(|v| v == "normalized_name_variants")));
    }
    #[test] fn unknown_fields_without_invoice_header_remain_excluded() {
        let fields = vec!["supplier_name".to_owned()];
        let r = merge_requested(&[("text".into(),json!({"document_type":"unknown","supplier_name":"ООО Рубин"}))],
            &Map::new(), &fields, |_| {});
        assert!(r["supplier_name"].is_null());
    }
    #[test] fn explicit_unsupported_disables_unknown_admission() {
        let fields = vec!["supplier_name".to_owned()];
        let r = merge_requested(&[("text".into(),json!({"document_type":"unknown","supplier_name":"ООО Рубин"})),
            ("vision".into(),json!({"document_type":"unsupported","supplier_name":"ООО Рубин"})),
            ("regex".into(),json!({"document_type":"invoice"}))], &Map::new(), &fields, |_| {});
        assert!(r["supplier_name"].is_null());
    }
    #[test] fn v060_replay_nf299_parties_and_qr_caption() {
        let native = r#"ИНН 300902659079  Р/Счет 40802810410200000875
ИП Шишкин Кирилл Петрович
Поставщик (получатель платежа)
Филиал "Центральный" Банка ВТБ  БИК 044525411
(ПАО)
Банк  Корр.счет 30101810145250000411
Назначение платежа
СЧЕТ № НФ-299 от 01.12.2026
Покупатель: ООО «СЗ «РЭС-ЗВЕЗДНАЯ», ИНН 3000013051, КПП 300001001
Итого: без НДС 122 000.00
Итого к оплате: Сто двадцать две тысячи рублей 00 копеек
В том числе НДС: без НДС"#;
        let regex=extract_full(native);
        assert_eq!(regex["supplier_inn"],"300902659079");
        assert_eq!(regex["supplier_name"],"ИП Шишкин Кирилл Петрович");
        assert_eq!(regex["supplier_account"],"40802810410200000875");
        assert_eq!(regex["payer_inn"],"3000013051");
        assert_eq!(regex["net_amount_rub"],"122000.00");
        assert_eq!(regex["vat_amount_rub"],"0.00");
        let wrong=json!({"document_type":"unknown","supplier_inn":"300902659079","supplier_name":"ИП Шишкин Кирилл Петрович","payer_inn":"300902659079","payer_name":"ИП Шишкин Кирилл Петрович","payer_account":"40802810410200000875","payer_bik":"044525411","payment_description":"оплата в приложении банка"});
        let methods=vec![("text".into(),wrong.clone()),("vision".into(),wrong),("ocr".into(),json!({"document_type":"unknown","supplier_inn":"300902659079","supplier_name":"Шишкин Кирилл Петрович","payer_name":"Шишкин Кирилл Петрович","payer_account":"40802810410200000875"})),("regex".into(),regex)];
        let mut fields=requested_fields(None);fields.extend(["supplier_name","payer_name","payer_account","payer_bik","net_amount_rub","vat_amount_rub","vat_status"].map(str::to_owned));
        let r=merge_requested_context(&methods,&Map::new(),&fields,true, |_| {});
        assert_eq!(r["payer_inn"],"3000013051");
        assert_eq!(r["payer_name"],"ООО «СЗ «РЭС-ЗВЕЗДНАЯ»");
        assert_eq!(r["supplier_name"],"ИП Шишкин Кирилл Петрович");
        assert!(r["payer_account"].is_null());assert!(r["payer_bik"].is_null());
        assert!(r["payment_description"].is_null());
        assert_eq!(r["_combo"]["decision"],"accepted_with_warnings");
    }
    #[test] fn v060_etm_mixed_pdf_totals_and_names() {
        let native=r#"--- PAGE 1 ---
Образец заполнения платежного поручения
ИНН 7842224734 КПП 784201001
Получатель
АО "ТД "Электротехмонтаж" Сч. № 40702810432000006277
Банк Получателя Сч. № 30101810600000000786
в Филиал "Санкт-Петербургский" АО "Альфа-Банк" БИК 044030786
Назначение платежа для покупателя
Покупатель:
СЧЕТ N 326/3332282520 от 03.12.2026
ООО "СЗ "РЭС-НАХИМОВА" (ИНН: 3000011270)
Сумма руб. Сумма НДС Всего с НДС
Итого : 77455.00 0 17040.10 94495.10
ИТОГО К ОПЛАТЕ: Девяносто четыре тысячи четыреста девяносто пять рублей 10 копеек
--- PAGE 2 ---
[No usable native text on this page; see OCR/vision]"#;
        let regex=extract_full(native);
        assert_eq!(regex["amount_rub"],"94495.10");
        assert_eq!(regex["net_amount_rub"],"77455.00");
        assert_eq!(regex["vat_amount_rub"],"17040.10");
        assert_eq!(regex["payer_inn"],"3000011270");
        assert_eq!(regex["supplier_name"],r#"АО "ТД "Электротехмонтаж""#);
        let text=json!({"document_type":"unknown","supplier_inn":"7842224734","supplier_name":r#"АО "ТД "Электротехмонтаж""#});
        let ocr=json!({"document_type":"unknown","supplier_inn":"7842224734","supplier_name":r#"AO\"ТД\"Электротехмонтаж""#});
        let vision=json!({"document_type":"unknown","supplier_name":"ЭТМ","payer_account":"40702810432000006277","payer_bik":"301018106"});
        let methods=vec![("text".into(),text),("ocr".into(),ocr),("vision".into(),vision),("regex".into(),regex)];
        let mut fields=requested_fields(None);fields.extend(["supplier_name","payer_name","payer_account","payer_bik","net_amount_rub","vat_amount_rub"].map(str::to_owned));
        let r=merge_requested_context(&methods,&Map::new(),&fields,true, |_| {});
        assert_eq!(r["supplier_name"],r#"АО "ТД "Электротехмонтаж""#);
        assert_eq!(r["amount_rub"],"94495.10");
        assert!(r["payer_account"].is_null());assert!(r["payer_bik"].is_null());
        assert_eq!(r["_combo"]["decision"],"accepted_with_warnings");
    }
    #[test] fn v060_no_native_anchor_same_inn_not_ready() {
        let a=json!({"document_type":"invoice","invoice_number":"1","invoice_date":"2026-12-01","amount_rub":"122000.00","currency":"RUB","supplier_inn":"300902659079","payer_inn":"300902659079"});
        let r=merge(&[("text".into(),a)],&Map::new());
        assert_eq!(r["_combo"]["decision"],"manual_review");
        assert_eq!(r["document_type"],"unknown");
    }
    #[test] fn v060_ip_prefix_requires_valid_shared_inn() {
        let fields=vec!["supplier_name".to_owned(),"supplier_inn".to_owned()];
        let a=json!({"document_type":"invoice","supplier_inn":"300902659079","supplier_name":"ИП Шишкин Кирилл Петрович"});
        let b=json!({"document_type":"invoice","supplier_inn":"300902659079","supplier_name":"Шишкин Кирилл Петрович"});
        let r=merge_requested(&[("text".into(),a),("ocr".into(),b)],&Map::new(),&fields, |_| {});
        assert_eq!(r["supplier_name"],"ИП Шишкин Кирилл Петрович");
    }
    #[test] fn v060_does_not_infer_arbitrary_three_amounts() {
        assert!(extract_full("СЧЕТ № 1 от 01.12.2026\nИтого: 10.00 2.00 12.00")["amount_rub"].is_null());
        assert!(extract_full("СЧЕТ № 1 от 01.12.2026\nСумма НДС Всего с НДС\nИтого: 10.00 2.00 13.00")["amount_rub"].is_null());
    }
    #[test] fn v060_bank_checksum_examples() {
        assert!(account_checksum("044030786","40702810432000006277",false));
        assert!(account_checksum("044030786","30101810600000000786",true));
        assert!(account_checksum("044525411","40802810410200000875",false));
        assert!(account_checksum("044525411","30101810145250000411",true));
        assert!(!account_checksum("044525411","40802810410200000876",false));
    }

    // Uses the user's local invoice files; no Ollama or RabbitMQ is needed.
    #[tokio::test]
    #[ignore = "requires original PDF fixtures in tests/fixtures/pdf_live/"]
    async fn v060_etm_actual_pdf() {
        let mut results=Vec::new();
        for (file,missing) in [("tests/fixtures/pdf_live/file-128616-page1.pdf",vec![]),("tests/fixtures/pdf_live/file-128616.pdf",vec![2])] {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(file);
            let data = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let prepared=ollama_service::pdf_input::prepare_mode(data,"combo-text").await.unwrap();
            assert_eq!(prepared.native_missing_pages,missing);
            let r=super::extract_full(prepared.text.as_deref().unwrap());
            println!("{file}: {r}");
            for (key,expected) in [("document_type","invoice"),("invoice_number","326/3332282520"),("invoice_date","2026-12-03"),("supplier_inn","7842224734"),("payer_inn","3000011270"),("amount_rub","94495.10"),("vat_amount_rub","17040.10")] {
                assert_eq!(r[key],expected,"{file}: {key}");
            }
            results.push(r);
        }
        assert_eq!(results[0],results[1]);
    }


    #[test] fn v061_address_format_only() {
        assert_eq!(address_key("191144, г. Санкт-Петербург, д. 44, литер Б, Помещ. 6-Н"),
                   address_key("191144,, г Санкт-Петербург, д 44, литер Б, помещ 6-н"));
        assert_ne!(address_key("414000, д. 44"),address_key("41400, д. 44"));
        assert_ne!(address_key("д. 44, литера Б"),address_key("д. 44, литера А"));
        assert_ne!(address_key("д. 44"),address_key("д. 4"));
    }

    #[test] fn v061_address_votes_preserve_digits() {
        let fields=vec!["supplier_address".to_owned(),"payer_address".to_owned()];
        let a=json!({"document_type":"invoice","supplier_address":"191144, д. 44, Помещ. 6-Н","payer_address":"414000, д. 121"});
        let b=json!({"document_type":"invoice","supplier_address":"191144,, д 44, помещ 6-н","payer_address":"41400, д. 121"});
        let r=merge_requested(&[("text".into(),a),("ocr".into(),b)],&Map::new(),&fields, |_| {});
        assert_eq!(r["supplier_address"],"191144, д. 44, Помещ. 6-Н");
        assert!(r["payer_address"].is_null());
        assert!(r["_combo"]["warnings"].as_array().unwrap().iter().any(|w|w["field"]=="supplier_address" && w["reasons"].as_array().unwrap().contains(&json!("normalized_address_variants"))));
    }

    #[test] fn v061_nf299_addresses_and_description() {
        let native=r#"--- PAGE 1 ---
ИНН 300902659079  Р/Счет 40802810410200000875
ИП Шишкин Кирилл Петрович
Поставщик (получатель платежа)
Филиал "Центральный" Банка ВТБ  БИК 044525411
(ПАО)
Банк  Корр.счет 30101810145250000411
Назначение платежа                          оплата в приложении банка
Адрес: Астраханская область, Астрахань, Безжонова, д. 76, кв. 151
СЧЕТ № НФ-299 от 01.12.2026
Покупатель: ООО «СЗ «РЭС-ЗВЕЗДНАЯ», ИНН 3000013051, КПП 300001001
Адрес: 414000, Астраханская область, ул. Набережная 1 Мая, Строение 121, помещ. 5
Телефон: 8 (8512) 484-484
Основание: договор № 38/26 от 01.09.2026
№ Наименование  Кол-во  Цена  НДС  %  Сумма
1 Размещение рекламы в декабре  1 шт  32000.00 0.00 без НДС 32000.00
2 Размещение рекламы в декабре  3 шт  30000.00 0.00 без НДС 90000.00
Итого: без НДС 122 000.00
Итого к оплате: Сто двадцать две тысячи рублей 00 копеек
В том числе НДС: без НДС"#;
        let r=extract_full(native);
        assert_eq!(r["payer_inn"],"3000013051");
        assert_eq!(r["supplier_inn"],"300902659079");
        assert_eq!(r["supplier_address"],"Астраханская область, Астрахань, Безжонова, д. 76, кв. 151");
        assert_eq!(r["payer_address"],"414000, Астраханская область, ул. Набережная 1 Мая, Строение 121, помещ. 5");
        assert_eq!(r["payment_description"],"Размещение рекламы в декабре");
        assert!(r["payment_purpose"].is_null());
        assert!(r["cost_article"].is_null());
        assert_eq!(r["vat_status"],"exempt");
    }

    #[test] fn v061_etm_additional_context() {
        let native=r#"--- PAGE 1 ---
Адрес: 191144, Санкт-Петербург, д. 44, литера Б, Помещ. 6-Н,
Офис: 414004, Астрахань
Образец заполнения платежного поручения
ИНН 7842224734 КПП 784201001
Получатель
АО "ТД "Электротехмонтаж" Сч. № 40702810432000006277
Банк Получателя Сч. № 30101810600000000786
в Филиал "Санкт-Петербургский" АО "Альфа-Банк" БИК 044030786
Назначение платежа для ООО РЭС-НАХИМОВА
Оплата за товар(услуги) по сч. N 326/3332282520 от 03.12.2026 В т.ч. НДС - 17040.1 руб КОД 970182963
Покупатель:
СЧЕТ N 326/3332282520 от 03.12.2026
ООО "СЗ "РЭС-НАХИМОВА" (ИНН: 3000011270)
Адрес: 414000,Астраханская область,,Астрахань,,Набережная 1 мая,,стр. 121,пом. 5 Тел.: 8(8512)484484
Лист:1
N Код Артикул/ У Ед. Количе- Цена Сумма НДС Всего с НДС
п/п товара ЭТМ Наименование товара ( услуги ) произв-ль * изм. ство руб.
1 2 3 4 5 6 7 8 9 10 11 12 13 14
1 ETM9040563 Прожектор СДО 06-20 светодиодный черны LPDO601-20 S шт 150. 237.08 0 35562.00 0 22% 7823.64 43385.64
                   й IP65 6500 K                          -65-K02
2 ETM319351 Строительно-монтажная клемма СМК 222-4 UKZ-001-41 S шт 300. 21.67 0 6501.00 0 22% 1430.22 7931.22
                   13                                     3
3 ETM6165627 Провод силовой ПУГВВ 2х1.5 ТРТС Ореол Rм 800. 44.24 0 35392.00 0 22% 7786.24 43178.24
Итого : 77455.00 0 17040.10 94495.10
ИТОГО К ОПЛАТЕ: Девяносто четыре тысячи четыреста девяносто пять рублей 10 копеек"#;
        let one=extract_full(native);
        let two=extract_full(&format!("{native}\n--- PAGE 2 ---\n[No usable native text on this page; see OCR/vision]"));
        assert_eq!(one,two);
        assert_eq!(two["amount_rub"],"94495.10");
        assert_eq!(two["supplier_address"],"191144, Санкт-Петербург, д. 44, литера Б, Помещ. 6-Н");
        assert!(two["payer_address"].as_str().unwrap().starts_with("414000"));
        assert!(two["supplier_bank"].as_str().unwrap().contains("Альфа-Банк"));
        assert!(two["payment_purpose"].as_str().unwrap().contains("КОД 970182963"));
        let d=two["payment_description"].as_str().unwrap();
        assert!(d.contains("черный IP65 6500 K"));
        assert!(d.contains("СМК 222-413"));
        assert!(d.contains("Провод силовой"));
        assert!(two["cost_article"].is_null());
        let compact=native.lines().map(|line|line.split_whitespace().collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join("\n");
        let compact=extract_full(&compact);
        assert_eq!(compact["payment_description"],two["payment_description"]);
        assert_eq!(compact["vat_rate"],"22%");
    }

    #[test] fn v061_full_exempt_and_product_code() {
        let fields:Vec<_>=REQUIRED.iter().chain(OPTIONAL.iter()).copied()
            .chain(["supplier_name","payer_name","supplier_address","payer_address","vat_rate","vat_status","net_amount_rub","vat_amount_rub"])
            .map(str::to_owned).collect();
        let regex=json!({"document_type":"invoice","invoice_number":"НФ-299","invoice_date":"2026-12-01","amount_rub":"122000.00","currency":"RUB","supplier_inn":"300902659079","payer_inn":"3000013051","vat_status":"exempt","vat_amount_rub":"0.00","net_amount_rub":"122000.00"});
        let a=json!({"document_type":"invoice","supplier_inn":"300902659079","payer_inn":"3000013051","vat_rate":"mixed","vat_status":"exempt","cost_article":"ETM9040563"});
        let r=merge_requested_context(&[("regex".into(),regex.clone()),("text".into(),a.clone()),("ocr".into(),a.clone())],&Map::new(),&fields,true, |_| {});
        assert!(r["vat_rate"].is_null());assert!(r["cost_article"].is_null());
        assert_eq!(r["_combo"]["decision"],"accepted_with_warnings");
        let mut bad=a;bad["vat_rate"]=json!("22%");
        let r=merge_requested_context(&[("regex".into(),regex),("text".into(),bad)],&Map::new(),&fields,true, |_| {});
        assert_eq!(r["_combo"]["decision"],"manual_review");
        assert!(r["_combo"]["unresolved"].as_array().unwrap().contains(&json!("vat_status")));
    }

    #[test] fn v061_basic_contract_unchanged() {
        let fields=requested_fields(None);assert_eq!(fields.len(),18);
        let a=json!({"document_type":"invoice","invoice_number":"1","invoice_date":"2026-12-01","amount_rub":"122000.00","currency":"RUB","supplier_inn":"300902659079","payer_inn":"3000013051","cost_article":"legacy","vat_rate":"mixed","payer_address":"not requested"});
        let r=merge_requested_context(&[("text".into(),a)],&Map::new(),&fields,true, |_| {});
        assert_eq!(r["cost_article"],"legacy");
        assert!(r.get("vat_rate").is_none());assert!(r.get("payer_address").is_none());
        assert_eq!(r["_combo"]["decision"],"accepted_with_warnings");
    }

    // Separate actual-PDF test, not a network or GPU test. The old v060 test
    // remains unchanged and is useful even if a new optional field abstains.
    #[tokio::test]
    #[ignore = "requires original PDF fixtures in tests/fixtures/pdf_live/"]
    async fn v061_actual_pdf() {
        let mut out=Vec::new();
        for (file,missing) in [("tests/fixtures/pdf_live/file-128616-page1.pdf",vec![]),("tests/fixtures/pdf_live/file-128616.pdf",vec![2]),("tests/fixtures/pdf_live/file-129640.pdf",vec![])] {
            let path=std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(file);
            let bytes=std::fs::read(&path).unwrap_or_else(|e|panic!("{}: {e}",path.display()));
            let prepared=ollama_service::pdf_input::prepare_mode(bytes,"combo-text").await.unwrap();
            assert_eq!(prepared.native_missing_pages,missing);
            let r=extract_full(prepared.text.as_deref().unwrap());
            println!("{file}: {r}");
            let (total,supplier,payer)=if file.contains("129640") {("122000.00","300902659079","3000013051")} else {("94495.10","7842224734","3000011270")};
            assert_eq!(r["amount_rub"],total);assert_eq!(r["supplier_inn"],supplier);assert_eq!(r["payer_inn"],payer);
            assert!(r["cost_article"].is_null());
            // Supplemental fields: the live pdf-extract layout may differ
            // from a PDF viewer. Log abstentions explicitly rather than hide them.
            for k in ["supplier_address","payer_address","supplier_bank","payment_description"] {
                if r[k].is_null() {println!("OPTIONAL ABSTENTION {file}: {k}");}
            }
            out.push(r);
        }
        assert_eq!(out[0],out[1]);
    }

    #[test] fn v062_etm_vat_overrides_false_exempt() {
        let text="СЧЕТ № 1 от 03.12.2026\nПокупатель: ООО, ИНН 3000011270\nПоставщик: АО, ИНН 7842224734\nСумма НДС Всего с НДС\n1 Прожектор 35562.00 0 22% 7823.64 43385.64\n2 Клемма 6501.00 0 22% 1430.22 7931.22\n3 Провод 35392.00 0 22% 7786.24 43178.24\nИтого: 77455.00 0 17040.10 94495.10\nруб.\n--- PAGE 2 ---\n[No usable native text on this page; see OCR/vision]";
        let r=extract_full(text);
        assert_eq!(r["vat_rate"],"22%");assert_eq!(r["vat_status"],"taxable");
        let wrong=json!({"document_type":"invoice","vat_status":"exempt","vat_rate":"17%"});
        let fields:Vec<_>=requested_fields(None).into_iter().chain(["vat_status","vat_rate","vat_amount_rub","net_amount_rub"].map(str::to_owned)).collect();
        let result=merge_requested_context(&[("regex".into(),r),("text".into(),wrong.clone()),("ocr".into(),wrong)],&Map::new(),&fields,true, |_| {});
        assert_eq!(result["vat_rate"],"22%");assert_eq!(result["vat_status"],"taxable");
        assert_eq!(result["document_type"],"invoice");assert_eq!(result["_combo"]["decision"],"accepted_with_warnings");
    }
    #[test] fn v062_mixed_and_unverified_rates() {
        let text="СЧЕТ № 1 от 03.12.2026\nСумма НДС Всего с НДС\n1 Товар 100.00 22% 22.00 122.00\n2 Товар 100.00 10% 10.00 110.00\nИтого: 200.00 32.00 232.00";
        assert_eq!(extract_full(text)["vat_rate"],"mixed");
        assert!(extract_full(&text.replace("10%","17%"))["vat_rate"].is_null());
        assert!(extract_full("СЧЕТ № 1 от 03.12.2026\nСумма НДС Всего с НДС\nИтого: 100.00 22.00 122.00")["vat_rate"].is_null());
    }
    #[test] fn v062_classification_separate_legacy_safety() {
        let r=merge(&[("text".into(),json!({"document_type":"invoice"}))],&Map::new());
        assert_eq!(r["_combo"]["classification"],"invoice");
        assert_eq!(r["_combo"]["decision"],"manual_review");
        assert_eq!(r["document_type"],"unknown");
    }
    #[tokio::test]
    #[ignore = "requires original PDF fixtures in tests/fixtures/pdf_live/"]
    async fn v062_actual_pdf_vat() {
        for (file,rate,status) in [("file-128616-page1.pdf",json!("22%"),"taxable"),("file-128616.pdf",json!("22%"),"taxable"),("file-129640.pdf",Value::Null,"exempt")] {
            let path=std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pdf_live").join(file);
            let prepared=ollama_service::pdf_input::prepare_mode(std::fs::read(path).unwrap(),"combo-text").await.unwrap();
            let r=extract_full(prepared.text.as_deref().unwrap());
            println!("{file}: {r}");
            assert_eq!(r["vat_rate"],rate);assert_eq!(r["vat_status"],status);
        }
    }

    #[test] fn payee_header_separate_cells() {
        let text="ИНН 300902659079\nР/Счет\n40802810410200000875\n\nИП Поставщик\n\nПоставщик (получатель платежа)\nБанк\nБИК\n044525411\nКорр.счет\n30101810145250000411\nНазначение платежа\nСЧЕТ № 1 от 01.12.2026\nПокупатель: ООО, ИНН 3000013051\nИтого: 100.00 руб.";
        let regex=extract_full(text);
        assert_eq!(regex["supplier_inn"],"300902659079");
        assert_eq!(regex["supplier_account"],"40802810410200000875");
        assert_eq!(regex["supplier_bik"],"044525411");
        assert_eq!(regex["supplier_corr_account"],"30101810145250000411");
        let fields=requested_fields(None);
        let r=merge_requested_context(&[("regex".into(),regex)],&Map::new(),&fields,true, |_| {});
        assert!(r.get("supplier_name").is_none());
        assert_eq!(r["supplier_account"],"40802810410200000875");
        assert!(r["supplier_kpp"].is_null());
        assert_eq!(r["_combo"]["decision"],"accepted_with_warnings");
    }

    #[test] fn compact_table_rate_and_names() {
        let t = "СЧЕТ № 1 от 01.12.2026\nN Код Артикул/ У Ед. Цена Сумма НДС Всего с НДС\nп/п товара Наименование товара произв-ль изм.\n1 2 3 4 5 6 7 8 9 10\n1 CODE01 Прожектор черны A-12 S шт 1. 100.00 0 100.00 0 22% 22.00 122.00\nй светодиодный -K02\n2 CODE02 Клемма 222-4 B-13 S шт 1. 200.00 0 200.00 0 22% 44.00 244.00\n13 3\n3 CODE03 Провод силовой B-14 Rм 1. 300.00 0 300.00 0 22% 66.00 366.00\nИтого: 600.00 0 132.00 732.00";
        let r=extract_full(t);
        assert_eq!(r["vat_rate"],"22%"); assert_eq!(r["vat_status"],"taxable");
        let names=r["payment_description"].as_str().unwrap();
        for name in ["Прожектор черный светодиодный","Клемма 222-413","Провод силовой"] {assert!(names.contains(name),"{names}");}
        let bad=extract_full(&t.replace("66.00 366.00","60.00 366.00"));
        assert!(bad["vat_rate"].is_null());
        let unrelated=extract_full("СЧЕТ № 1 от 01.12.2026\nСкидка 22%\nИтого: 100.00 руб.");
        assert!(unrelated["vat_rate"].is_null());
    }


}
