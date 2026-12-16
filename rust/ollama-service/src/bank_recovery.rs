//! BASIC SBIS invoice bank recovery. Source evidence, not independent votes.
use regex::Regex;
use serde_json::{json, Value};
use std::collections::BTreeSet;

const BANK_KEYS: &[&str] = &["supplier_account", "supplier_bik", "supplier_corr_account", "supplier_bank"];
const PROMPT: &str = "\nДля счета на оплату обязательно верни ключи supplier_account, supplier_bik, supplier_corr_account, supplier_bank (null только если реквизит отсутствует или неразборчив). Прочитай шапку платежного поручения и блок продавца/получателя с его ИНН. Сч. № возле Получатель — расчетный счет; Сч. № возле Банк получателя — счет банка. Не бери счет плательщика, КБК, лицевой счет или счет банка вместо счета получателя. Для казначейства расчетный счет получателя начинается 03, ЕКС 40102 не является корреспондентским счетом 301. Копируй цифры без изменений.";

fn re(s: &str) -> Regex { Regex::new(s).expect("static bank regex") }
fn exact_digits(s: &str, n: usize) -> bool { s.len() == n && s.bytes().all(|b| b.is_ascii_digit()) }
fn checksum(bik: &str, account: &str, corr: bool) -> bool {
    if !exact_digits(bik,9) || !exact_digits(account,20) { return false; }
    let prefix = if corr { format!("0{}", &bik[4..6]) } else { bik[6..].to_owned() };
    prefix.bytes().chain(account.bytes()).enumerate()
        .map(|(i,b)| u32::from(b-b'0') * [7,1,3][i%3]).sum::<u32>() % 10 == 0
}

/// Restrict this policy to the actual 18-key SBIS schema (not contract or FULL tests).
pub fn basic_invoice(schema: &Value) -> bool {
    schema["properties"].as_object().is_some_and(|p|
        ["document_type", "supplier_inn", "payer_inn", "supplier_account", "supplier_bik", "supplier_corr_account", "supplier_bank"].iter().all(|k| p.contains_key(*k))
        && !p.contains_key("payer_name") && !p.contains_key("supplier_name"))
}

