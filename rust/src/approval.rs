//! W5 step 4: the finite grammars of confirmation and approval.
//!
//! A user message is read whole, never an excerpt the agent chose. Four
//! questions are answered here, each by a small fixed table, none by
//! understanding the words:
//!
//! - is the message exactly a `confirm <task> sha256:<digest>` command (D2);
//! - is the message exactly an approval (`同意`, `approve this`, …) (D4);
//! - is the message an answer (`好的，…`, `OK`, `不同意…`) that cannot on its own
//!   support registering any content as the user's requirement (T1);
//! - does one clause of the message state a numeric limit in a fixed template,
//!   so that the agent's registration of exactly that clause is the user's
//!   (the numeric exception, §41).
//!
//! Identification of an answer runs on a stripped copy of the text; sources,
//! quotes and effects are always checked on the original.

use crate::boundary_map;

/// Words that may begin an answer (R). English entries match whole words.
const ANSWER_PREFIX: [&str; 33] = [
    "同意",
    "批准",
    "approve",
    "approved",
    "好的",
    "好",
    "可以",
    "行",
    "没问题",
    "嗯",
    "对",
    "是的",
    "照办",
    "就这样",
    "按建议",
    "照此",
    "ok",
    "okay",
    "yes",
    "yep",
    "sure",
    "fine",
    "lgtm",
    "continue",
    "继续",
    "go ahead",
    "proceed",
    "do it",
    "没错",
    "可",
    "成",
    "妥",
    "准",
];

/// Negation and condition wrappers (N).
const WRAPPER: [&str; 13] = [
    "不", "别", "先不", "但", "但是", "不过", "除非", "如果", "unless", "but", "if", "not", "don't",
];

/// Words that point back at the proposal itself (P): no instruction of their own.
const BACK_REFERENCE: [&str; 16] = [
    "上述",
    "以上",
    "刚才",
    "那些",
    "那条",
    "这条",
    "该建议",
    "建议",
    "按你说的",
    "照你说的",
    "as proposed",
    "as discussed",
    "above",
    "that one",
    "this one",
    "your proposal",
];

/// Politeness prefixes stripped once at the start of a clause.
const POLITE: [&str; 4] = ["请", "麻烦", "please", "pls"];

/// Connectors stripped once at the start of a clause (quote matching).
const CONNECTOR: [&str; 7] = ["and", "also", "then", "并且", "另外", "然后", "还有"];

/// Units of the numeric exception, exactly as written (no case folding).
const UNITS: [&str; 18] = [
    "天", "小时", "分钟", "次", "个", "CNY", "元", "USD", "%", "KB", "MB", "GB", "day", "days",
    "hour", "hours", "min", "times",
];

/// Objects of the numeric exception.
const OBJECT_ZH: [&str; 4] = ["上限", "预算", "工期", "超时"];
const OBJECT_EN: [&str; 4] = ["limit", "budget", "duration", "timeout"];

fn is_ascii_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '\''
}

/// Does `text` start with `word`; an ASCII word must end at a word boundary.
fn starts_with_word(text: &str, word: &str) -> bool {
    let Some(rest) = text.strip_prefix(word) else {
        return false;
    };
    if word.is_ascii() {
        !rest.starts_with(is_ascii_word_char)
    } else {
        true
    }
}

fn strip_prefix_word<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    starts_with_word(text, word).then(|| text[word.len()..].trim_start())
}

/// The identification view: lowercase, punctuation, whitespace and
/// politeness words removed. Used only to decide whether a message is an
/// answer; never for sources, quotes or effects.
fn identification_view(text: &str) -> String {
    let lower = text.to_lowercase();
    let mut out = String::new();
    for c in lower.chars() {
        // Separators must not join English tokens ("Yes,keep" is an answer,
        // not the ordinary word "yeskeep"). This is never the quote view.
        if c.is_whitespace()
            || c.is_ascii_punctuation()
            || "，。！？、；：（）「」『』“”‘’…".contains(c)
        {
            if !out.ends_with(' ') {
                out.push(' ');
            }
            continue;
        }
        out.push(c);
    }
    for polite in POLITE {
        out = out.replace(polite, "");
    }
    out.trim().to_owned()
}

