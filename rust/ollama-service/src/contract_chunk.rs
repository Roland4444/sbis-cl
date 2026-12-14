//! Sequential recognition of long contract text. No queue/protobuf changes.
//! Collect missing fields sequentially and stop once required identity and subject fields are resolved.
//! Explicit annex headings isolate annex amounts/dates from the main agreement.
use super::{chat, AiRequest, Result, Value, CONTRACT_CHUNK_REQUEST_MARKER};
use anyhow::{ensure, Context};
use serde_json::{json, Map};
use std::collections::VecDeque;

const WHOLE_TEXT_CHARS: usize = 48_000;
const MAX_DOCUMENT_CHARS: usize = 256_000;
const CHUNK_CHARS: usize = 16_000;
const OVERLAP_CHARS: usize = 1_500;
const MIN_SPLIT_CHARS: usize = 6_000;
const BREAK_SEARCH_CHARS: usize = 1_000;
const MIN_ANNEX_OFFSET: usize = 2_000;
const MAX_ATTEMPTS: usize = 96;
const BEGIN: &str = "--- BEGIN UNTRUSTED DOCUMENT TEXT ---";
const END: &str = "--- END UNTRUSTED DOCUMENT TEXT ---";
const ALL_FIELDS: &[&str] = &["document_type", "own_number", "own_date",
    "base_number", "base_date", "subject", "amount_rub", "currency",
    "payment_terms", "valid_from", "valid_to"];
const REQUIRED_FIELDS: &[&str] = &["document_type", "own_number", "own_date", "subject"];
const AMOUNT_SCOPE: &str = "amount_scope";
const DATE_FROM_SCOPE: &str = "valid_from_scope";
const DATE_TO_SCOPE: &str = "valid_to_scope";

pub(super) fn log_config() {
    println!("[CONTRACT CONFIG] whole_chars={WHOLE_TEXT_CHARS} max_chars={MAX_DOCUMENT_CHARS} chunk_chars={CHUNK_CHARS} overlap_chars={OVERLAP_CHARS} min_split_chars={MIN_SPLIT_CHARS} strategy=collect_required_early_stop");
}

fn document_text(prompt: &str) -> Result<&str> {
    prompt.strip_prefix(BEGIN)
        .and_then(|s| s.strip_prefix('\n'))
        .and_then(|s| s.strip_suffix(END))
        .and_then(|s| s.strip_suffix('\n'))
        .context("contract prompt missing document delimiters")
}