/// Enforce presence, not non-nullability; also upgrades already queued requests.
pub fn strengthen(schema: &mut Value, system: &mut String) {
    if !basic_invoice(schema) { return; }
    if !schema["required"].is_array() { schema["required"] = json!([]); }
    let required = schema["required"].as_array_mut().expect("required array");
    for key in BANK_KEYS {
        if !required.iter().any(|v| v.as_str() == Some(*key)) { required.push(json!(key)); }
    }
    system.push_str(PROMPT);
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Bank {
    account: String,
    bik: String,
    corr: Option<String>,
    eks: Option<String>,
}

fn unique<T: Ord>(mut items: BTreeSet<T>) -> Option<T> {
    if items.len() == 1 { items.pop_first() } else { None }
}

// Read one bounded header, never the complete document or the buyer's block.
// A payment template can put the BIK and bank account BEFORE the supplier INN.
// OCR/pdf-extract can put cell values on independent lines; the candidate
// must still be a unique, checked bank tuple in a recipient-labelled region.
fn candidates(text: &str, supplier: &str, payer: Option<&str>, is_ocr: bool) -> BTreeSet<Bank> {
    let mut out = BTreeSet::new();
    if !(exact_digits(supplier,10) || exact_digits(supplier,12)) { return out; }
    let text = text.replace('\u{a0}', " ").replace('\u{202f}', " ");
    let pages = re(r"(?m)^--- PAGE [0-9]+ ---[ \t]*$|\x0c");
    // Only OCR text gets the observed label aliases; never rewrite digits.
    let buyer = re(if is_ocr {
        r"(?im)^[ 	]*(?:покупатель|платель[щш]ик|заказчик|грузополучатель)\b"
    } else {
        r"(?im)^[ 	]*(?:покупатель|плательщик|заказчик|грузополучатель)\b"
    });
    let payee = re(r"(?im)^[ \t]*(?:банк[ \t]+получателя|получатель|поставщик|продавец)\b|образец\s+заполнения\s+плат[её]жного\s+поручения");
    let account_label = re(if is_ocr {
        // RapidOCR can emit Latin P/c/e in otherwise Cyrillic labels.
        r"(?i)(?:\bсч\.?\s*№|\b[рp]асч\.?\s*[сc]ч[еёe]т|\bрасч[её]тный\s+сч[её]т|\bр\s*/\s*с(?:ч[её]т)?|\bсч[её]т\s+получателя)"
    } else {
        r"(?i)(?:\bсч\.?\s*№|\bрасч\.?\s*сч[её]т|\bрасч[её]тный\s+сч[её]т|\bр\s*/\s*с(?:ч[её]т)?|\bсч[её]т\s+получателя)"
    });
    let bik_label = re(if is_ocr {
        // Observed BMK alias, including mixed Cyrillic/Latin glyphs.
        // Still require a literal nine-digit BIK and the existing checksum.
        r"(?i)\b(?:БИК|[BВ][MМ][KК])\s*[:=№]?\s*([0-9]{9})\b"
    } else {
        r"(?i)\bБИК\s*[:=№]?\s*([0-9]{9})\b"
    });
    let all_digits = re(r"\b[0-9]+\b");
    let account_digits = re(r"\b[0-9]{20}\b");
    let treasury = re(r"(?i)казначейств|\bУФК\b");
    for page in pages.split(&text) {
        // Bound by characters rather than byte offsets (Cyrillic is UTF-8).
        let prefix: String = page.chars().take(5000).collect();
        let end = buyer.find(&prefix).map_or(prefix.len(), |m| m.start());
        let header = &prefix[..end];
        if !all_digits.find_iter(header).any(|m| m.as_str()==supplier) ||
            payer.filter(|p| *p!=supplier).is_some_and(|p| all_digits.find_iter(header).any(|m| m.as_str()==p)) ||
            !payee.is_match(header) || !account_label.is_match(header) { continue; }
        let biks: BTreeSet<_> = bik_label.captures_iter(header).map(|c|c[1].to_owned()).collect();
        let Some(bik) = unique(biks) else { continue; };
        let accounts: BTreeSet<_> = account_digits.find_iter(header).map(|m|m.as_str().to_owned()).collect();
        // Treasury: the 032 account belongs to the payee; 40102 is the EKS,
        // not a commercial correspondent account. Do not apply a commercial
        // settlement-account checksum to the 032 number. Require explicit
        // treasury wording, a unique 032/40102 pair and the bank-side checksum.
        if treasury.is_match(header) {
            let a = unique(accounts.iter().filter(|a|a.starts_with("032")).cloned().collect());
            let e = unique(accounts.iter().filter(|a|a.starts_with("40102") && checksum(&bik,a,true)).cloned().collect());
            if let (Some(account),Some(eks)) = (a,e) {
                out.insert(Bank { account, bik, corr: None, eks: Some(eks) });
            }
            continue;
        }
        // Do not select among several valid accounts by position or guesswork.
        let eligible: BTreeSet<_> = accounts.iter().filter(|a|
            !a.starts_with("301") && !a.starts_with("40102") && !a.starts_with("03") &&
            (a.starts_with("4") || a.starts_with("30")) && checksum(&bik,a,false)).cloned().collect();
        let Some(account) = unique(eligible) else { continue; };
        let corrs: BTreeSet<_> = accounts.iter().filter(|a|a.starts_with("301") && checksum(&bik,a,true)).cloned().collect();
        let corr = unique(corrs);
        out.insert(Bank {account,bik,corr,eks:None});
    }
    out
}

// OCR tables frequently lose the BIK label, or put it in a different cell.
// This second parser is OCR-only: do not infer missing digits or consult fixtures.
// Require the recipient region, exact supplier INN, explicit account labels,
// and a unique pair of checksummed accounts for an unlabeled commercial BIK.
fn scan_candidates(text: &str, supplier: &str, payer: Option<&str>) -> BTreeSet<Bank> {
    let mut out = BTreeSet::new();
    if !(exact_digits(supplier,10) || exact_digits(supplier,12)) || !payer.is_some_and(|p| p!=supplier && (exact_digits(p,10)||exact_digits(p,12))) { return out; }
    let pages = re(r"(?m)^--- PAGE [0-9]+ ---[ \t]*$|\x0c");
    let buyer = re(r"(?im)^[ \t|]*(?:[пp]окупател[ьяь]|[пp]латель[щш]ик|заказчик|грузополучатель)\b");
    let payee = re(r"(?i)\b(?:банк\s+получателя|получатель|поставщик|продавец)\b|образец\s+заполнения\s+плат[её]жного\s+поручения");
    let bank_region = re(r"(?im)^[ \t|]*(?:банк[ \t]+получателя|получатель|продавец|поставщик)\b");
    // Observed RapidOCR: C4. № is a distorted account label.
    // Interpret only the label, never change any digits of the account itself.
    let account_label = re(r"(?i)(?:\b(?:[сc][чu](?:[еёe]т)?\.?\s*(?:№|no\.?|#)|[сc]4\.?[ \t]*№)|\b[рp]асч\.?\s*[сc]ч[еёe]т|\bрасч[её]тный\s+сч[её]т|\bр\s*/\s*с|\bсч[её]т\s+получателя)");
    let bik_label = re(r"(?i)\b(?:Б[ИиI1МM][КK]|[BВ][MМИI][KК]|5[ИиI1]?[КK])\s*[:=№|\[\]—–\-]*\s*([0-9]{9})\b");
    let digits = re(r"[0-9]+");
    let treasury = re(r"(?i)казначейств|\b[уy][фf][кk]\b");
    // Join only explicitly separated, numeric-only account lines next to a
    // labelled account, not arbitrary numbers elsewhere in the document.
    let split_account = re(r"(?m)^[ \t|\[]*([0-9]{4,16})[ \t]+([0-9]{4,16})[ \t|\]]*$|^[ \t|\[]*([0-9]{4,16})[ \t|\]]*\n[ \t|\[]*([0-9]{4,16})[ \t|\]]*$");
    let text=text.replace('\u{a0}'," ").replace('\u{202f}'," ");
    for page in pages.split(&text) {
        let prefix: String=page.chars().take(5000).collect();
        let end=buyer.find(&prefix).map_or(prefix.len(),|m|m.start());
        let header=&prefix[..end];
        if !digits.find_iter(header).any(|m|m.as_str()==supplier) ||
            payer.is_some_and(|p|digits.find_iter(header).any(|m|m.as_str()==p)) ||
            !payee.is_match(header) || !bank_region.is_match(header) || !account_label.is_match(header) { continue; }
        let explicit: BTreeSet<String>=bik_label.captures_iter(header).map(|c|c[1].to_owned()).collect();
        if explicit.len()>1 { continue; }
        let mut accounts:BTreeSet<String>=digits.find_iter(header).filter(|m|m.as_str().len()==20).map(|m|m.as_str().to_owned()).collect();
        for c in split_account.captures_iter(header) {
            let m=c.get(0).unwrap();
            // Require a nearby label before the split account.
            let start=header[..m.start()].char_indices().rev().nth(80).map_or(0,|(i,_)|i);
            if !account_label.is_match(&header[start..m.start()]) {continue;}
            let (a,b)=if let (Some(a),Some(b))=(c.get(1),c.get(2)){(a,b)}else{(c.get(3).unwrap(),c.get(4).unwrap())};
            let joined=format!("{}{}",a.as_str(),b.as_str());
            if exact_digits(&joined,20) { accounts.insert(joined); }
        }
        let biks=if explicit.is_empty() {
            // Only literal nine-digit values. No slicing or correcting digits.
            digits.find_iter(header).filter(|m|m.as_str().len()==9 && m.as_str().starts_with("04")).map(|m|m.as_str().to_owned()).collect::<BTreeSet<_>>()
        } else { explicit.clone() };
        let mut page_banks=BTreeSet::new();
        for bik in biks {
            if treasury.is_match(header) {
                // No unlabeled treasury BIK: EKS does not identify a payee by itself.
                if explicit.is_empty() {continue;}
                let a=unique(accounts.iter().filter(|a|a.starts_with("032")).cloned().collect());
                let e=unique(accounts.iter().filter(|a|a.starts_with("40102") && checksum(&bik,a,true)).cloned().collect());
                if let (Some(account),Some(eks))=(a,e) {page_banks.insert(Bank{account,bik,corr:None,eks:Some(eks)});}
                continue;
            }
            // Both customer and correspondent checksums plus the bank-code
            // suffix on a 301 account are required for the fallback.
            let a=unique(accounts.iter().filter(|a| (a.starts_with("4") || a.starts_with("30")) && !a.starts_with("301") && !a.starts_with("40102") && checksum(&bik,a,false)).cloned().collect());
            let c=unique(accounts.iter().filter(|a|a.starts_with("301") && a.ends_with(&bik[6..]) && checksum(&bik,a,true)).cloned().collect());
            if let (Some(account),Some(corr))=(a,c) {page_banks.insert(Bank{account,bik,corr:Some(corr),eks:None});}
        }
        out.extend(page_banks);
    }
    out
}

// Keep the proven strict parser first. Do not override conflicting results.
fn ocr_candidates(text:&str,supplier:&str,payer:Option<&str>)->BTreeSet<Bank> {
    let pages=re(r"(?m)^--- PAGE [0-9]+ ---[ \t]*$|\x0c");
    let mut out=BTreeSet::new();
    for page in pages.split(text) {
        let strict=candidates(page,supplier,payer,true);
        if strict.is_empty() {out.extend(scan_candidates(page,supplier,payer));}
        else {
            // Do not discard conflicting strict candidates. On a unique
            // match, also collect the stronger OCR tuple to supplement corr.
            if strict.len()==1 {out.extend(scan_candidates(page,supplier,payer));}
            out.extend(strict);
        }
    }
    out
}

fn agrees_with_treasury_model(result: &Value, bank: &Bank, supplier: &str) -> bool {
    // OCR-only treasury account lacks the ordinary customer checksum. Require
    // agreement with the separate vision reading, not the OCR-model reading.
    let v = &result["_combo"]["methods"]["vision"];
    v["document_type"].as_str()==Some("invoice") && v["supplier_inn"].as_str()==Some(supplier) &&
        v["supplier_account"].as_str()==Some(bank.account.as_str()) && v["supplier_bik"].as_str()==Some(bank.bik.as_str())
}

/// Enrich only recognized invoice results. Preserve original voting evidence;
/// audit the bank decision separately. If no verified tuple, prevent creating
/// an incomplete invoice rather than trusting a model's unverified digits.
pub fn should_retry_scan(result: &Value, native: Option<&str>, ocr: Option<&str>) -> bool {
    if native.is_some() || (result["document_type"]!="invoice" && result["_combo"]["classification"]!="invoice") { return false; }
    // Do not use a crop to override conflicting bank tuples already detected.
    let supplier=result["supplier_inn"].as_str().unwrap_or("");
    if !(exact_digits(supplier,10) || exact_digits(supplier,12)) { return false; }
    let payer=result["payer_inn"].as_str();
    ocr.map_or(true,|t|ocr_candidates(t,supplier,payer).is_empty())
}

// Two overlapping crops can have the same account/BIK with a missing corr
// in one crop. Merge only non-conflicting optional information.
fn unique_header_bank(items: BTreeSet<Bank>) -> Option<Bank> {
    let mut iter=items.into_iter();
    let mut first=iter.next()?;
    for item in iter {
        if first.account!=item.account || first.bik!=item.bik || first.eks!=item.eks { return None; }
        match (&first.corr,&item.corr) {
            (Some(a),Some(b)) if a!=b => return None,
            (None,Some(_)) => first.corr=item.corr,
            _=>{}
        }
    }
    Some(first)
}


// A name is a separate, optional source-derived field. Never copy a BIK as a
// name, nor inherit a model name after changing the account. Only inspect a
// page that independently proves the selected recipient tuple.
fn bank_name_from_source(text: &str, supplier: &str, payer: Option<&str>, bank: &Bank, is_ocr: bool) -> Option<String> {
    let pages = re(r"(?m)^--- PAGE [0-9]+ ---[ \t]*$|\x0c");
    let buyer = re(r"(?im)^[ \t|]*(?:[пp]окупател[ьяь]|[пp]латель[щш]ик|заказчик|грузополучатель)\b");
    let bankword = re(r"(?i)банк|\bУФК\b");
    let excluded = re(r"(?i)банк\s+получателя|банк\s+плательщика|назначение\s+платежа|покупатель|плательщик|поставщик|продавец|\bИНН\b|\bКПП\b");
    let bik_label = re(r"(?i)\b(?:БИК|Б[ИиI1МM][КK]|[BВ][MМИI][KК]|5[ИиI1NН]?[КK])\s*[:=№|]*\s*$");
    let inline = re(r"(?i)^\s*[вv]\s+(.+?)(?:,\s*(?:корр\.?\s*сч[её]т|к\s*/\s*с)|$)");
    let account_label = re(r"(?i)(?:\b[сc][ч4]\.?\s*№|\bкорр\.?\s*сч[её]т)\s*$");
    let exact_bik = re(&format!(r"\b{}\b",regex::escape(&bank.bik)));
    let bank_side = bank.corr.as_deref().or(bank.eks.as_deref());
    let name_ok = |v:&str| bankword.is_match(v) && !excluded.is_match(v) && v.chars().count()<=220 && !re(r"[0-9]{9,}").is_match(v);
    let normalize = |v:&str| -> String {
        let mut v=v.split_whitespace().collect::<Vec<_>>().join(" ");
        if is_ocr {
            // Observed textual aliases only. No account/BIK digit is changed.
            v=v.replace("ОО0 ","ООО ").replace("О3ОН", "ОЗОН").replace("*илиал", "Филиал");
        }
        v.trim_matches(|c:char| c==' ' || c=='|' || c==',').to_owned()
    };
    let mut names=BTreeSet::new();
    for page in pages.split(text) {
        let tuples=if is_ocr {ocr_candidates(page,supplier,payer)} else {candidates(page,supplier,payer,false)};
        let Some(proof)=unique_header_bank(tuples) else {continue;};
        if proof.account!=bank.account || proof.bik!=bank.bik || proof.eks!=bank.eks ||
            (proof.corr.is_some() && proof.corr!=bank.corr) {continue;}
        let prefix:String=page.chars().take(5000).collect();
        let end=buyer.find(&prefix).map_or(prefix.len(),|m|m.start());
        let lines:Vec<&str>=prefix[..end].lines().map(str::trim).filter(|l|!l.is_empty()).collect();
        for (i,line) in lines.iter().enumerate() {
            // Explicit inline association: account or BIK followed by “в BANK”.
            for digits in [bank.account.as_str(),bank.bik.as_str()] {
                if let Some((_,tail))=line.split_once(digits) {
                    if let Some(c)=inline.captures(tail) { let v=normalize(&c[1]); if name_ok(&v) {names.insert(v);} }
                }
            }
            if let Some(m)=exact_bik.find(line) {
                let left=bik_label.replace(&line[..m.start()],"");
                // Prefer the bank name to the left of the BIK cell. OCR may
                // place the name, label and value on three consecutive lines.
                let mut candidate=if name_ok(left.trim()) {Some(left.trim().to_owned())} else {
                    lines[..i].iter().rev().take(2).find(|v|name_ok(v)).map(|v|(*v).to_owned())
                };
                if let Some(v)=candidate.as_mut() {
                    // Split branch location, e.g. “г.” / “Астрахань” or “УФК по”.
                    if v.ends_with("г.") || v.to_lowercase().ends_with(" по") {
                        if let Some(next)=lines.get(i+1) {
                            let mut loc=next.to_string();
                            if let Some(side)=bank_side {if let Some((l,_))=loc.split_once(side){loc=account_label.replace(l,"").trim().to_owned();}}
                            if !loc.is_empty() && loc.chars().count()<100 && !re(r"[0-9]|(?i:банк|получатель|сч[её]т)").is_match(&loc) {v.push(' ');v.push_str(&loc);}
                        }
                    }
                    let v=normalize(v);if name_ok(&v){names.insert(v);}
                }
            }
            // In the reversed payment table, the bank label and its own
            // correspondent/EKS account precede the actual bank name.
            if line.to_lowercase().starts_with("банк получателя") {
                if let Some(side)=bank_side {
                    for j in i..lines.len().min(i+4) {
                        if lines[j].contains(side) {
                            if let Some(next)=lines.get(j+1) {
                                let v=normalize(next);if name_ok(&v){names.insert(v);}
                            }
                        }
                    }
                }
            }
        }
    }
    // Case/number-sign differences are cosmetic; retain source spelling. Do
    // not choose arbitrarily between different bank names or branches.
    let mut groups=std::collections::BTreeMap::new();
    for n in names {let key=n.to_lowercase().replace('№',"n");groups.entry(key).or_insert(n);}
    if groups.len()==1 {groups.into_values().next()} else {None}
}


/// Positive evidence of more than one invoice title blocks the single-invoice
/// route. This is a conservative safety gate, not a general PDF segmenter.
fn distinct_pdf_headers(text:&str)->Vec<String> {
    let title=re(r"(?im)^[ \t|]*(?:[сc]ч[еёe]т(?:[-–]оферта)?(?:[ \t]+на[ \t]+оплату)?)[ \t]*(?:№|no\.?|#)[ \t]*([0-9a-zа-яё][0-9a-zа-яё._/\-]*?)[ \t]*[оo][тt][ \t]+([0-9]{1,2}(?:\.[0-9]{1,2}\.[0-9]{2,4}\b|[ \t]+[а-яё]+[ \t]+[0-9]{4}\b))");
    let mut keys=std::collections::BTreeMap::new();
    for c in title.captures_iter(text) {
        let n=c[1].to_owned();
        let date=c[2].split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
        // Do not mistake OCR glyph/case variation or a repeated title on a
        // continuation page for a distinct invoice. Never rewrite its number.
        let key=(fold_number(&n.to_uppercase()),date.clone());
        keys.entry(key).or_insert(format!("{n} от {date}"));
    }
    keys.into_values().collect()
}
// A conservative automatic split: every physical page must have exactly
// one unambiguous title; adjacent repeated titles belong to one invoice.
// Headerless continuation pages and mixed/incomplete evidence require review.
fn pdf_page_split_plan(text:&str)->Option<Value> {
    let marker=re(r"(?m)^--- PAGE ([0-9]+) ---[ \t]*\r?$");
    let marks:Vec<_>=marker.captures_iter(text).collect();
    if !(2..=8).contains(&marks.len()) || !text[..marks[0].get(0)?.start()].trim().is_empty(){return None;}
    let mut groups:Vec<Value>=Vec::new();
    let mut keys:Vec<(String,String)>=Vec::new();
    for (i,c) in marks.iter().enumerate(){
        let page=i+1;
        if c[1].parse::<usize>().ok()?!=page{return None;}
        let start=c.get(0)?.end();
        let end=marks.get(i+1).and_then(|m|m.get(0)).map(|m|m.start()).unwrap_or(text.len());
        let page_text=&text[start..end];
        let headers=distinct_pdf_headers(page_text);
        if headers.len()!=1{return None;}
        let (number,_)=headers[0].split_once(" от ")?;
        let date=scan_header_date(page_text,number)?;
        let key=(fold_number(&number.to_uppercase()),date.clone());
        if keys.last()==Some(&key){groups.last_mut()?["last_page"]=json!(page);continue;}
        if keys.contains(&key){return None;}
        keys.push(key);
        groups.push(json!({"first_page":page,"last_page":page,"invoice_number":number,"invoice_date":date}));
    }
    if groups.len()<2{return None;}
    Some(json!({"version":1,"page_count":marks.len(),"groups":groups}))
}
fn equivalent_split_plans(a:&Value,b:&Value)->bool {
    if a["page_count"]!=b["page_count"]{return false;}
    let (Some(a),Some(b))=(a["groups"].as_array(),b["groups"].as_array()) else{return false;};
    a.len()==b.len() && a.iter().zip(b).all(|(x,y)|x["first_page"]==y["first_page"] && x["last_page"]==y["last_page"] && x["invoice_date"]==y["invoice_date"] && fold_number(&x["invoice_number"].as_str().unwrap_or("").to_uppercase())==fold_number(&y["invoice_number"].as_str().unwrap_or("").to_uppercase()))
}
fn verified_split_plan(native:Option<&str>,ocr:Option<&str>)->Option<Value>{
    match (native,ocr){
        (Some(n),Some(o))=>{let a=pdf_page_split_plan(n)?;let b=pdf_page_split_plan(o)?;equivalent_split_plans(&a,&b).then_some(a)},
        (Some(n),None)=>pdf_page_split_plan(n),
        (None,Some(o))=>pdf_page_split_plan(o),
        _=>None,
    }
}
pub fn guard_pdf_multiple_titles(result:&mut Value,native:Option<&str>,ocr:Option<&str>) {
    if result["document_type"]!="invoice" && result["_combo"]["classification"]!="invoice" {return;}
    let Some((source,headers))=[("native_text",native),("ocr",ocr)].into_iter().filter_map(|(source,t)|t.map(|text|(source,distinct_pdf_headers(text)))).find(|(_,v)|v.len()>1) else {return;};
    if !result["_combo"].is_object(){result["_combo"]=json!({"classification":"invoice","warnings":[],"unresolved":[]});}
    result["_combo"]["multi_invoice"]=json!({"status":"multiple_headers","source":source,"headers":headers});
    if let Some(plan)=verified_split_plan(native,ocr){result["_combo"]["multi_invoice"]["split_plan"]=plan;}
    result["_combo"]["decision"]=json!("manual_review");result["document_type"]=json!("unknown");result["invoice_number"]=Value::Null;
    if let Some(v)=result["_combo"]["votes"].get_mut("invoice_number") {v["accepted"]=Value::Null;}
    if !result["_combo"]["unresolved"].is_array(){result["_combo"]["unresolved"]=json!([]);}
    let u=result["_combo"]["unresolved"].as_array_mut().unwrap();
    if !u.iter().any(|v|v=="multiple_invoice_headers"){u.push(json!("multiple_invoice_headers"));}
    if let Some(w)=result["_combo"]["warnings"].as_array_mut(){w.push(json!({"field":"document_type","reasons":["multiple_invoice_headers"],"source":source}));}
}

pub fn apply(result: &mut Value, native: Option<&str>, ocr: Option<&str>) {
    apply_from(result,native,ocr,"ocr");
}

pub fn apply_header_retry(result: &mut Value, text: &str) {
    apply_from(result,None,Some(text),"ocr_header_retry");
}

fn apply_from(result: &mut Value, native: Option<&str>, ocr: Option<&str>, ocr_source: &str) {
    if result["document_type"].as_str()!=Some("invoice") && result["_combo"]["classification"].as_str()!=Some("invoice") { return; }
    let supplier = result["supplier_inn"].as_str().unwrap_or("").to_owned();
    let payer = result["payer_inn"].as_str().map(str::to_owned);
    let n = native.map(|t| candidates(t,&supplier,payer.as_deref(),false)).unwrap_or_default();
    let o = ocr.map(|t| if native.is_none() {ocr_candidates(t,&supplier,payer.as_deref())} else {candidates(t,&supplier,payer.as_deref(),true)}).unwrap_or_default();
    let (bank, source) = if !n.is_empty() {
        (unique(n), "native_text")
    } else {
        ((if native.is_none() { unique_header_bank(o) } else { unique(o) }).filter(|b| b.eks.is_none() || agrees_with_treasury_model(result,b,&supplier)), ocr_source)
    };
    if !result["_combo"].is_object() { result["_combo"] = json!({"classification":"invoice","decision":"consensus","unresolved":[],"warnings":[]}); }
    if let Some(b) = bank {
        let bank_name = if source=="native_text" {native.and_then(|t|bank_name_from_source(t,&supplier,payer.as_deref(),&b,false))}
                        else {ocr.and_then(|t|bank_name_from_source(t,&supplier,payer.as_deref(),&b,true))};
        result["supplier_bank"] = json!(bank_name);
        result["supplier_account"] = json!(b.account);
        result["supplier_bik"] = json!(b.bik);
        result["supplier_corr_account"] = json!(b.corr);
        result["_combo"]["bank_recovery"] = json!({"status":"verified","source":source,"supplier_inn":supplier,"account":result["supplier_account"],"bik":result["supplier_bik"],"corr_account":result["supplier_corr_account"],"treasury_eks":b.eks,"bank_name":result["supplier_bank"],"bank_name_status":if result["supplier_bank"].is_null(){"unverified"}else{"source_verified"}});
        // Keep the accepted vote audit consistent with the final bank override.
        for key in BANK_KEYS {
            let accepted = result[*key].clone();
            if let Some(vote) = result["_combo"]["votes"].get_mut(*key) { vote["accepted"] = accepted; vote["bank_recovery_source"] = json!(source); }
        }
        if let Some(warnings)=result["_combo"]["warnings"].as_array_mut() {
            warnings.push(json!({"field":"supplier_account","reasons":["source_verified_bank_recovery"],"source":source}));
        }
        if result["_combo"]["decision"].as_str()==Some("consensus") { result["_combo"]["decision"] = json!("accepted_with_warnings"); }
        if native.is_none() && source != "native_text" {
            // Only a source-verified account can clear the bank-specific gate.
            if let Some(u)=result["_combo"]["unresolved"].as_array_mut() {u.retain(|v|v.as_str()!=Some("supplier_account"));}
            if let Some(text)=ocr { repair_scan_number(result,text); repair_scan_header_conflict(result,text); }
        }
    } else {
        for key in BANK_KEYS { result[*key] = Value::Null; if let Some(vote)=result["_combo"]["votes"].get_mut(*key) { vote["accepted"] = Value::Null; } }
        result["document_type"] = json!("unknown");
        result["_combo"]["decision"] = json!("manual_review");
        result["_combo"]["bank_recovery"] = json!({"status":"unverified","reason":"no unique source-verified supplier bank tuple"});
        if !result["_combo"]["unresolved"].is_array() { result["_combo"]["unresolved"] = json!([]); }
        let u = result["_combo"]["unresolved"].as_array_mut().expect("unresolved array");
        if !u.iter().any(|v|v.as_str()==Some("supplier_account")) { u.push(json!("supplier_account")); }
        if let Some(warnings)=result["_combo"]["warnings"].as_array_mut() {
            warnings.push(json!({"field":"supplier_account","reasons":["bank_details_unverified"],"accepted":null}));
        }
    }
}

// For visually identical Latin/Cyrillic characters in scan invoice titles,
// use the source title only if every available model number agrees after
// folding. Preserve genuine Latin identifiers if no Cyrillic evidence exists.
fn fold_number(s:&str)->String {
    s.chars().map(|c|match c {'А'=>'A','В'=>'B','С'=>'C','Е'=>'E','Н'=>'H','К'=>'K','М'=>'M','О'=>'O','Р'=>'P','Т'=>'T','Х'=>'X','У'=>'Y',_=>c}).collect()
}
// Accept an attached OCR date separator only with a complete numeric date.
// A payment-purpose reference can establish the script of a mixed-script
// title, but never substitute a different number or supply a missing title.
fn scan_title_number(text: &str) -> Option<String> {
    let title=re(r"(?im)^[ \t|]*(?:[сc]ч[еёe]т(?:[-–]оферта)?(?:\s+на\s+оплату)?)\s*(?:№|no\.?|#)\s*([0-9a-zа-яё][0-9a-zа-яё._/\-]*)\s+от\s+[0-9]");
    let numeric_title=re(r"(?im)^[ \t|]*(?:[сc]ч[еёe]т(?:[-–]оферта)?(?:[ \t]+на[ \t]+оплату)?)[ \t]*(?:№|no\.?|#)[ \t]*([0-9a-zа-яё][0-9a-zа-яё._/\-]*?)[ \t]*[оo][тt][ \t]+([0-9]{1,2}\.[0-9]{1,2}\.[0-9]{4})(?:г\.?|\b)");
    let numeric: Vec<(String,String)>=numeric_title.captures_iter(text).map(|c|(c[1].to_owned(),c[2].to_owned())).collect();
    let mut titles:BTreeSet<String>=title.captures_iter(text).map(|c|c[1].to_owned()).collect();
    titles.extend(numeric.iter().map(|(n,_)|n.clone()));
    let first=titles.iter().next()?;
    let folded=fold_number(first);
    if titles.iter().any(|v|fold_number(v)!=folded) {return None;}
    let has_cyrillic=|v:&str|v.chars().any(|c|('А'..='я').contains(&c) || c=='Ё' || c=='ё');
    let has_latin=|v:&str|v.chars().any(|c|c.is_ascii_alphabetic());
    let cyrillic_only=|v:&str|has_cyrillic(v) && !has_latin(v);
    let pure:BTreeSet<String>=titles.iter().filter(|v|cyrillic_only(v)).cloned().collect();
    if titles.len()>1 {return unique(pure);}
    if !(has_cyrillic(first) && has_latin(first)) {return Some(first.clone());}
    // Mixed script is ambiguous. Require an actual Cyrillic reading of the
    // same number and same numeric date in an explicit payment reference.
    let dates:BTreeSet<&str>=numeric.iter().filter(|(n,_)|fold_number(n)==folded).map(|(_,d)|d.as_str()).collect();
    if dates.len()!=1 {return None;}
    let date=*dates.iter().next()?;
    let reference=re(r"(?i)\bсогласно[ \t]+сч[её]та[ \t]*(?:№|no\.?|#)[ \t]*([0-9a-zа-яё][0-9a-zа-яё._/\-]*)[ \t]+[оo][тt][ \t]+([0-9]{1,2}\.[0-9]{1,2}\.[0-9]{4})(?:г\.?|\b)");
    let matching:BTreeSet<String>=reference.captures_iter(text).filter(|c|&c[2]==date && fold_number(&c[1])==folded && cyrillic_only(&c[1])).map(|c|c[1].to_owned()).collect();
    unique(matching)
}
fn repair_scan_number(result:&mut Value,text:&str) {
    let Some(number)=scan_title_number(text) else {return;};
    let folded=fold_number(&number);
    let methods=&result["_combo"]["methods"];
    let values:Vec<String>=["ocr","vision","regex"].iter().filter_map(|m|methods[*m]["invoice_number"].as_str().map(str::to_owned)).collect();
    if values.is_empty() || values.iter().any(|v|fold_number(v)!=folded) {return;}
    let changed=result["invoice_number"].as_str()!=Some(number.as_str());
    result["invoice_number"]=json!(number);
    let accepted=result["invoice_number"].clone();
    if let Some(vote)=result["_combo"]["votes"].get_mut("invoice_number") {vote["accepted"]=accepted;}
    if let Some(u)=result["_combo"]["unresolved"].as_array_mut(){u.retain(|v|v.as_str()!=Some("invoice_number"));}
    if changed {if let Some(w)=result["_combo"]["warnings"].as_array_mut(){w.push(json!({"field":"invoice_number","reasons":["source_verified_scan_header"],"source":"ocr"}));}}
    // A previous COMBO tie may have made document_type unknown. Restore it
    // only when there is no other unresolved required field or conflict veto.
    if result["_combo"]["classification"]=="invoice" && result["_combo"]["regex_conflict_veto"]!=true && result["_combo"]["unresolved"].as_array().is_some_and(|u|u.is_empty()) &&
       ["invoice_number","invoice_date","supplier_inn","payer_inn","amount_rub","currency"].iter().all(|k|result[*k].as_str().is_some_and(|v|!v.is_empty())) {
        result["document_type"]=json!("invoice"); result["_combo"]["decision"]=json!("accepted_with_warnings");
    }
}


// A complete date in an actual invoice title is stronger evidence than a
// model date taken from a contract reference. No inferred year or day.
fn scan_full_date(day:&str,month:&str,year:&str)->Option<String> {
    let d:u32=day.parse().ok()?;
    let m:u32=match month.to_lowercase().as_str() {
        "января"=>1,"февраля"=>2,"марта"=>3,"апреля"=>4,"мая"=>5,"июня"=>6,
        "июля"=>7,"августа"=>8,"сентября"=>9,"октября"=>10,"ноября"=>11,"декабря"=>12,
        _=>month.parse().ok()?,
    };
    let y:u32=year.parse().ok()?;
    if !(1..=9999).contains(&y) {return None;}
    let max=match m {1|3|5|7|8|10|12=>31,4|6|9|11=>30,2 if y%4==0 && (y%100!=0 || y%400==0)=>29,2=>28,_=>return None};
    if !(1..=max).contains(&d){return None;}
    Some(format!("{y:04}-{m:02}-{d:02}"))
}
fn scan_header_date(text:&str,number:&str)->Option<String>{
    // Only actual standalone titles, not "основания", contracts or payment text.
    let title=re(r"(?im)^[ \t|]*(?:[сc]ч[еёe]т(?:[-–]оферта)?(?:[ \t]+на[ \t]+оплату)?)[ \t]*(?:№|no\.?|#)[ \t]*([0-9a-zа-яё][0-9a-zа-яё._/\-]*?)[ \t]*[оo][тt][ \t]+([^\r\n]+)");
    let numeric=re(r"^([0-9]{1,2})\.[ \t]*([0-9]{1,2})\.[ \t]*([0-9]{4})(?:\b|г\.?)");
    let verbal=re(r"(?i)^([0-9]{1,2})[ \t]+(января|февраля|марта|апреля|мая|июня|июля|августа|сентября|октября|ноября|декабря)[ \t]+([0-9]{4})\b");
    let mut dates=BTreeSet::new();
    let key=fold_number(&number.to_uppercase());
    for c in title.captures_iter(text){
        if fold_number(&c[1].to_uppercase())!=key{return None;}
        let d=numeric.captures(&c[2]).or_else(||verbal.captures(&c[2]))?;
        dates.insert(scan_full_date(&d[1],&d[2],&d[3])?);
    }
    unique(dates)
}
fn repair_scan_header_conflict(result:&mut Value,text:&str){
    if result["_combo"]["classification"]!="invoice" || result["_combo"]["regex_conflict_veto"]==true || result["_combo"]["bank_recovery"]["status"]!="verified" {return;}
    let Some(unresolved)=result["_combo"]["unresolved"].as_array() else {return;};
    let fix_number=unresolved.iter().any(|v|v=="invoice_number");
    let fix_date=unresolved.iter().any(|v|v=="invoice_date");
    if !fix_number && !fix_date{return;}
    let Some(title_number)=scan_title_number(text) else {return;};
    let Some(date)=scan_header_date(text,&title_number) else {return;};
    let methods=&result["_combo"]["methods"];
    let values:Vec<String>=["ocr","vision","regex"].iter().filter_map(|m|methods[*m]["invoice_number"].as_str().map(str::to_owned)).collect();
    let key=fold_number(&title_number.to_uppercase());
    if values.is_empty() || values.iter().any(|v|fold_number(&v.to_uppercase())!=key){return;}
    let mut number=title_number.clone();
    if fix_number && values.iter().any(|v|fold_number(v)!=fold_number(&title_number)) {
        // Resolve case-only variation of a Cyrillic ID, never uppercase an
        // arbitrary Latin identifier. Require an actual uppercase model reading.
        let upper=title_number.to_uppercase();
        if !title_number.chars().any(|c|('А'..='я').contains(&c)||c=='Ё'||c=='ё') || title_number.chars().any(|c|c.is_ascii_alphabetic()) ||
            !values.iter().all(|v|v.to_uppercase()==upper) || !values.iter().any(|v|v==&upper){return;}
        number=upper;
    }
    // At least one real model must corroborate the complete header pair.
    // A conflicting date can be rejected only in favour of source evidence.
    if !["ocr","vision"].iter().any(|m|methods[*m]["invoice_number"].as_str().is_some_and(|v|fold_number(&v.to_uppercase())==key) && methods[*m]["invoice_date"].as_str()==Some(date.as_str())){return;}
    if !fix_number && !result["invoice_number"].as_str().is_some_and(|v|fold_number(&v.to_uppercase())==key){return;}
    if !fix_date && result["invoice_date"].as_str()!=Some(date.as_str()){return;}
    // Do not change already accepted fields. Preserve raw model votes.
    for (field,value,fix) in [("invoice_number",number,fix_number),("invoice_date",date,fix_date)] {
        if !fix {continue;}
        result[field]=json!(value);
        let accepted=result[field].clone();
        if let Some(v)=result["_combo"]["votes"].get_mut(field){v["accepted"]=accepted;}
        if let Some(u)=result["_combo"]["unresolved"].as_array_mut(){u.retain(|v|v.as_str()!=Some(field));}
        if let Some(w)=result["_combo"]["warnings"].as_array_mut(){w.push(json!({"field":field,"reasons":["source_verified_scan_header"],"source":"ocr"}));}
    }
    if result["_combo"]["unresolved"].as_array().is_some_and(|u|u.is_empty()) &&
       ["invoice_number","invoice_date","supplier_inn","payer_inn","amount_rub","currency","supplier_account","supplier_bik"].iter().all(|k|result[*k].as_str().is_some_and(|v|!v.is_empty())){
        result["document_type"]=json!("invoice");result["_combo"]["decision"]=json!("accepted_with_warnings");
    }
}

#[cfg(test)]
pub fn diagnostic_candidates(text:&str,supplier:&str,payer:Option<&str>)->Value {
    let raw=ocr_candidates(text,supplier,payer);
    let rows:Vec<Bank>=match unique_header_bank(raw.clone()) {Some(b)=>vec![b],None=>raw.into_iter().collect()};
    json!(rows.into_iter().map(|b|json!({"account":b.account,"bik":b.bik,"corr":b.corr,"eks":b.eks})).collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_bank_multi_v8_actual_replay(){
        let rows:Value=serde_json::from_str(include_str!("../tests/fixtures/multi_invoice_48/observed_v7.json")).unwrap();
        for row in rows.as_array().unwrap(){
            let mut r=row["actual"].clone();let text=row["text"].as_str().unwrap();
            apply(&mut r,None,Some(text));guard_pdf_multiple_titles(&mut r,None,Some(text));
            let n=if row["page"]==1{"11-24/26"}else{"122-АЛ"};
            assert_eq!(r["invoice_number"],n);assert_eq!(r["invoice_date"],"2026-12-09");
            assert_eq!(r["supplier_bank"],"Филиал \"Центральный\" Банк ВТБ");
            assert_eq!(r["supplier_account"],"40702810606470000072");assert_eq!(r["supplier_bik"],"044525411");
            assert_eq!(r["supplier_corr_account"],"30101810145250000411");assert_eq!(r["document_type"],"invoice");
            assert_eq!(r["_combo"]["unresolved"],json!([]));
            assert_eq!(r["amount_rub"],row["actual"]["amount_rub"]);
        }
        let row=&rows[1];let text=row["text"].as_str().unwrap();
        let mut blocked=row["actual"].clone();blocked["_combo"]["unresolved"]=json!(["invoice_date","invoice_number","amount_rub"]);
        apply(&mut blocked,None,Some(text));assert_eq!(blocked["document_type"],"unknown");assert_eq!(blocked["_combo"]["unresolved"],json!(["amount_rub"]));
        for bad in [text.replace("9 декабря 2026","31 ноября 2026"),format!("{text}\nСчет № 122-Ал от 8 декабря 2026 г."),text.replace("Счет № 122-Ал","Договор № 122-Ал")] {
            let mut r=row["actual"].clone();apply(&mut r,None,Some(&bad));assert_eq!(r["document_type"],"unknown");assert!(r["invoice_date"].is_null());
        }
        let mut wrong=row["actual"].clone();wrong["_combo"]["methods"]["vision"]["invoice_number"]=json!("123-АЛ");apply(&mut wrong,None,Some(text));assert_eq!(wrong["document_type"],"unknown");
        let mut wrong_date=row["actual"].clone();wrong_date["_combo"]["methods"]["vision"]["invoice_date"]=json!("2026-12-08");apply(&mut wrong_date,None,Some(text));assert_eq!(wrong_date["document_type"],"unknown");
        let mut veto=row["actual"].clone();veto["_combo"]["regex_conflict_veto"]=json!(true);apply(&mut veto,None,Some(text));assert_eq!(veto["document_type"],"unknown");
    }



    #[test]
    fn basic_bank_multi_invoice_guard() {
        let rows:Value=serde_json::from_str(include_str!("../tests/fixtures/bank_name_v7/ocr.json")).unwrap();
        for row in rows.as_array().unwrap() {
            let text=row["text"].as_str().unwrap();
            let mut r=json!({"document_type":"invoice","invoice_number":row["expected"]["number"],"_combo":{"classification":"invoice","decision":"accepted_with_warnings","unresolved":[],"warnings":[]}});
            guard_pdf_multiple_titles(&mut r,None,Some(text));
            if row["id"]==48 {assert_eq!(r["document_type"],"unknown");assert_eq!(r["_combo"]["multi_invoice"]["headers"].as_array().unwrap().len(),2);}
            else {assert_eq!(r["document_type"],"invoice","unexpected multi-title on {}: {r}",row["id"]);}
        }
        assert_eq!(distinct_pdf_headers("Счет № 123 от 07.12.2026\n--- PAGE 2 ---\nСчет № 123 от 07.12.2026").len(),1);
        assert_eq!(distinct_pdf_headers("Счет № 123 от 07.12.2026\nСчет № 123 от 08.12.2026").len(),2);
    }

    #[test]
    fn basic_bank_name_v7_source_replay() {
        let rows:Value=serde_json::from_str(include_str!("../tests/fixtures/bank_name_v7/ocr.json")).unwrap();
        for row in rows.as_array().unwrap() {
            let f=&row["expected"];let supplier=f["supplier_inn"].as_str().unwrap();let payer=f["payer_inn"].as_str();
            let b=Bank{account:f["account"].as_str().unwrap().into(),bik:f["bik"].as_str().unwrap().into(),corr:f["corr"].as_str().map(str::to_owned),eks:f["eks"].as_str().map(str::to_owned)};
            let ocr=row["text"].as_str().unwrap();
            let expected=row["name_contains"].as_str().unwrap().to_lowercase();
            let name=bank_name_from_source(ocr,supplier,payer,&b,true).unwrap_or_else(||panic!("OCR id {}",row["id"]));
            assert!(name.to_lowercase().contains(&expected),"OCR id {}: {name}",row["id"]);
            let native=std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bank_weekly").join(format!("{}.txt",row["id"]))).unwrap();
            let name=bank_name_from_source(&native,supplier,payer,&b,false).unwrap_or_else(||panic!("native id {}",row["id"]));
            assert!(name.to_lowercase().contains(&expected),"native id {}: {name}",row["id"]);
        }
        let rows:Value=serde_json::from_str(include_str!("../tests/fixtures/excel_native/expected.json")).unwrap();
        for f in rows.as_array().unwrap().iter().filter(|f| f["kind"]=="invoice") {
            let t=std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/excel_native").join(f["text_file"].as_str().unwrap())).unwrap();
            let mut r=json!({"document_type":"invoice","supplier_inn":f["supplier_inn"],"payer_inn":f["payer_inn"],"supplier_bank":f["bik"]});
            apply(&mut r,Some(&t),None);
            let name=r["supplier_bank"].as_str().expect("Excel bank name");
            let expected=if f["number"]=="78" {"сбербанк"} else {"альфа-банк"};
            assert!(name.to_lowercase().contains(expected),"{r}");
            assert_eq!(r["supplier_account"],f["account"]);
        }
    }
    #[test]
    fn basic_bank_name_v7_refuses_unrelated_or_conflicting_name() {
        let b=Bank{account:"40802810805000061351".into(),bik:"041203602".into(),corr:Some("30101810500000000602".into()),eks:None};
        let prefix="ПАО Банк Первый БИК 041203602\nСч. № 30101810500000000602\nБанк получателя\nИНН 260319187251\nСч. № 40802810805000061351\nПолучатель\n";
        let text=format!("{prefix}Покупатель ИНН 3000011270\nБанк Второй");
        assert_eq!(bank_name_from_source(&text,"260319187251",Some("3000011270"),&b,false).as_deref(),Some("ПАО Банк Первый"));
        let text=format!("{prefix}\n--- PAGE 2 ---\n{}",prefix.replace("Первый","Второй"));
        assert!(bank_name_from_source(&text,"260319187251",Some("3000011270"),&b,false).is_none());
        let text=prefix.replace("ПАО Банк Первый ","");
        assert!(bank_name_from_source(&text,"260319187251",Some("3000011270"),&b,false).is_none());
    }

    #[test]
    fn basic_bank_weekly_source_texts() {
        let fixtures: Value = serde_json::from_str(include_str!("../tests/fixtures/bank_weekly/expected.json")).unwrap();
        for f in fixtures.as_array().unwrap() {
            let id=f["id"].as_u64().unwrap();
            let path=std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bank_weekly").join(format!("{id}.txt"));
            let text=std::fs::read_to_string(path).unwrap();
            let mut r=json!({"document_type":"invoice","supplier_inn":f["supplier_inn"],"payer_inn":f["payer_inn"]});
            if id==48 { apply(&mut r,None,Some(&text)); } else { apply(&mut r,Some(&text),None); }
            assert_eq!(r["document_type"],"invoice","fixture {id}: {r}");
            assert_eq!(r["supplier_account"],f["account"],"fixture {id}");
            assert_eq!(r["supplier_bik"],f["bik"],"fixture {id}");
            assert_eq!(r["supplier_corr_account"],f["corr"],"fixture {id}");
            assert_eq!(r["_combo"]["bank_recovery"]["treasury_eks"],f["eks"],"fixture {id}");
        }
    }
    #[test]
    fn basic_bank_refuses_payer_or_unverified_model() {
        let mut r=json!({"document_type":"invoice","supplier_inn":"260319187251","payer_inn":"3000011270","supplier_account":"40802810805000061351","supplier_bik":"041203602"});
        apply(&mut r,Some("Поставщик ИНН 260319187251\nПокупатель ИНН 3000011270\nБИК 041203602\nРасч. счет 40802810805000061351"),None);
        assert_eq!(r["document_type"],"unknown"); assert!(r["supplier_account"].is_null());
    }
    #[test]
    fn basic_bank_header_retry_accepts_verified_scan_and_rejects_conflict() {
        let text=include_str!("../tests/fixtures/bank_weekly/48.header-tesseract.txt");
        let mut r=json!({"document_type":"invoice","supplier_inn":"3015115916","payer_inn":"3000011270"});
        apply_header_retry(&mut r,text);
        assert_eq!(r["supplier_account"],"40702810606470000072");
        assert_eq!(r["supplier_bik"],"044525411");
        assert_eq!(r["supplier_corr_account"],"30101810145250000411");
        assert_eq!(r["_combo"]["bank_recovery"]["source"],"ocr_header_retry");
        let a=Bank { account:"40702810606470000072".into(),bik:"044525411".into(),corr:None,eks:None };
        let mut b=a.clone(); b.account="40702810900020000019".into();
        assert!(unique_header_bank([a,b].into_iter().collect()).is_none());
    }

    #[test]
    fn basic_bank_rapidocr_actual_replay() {
        let text = include_str!("../tests/fixtures/bank_weekly/48.header-rapidocr.txt");
        let supplier = "3015115916";
        let payer = "3000011270";
        let expected = Bank {
            account: "40702810606470000072".into(),
            bik: "044525411".into(),
            corr: Some("30101810145250000411".into()),
            eks: None,
        };
        // Both actual OCR crops must succeed independently, including the
        // misspelled buyer boundary on PAGE 2.
        for page in re(r"(?m)^--- PAGE [0-9]+ ---[ \t]*$").split(text).filter(|p| !p.trim().is_empty()) {
            assert_eq!(unique(candidates(page, supplier, Some(payer), true)), Some(expected.clone()));
        }
        assert!(candidates(text, supplier, Some(payer), false).is_empty());
        let mut r = json!({"document_type":"invoice", "supplier_inn":supplier,"payer_inn":payer});
        apply_header_retry(&mut r, text);
        assert_eq!(r["document_type"], "invoice");
        assert_eq!(r["supplier_account"], expected.account.as_str());
        assert_eq!(r["supplier_bik"], expected.bik.as_str());
        assert_eq!(r["supplier_corr_account"], expected.corr.as_deref().unwrap());
        assert_eq!(r["_combo"]["bank_recovery"]["status"], "verified");
        let corrupt = text.replace("40702810606470000072", "40702810606470000073");
        assert!(candidates(&corrupt, supplier, Some(payer), true).is_empty());
        let buyer_only = "Продавец ИНН 3015115916\nПлательшик ИНН 3000011270\nPасч.\ncчeт\n40702810606470000072\nBMK 044525411";
        assert!(candidates(buyer_only, supplier, Some(payer), true).is_empty());
        // Never resolve conflicting BIKs by guessing which one is correct.
        let conflict = text.replace("BMK 044525411", "BMK 044525411\nBMK 044525412");
        assert!(candidates(&conflict, supplier, Some(payer), true).is_empty());
    }

    #[test]
    fn basic_bank_scan_v4_actual_ocr_replay() {
        let expected:Value=serde_json::from_str(include_str!("../tests/fixtures/bank_weekly/expected.json")).unwrap();
        let dir=std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/scan_v4_tesseract");
        for f in expected.as_array().unwrap() {
            let id=f["id"].as_u64().unwrap();
            let text=std::fs::read_to_string(dir.join(format!("{id}.txt"))).unwrap();
            let b=unique_header_bank(ocr_candidates(&text,f["supplier_inn"].as_str().unwrap(),f["payer_inn"].as_str())).unwrap_or_else(||panic!("scan {id}: no unique tuple"));
            assert_eq!(json!(b.account),f["account"],"scan {id}");
            assert_eq!(json!(b.bik),f["bik"],"scan {id}");
            assert_eq!(json!(b.corr),f["corr"],"scan {id}");
            assert_eq!(json!(b.eks),f["eks"],"scan {id}");
        }
    }

    #[test]
    fn basic_bank_scan_v4_lost_label_split_and_conflict() {
        let supplier="260319187251"; let payer=Some("3000011270");
        let text="Банк получателя\n041203602\nСч. № 30101810500000000602\nИНН 260319187251\nПолучатель\nСч. №\n4080281080\n5000061351\nПокупатель ИНН 3000011270";
        let b=unique_header_bank(ocr_candidates(text,supplier,payer)).expect("split source tuple");
        assert_eq!(b.account,"40802810805000061351");
        assert_eq!(b.bik,"041203602");
        assert_eq!(b.corr.as_deref(),Some("30101810500000000602"));
        assert!(ocr_candidates(&text.replace("5000061351","5000061352"),supplier,payer).is_empty());
        let buyer_only="Продавец ИНН 260319187251\nПокупатель ИНН 3000011270\nБанк получателя\n041203602\nСч. № 40802810805000061351\nСч. № 30101810500000000602";
        assert!(ocr_candidates(buyer_only,supplier,payer).is_empty());
        let conflicting=text.replace("041203602","БИК 041203602\nБИК 041203603");
        assert!(ocr_candidates(&conflicting,supplier,payer).is_empty());
    }

    #[test]
    fn basic_bank_scan_v4_treasury_number_tie() {
        let dir=std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/scan_v4_tesseract");
        let text=std::fs::read_to_string(dir.join("12.txt")).unwrap();
        let mut r=json!({"document_type":"unknown","supplier_inn":"6168054889","payer_inn":"3000011270","amount_rub":"22705.42","currency":"RUB","invoice_date":"2026-12-07","invoice_number":null,"_combo":{"classification":"invoice","decision":"manual_review","unresolved":["invoice_number"],"warnings":[],"votes":{},"methods":{"ocr":{"document_type":"invoice","invoice_number":"150AАВ"},"vision":{"document_type":"invoice","invoice_number":"150AAB","supplier_inn":"6168054889","supplier_account":"03214643000000013235","supplier_bik":"012202102"}}}});
        let mut blocked=r.clone();blocked["_combo"]["unresolved"]=json!(["invoice_number","amount_rub"]);
        apply_header_retry(&mut r,&text);
        assert_eq!(r["supplier_account"],"03214643000000013235");
        assert_eq!(r["invoice_number"],"150ААВ");
        assert_eq!(r["document_type"],"invoice");
        apply_header_retry(&mut blocked,&text);
        assert_eq!(blocked["document_type"],"unknown");
        assert_eq!(blocked["_combo"]["unresolved"],json!(["amount_rub"]));
        let mut no_vision=r.clone(); no_vision["_combo"]["methods"]["vision"]=Value::Null;
        apply_header_retry(&mut no_vision,&text);
        assert_eq!(no_vision["_combo"]["bank_recovery"]["status"],"unverified");
    }

    #[test]
    fn basic_bank_scan_v6_actual_combo_replay() {
        let rows:Value=serde_json::from_str(include_str!("../tests/fixtures/scan_v6/observed_combo_and_ocr.json")).unwrap();
        for row in rows.as_array().unwrap() {
            let id=&row["id"]; let expected=&row["expected"];
            let mut r=row["actual"].clone();
            apply(&mut r,None,Some(row["text"].as_str().unwrap()));
            assert_eq!(r["_combo"]["bank_recovery"]["status"],"verified","id={id}");
            assert_eq!(r["supplier_account"],expected["account"],"id={id}");
            assert_eq!(r["supplier_bik"],expected["bik"],"id={id}");
            assert_eq!(r["supplier_corr_account"],expected["corr"],"id={id}");
            assert_eq!(r["_combo"]["bank_recovery"]["treasury_eks"],expected["eks"],"id={id}");
            assert_eq!(r["invoice_number"],expected["number"],"id={id}");
            assert_eq!(r["supplier_inn"],expected["supplier_inn"],"id={id}");
            assert_eq!(r["payer_inn"],expected["payer_inn"],"id={id}");
            assert_eq!(r["document_type"],"invoice","id={id}");
            assert!(r["_combo"]["unresolved"].as_array().unwrap().is_empty(),"id={id}");
        }
    }
    #[test]
    fn basic_bank_scan_v6_number_conflicts() {
        let text="согласно счета № 150ААВ от 07.12.2026г.\nСЧЕТ № 150AАВOт 07.12.2026";
        assert_eq!(scan_title_number(text).as_deref(),Some("150ААВ"));
        assert_eq!(scan_title_number("Счет № AB-123 от 07.12.2026").as_deref(),Some("AB-123"));
        assert!(scan_title_number("СЧЕТ № 150AАВOт 07.12.2026").is_none());
        assert!(scan_title_number(&text.replace("150ААВ от","151ААВ от")).is_none());
        assert!(scan_title_number(&text.replace("от 07.12.2026г.","от 08.12.2026г.")).is_none());
        assert!(scan_title_number(&format!("{text}\nСчет № 151 от 07.12.2026")).is_none());
        let rows:Value=serde_json::from_str(include_str!("../tests/fixtures/scan_v6/observed_combo_and_ocr.json")).unwrap();
        let row=rows.as_array().unwrap().iter().find(|r|r["id"]==12).unwrap();
        let mut blocked=row["actual"].clone();
        blocked["_combo"]["unresolved"]=json!(["invoice_number","amount_rub"]);
        apply(&mut blocked,None,Some(row["text"].as_str().unwrap()));
        assert_eq!(blocked["document_type"],"unknown");
        assert_eq!(blocked["_combo"]["unresolved"],json!(["amount_rub"]));
        let mut conflict=row["actual"].clone();
        conflict["_combo"]["methods"]["vision"]["invoice_number"]=json!("151AAB");
        apply(&mut conflict,None,Some(row["text"].as_str().unwrap()));
        assert_eq!(conflict["document_type"],"unknown");
        assert_eq!(conflict["invoice_number"],Value::Null);
        let mut veto=row["actual"].clone();
        veto["_combo"]["regex_conflict_veto"]=json!(true);
        apply(&mut veto,None,Some(row["text"].as_str().unwrap()));
        assert_eq!(veto["document_type"],"unknown");
    }

    #[test]
    fn basic_bank_scan_v5_actual_rapidocr_id10() {
        let initial=include_str!("../tests/fixtures/scan_v5_rapidocr/10.initial.txt");
        let retry=include_str!("../tests/fixtures/scan_v5_rapidocr/10.retry.txt");
        let supplier="260319187251";
        let payer=Some("3000011270");
        let expected=Bank{account:"40802810805000061351".into(),bik:"041203602".into(),corr:Some("30101810500000000602".into()),eks:None};
        for text in [initial,retry] {
            assert_eq!(unique_header_bank(ocr_candidates(text,supplier,payer)),Some(expected.clone()));
            // No reliance on a model bank answer; correct source evidence alone.
            let mut r=json!({"document_type":"invoice","supplier_inn":supplier,"payer_inn":payer,"supplier_account":null,"supplier_bik":null});
            assert!(!should_retry_scan(&r,None,Some(text)));
            apply(&mut r,None,Some(text));
            assert_eq!(r["supplier_account"],expected.account.as_str());
            assert_eq!(r["supplier_bik"],expected.bik.as_str());
            assert_eq!(r["supplier_corr_account"],expected.corr.as_deref().unwrap());
            assert_eq!(r["_combo"]["bank_recovery"]["status"],"verified");
            assert_eq!(r["document_type"],"invoice");
            assert!(candidates(text,supplier,payer,false).is_empty());
            assert!(ocr_candidates(&text.replace("40802810805000061351","40802810805000061352"),supplier,payer).is_empty());
            assert!(ocr_candidates(&text.replace("30101810500000000602","30101810500000000603"),supplier,payer).is_empty());
            assert!(ocr_candidates(text,"1234567890",payer).is_empty());
            assert!(ocr_candidates(&text.replace("041203602","041203602\nБИК 044525225"),supplier,payer).is_empty());
        }
        let buyer_only="Поставщик ИНН 260319187251\nПокупатель ИНН 3000011270\nБанк получателя\n5К\n041203602\nC4.№\n30101810500000000602\nC4.№\n40802810805000061351";
        assert!(ocr_candidates(buyer_only,supplier,payer).is_empty());
    }

    #[test]
    fn basic_bank_refuses_bad_checksum() {
        let mut r=json!({"document_type":"invoice","supplier_inn":"260319187251","payer_inn":"3000011270"});
        apply(&mut r,Some("Продавец ИНН 260319187251\nБИК 041203602\nРасч. счет 40802810805000061352"),None);
        assert_eq!(r["_combo"]["bank_recovery"]["status"],"unverified");
    }
}

#[cfg(test)]
#[test]
#[ignore = "requires local Ollama and OCR; exact saved AI requests; no AMQP or CRM"]
fn live_pdf_bank_weekly() { run_live_bank_weekly(None,"pdf-bank-weekly-results.json"); }

#[cfg(test)]
#[test]
#[ignore = "requires local Ollama and OCR; scan only; no AMQP or CRM"]
fn live_pdf_bank_scan_only() { run_live_bank_weekly(Some(48),"pdf-bank-scan-results.json"); }

#[cfg(test)]
fn run_live_bank_weekly(only: Option<u64>, report_file: &str) {
    use prost::Message;
    use ollama_service::wire::{AiRequest,AiResponse};
    use std::{path::Path, time::Instant};
    super::load_service_env().expect("load .env");
    assert_eq!(std::env::var("OLLAMA_PDF_MODE").ok().as_deref(),Some("combo"),"use COMBO for this test");
    let base=std::env::var("OLLAMA_URL").unwrap_or_else(|_|"http://127.0.0.1:11434".into());
    let model=std::env::var("OLLAMA_MODEL").unwrap_or_else(|_|"qwen3:4b-instruct".into());
    let fixtures: Value=serde_json::from_str(include_str!("../tests/fixtures/bank_weekly/expected.json")).unwrap();
    let dir=Path::new(env!("CARGO_MANIFEST_DIR"));
    let rt=tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let client=reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let mut rows=Vec::new();
    let total=Instant::now();
    for f in fixtures.as_array().unwrap() {
        let id=f["id"].as_u64().unwrap();
        if only.is_some_and(|x|x!=id) { continue; }
        let body=std::fs::read(dir.join("tests/fixtures/bank_weekly").join(format!("{id}.ai"))).expect("original Lisp AI request");
        let req=AiRequest::decode(body.as_slice()).expect("decode exact protobuf");
        let started=Instant::now();
        let resp=rt.block_on(super::handle_ai_request(&client,&base,&model,&req.request_id,&body,started));
        let resp=AiResponse::decode(resp.encode_to_vec().as_slice()).expect("response protobuf roundtrip");
        let v:Value=serde_json::from_str(&resp.content).unwrap_or(Value::Null);
        let multi_guard_ok=if id==48 {v["document_type"]=="unknown" && v["_combo"]["multi_invoice"]["status"]=="multiple_headers"} else {v["document_type"]=="invoice" && v["invoice_number"]==f["number"]};
        let ok=resp.success && multi_guard_ok && v["payer_inn"]==f["payer_inn"] && v["supplier_inn"]==f["supplier_inn"] && v["supplier_account"]==f["account"] && v["supplier_bik"]==f["bik"] && v["supplier_corr_account"]==f["corr"] && v["_combo"]["bank_recovery"]["treasury_eks"]==f["eks"] && v["_combo"]["bank_recovery"]["status"]=="verified";
        let row=json!({"item_id":id,"number":f["number"],"bank_ok":ok,"invoice_ready":v["document_type"]=="invoice","elapsed_ms":started.elapsed().as_millis(),"expected":f,"actual":v,"error":resp.error});
        println!("[BANK TEST] id={id} ok={ok} elapsed_ms={} decision={}",started.elapsed().as_millis(),row["actual"]["_combo"]["decision"]);
        rows.push(row);
    }
    let passed=rows.iter().filter(|r|r["bank_ok"]==true).count();
    let ready=rows.iter().filter(|r|r["invoice_ready"]==true).count();
    assert!(!rows.is_empty(),"no test cases selected");
    let report=json!({"passed":passed,"total":rows.len(),"invoice_ready":ready,"elapsed_ms":total.elapsed().as_millis(),"results":rows});
    let path=dir.join(report_file);
    std::fs::write(&path,serde_json::to_vec_pretty(&report).unwrap()).expect("write results");
    println!("[BANK TEST SUMMARY] {passed}/{} bank checks; {ready} invoice-ready; {}",report["total"],path.display());
    assert_eq!(passed,report["total"].as_u64().unwrap() as usize,"see {report_file}");
}


#[cfg(test)]
#[test]
#[ignore = "requires local OCR only; no Ollama or AMQP or CRM"]
fn live_pdf_bank_scan_ocr_only() {
    use prost::Message;
    use ollama_service::wire::AiRequest;
    let start=std::time::Instant::now();
    super::load_service_env().expect("load .env");
    let dir=std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let body=std::fs::read(dir.join("tests/fixtures/bank_weekly/48.ai")).unwrap();
    let req=AiRequest::decode(body.as_slice()).unwrap();
    let rt=tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let attempt=rt.block_on(ollama_service::pdf_input::prepare_bank_header_ocr(req.document_content.unwrap()));
    let mut r=json!({"document_type":"invoice","supplier_inn":"3015115916","payer_inn":"3000011270"});
    let report=match attempt {
        Ok(ocr)=> {
            apply_header_retry(&mut r,&ocr.text);
            let ok=r["supplier_account"]=="40702810606470000072" && r["supplier_bik"]=="044525411" && r["supplier_corr_account"]=="30101810145250000411";
            json!({"bank_ok":ok,"engine":ocr.engine,"ocr_text":ocr.text,"actual":r,"elapsed_ms":start.elapsed().as_millis()})
        },
        Err(e)=>json!({"bank_ok":false,"error":format!("{e:#}"),"elapsed_ms":start.elapsed().as_millis()}),
    };
    let path=dir.join("pdf-bank-scan-ocr-results.json");
    std::fs::write(&path,serde_json::to_vec_pretty(&report).unwrap()).unwrap();
    println!("[SCAN OCR TEST] {}",path.display());
    assert_eq!(report["bank_ok"],true,"see pdf-bank-scan-ocr-results.json");
}

#[cfg(test)]
#[test]
fn basic_bank_multi_v9_plan(){
    let t="--- PAGE 1 ---\nСчет № 11-24/26 от 9 декабря 2026 г.\n--- PAGE 2 ---\nСчет № 122-Ал от 9 декабря 2026 г.\nОснования Договор подряда 11-24/26 от 13.10.2026";
    let p=verified_split_plan(None,Some(t)).unwrap();
    assert_eq!(p["page_count"],2);assert_eq!(p["groups"][1]["invoice_date"],"2026-12-09");
    let mut v=json!({"document_type":"invoice"});guard_pdf_multiple_titles(&mut v,None,Some(t));
    assert_eq!(v["document_type"],"unknown");assert_eq!(v["_combo"]["multi_invoice"]["split_plan"],p);
    let repeated=t.replace("--- PAGE 2 ---","--- PAGE 2 ---\nСчет № 11-24/26 от 9 декабря 2026 г.\n--- PAGE 3 ---");
    assert_eq!(pdf_page_split_plan(&repeated).unwrap()["groups"][0]["last_page"],2);
    let missing=t.replace("--- PAGE 2 ---","--- PAGE 2 ---\nПродолжение\n--- PAGE 3 ---");assert!(pdf_page_split_plan(&missing).is_none());
    let conflict=t.replace("122-Ал","999");assert!(verified_split_plan(Some(t),Some(&conflict)).is_none());
    assert!(pdf_page_split_plan(&t.replace("9 декабря","32 декабря")).is_none());
    assert!(pdf_page_split_plan(&t.replace("--- PAGE 2 ---","--- PAGE 3 ---")).is_none());
    let actual=include_str!("../tests/fixtures/multi_invoice_48/combined_actual_ocr.txt");
    let plan=pdf_page_split_plan(actual).expect("actual two-invoice OCR");
    assert_eq!(plan["groups"][0]["invoice_number"],"11-24/26");
    assert_eq!(plan["groups"][1]["invoice_number"],"122-Ал");
}