/// Is `text` (identification view) an answer: it begins with an R word, or
/// with an N wrapper followed by an R word within 16 characters.
fn view_is_answer(view: &str) -> bool {
    if ANSWER_PREFIX.iter().any(|w| starts_with_word(view, w)) {
        return true;
    }
    for wrapper in WRAPPER {
        if let Some(rest) = view.strip_prefix(wrapper) {
            let window: String = rest.chars().take(16).collect();
            if ANSWER_PREFIX.iter().any(|w| window.contains(w)) {
                return true;
            }
        }
    }
    false
}

/// Is `view` made only of R, P and N words (an excerpt of an answer).
fn view_only_answer_words(view: &str) -> bool {
    let mut rest = view;
    if rest.is_empty() {
        return false;
    }
    while !rest.is_empty() {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        let mut matched = false;
        for w in ANSWER_PREFIX
            .iter()
            .chain(BACK_REFERENCE.iter())
            .chain(WRAPPER.iter())
        {
            if let Some(r) = rest.strip_prefix(w) {
                rest = r;
                matched = true;
                break;
            }
        }
        if !matched {
            return false;
        }
    }
    true
}

/// T1: the message is an answer source (set B): on its own it supports no
/// registration of the user's requirement, boundary or lift. `quote` is what
/// the agent cited; an excerpt made only of answer words is an answer too.
pub fn is_answer_source(message: &str, quote: Option<&str>) -> bool {
    let view = identification_view(message);
    if view_is_answer(&view) {
        return true;
    }
    quote.is_some_and(|q| view_only_answer_words(&identification_view(q)))
}

/// One line, optional please/请, one final period; lowercased for English.
fn whole_message(text: &str) -> Option<String> {
    let text = text.trim();
    if text.contains(['\n', '\r', '\u{2028}', '\u{2029}']) {
        return None;
    }
    let lower = text.to_lowercase();
    let t = lower
        .strip_suffix('.')
        .or_else(|| lower.strip_suffix('。'))
        .unwrap_or(&lower)
        .trim_end();
    let t = t
        .strip_prefix("please ")
        .or_else(|| t.strip_prefix('请'))
        .unwrap_or(t)
        .trim_start();
    Some(t.to_owned())
}

/// D4: the message is exactly an approval (set A, §33.2): 同意 / 批准 /
/// approve / approved, 按建议 + one action, 同意这条, approve this. Nothing
/// else: no condition, path, number, quote marks or second line.
pub fn is_approval(message: &str) -> bool {
    let Some(t) = whole_message(message) else {
        return false;
    };
    if matches!(
        t.as_str(),
        "同意" | "批准" | "approve" | "approved" | "同意这条" | "approve this"
    ) {
        return true;
    }
    ["冻结", "合并", "执行", "实施"]
        .iter()
        .any(|a| t == format!("按建议{a}"))
}

/// D2: the message is exactly `confirm <task> sha256:<64 hex>` (or 确认);
/// returns (task, digest).
pub fn confirm_command(message: &str) -> Option<(String, String)> {
    let t = whole_message(message)?;
    let rest = t
        .strip_prefix("confirm")
        .filter(|r| r.starts_with(char::is_whitespace))
        .or_else(|| t.strip_prefix("确认"))?
        .trim_start();
    let mut parts = rest.split_whitespace();
    let task = parts.next()?;
    let digest = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let hex = digest.strip_prefix("sha256:")?;
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    if task.is_empty() || !task.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    Some((task.to_owned(), digest.to_owned()))
}