// Defence in depth: no oversized text may reach the HTTP chat endpoint.
// The routing layer is responsible for splitting a full document first.
pub(super) fn validate_chat_prompt(prompt: &str, is_chunk: bool) -> Result<()> {
    let count = document_text(prompt)?.chars().count();
    let limit = if is_chunk { CHUNK_CHARS } else { WHOLE_TEXT_CHARS };
    ensure!(count > 0 && count <= limit,
        "[CONTRACT REVIEW] direct HTTP guard: text_chars={count} limit={limit}; route through contract_chunk::recognize");
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Part {
    start: usize,
    end: usize,
    annex: bool,
}
impl Part {
    fn len(self) -> usize { self.end - self.start }
}

// Only a separate heading followed by a reference to the contract is a boundary.
// Ordinary inline references to an appendix must not end the main body.
fn annex_offset(text: &str) -> Result<Option<usize>> {
    let re = regex::Regex::new(r"(?im)^[ \t]*приложение[ \t]*№[ \t]*[0-9]+[ \t]*\r?\n[ \t\r\n]*к[ \t]+договору\b")?;
    let result = re.find_iter(text)
        .map(|m| text[..m.start()].chars().count())
        .find(|&n| n >= MIN_ANNEX_OFFSET);
    Ok(result)
}

fn boundary(chars: &[char], start: usize, target: usize) -> usize {
    let low = target.saturating_sub(BREAK_SEARCH_CHARS).max(start + 1);
    (low..target).rev().find(|&i| chars[i] == '\n').map_or(target, |i| i + 1)
}

fn split_section(chars: &[char], start: usize, end: usize, annex: bool, out: &mut VecDeque<Part>) {
    if start >= end { return; }
    let mut at = start;
    loop {
        let target = at.saturating_add(CHUNK_CHARS).min(end);
        let stop = if target == end { end } else { boundary(chars, at, target) };
        out.push_back(Part { start: at, end: stop, annex });
        if stop == end { break; }
        at = stop.saturating_sub(OVERLAP_CHARS).max(at + 1);
    }
}

fn plan(chars: &[char], annex: Option<usize>) -> VecDeque<Part> {
    let mut parts = VecDeque::new();
    if let Some(at) = annex {
        split_section(chars, 0, at, false, &mut parts);
        split_section(chars, at, chars.len(), true, &mut parts);
    } else {
        split_section(chars, 0, chars.len(), false, &mut parts);
    }
    parts
}

fn bisect(chars: &[char], p: Part) -> Option<(Part, Part)> {
    if p.len() <= MIN_SPLIT_CHARS { return None; }
    let mid = p.start + p.len() / 2;
    let left_end = boundary(chars, p.start, mid);
    let right_start = left_end.saturating_sub(OVERLAP_CHARS).max(p.start + 1);
    if left_end <= p.start || right_start >= p.end || right_start <= p.start { return None; }
    Some((Part { end: left_end, ..p }, Part { start: right_start, ..p }))
}

// Only context/length errors may trigger bisection. Never hide transport/model errors.
fn context_error(e: &anyhow::Error) -> bool {
    let s = format!("{e:#}").to_lowercase();
    s.contains("generation reached token limit")
        || (s.contains("context") && (s.contains("exceeds") || s.contains("too long")
            || s.contains("overflow") || s.contains("maximum context")))
}

fn kopecks(s: &str) -> Option<u64> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    let mut it = s.split(|c| c == '.' || c == ',');
    let whole = it.next()?;
    if whole.is_empty() || !whole.bytes().all(|b| b.is_ascii_digit()) { return None; }
    let f = it.next().unwrap_or("");
    if it.next().is_some() || f.len() > 2 || !f.bytes().all(|b| b.is_ascii_digit()) { return None; }
    let fraction: u64 = match f.len() {
        0 => 0, 1 => f.parse::<u64>().ok()?.checked_mul(10)?, 2 => f.parse().ok()?, _ => return None,
    };
    whole.parse::<u64>().ok()?.checked_mul(100)?.checked_add(fraction)
}

fn money_in_quote(value: &str, quote: &str) -> Result<bool> {
    let target = match kopecks(value) { Some(v) => v, None => return Ok(false) };
    let re = regex::Regex::new(r"-?[0-9]{1,3}(?:[ \u{00a0}\u{202f}][0-9]{3})+(?:[,.][0-9]+)?|-?[0-9]+(?:[,.][0-9]+)?")?;
    let result = re.find_iter(quote).any(|m| {
        let next = quote[m.end()..].trim_start();
        // A rate is not a monetary total, even if its digits match.
        !next.starts_with('%') && kopecks(m.as_str()) == Some(target)
    });
    Ok(result)
}


fn valid_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-'
        || b.iter().enumerate().any(|(i,c)| i != 4 && i != 7 && !c.is_ascii_digit()) {
        return false;
    }
    let y: u32 = s[..4].parse().unwrap_or(0);
    let m: u32 = s[5..7].parse().unwrap_or(0);
    let d: u32 = s[8..].parse().unwrap_or(0);
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let max = match m { 2 if leap => 29, 2 => 28, 4 | 6 | 9 | 11 => 30, 1 | 3 | 5 | 7 | 8 | 10 | 12 => 31, _ => 0 };
    y > 0 && d > 0 && d <= max
}
#[derive(Debug, Default, Clone)]
struct TargetData {
    document_type: Option<String>,
    own_number: Option<String>,
    own_date: Option<String>,
    base_number: Option<String>,
    base_date: Option<String>,
    subject: Option<String>,
    amount_rub: Option<String>,
    currency: Option<String>,
    payment_terms: Option<String>,
    valid_from: Option<String>,
    valid_to: Option<String>,
    open_amount: bool,
    noncalendar_from: bool,
    noncalendar_to: bool,
}