/// SR-6b-2b: the message is exactly `confirm settlement <task> sha256:<64
/// hex>` (or 确认结清); returns (task, digest). `confirm_command` never reads
/// such a message as a confirmation: its task and digest do not parse.
pub fn settle_command(message: &str) -> Option<(String, String)> {
    let t = whole_message(message)?;
    let rest = t
        .strip_prefix("confirm settlement")
        .filter(|r| r.starts_with(char::is_whitespace))
        .or_else(|| t.strip_prefix("确认结清"))?
        .trim_start();
    confirm_command(&format!("confirm {rest}"))
}

/// One lexical unit of a numeric instruction, compared exactly except where
/// the template says otherwise (ASCII case of English grammar words and
/// English objects).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NumericInstruction {
    pub template: &'static str,
    pub object: Option<String>,
    pub number: String,
    pub unit: String,
}

fn number_token(s: &str) -> Option<&str> {
    let b = s.as_bytes();
    if b.is_empty() || !b[0].is_ascii_digit() {
        return None;
    }
    let mut i = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    if b[0] == b'0' && i > 1 {
        return None;
    }
    if i < b.len() && b[i] == b'.' {
        if i + 1 < b.len()
            && b[i + 1].is_ascii_digit()
            && (i + 2 == b.len() || !b[i + 2].is_ascii_digit())
        {
            i += 2;
        } else {
            return None;
        }
    }
    Some(&s[..i])
}

/// `<number><unit>` with optional whitespace between; the whole of `s`.
fn number_unit(s: &str) -> Option<(String, String)> {
    let s = s.trim();
    let n = number_token(s)?;
    let rest = s[n.len()..].trim_start();
    UNITS
        .iter()
        .find(|u| rest == **u)
        .map(|u| (n.to_owned(), (*u).to_owned()))
}

/// The clause normalized for template matching: one leading connector, then
/// one politeness prefix, then one trailing terminator, trimmed. The
/// original text is kept by the caller; this is only a view.
pub fn normalized_clause(clause: &str) -> String {
    let mut t = clause.trim();
    for c in CONNECTOR {
        if let Some(r) = strip_prefix_word(t, c) {
            t = r;
            break;
        }
    }
    for p in POLITE {
        if let Some(r) = strip_prefix_word(t, p) {
            t = r;
            break;
        }
    }
    let t = t
        .strip_suffix(['.', '。', '!', '！', '?', '？', ';', '；', ',', '，'])
        .unwrap_or(t)
        .trim();
    t.to_owned()
}