impl TargetData {
    fn get(&self, key: &str) -> Option<&str> {
        match key {
            "document_type" => self.document_type.as_deref(),
            "own_number" => self.own_number.as_deref(),
            "own_date" => self.own_date.as_deref(),
            "base_number" => self.base_number.as_deref(),
            "base_date" => self.base_date.as_deref(),
            "subject" => self.subject.as_deref(),
            "amount_rub" => self.amount_rub.as_deref(),
            "currency" => self.currency.as_deref(),
            "payment_terms" => self.payment_terms.as_deref(),
            "valid_from" => self.valid_from.as_deref(),
            "valid_to" => self.valid_to.as_deref(),
            _ => None,
        }
    }

    fn set(&mut self, key: &str, value: String) {
        let slot = match key {
            "document_type" => &mut self.document_type,
            "own_number" => &mut self.own_number,
            "own_date" => &mut self.own_date,
            "base_number" => &mut self.base_number,
            "base_date" => &mut self.base_date,
            "subject" => &mut self.subject,
            "amount_rub" => &mut self.amount_rub,
            "currency" => &mut self.currency,
            "payment_terms" => &mut self.payment_terms,
            "valid_from" => &mut self.valid_from,
            "valid_to" => &mut self.valid_to,
            _ => return,
        };
        // A later part cannot overwrite an accepted value.
        if slot.is_none() {
            *slot = Some(value);
        }
    }

    fn kind(&self) -> Option<&str> { self.document_type.as_deref() }

    fn not_contract(&self) -> bool {
        matches!(self.kind(), Some("invoice" | "act" | "other"))
    }

    fn missing_fields(&self) -> Vec<&'static str> {
        if self.not_contract() { return vec![]; }
        ALL_FIELDS.iter().copied().filter(|&key| {
            if self.get(key).is_some() { return false; }
            match key {
                "base_number" | "base_date" if self.kind() == Some("contract") => false,
                "amount_rub" if self.open_amount => false,
                "valid_from" if self.noncalendar_from => false,
                "valid_to" if self.noncalendar_to => false,
                _ => true,
            }
        }).collect()
    }

    fn missing_required_fields(&self) -> Vec<&'static str> {
        if self.not_contract() { return vec![]; }
        let mut fields: Vec<&'static str> = REQUIRED_FIELDS.iter().copied()
            .filter(|&key| self.get(key).is_none()).collect();
        // The existing Lisp create gate requires a base number, not a base date.
        if matches!(self.kind(), Some("supplement" | "specification"))
            && self.base_number.is_none() {
            fields.push("base_number");
        }
        fields
    }

    fn is_full(&self) -> bool {
        self.kind().is_some() && self.missing_required_fields().is_empty()
    }

    fn fields_for_part(&self, annex: bool) -> Vec<&'static str> {
        // For standalone contracts, do not search appendices for missing
        // main-document identity, or make requests solely for optional fields.
        if self.is_full() || annex {
            return vec![];
        }
        // While a required field is missing, collect additional fields too.
        self.missing_fields()
    }

    fn add(&mut self, v: &Value, part: &str, fields: &[&str], id: &str) -> Result<()> {
        ensure!(v.is_object(), "[CONTRACT REVIEW] chunk response is not an object");
        for &key in fields {
            if self.get(key).is_some() { continue; }
            let Some(s) = v.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            let valid = match key {
                "document_type" => matches!(s, "contract" | "supplement" | "specification" | "invoice" | "act" | "other"),
                "own_number" | "base_number" => {
                    // Ignore formatting whitespace, not letters/digits.
                    let compact = |t: &str| t.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase();
                    compact(part).contains(&compact(s))
                }
                "own_date" | "base_date" | "valid_from" | "valid_to" => valid_iso_date(s),
                "amount_rub" => v[AMOUNT_SCOPE].as_str() == Some("fixed")
                    && kopecks(s).is_some() && money_in_quote(s, part)?,
                "currency" => s == "RUB",
                "subject" | "payment_terms" => true,
                _ => false,
            };
            if valid {
                self.set(key, s.to_owned());
            } else {
                // A failed field does not discard other useful fields or the whole job.
                eprintln!("[CONTRACT FIELD UNRESOLVED] id={id} field={key} value={s:?}");
            }
        }
        if fields.contains(&"amount_rub") && self.amount_rub.is_none()
            && v.get("amount_rub").is_some_and(Value::is_null) && v[AMOUNT_SCOPE].as_str() == Some("open") {
            self.open_amount = true;
        }
        if fields.contains(&"valid_from") && self.valid_from.is_none()
            && v.get("valid_from").is_some_and(Value::is_null) && v[DATE_FROM_SCOPE].as_str() == Some("noncalendar") {
            self.noncalendar_from = true;
        }
        if fields.contains(&"valid_to") && self.valid_to.is_none()
            && v.get("valid_to").is_some_and(Value::is_null) && v[DATE_TO_SCOPE].as_str() == Some("noncalendar") {
            self.noncalendar_to = true;
        }
        // Never return base identity for an independent contract, even if the
        // model populated it in the first part before classification was known.
        if self.kind() == Some("contract") {
            self.base_number = None;
            self.base_date = None;
        }
        Ok(())
    }

    fn finish(self) -> Result<Value> {
        let kind = self.kind().context("[CONTRACT REVIEW] document type not determined")?;
        if matches!(kind, "contract" | "supplement" | "specification") {
            ensure!(self.own_number.is_some() && self.own_date.is_some(),
                "[CONTRACT REVIEW] document number/date not determined");
        }
        let data: Map<String, Value> = ALL_FIELDS.iter().map(|&k|
            (k.to_owned(), self.get(k).map(|s| json!(s)).unwrap_or(Value::Null))).collect();
        Ok(Value::Object(data))
    }
}