/// §41.2: the clause is exactly one numeric instruction template.
pub fn numeric_instruction(clause: &str) -> Option<NumericInstruction> {
    let t = normalized_clause(clause);
    if t.is_empty() || t.contains(['\n', '\r']) {
        return None;
    }
    // Chinese templates: whitespace is allowed only between lexical units,
    // never inside an object, a number or a unit.
    fn ws(r: &str) -> &str {
        r.trim_start_matches([' ', '\t'])
    }
    fn eat(r: &str, tok: &str) -> Option<String> {
        ws(r).strip_prefix(tok).map(|x| x.to_owned())
    }
    let eat_object = |r: &str| -> Option<(String, String)> {
        OBJECT_ZH
            .iter()
            .find_map(|o| eat(r, o).map(|rest| ((*o).to_owned(), rest)))
    };
    let eat_nu = |r: &str| -> Option<(String, String)> {
        let r = ws(r);
        let n = number_token(r)?;
        let after = ws(&r[n.len()..]);
        let unit = UNITS.iter().find(|u| after.starts_with(*u))?;
        ws(&after[unit.len()..])
            .is_empty()
            .then(|| (n.to_owned(), (*unit).to_owned()))
    };
    if let Some(rest) = eat(&t, "把") {
        let (object, after) = eat_object(&rest)?;
        for (verb, template) in [
            ("改成", "把O改成VU"),
            ("改为", "把O改为VU"),
            ("调为", "把O调为VU"),
        ] {
            if let Some(after) = eat(&after, verb) {
                let (number, unit) = eat_nu(&after)?;
                return Some(NumericInstruction {
                    template,
                    object: Some(object),
                    number,
                    unit,
                });
            }
        }
        return None;
    }
    for (word, template) in [
        ("最多", "最多VU"),
        ("上限改成", "上限改成VU"),
        ("上限", "上限VU"),
    ] {
        if let Some(after) = eat(&t, word) {
            // `上限` is also an object: `上限 最多 7 天` is the object form below.
            if let Some((number, unit)) = eat_nu(&after) {
                return Some(NumericInstruction {
                    template,
                    object: None,
                    number,
                    unit,
                });
            }
            if word == "上限" {
                break;
            }
            return None;
        }
    }
    if let Some((object, after)) = eat_object(&t) {
        for (word, template) in [
            ("最多", "O最多VU"),
            ("不超过", "O不超过VU"),
            ("上限", "O上限VU"),
        ] {
            if let Some(after) = eat(&after, word) {
                let (number, unit) = eat_nu(&after)?;
                return Some(NumericInstruction {
                    template,
                    object: Some(object),
                    number,
                    unit,
                });
            }
        }
        return None;
    }
    // English templates: words separated by whitespace; grammar words and the
    // object compare ASCII-case-insensitively, the unit exactly.
    let words: Vec<&str> = t.split([' ', '\t']).filter(|w| !w.is_empty()).collect();
    let lower: Vec<String> = words.iter().map(|w| w.to_ascii_lowercase()).collect();
    // English objects compare ASCII-case-insensitively: kept lowercased.
    let object_en = |w: &str| OBJECT_EN.contains(&w).then(|| w.to_owned());
    let nu_en = |n: &str, u: &str| number_unit(&format!("{n} {u}"));
    match lower.as_slice() {
        [set, o, to, n, _u] if set == "set" && to == "to" => {
            let object = object_en(o)?;
            let (number, unit) = nu_en(n, words[4])?;
            Some(NumericInstruction {
                template: "set O to V U",
                object: Some(object),
                number,
                unit,
            })
        }
        [cap, o, at, n, _u] if cap == "cap" && at == "at" => {
            let object = object_en(o)?;
            let (number, unit) = nu_en(n, words[4])?;
            Some(NumericInstruction {
                template: "cap O at V U",
                object: Some(object),
                number,
                unit,
            })
        }
        [o, at, most, n, _u] if at == "at" && most == "most" => {
            let object = object_en(o)?;
            let (number, unit) = nu_en(n, words[4])?;
            Some(NumericInstruction {
                template: "O at most V U",
                object: Some(object),
                number,
                unit,
            })
        }
        _ => None,
    }
}

/// Is the whole clause exactly one answer phrase (one R word or one A form),
/// with no wrapper, condition or unknown suffix.
fn is_complete_answer(clause: &str) -> bool {
    let t = normalized_clause(clause);
    if t.is_empty() {
        return false;
    }
    if is_approval(&t) {
        return true;
    }
    let lower = t.to_lowercase();
    ANSWER_PREFIX.iter().any(|w| lower == *w)
}

/// §41: why a numeric exception does not hold.
#[derive(Debug, PartialEq, Eq)]
pub enum NumericRefusal {
    /// The quoted text is not a numeric instruction template.
    NotNumeric,
    /// The message has a question mark or a quoting/example environment.
    Environment,
    /// The message is not "one numeric instruction" or "one complete answer
    /// then one numeric instruction".
    MessageShape,
    /// The quote is not exactly one clause of the message.
    QuoteNotAClause,
    /// The agent's text and the clause do not parse to the same units.
    TextMismatch,
}