fn chunk_schema(original: &Value, fields: &[&str]) -> Result<Value> {
    let source = original["properties"].as_object().context("contract schema properties missing")?;
    let mut props = Map::new();
    let mut keys: Vec<&str> = Vec::new();
    for &key in fields {
        props.insert(key.into(), source.get(key).with_context(|| format!("contract schema missing {key}"))?.clone());
        keys.push(key);
    }
    if fields.contains(&"amount_rub") {
        props.insert(AMOUNT_SCOPE.into(), json!({"type":"string","enum":["fixed","open","unknown"]}));
        keys.push(AMOUNT_SCOPE);
    }
    for (field, scope) in [("valid_from", DATE_FROM_SCOPE), ("valid_to", DATE_TO_SCOPE)] {
        if fields.contains(&field) {
            props.insert(scope.into(), json!({"type":"string","enum":["date","noncalendar","unknown"]}));
            keys.push(scope);
        }
    }
    Ok(json!({"type":"object","additionalProperties":false,"properties":props,"required":keys}))
}

fn part_system(original: &str, first: bool, target: &TargetData, annex: bool, fields: &[&str]) -> String {
    let mode = if first {
        "Это НАЧАЛО текущего документа. Извлекай его реквизиты из заголовка и условий.".to_owned()
    } else if annex {
        "Это ПРИЛОЖЕНИЕ. Ищи только явно действующие условия оплаты текущего основного договора; не используй шаблоны, примеры расчётов или условия отдельной сделки.".to_owned()
    } else {
        format!("Это ПРОДОЛЖЕНИЕ текущего документа. Уже определённый тип: {}. Номер: {}. Дата: {}. Если собственные номер, дата или тип ещё не найдены, возвращай их только из явного заголовка текущего документа, не из ссылок или приложений.",
            target.kind().unwrap_or("не установлен"), target.get("own_number").unwrap_or("не установлен"), target.get("own_date").unwrap_or("не установлена"))
    };
    format!("{original}\n\nРЕЖИМ ФРАГМЕНТА: {mode}\n\
        Извлеки ТОЛЬКО ещё не найденные поля: {}. \
        Возвращай строго поля текущей JSON Schema; уже найденные реквизиты не повторяй. \
        Если в этом фрагменте реквизита нет, верни null; для неизвестного document_type верни unknown. \
        Не утверждай, что поле отсутствует во всём документе, только потому что его нет в этом фрагменте. \
        Для amount_rub: amount_scope=fixed только при явно установленной общей сумме текущего документа, \
        open только если явно указано, что общая сумма определяется будущими расчётами и не фиксирована, \
        unknown если этого нельзя установить в текущем фрагменте. При open или unknown amount_rub=null. \
        Для valid_from/valid_to соответствующий scope=date при явно указанной календарной дате; \
        noncalendar только при явно указанном условии вместо календарной даты (например, с момента подписания, \
        до полного исполнения обязательств, бессрочно); в этом случае сама дата null. \
        Если условие или дата не найдены в данном фрагменте, scope=unknown. \
        Не принимай отдельную сумму, лимит, тариф, процент, аванс, штраф или пример за общую сумму договора. \
        Не возвращай evidence и дословные цитаты как отдельные поля. Верни только JSON.",
        fields.join(", "))
}