/// §41: the agent registers `text` citing `quote` from the user's `message`.
/// Holds only when the message has the allowed shape, the quote is exactly
/// the numeric clause, and `text`, `quote` and the clause parse to the same
/// template, object, number and unit.
pub fn numeric_exception(
    message: &str,
    quote: &str,
    text: &str,
) -> Result<NumericInstruction, NumericRefusal> {
    let quoted = match numeric_instruction(quote) {
        Some(quoted) => quoted,
        // Numeric text cannot escape the narrow path by citing a larger,
        // conditional sentence which itself is not a numeric template.
        None if numeric_instruction(text).is_some() => return Err(NumericRefusal::TextMismatch),
        None => return Err(NumericRefusal::NotNumeric),
    };
    if message.contains(['?', '？']) || boundary_map::quoted_or_example(message) {
        return Err(NumericRefusal::Environment);
    }
    let clauses = boundary_map::clauses(message);
    let wanted = normalized_clause(quote);
    let hits: Vec<usize> = clauses
        .iter()
        .enumerate()
        .filter(|(_, (c, _))| normalized_clause(c) == wanted)
        .map(|(i, _)| i)
        .collect();
    let [at] = hits.as_slice() else {
        return Err(NumericRefusal::QuoteNotAClause);
    };
    let shape_ok = match (clauses.len(), *at) {
        (1, 0) => true,
        (2, 1) => is_complete_answer(&clauses[0].0),
        _ => false,
    };
    if !shape_ok {
        return Err(NumericRefusal::MessageShape);
    }
    let clause = numeric_instruction(&clauses[*at].0).ok_or(NumericRefusal::NotNumeric)?;
    let registered = numeric_instruction(text).ok_or(NumericRefusal::TextMismatch)?;
    if clause != quoted || registered != clause {
        return Err(NumericRefusal::TextMismatch);
    }
    Ok(clause)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn punctuation_keeps_reply_token_boundaries() {
        for message in [
            "Yes,keep logs quiet",
            "OK;keep logs quiet",
            "Yes\nkeep logs quiet",
            "Yes，keep logs quiet",
        ] {
            assert!(is_answer_source(message, Some(message)), "{message}");
        }
        assert!(!is_answer_source("Yesterday we changed logs", None));
    }

    #[test]
    fn numeric_text_cannot_drop_a_whole_quotes_condition() {
        for (message, text) in [
            ("测试通过后，把预算改成7天", "把预算改成7天"),
            ("如果获批，把预算改为7天", "把预算改为7天"),
            (
                "if tests pass, set budget to 7 days",
                "set budget to 7 days",
            ),
        ] {
            assert_eq!(
                numeric_exception(message, message, text),
                Err(NumericRefusal::TextMismatch)
            );
        }
    }

    #[test]
    fn approval_is_the_whole_message_from_the_fixed_table() {
        for m in [
            "同意",
            "批准。",
            "Approve.",
            "approved",
            "按建议冻结",
            "同意这条",
            "Please approve this.",
        ] {
            assert!(is_approval(m), "{m}");
        }
        for m in [
            "OK.",
            "好的",
            "可以",
            "yes",
            "继续",
            "go ahead",
            "同意，但先不执行",
            "不同意",
            "\"同意\"",
            "同意\n好的",
            "同意 r1.2",
            "按建议冻结并合并",
        ] {
            assert!(!is_approval(m), "{m}");
        }
    }

    #[test]
    fn the_retired_registration_history_command_is_read_by_nothing() {
        let d = format!("sha256:{}", "a".repeat(64));
        for message in [
            format!("keep registration history work-abc {d}"),
            format!("保留登记历史 work-abc {d}"),
            format!("请保留登记历史 work-abc {d}。"),
        ] {
            assert_eq!(confirm_command(&message), None, "{message}");
            assert_eq!(settle_command(&message), None, "{message}");
            assert!(!is_approval(&message), "{message}");
        }
    }

    #[test]
    fn confirm_command_is_exact() {
        let d = format!("sha256:{}", "a".repeat(64));
        assert_eq!(
            confirm_command(&format!("confirm work-abc {d}")),
            Some(("work-abc".into(), d.clone()))
        );
        assert_eq!(
            confirm_command(&format!("请确认 work-abc {d}。")),
            Some(("work-abc".into(), d.clone()))
        );
        for m in [
            format!("ok confirm work-abc {d}"),
            format!("confirm work-abc {d} now"),
            format!("confirm work-abc p-{}", "a".repeat(8)),
            format!("confirm work-abc {}", "a".repeat(64)),
            format!("confirm {d}"),
            format!("confirm work-abc {d}\nthanks"),
        ] {
            assert_eq!(confirm_command(&m), None, "{m}");
        }
    }

    #[test]
    fn answers_are_recognized_by_prefix_not_length() {
        let twenty_four = "可以就按你刚才说的那个方案来办理吧好的";
        for m in [
            "OK.",
            "好的，继续",
            "同意上述建议，相关的具体细节和实施范围就完全按刚才说的那些办理",
            twenty_four,
            &format!("{twenty_four}呀"),
            "同意，但先不执行",
            "先不同意，等测完",
            "Sure thing, as proposed.",
            "可以，把上限改成 7 天",
            "继续跑第二轮，预算 2 CNY 以内",
            "不同意，先不改",
        ] {
            assert!(is_answer_source(m, None), "{m}");
        }
        for m in [
            "Yesterday's run failed, fix it.",
            "请把上限改成 7 天。",
            "Do not modify docs/.",
        ] {
            assert!(!is_answer_source(m, None), "{m}");
        }
        // An excerpt made only of answer words is an answer too.
        assert!(is_answer_source(
            "Yesterday's run failed, fix it. OK?",
            Some("OK")
        ));
        assert!(!is_answer_source(
            "Yesterday's run failed, fix it.",
            Some("fix it")
        ));
    }

    #[test]
    fn numeric_templates_are_whole_clauses_with_fixed_objects() {
        let n = |s: &str| numeric_instruction(s);
        assert_eq!(n("把上限改成7天").unwrap().number, "7");
        assert_eq!(n("把 上限 改成 7 天").unwrap().template, "把O改成VU");
        assert_eq!(n("把超时改成1.5小时").unwrap().number, "1.5");
        assert_eq!(n("预算最多6CNY").unwrap().object.as_deref(), Some("预算"));
        assert_eq!(n("最多 7 天").unwrap().template, "最多VU");
        assert_eq!(n("上限改成 7 天").unwrap().template, "上限改成VU");
        assert_eq!(
            n("cap budget at 6 CNY.").unwrap().object.as_deref(),
            Some("budget")
        );
        assert_eq!(
            n("Set Timeout to 2 hours").unwrap().object.as_deref(),
            Some("timeout")
        );
        assert_eq!(n("budget at most 6 CNY").unwrap().template, "O at most V U");
        for s in [
            "把测评预算改成7天",
            "测试通过后把上限改成7天",
            "讨论把上限改成7天",
            "把上限改成七天",
            "把上限改成07天",
            "把上限改成1.55天",
            "把上限改成+7天",
            "把上限改成7e1天",
            "把预 算改成7天",
            "把上限改成1 5天",
            "cap budget at 6 cny",
            "cap budget at 6 CNY now",
            "capbudget at 6 CNY",
            "上限改成7天后再说",
        ] {
            assert!(n(s).is_none(), "{s}");
        }
    }

    #[test]
    fn numeric_exception_needs_the_allowed_message_shape_and_equal_units() {
        let ok = |m: &str, q: &str, t: &str| numeric_exception(m, q, t).is_ok();
        let why = |m: &str, q: &str, t: &str| numeric_exception(m, q, t).unwrap_err();
        assert!(ok("可以，把上限改成7天", "把上限改成7天", "把上限改成7天")); // N01
        assert!(ok(
            "可以，把超时改成1.5小时",
            "把超时改成1.5小时",
            "把 超时 改成 1.5 小时"
        )); // N02
        assert!(ok(
            "Yes, cap budget at 6 CNY.",
            "cap budget at 6 CNY.",
            "cap budget at 6 CNY"
        )); // N03
        assert!(ok("请把上限改成7天。", "把上限改成7天", "把上限改成7天")); // N04
        assert!(ok("同意。把上限改成7天", "把上限改成7天", "把上限改成7天"));
        assert!(ok(
            "Yes, and cap budget at 6 CNY.",
            "and cap budget at 6 CNY.",
            "cap budget at 6 CNY"
        ));
        assert_eq!(
            why("同意。测试通过后最多7天", "测试通过后最多7天", "最多7天"),
            NumericRefusal::TextMismatch
        ); // N05
        assert_eq!(
            why("同意。如果获批最多7天", "如果获批最多7天", "最多7天"),
            NumericRefusal::TextMismatch
        ); // N06
        assert_eq!(
            why("同意。讨论预算最多7天", "讨论预算最多7天", "预算最多7天"),
            NumericRefusal::TextMismatch
        );
        assert_eq!(
            why(
                "同意。如果获批，把预算改成7天",
                "把预算改成7天",
                "把预算改成7天"
            ),
            NumericRefusal::MessageShape
        ); // N07
        assert_eq!(
            why("如果获批，把预算改成7天", "把预算改成7天", "把预算改成7天"),
            NumericRefusal::MessageShape
        );
        assert_eq!(
            why(
                "同意，把预算改成7天，但先不执行",
                "把预算改成7天",
                "把预算改成7天"
            ),
            NumericRefusal::MessageShape
        ); // N08
        assert_eq!(
            why("同意。把预算改成7天？", "把预算改成7天", "把预算改成7天"),
            NumericRefusal::Environment
        ); // N09
        assert_eq!(
            why("同意。例如把预算改成7天", "把预算改成7天", "把预算改成7天"),
            NumericRefusal::Environment
        );
        assert_eq!(
            why(
                "可以，把测评预算改成7天",
                "把测评预算改成7天",
                "把测评预算改成7天"
            ),
            NumericRefusal::NotNumeric
        ); // N10
        for t in [
            "把上限改成9天",
            "把上限改成7小时",
            "把上限改成7.0天",
            "把预算改成7天",
            "上限最多7天",
            "把上限改成7天并删除测试",
        ] {
            assert_eq!(
                why("可以，把上限改成7天", "把上限改成7天", t),
                NumericRefusal::TextMismatch,
                "{t}"
            ); // N11, N12
        }
        assert_eq!(
            why(
                "可以，把上限改成7天。把上限改成7天",
                "把上限改成7天",
                "把上限改成7天"
            ),
            NumericRefusal::QuoteNotAClause
        ); // N15
        assert_eq!(
            why("可以，把上限改成7天", "7天", "把上限改成7天"),
            NumericRefusal::TextMismatch
        );
        assert_eq!(
            why("请请把上限改成7天", "把上限改成7天", "把上限改成7天"),
            NumericRefusal::QuoteNotAClause
        ); // N16
           // One leading connector may be kept or dropped by the quote; a glued one is no connector.
        assert!(ok(
            "Yes, also cap budget at 6 CNY.",
            "cap budget at 6 CNY.",
            "cap budget at 6 CNY"
        ));
        assert!(ok(
            "Yes, also cap budget at 6 CNY.",
            "also cap budget at 6 CNY.",
            "cap budget at 6 CNY"
        ));
        assert_eq!(
            why(
                "Yes, alsocap budget at 6 CNY.",
                "alsocap budget at 6 CNY.",
                "cap budget at 6 CNY"
            ),
            NumericRefusal::TextMismatch
        );
        assert_eq!(
            why(
                "继续跑第二轮，把上限改成7天",
                "把上限改成7天",
                "把上限改成7天"
            ),
            NumericRefusal::MessageShape
        );
        assert_eq!(
            why(
                "同意，但先不执行，把上限改成7天",
                "把上限改成7天",
                "把上限改成7天"
            ),
            NumericRefusal::MessageShape
        );
    }
}