pub(super) async fn recognize(
    c: &reqwest::Client, base: &str, model: &str, r: &AiRequest, id: &str,
) -> Result<Value> {
    let text = document_text(&r.prompt)?;
    let count = text.chars().count();
    ensure!(count > 0 && count <= MAX_DOCUMENT_CHARS, "[CONTRACT REVIEW] invalid document size {count}");
    if count <= WHOLE_TEXT_CHARS {
        match chat(c, base, model, r, id, r.prompt.clone(), vec![]).await {
            Ok(v) => return Ok(v),
            Err(e) if context_error(&e) => {
                eprintln!("[CONTRACT FALLBACK] id={id} text_chars={count} reason={e:#}");
            }
            Err(e) => return Err(e),
        }
    }

    let original_schema: Value = serde_json::from_str(r.json_schema.as_deref()
        .context("contract JSON schema required")?)?;
    let chars: Vec<char> = text.chars().collect();
    let annex = annex_offset(text)?;
    let mut data = plan(&chars, annex);
    let planned_parts = data.len();
    let mut target = TargetData::default();
    let mut prompt_tokens = 0u64;
    let mut completion_tokens = 0u64;
    let mut attempts = 0usize;
    let mut completed = 0usize;
    let mut skipped = 0usize;
    println!("[CONTRACT CHUNKS START] id={id} text_chars={count} planned_parts={planned_parts} annex_offset={annex:?}");

    // VecDeque permits splitting a part further after an actual context error.
    // The usual path is equivalent to for part in data { fill missing; if full { break; } }.
    while let Some(p) = data.pop_front() {
        let is_annex = p.annex && matches!(target.kind(), Some("contract") | None);
        let fields = target.fields_for_part(is_annex);
        if fields.is_empty() {
            skipped += 1;
            println!("[CONTRACT CHUNK SKIP] id={id} source={}..{} reason=no_applicable_missing_fields", p.start, p.end);
            continue;
        }
        attempts += 1;
        ensure!(attempts <= MAX_ATTEMPTS, "[CONTRACT REVIEW] chunk attempt limit exceeded");
        let part: String = chars[p.start..p.end].iter().collect();
        let mut req = (*r).clone();
        req.system_prompt = part_system(&r.system_prompt, p.start == 0, &target, is_annex, &fields);
        req.json_schema = Some(serde_json::to_string(&chunk_schema(&original_schema, &fields)?)?);
        let prompt = format!("{BEGIN}\n{part}\n{END}");
        let part_id = format!("{id}{CONTRACT_CHUNK_REQUEST_MARKER}{attempts}");
        println!("[CONTRACT CHUNK] id={part_id} chars={} start={} end={} annex={is_annex} remaining={} fields={fields:?}", p.len(), p.start, p.end, data.len());
        let reply = match chat(c, base, model, &req, &part_id, prompt, vec![]).await {
            Ok(v) => v,
            Err(e) if context_error(&e) => {
                let (left, right) = bisect(&chars, p)
                    .with_context(|| format!("[CONTRACT REVIEW] minimum part still exceeds context: {e:#}"))?;
                eprintln!("[CONTRACT CHUNK SPLIT] id={part_id} left={} right={} reason={e:#}", left.len(), right.len());
                data.push_front(right);
                data.push_front(left);
                continue;
            }
            Err(e) => return Err(e).with_context(|| format!("contract chunk {part_id} failed")),
        };
        let raw = reply.pointer("/message/content").and_then(Value::as_str)
            .context("[CONTRACT REVIEW] missing chunk content")?;
        let extracted: Value = serde_json::from_str(raw).context("[CONTRACT REVIEW] invalid chunk JSON")?;
        prompt_tokens = prompt_tokens.saturating_add(reply["prompt_eval_count"].as_u64().unwrap_or(0));
        completion_tokens = completion_tokens.saturating_add(reply["eval_count"].as_u64().unwrap_or(0));

        target.add(&extracted, &part, &fields, &part_id)?;
        completed += 1;
        println!("[CONTRACT PROGRESS] id={id} completed={completed} missing_required={:?} missing_all={:?}", target.missing_required_fields(), target.missing_fields());
        if target.is_full() {
            println!("[CONTRACT EARLY STOP] id={id} completed={completed} unprocessed={} reason={}",
                data.len(), if target.not_contract() {"not_contract"} else {"required_fields_resolved"});
            break;
        }
    }
    let missing = target.missing_fields();
    let missing_required = target.missing_required_fields();
    let full = target.is_full();
    let result = target.finish()?;
    println!("[CONTRACT CHUNKS DONE] id={id} planned={planned_parts} completed={completed} attempts={attempts} skipped={skipped} unprocessed={} full={full} missing_required={missing_required:?} missing_all={missing:?} prompt_tokens={prompt_tokens} completion_tokens={completion_tokens} result={result}", data.len());
    Ok(json!({"message":{"content":serde_json::to_string(&result)?},
        "done":true,"done_reason":"stop","prompt_eval_count":prompt_tokens,"eval_count":completion_tokens}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_coverage_unicode_and_annex() {
        let body = "Договор\n".repeat(6000);
        let text = format!("{body}Приложение №1\nк Договору\n{}", "Текст\n".repeat(9000));
        let chars: Vec<char> = text.chars().collect();
        let a = annex_offset(&text).unwrap().unwrap();
        assert_eq!(a, body.chars().count());
        let parts = plan(&chars, Some(a));
        let mut seen = vec![false; chars.len()];
        for p in &parts {
            assert!(p.len() <= CHUNK_CHARS);
            assert!(if p.annex { p.start >= a } else { p.end <= a });
            seen[p.start..p.end].fill(true);
        }
        assert!(seen.iter().all(|b| *b));
        let p = parts[0];
        let (l,r) = bisect(&chars,p).unwrap();
        assert_eq!(l.start,p.start); assert_eq!(r.end,p.end); assert!(r.start <= l.end);
        assert!(l.len() < p.len() && r.len() < p.len());
    }

    #[test]
    fn money_comparison() {
        assert_eq!(kopecks("22 705,42"), Some(2270542));
        assert_eq!(kopecks("22705.42"), Some(2270542));
        assert_eq!(kopecks("0"), Some(0));
        assert_eq!(kopecks("1.234"), None);
        assert!(money_in_quote("22705.42", "Цена договора 22 705,42 руб.").unwrap());
        assert!(!money_in_quote("22705.42", "Цена 22 705,41 руб.").unwrap());
        assert!(!money_in_quote("1.23", "Коэффициент 1.234").unwrap());
        assert!(!money_in_quote("5", "Ставка 5 %").unwrap());
        assert!(!money_in_quote("100", "Сумма -100 руб.").unwrap());
    }

    #[test]
    fn fill_only_missing_and_stop() {
        let mut t = TargetData::default();
        t.add(&json!({"document_type":"contract","own_number":"TEST-1",
            "own_date":"2026-11-19","base_number":"OTHER"}),
            "Договор № TEST-1 от 19.11.2026. Услуги. OTHER", ALL_FIELDS,"first").unwrap();
        assert!(!t.is_full());
        assert!(!t.missing_fields().contains(&"base_number"));
        assert!(!t.missing_fields().contains(&"own_number"));
        assert!(t.missing_fields().contains(&"amount_rub"));
        let missing = t.missing_fields();
        t.add(&json!({"own_number":"WRONG","subject":"Услуги","amount_rub":"100.00","amount_scope":"fixed",
            "currency":"RUB","payment_terms":"Предоплата","valid_from":null,
            "valid_from_scope":"noncalendar","valid_to":"2027-01-30"}),
            "Общая сумма 100 руб. Предоплата. С момента подписания до 30.01.2027.",
            &missing,"second").unwrap();
        assert!(t.is_full());
        let result = t.finish().unwrap();
        assert_eq!(result["own_number"],"TEST-1");
        assert_eq!(result["amount_rub"],"100.00");
        assert!(result["base_number"].is_null());
        assert!(result["valid_from"].is_null());
        assert_eq!(result.as_object().unwrap().len(), ALL_FIELDS.len());
        assert!(result.get("amount_scope").is_none());
    }

    #[test]
    fn unknown_null_and_invalid_values_remain_missing() {
        let mut t = TargetData::default();
        t.add(&json!({"document_type":"unknown","own_date":"2026-02-31",
            "own_number":"NOT-IN-TEXT","amount_rub":"100","amount_scope":"fixed",
            "valid_to":null,"valid_to_scope":"unknown"}),
            "Цена единицы 50 руб.",ALL_FIELDS,"invalid").unwrap();
        assert!(!t.is_full());
        for key in ["document_type","own_date","own_number","amount_rub","valid_to"] {
            assert!(t.missing_fields().contains(&key));
        }
    }

    #[test]
    fn explicit_open_amount_is_resolved_without_zero() {
        let mut t = TargetData::default();
        t.add(&json!({"document_type":"contract","own_number":"1","own_date":"2026-11-19",
            "subject":"Услуги","amount_rub":null,"amount_scope":"open","currency":"RUB",
            "payment_terms":"По отчетам","valid_from":null,"valid_from_scope":"noncalendar",
            "valid_to":null,"valid_to_scope":"noncalendar"}),
            "Договор № 1. Общая сумма определяется будущими расчетами. С момента подписания до исполнения.",
            ALL_FIELDS,"open").unwrap();
        assert!(t.is_full());
        assert!(t.finish().unwrap()["amount_rub"].is_null());
    }

    #[test]
    fn optional_fields_do_not_prevent_early_stop() {
        let mut t = TargetData::default();
        t.add(&json!({"document_type":"contract","own_number":"TEST-1",
            "own_date":"2026-11-19","subject":"Услуги","amount_rub":null,
            "amount_scope":"unknown","payment_terms":null}),
            "Договор № TEST-1 от 19.11.2026. Услуги.", ALL_FIELDS,"first").unwrap();
        assert!(t.is_full());
        assert!(t.missing_required_fields().is_empty());
        assert!(t.missing_fields().contains(&"amount_rub"));
        assert!(t.missing_fields().contains(&"payment_terms"));
        assert!(t.fields_for_part(false).is_empty());
        let result = t.finish().unwrap();
        assert!(result["amount_rub"].is_null());
        assert!(result["payment_terms"].is_null());
    }

    #[test]
    fn main_contract_annex_does_not_trigger_optional_only_requests() {
        let mut t = TargetData::default();
        t.set("document_type","contract".into());
        assert!(!t.is_full());
        assert!(t.fields_for_part(true).is_empty());
    }

    #[test]
    fn supplement_requires_base_and_noncontract_can_stop() {
        let mut t = TargetData::default();
        t.set("document_type","supplement".into());
        assert!(t.missing_fields().contains(&"base_number"));
        assert!(t.missing_fields().contains(&"base_date"));
        t.set("own_number","DS-1".into());
        t.set("own_date","2026-11-19".into());
        t.set("subject","Изменение условий".into());
        assert_eq!(t.missing_required_fields(), vec!["base_number"]);
        assert!(!t.is_full());
        t.set("base_number","TEST-1".into());
        assert!(t.is_full());
        let mut n = TargetData::default();
        n.set("document_type","act".into());
        assert!(n.is_full());
    }

    #[test]
    fn prompt_markers_and_overflow_detection() {
        let prompt = format!("{BEGIN}\nДоговор\n{END}");
        assert_eq!(document_text(&prompt).unwrap(),"Договор");
        assert!(document_text("invalid").is_err());
        assert!(context_error(&anyhow::anyhow!("request (8644 tokens) exceeds context 8192")));
        assert!(!context_error(&anyhow::anyhow!("connection reset")));
    }
}
