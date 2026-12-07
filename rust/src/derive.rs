//! Pure, in-memory derivation of session facts.
//!
//! This is a semantic port of the S2 projection in `plg-session.py`.  It does
//! not read sessions, load verifier files, save capsules, or dispatch hooks.

use std::sync::OnceLock;

use fancy_regex::{Regex, RegexBuilder};
use regex_syntax::hir::literal::{ExtractKind, Extractor};
use regex_syntax::hir::{Hir, HirKind};
use serde_json::{json, Map, Value};

#[derive(Debug)]
pub struct Rule {
    id: String,
    report: Pattern,
    summary: Pattern,
    /// What the report says when it reports a failure. A report that says so
    /// fails the verification even under exit code 0 (a pipe such as
    /// `| tail` or a script that prints failures without exiting non-zero
    /// hides the real status); it never turns a non-zero exit into a pass.
    failed: Option<Pattern>,
    /// A declared verification command (verify tiers): a Bash run of exactly
    /// this command, without a pipe, is observed verification decided by its
    /// exit code; the report patterns are unused.
    command: Option<String>,
}

impl Rule {
    pub fn observed(id: &str, command: &str) -> Result<Rule, String> {
        let id = format!("observed-verify:{id}");
        Ok(Rule {
            report: compile_rule_pattern(&id, "report", "$^")?,
            summary: compile_rule_pattern(&id, "summary", "$^")?,
            failed: None,
            command: Some(command.to_owned()),
            id,
        })
    }
}

/// One grammar pattern: validated when the grammar loads, compiled on first
/// use. Compiling the Python-compatible translation (Unicode lookarounds for
/// `\b`) costs tens of milliseconds per rule, and a hook is a fresh process
/// per tool call, so eager compilation dominated every Bash post-tool
/// (EvoCode run 2026-09-24: 93 ms of which ~75 ms was grammar compilation).
#[derive(Debug)]
struct Pattern {
    id: String,
    field: &'static str,
    translated: String,
    /// Every match contains one of these literals. None: no such finite set
    /// is known, so the regex must run.
    required: Option<Vec<Vec<u8>>>,
    compiled: OnceLock<Result<Regex, String>>,
}

impl Pattern {
    /// Cheap necessary condition for a match; false only when no match is
    /// possible.
    fn may_match(&self, text: &str) -> bool {
        self.required.as_ref().is_none_or(|required| {
            required.iter().any(|literal| {
                text.as_bytes()
                    .windows(literal.len())
                    .any(|w| w == literal.as_slice())
            })
        })
    }

    fn regex(&self) -> Result<&Regex, String> {
        self.compiled
            .get_or_init(|| {
                RegexBuilder::new(&self.translated)
                    .multi_line(true)
                    .build()
                    .map_err(|error| {
                        format!(
                            "verifier rule {:?} {} translated regex failed: {error}",
                            self.id, self.field
                        )
                    })
            })
            .as_ref()
            .map_err(Clone::clone)
    }
}

const PYTHON_WORD: &str = r"[\p{L}\p{N}_]";
const PYTHON_NOT_WORD: &str = r"[^\p{L}\p{N}_]";
const PYTHON_SPACE: &str = r"[\s\x1c-\x1f]";
const PYTHON_NOT_SPACE: &str = r"[^\s\x1c-\x1f]";
const PYTHON_WORD_BOUNDARY: &str =
    r"(?:(?<![\p{L}\p{N}_])(?=[\p{L}\p{N}_])|(?<=[\p{L}\p{N}_])(?![\p{L}\p{N}_]))";
const PYTHON_NOT_WORD_BOUNDARY: &str =
    r"(?:(?<=[\p{L}\p{N}_])(?=[\p{L}\p{N}_])|(?<![\p{L}\p{N}_])(?![\p{L}\p{N}_]))";

fn translate_python_classes(pattern: &str) -> Result<String, String> {
    let mut translated = String::with_capacity(pattern.len());
    let mut input = pattern.chars().peekable();
    let mut in_class = false;
    let mut class_can_close = false;
    while let Some(ch) = input.next() {
        if ch == '\\' {
            let escaped = input
                .next()
                .ok_or_else(|| "regex ends with an incomplete escape".to_owned())?;
            if in_class {
                match escaped {
                    's' => translated.push_str(r"\s\x1c-\x1f"),
                    'w' => translated.push_str(r"\p{L}\p{N}_"),
                    'S' | 'W' => {
                        return Err(format!(
                            "Python \\{escaped} inside a character class is outside the shipped grammar"
                        ))
                    }
                    'b' => translated.push_str(r"\x08"),
                    _ => {
                        translated.push('\\');
                        translated.push(escaped);
                    }
                }
                class_can_close = true;
            } else {
                match escaped {
                    's' => translated.push_str(PYTHON_SPACE),
                    'S' => translated.push_str(PYTHON_NOT_SPACE),
                    'w' => translated.push_str(PYTHON_WORD),
                    'W' => translated.push_str(PYTHON_NOT_WORD),
                    'b' => translated.push_str(PYTHON_WORD_BOUNDARY),
                    'B' => translated.push_str(PYTHON_NOT_WORD_BOUNDARY),
                    _ => {
                        translated.push('\\');
                        translated.push(escaped);
                    }
                }
            }
            continue;
        }
        if in_class {
            translated.push(ch);
            if ch == ']' && class_can_close {
                in_class = false;
            } else if ch != '^' || class_can_close {
                class_can_close = true;
            }
        } else if ch == '[' {
            in_class = true;
            class_can_close = false;
            translated.push(ch);
        } else if ch == '(' && input.peek() == Some(&'?') {
            return Err("source regex group extensions are outside the shipped grammar".into());
        } else {
            translated.push(ch);
        }
    }
    Ok(translated)
}

fn compile_rule_pattern(id: &str, field: &'static str, pattern: &str) -> Result<Pattern, String> {
    let source = regex_syntax::ParserBuilder::new()
        .multi_line(true)
        .build()
        .parse(pattern)
        .map_err(|error| {
            format!("verifier rule {id:?} {field} regex is unsupported or invalid: {error}")
        })?;
    let translated = translate_python_classes(pattern)
        .map_err(|error| format!("verifier rule {id:?} {field} regex is unsupported: {error}"))?;
    fancy_regex::Expr::parse_tree(&translated).map_err(|error| {
        format!("verifier rule {id:?} {field} translated regex failed: {error}")
    })?;
    Ok(Pattern {
        id: id.to_owned(),
        field,
        translated,
        required: required_literals(&source),
        compiled: OnceLock::new(),
    })
}

/// A finite set of literals of which every match of `source` contains at
/// least one, or None. Candidates are the possible starts, the possible ends
/// and the literals some part of the pattern cannot match without; the most
/// selective wins (longest shortest literal, then fewest). Classes are never
/// expanded: the translation only changes class and word-boundary semantics,
/// never literal characters, so the set holds for the translated regex too.
fn required_literals(source: &Hir) -> Option<Vec<Vec<u8>>> {
    let edge = |kind| {
        let seq = Extractor::new().kind(kind).limit_class(1).extract(source);
        seq.literals().map(|literals| {
            literals
                .iter()
                .map(|literal| literal.as_bytes().to_vec())
                .collect()
        })
    };
    [
        edge(ExtractKind::Prefix),
        edge(ExtractKind::Suffix),
        inner_literals(source),
    ]
    .into_iter()
    .flatten()
    .filter(|set: &Vec<Vec<u8>>| !set.is_empty() && set.iter().all(|literal| !literal.is_empty()))
    .max_by_key(|set| {
        let shortest = set.iter().map(Vec::len).min().unwrap_or(0);
        (shortest, std::cmp::Reverse(set.len()))
    })
}

/// Literals of which every match contains one: a concatenation needs every
/// part (take its most selective part), an alternation needs one branch
/// (union, only if every branch has a set), a repetition needs its body once
/// when it must repeat at all.
fn inner_literals(hir: &Hir) -> Option<Vec<Vec<u8>>> {
    match hir.kind() {
        HirKind::Literal(literal) => Some(vec![literal.0.to_vec()]),
        HirKind::Capture(capture) => inner_literals(&capture.sub),
        HirKind::Repetition(repetition) if repetition.min >= 1 => inner_literals(&repetition.sub),
        HirKind::Concat(parts) => parts.iter().filter_map(inner_literals).max_by_key(|set| {
            let shortest = set.iter().map(Vec::len).min().unwrap_or(0);
            (shortest, std::cmp::Reverse(set.len()))
        }),
        HirKind::Alternation(branches) => {
            let mut union = Vec::new();
            for branch in branches {
                for literal in inner_literals(branch)? {
                    if !union.contains(&literal) {
                        union.push(literal);
                    }
                }
            }
            Some(union)
        }
        _ => None,
    }
}

pub fn load_rules(doc: &Value) -> Result<Vec<Rule>, String> {
    let Some(entries) = doc.get("rules").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut rules = Vec::new();
    for entry in entries {
        let Some(rule) = entry.as_object() else {
            continue;
        };
        let (Some(id), Some(report)) = (
            rule.get("id").and_then(Value::as_str),
            rule.get("report").and_then(Value::as_str),
        ) else {
            continue;
        };
        let summary = match rule.get("summary") {
            None => "$^",
            Some(value) => match value.as_str() {
                Some(value) => value,
                None => continue,
            },
        };
        let failed = match rule.get("failed") {
            None => None,
            Some(value) => match value.as_str() {
                Some(value) => Some(compile_rule_pattern(id, "failed", value)?),
                None => continue,
            },
        };
        let report = compile_rule_pattern(id, "report", report)?;
        let summary = compile_rule_pattern(id, "summary", summary)?;
        rules.push(Rule {
            id: id.to_owned(),
            report,
            summary,
            failed,
            command: None,
        });
    }
    Ok(rules)
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64() != Some(0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}

fn object<'a>(value: &'a Value, context: &str) -> Result<&'a Map<String, Value>, String> {
    value
        .as_object()
        .ok_or_else(|| format!("{context} must be an object"))
}

fn string_or_empty<'a>(
    object: &'a Map<String, Value>,
    key: &str,
    context: &str,
) -> Result<&'a str, String> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(""),
        Some(value) if !truthy(value) => Ok(""),
        Some(Value::String(value)) => Ok(value),
        Some(_) => Err(format!("{context}.{key} must be a string")),
    }
}

fn chars(value: &str, limit: usize) -> String {
    value.chars().take(limit).collect()
}

fn char_range(value: &str, start: usize, end: usize) -> String {
    value
        .chars()
        .skip(start)
        .take(end.saturating_sub(start))
        .collect()
}

fn numeric_zero(value: &Value) -> bool {
    match value {
        Value::Bool(value) => !*value,
        Value::Number(value) => value.as_f64() == Some(0.0),
        _ => false,
    }
}

/// A Bash command counts as a declared command when it is that command (up to
/// surrounding whitespace) and has no pipe: behind a pipe the exit code is the
/// last stage's, not the tests'.
pub fn observed_match(declared: &str, command: &str) -> bool {
    !command.contains('|') && command.trim() == declared.trim()
}

pub fn classify(ev: &Value, rules: &[Rule]) -> Result<Value, String> {
    if (crate::verification_events::is_unassigned(ev)
        || ev.get("cord_verification").is_some()
        || ev["kind"] == "verification_observation")
        && !crate::verification_events::is_execution(ev)
    {
        return Ok(Value::Null);
    }
    let ev = object(ev, "event")?;
    let command = string_or_empty(ev, "command", "event")?;
    let Some(exit_code) = ev.get("exit_code").filter(|value| !value.is_null()) else {
        return Ok(Value::Null);
    };
    if command.is_empty() {
        return Ok(Value::Null);
    }
    let output = string_or_empty(ev, "output_tail", "event")?;
    if ev.get("verified_by").and_then(Value::as_str) == Some("cord") {
        // Cord ran it: the exit code decides, no report grammar is involved.
        let tier = string_or_empty(ev, "tier", "event")?;
        let summary = output
            .split('\n')
            .map(python_strip)
            .filter(|line| !line.is_empty())
            .last()
            .unwrap_or_default();
        return Ok(json!({
            "rule": format!("cord-verify:{tier}"),
            "command": chars(command, 200),
            "outcome": if numeric_zero(exit_code) { "pass" } else { "fail" },
            "exit_code": exit_code.clone(),
            "summary": chars(summary, 160),
            "output_sha256": ev.get("output_sha256").cloned().unwrap_or(Value::Null),
            "ts": ev.get("ts").cloned().unwrap_or(Value::Null),
            "interrupted": ev.get("interrupted").is_some_and(truthy),
        }));
    }

    for rule in rules {
        if let Some(declared) = &rule.command {
            if !observed_match(declared, command) {
                continue;
            }
            let summary = output
                .split('\n')
                .map(python_strip)
                .rfind(|line| !line.is_empty())
                .unwrap_or_default();
            return Ok(json!({
                "rule": rule.id,
                "command": chars(command, 200),
                "outcome": if numeric_zero(exit_code) { "pass" } else { "fail" },
                "exit_code": exit_code.clone(),
                "summary": chars(summary, 160),
                "output_sha256": ev.get("output_sha256").cloned().unwrap_or(Value::Null),
                "ts": ev.get("ts").cloned().unwrap_or(Value::Null),
                "interrupted": ev.get("interrupted").is_some_and(truthy),
            }));
        }
        if !rule.report.may_match(output)
            || !rule.report.regex()?.is_match(output).map_err(|error| {
                format!("verifier rule {:?} report match failed: {error}", rule.id)
            })?
        {
            continue;
        }
        let summary = if !rule.summary.may_match(output) {
            String::new()
        } else if let Some(captures) =
            rule.summary.regex()?.captures(output).map_err(|error| {
                format!("verifier rule {:?} summary match failed: {error}", rule.id)
            })?
        {
            let matched = if captures.len() > 1 {
                captures.get(1).ok_or_else(|| {
                    format!(
                        "verifier rule {:?} summary group 1 did not participate",
                        rule.id
                    )
                })?
            } else {
                captures
                    .get(0)
                    .expect("a successful capture always has group 0")
            };
            chars(python_strip(matched.as_str()), 160)
        } else {
            String::new()
        };
        return Ok(json!({
            "rule": rule.id,
            "command": chars(command, 200),
            "outcome": if numeric_zero(exit_code) && !reports_failure(rule, output)? {
                "pass"
            } else {
                "fail"
            },
            "exit_code": exit_code.clone(),
            "summary": summary,
            "output_sha256": ev.get("output_sha256").cloned().unwrap_or(Value::Null),
            "ts": ev.get("ts").cloned().unwrap_or(Value::Null),
            "interrupted": ev.get("interrupted").is_some_and(truthy),
        }));
    }
    Ok(Value::Null)
}

fn reports_failure(rule: &Rule, output: &str) -> Result<bool, String> {
    let Some(failed) = &rule.failed else {
        return Ok(false);
    };
    if !failed.may_match(output) {
        return Ok(false);
    }
    failed
        .regex()?
        .is_match(output)
        .map_err(|error| format!("verifier rule {:?} failed match failed: {error}", rule.id))
}

fn append_unique(target: &mut Vec<Value>, value: &Value) {
    if !target.contains(value) {
        target.push(value.clone());
    }
}

fn python_strip(value: &str) -> &str {
    value.trim_matches(|ch: char| ch.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&ch))
}

pub(crate) fn event_files(event: &Map<String, Value>) -> Result<&[Value], String> {
    match event.get("files") {
        None | Some(Value::Null) => Ok(&[]),
        Some(value) if !truthy(value) => Ok(&[]),
        Some(Value::Array(files)) => Ok(files),
        Some(_) => Err("event.files must be an array".into()),
    }
}

pub fn derive(session: &Value, rules: &[Rule], since: Option<&str>) -> Result<Value, String> {
    if session.is_null() {
        return Ok(Value::Null);
    }
    let session = object(session, "session")?;
    let meta = session
        .get("meta")
        .ok_or_else(|| "session.meta is missing".to_owned())
        .and_then(|value| object(value, "session.meta"))?;
    let events = session
        .get("events")
        .and_then(Value::as_array)
        .ok_or("session.events must be an array")?;

    let mut fold = SessionFold::default();
    for event in events {
        fold.apply(event, rules, since)?;
    }
    fold.finish(meta)
}

/// Storage-independent, ordered fold. The caller owns source validation and
/// progress publication. An error invalidates this candidate; never publish a
/// partially applied fold. This state is not yet a persistent/bounded cache:
/// verification and save histories are retained for existing export semantics.
#[derive(Default)]
pub(crate) struct SessionFold {
    files: Vec<Value>,
    verifications: Vec<Value>,
    saves: Vec<Value>,
    tool_calls: u64,
    changed_after: Vec<Value>,
    changed_after_error: Option<String>,
}

impl SessionFold {
    pub(crate) fn apply(
        &mut self,
        event: &Value,
        rules: &[Rule],
        since: Option<&str>,
    ) -> Result<(), String> {
        let event = object(event, "session event")?;
        // Preserve positional semantics, including an out-of-order timestamp
        // after an accepted verification. The old second pass included these.
        if !self.verifications.is_empty()
            && event.get("kind").and_then(Value::as_str) == Some("tool")
        {
            match event_files(event) {
                Ok(files) => {
                    for file in files {
                        append_unique(&mut self.changed_after, file);
                    }
                }
                Err(error) => {
                    // The old second pass only examined the FINAL tail. A
                    // later accepted verification can supersede this tail.
                    self.changed_after_error.get_or_insert(error);
                }
            }
        }
        if let Some(since) = since.filter(|value| !value.is_empty()) {
            if string_or_empty(event, "ts", "session event")? <= since {
                return Ok(());
            }
        }
        if event.get("kind").and_then(Value::as_str) != Some("tool") {
            return Ok(());
        }
        self.tool_calls = self
            .tool_calls
            .checked_add(1)
            .ok_or("session fold tool count overflow")?;
        for file in event_files(event)? {
            append_unique(&mut self.files, file);
        }
        let verification = classify(&Value::Object(event.clone()), rules)?;
        if !verification.is_null() {
            self.verifications.push(verification);
            self.changed_after.clear();
            self.changed_after_error = None;
        }
        if event.get("save").is_some_and(truthy) {
            self.saves.push(json!({
                "ts": event.get("ts").cloned().unwrap_or(Value::Null),
                "capsule_sha256": event.get("capsule_sha256").cloned().unwrap_or(Value::Null),
            }));
        }
        Ok(())
    }

    pub(crate) fn finish(self, meta: &Map<String, Value>) -> Result<Value, String> {
        if let Some(error) = self.changed_after_error {
            return Err(error);
        }
        let last_verification = self.verifications.last().cloned().unwrap_or(Value::Null);
        Ok(json!({
        "session_id": meta.get("session_id").cloned().unwrap_or(Value::Null),
        "end_kind": meta.get("end_kind").cloned().unwrap_or(Value::Null),
        "tool_calls": self.tool_calls,
        "files": self.files,
        "verifications": self.verifications,
        "last_verification": last_verification,
        "changed_after_last_verification": self.changed_after,
        "agent_saves": self.saves,
        }))
    }
}

fn required_string<'a>(
    object: &'a Map<String, Value>,
    key: &str,
    context: &str,
) -> Result<&'a str, String> {
    object
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{context}.{key} must be a string"))
}

fn string_values(value: Option<&Value>, context: &str) -> Result<Vec<String>, String> {
    let Some(value) = value.filter(|value| truthy(value)) else {
        return Ok(Vec::new());
    };
    let values = value
        .as_array()
        .ok_or_else(|| format!("{context} must be an array"))?;
    values
        .iter()
        .map(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("{context} entries must be strings"))
        })
        .collect()
}

fn python_display(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "None".into(),
        Some(Value::String(value)) => value.clone(),
        Some(Value::Bool(true)) => "True".into(),
        Some(Value::Bool(false)) => "False".into(),
        Some(value) => value.to_string(),
    }
}

pub fn stage(d: &Value, note: Option<&str>) -> Result<String, String> {
    stage_inner(d, None, note)
}

/// Display a bounded database projection, not a complete derived history.
/// The exact changed count is independent of the first-six display window.
pub(crate) fn stage_projection(
    d: &Value,
    changed_count: u64,
    note: Option<&str>,
) -> Result<String, String> {
    let object = object(d, "fold projection")?;
    let changed = string_values(
        object.get("changed_after_last_verification"),
        "fold projection.changed_after_last_verification",
    )?;
    if changed.len() as u64 != changed_count.min(6)
        || string_values(object.get("files"), "fold projection.files")?.len() > 6
        || (changed_count > 0 && !object.get("last_verification").is_some_and(truthy))
    {
        return Err("fold projection display/count mismatch".into());
    }
    stage_inner(d, Some(changed_count), note)
}

fn stage_inner(
    d: &Value,
    changed_count: Option<u64>,
    note: Option<&str>,
) -> Result<String, String> {
    let note = note.filter(|value| !value.is_empty());
    let mut parts = Vec::new();
    if !truthy(d) {
        parts.push(
            "tool saw: no session record for this save; files touched are in touched_files".into(),
        );
        if let Some(note) = note {
            parts.push(note.into());
        }
        parts.push("the agent has not summarised this stretch".into());
        return Ok(parts.join("; "));
    }

    let d = object(d, "derived facts")?;
    if let Some(last) = d.get("last_verification").filter(|value| truthy(value)) {
        let last = object(last, "last_verification")?;
        let command = required_string(last, "command", "last_verification")?;
        let outcome = required_string(last, "outcome", "last_verification")?;
        let summary = string_or_empty(last, "summary", "last_verification")?;
        let summary = if summary.is_empty() {
            String::new()
        } else {
            format!(" ({summary})")
        };
        let interrupted = if last.get("interrupted").is_some_and(truthy) {
            " [interrupted]"
        } else {
            ""
        };
        parts.push(format!(
            "tool saw: verified `{}` → {outcome}{summary}{interrupted}",
            chars(command, 80)
        ));
        let changed = string_values(
            d.get("changed_after_last_verification"),
            "derived facts.changed_after_last_verification",
        )?;
        let count = changed_count.unwrap_or(changed.len() as u64);
        if count == 0 {
            parts.push("nothing changed since".into());
        } else {
            let names = changed
                .iter()
                .take(6)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            let suffix = if count > 6 { " …" } else { "" };
            parts.push(format!(
                "since then {} file(s) changed: {names}{suffix}",
                count
            ));
        }
    } else {
        let tool_calls = match d.get("tool_calls") {
            None => 0,
            Some(Value::Number(value)) => value
                .as_i64()
                .ok_or("derived facts.tool_calls must be an integer")?,
            Some(Value::Bool(value)) => i64::from(*value),
            Some(_) => return Err("derived facts.tool_calls must be an integer".into()),
        };
        let files = string_values(d.get("files"), "derived facts.files")?;
        let files = files.iter().take(6).cloned().collect::<Vec<_>>().join(", ");
        parts.push(format!(
            "tool saw: no verification run in this session; {tool_calls} tool call(s), files touched: {}",
            if files.is_empty() { "none" } else { &files }
        ));
    }
    if d.get("end_kind").and_then(Value::as_str) == Some("killed") {
        parts.push(format!(
            "session {} was killed; facts folded at the next start",
            python_display(d.get("session_id"))
        ));
    }
    if let Some(note) = note {
        parts.push(note.into());
    }
    parts.push("the agent has not summarised this stretch".into());
    Ok(parts.join("; "))
}

pub fn evidence(d: &Value, limit: i64) -> Result<Value, String> {
    if !truthy(d) {
        return Ok(Value::Array(Vec::new()));
    }
    let d = object(d, "derived facts")?;
    let verifications = match d.get("verifications") {
        None | Some(Value::Null) => &[][..],
        Some(value) if !truthy(value) => &[][..],
        Some(Value::Array(value)) => value,
        Some(_) => return Err("derived facts.verifications must be an array".into()),
    };
    let session_id = python_display(d.get("session_id"));
    let mut refs = Vec::new();
    for verification in verifications {
        let verification = object(verification, "verification")?;
        let ts = string_or_empty(verification, "ts", "verification")?;
        let command = required_string(verification, "command", "verification")?;
        let outcome = required_string(verification, "outcome", "verification")?;
        let summary = string_or_empty(verification, "summary", "verification")?;
        let locator = chars(
            &format!(
                "session:{session_id}#{} {}",
                char_range(ts, 11, 19),
                chars(command, 60)
            ),
            200,
        );
        let note = chars(
            &format!(
                "derived: {outcome}{}",
                if summary.is_empty() {
                    String::new()
                } else {
                    format!(" — {summary}")
                }
            ),
            300,
        );
        let mut reference = Map::from_iter([
            ("locator".into(), Value::String(locator)),
            ("note".into(), Value::String(note)),
        ]);
        if let Some(sha256) = verification
            .get("output_sha256")
            .filter(|value| truthy(value))
        {
            reference.insert("sha256".into(), sha256.clone());
        }
        refs.push(Value::Object(reference));
    }

    // Match Python's `out[-limit:]`, including its surprising limit=0 case
    // (`-0 == 0`, so the whole list is returned) and negative limits.
    let start = if limit > 0 {
        refs.len().saturating_sub(limit as usize)
    } else if limit == 0 {
        0
    } else {
        usize::try_from(limit.unsigned_abs())
            .unwrap_or(usize::MAX)
            .min(refs.len())
    };
    Ok(Value::Array(refs[start..].to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> Vec<Rule> {
        load_rules(&json!({
            "rules": [
                {"id": "first", "report": "^RESULT", "summary": "^RESULT: (.+)$"},
                {"id": "second", "report": "RESULT", "summary": "(RESULT.*)"}
            ]
        }))
        .unwrap()
    }

    #[test]
    fn rules_skip_missing_entries_but_reject_any_uncompilable_regex() {
        let loaded = load_rules(&json!({"rules": [
            null,
            {"id": "missing"},
            {"id": "ok", "report": "^ok$"}
        ]}))
        .unwrap();
        assert_eq!(loaded.len(), 1);

        let error = load_rules(&json!({"rules": [
            {"id": "python", "report": "value(?=:)"}
        ]}))
        .unwrap_err();
        assert!(error.contains("unsupported or invalid"));

        let malformed = load_rules(&json!({"rules": [
            {"id": "bad", "report": "["}
        ]}))
        .unwrap_err();
        assert!(malformed.contains("unsupported or invalid"));
    }

    fn shipped() -> Vec<Rule> {
        let doc: Value = serde_json::from_str(include_str!("../../bin/verifiers/v1.json")).unwrap();
        load_rules(&doc).unwrap()
    }

    #[test]
    fn required_literal_prefilter_never_changes_a_verdict() {
        let corpus = [
            "ok 1 - adds\nnot ok 2 - subs\n1..2\n# tests 2\n",
            "....\n----------------------------------------------------------------------\nRan 12 tests in 0.3s\n\nOK\n",
            "===== 3 passed, 1 skipped in 0.12s =====",
            "============ no tests ran in 0.01s ============",
            "test result: FAILED. 4 passed; 1 failed; 0 ignored",
            "  Tests:       2 failed, 9 passed, 11 total",
            "Tests: 9 passed",
            "summary pass=21 failed=0",
            "ok  \tgithub.com/x/y\t0.012s\n",
            "--- FAIL: TestThing (0.00s)\nFAIL\n",
            "PASS",
            "ok   gen11/bicgstab/jacobi iters=12   err=9.40e-08",
            "CASE_SUMMARY total_cases=388 success_count=381 fail_count=7",
            "make: Nothing to be done for 'all'.",
            "build rc=0",
            "",
            "Ran \u{3a3} tests",
            "résumé Ran 3 tests",
            "=== okay ===",
        ];
        let lazy = shipped();
        let mut eager = shipped();
        for rule in &mut eager {
            rule.report.required = None;
            rule.summary.required = None;
            if let Some(failed) = &mut rule.failed {
                failed.required = None;
            }
        }
        // Every shipped report pattern has a prefilter, so ordinary output
        // compiles nothing.
        assert!(lazy.iter().all(|rule| rule.report.required.is_some()));
        let mut matched = std::collections::BTreeSet::new();
        for output in corpus {
            let event = json!({"command": "t", "exit_code": 0, "output_tail": output});
            let verdict = classify(&event, &lazy).unwrap();
            assert_eq!(verdict, classify(&event, &eager).unwrap(), "{output:?}");
            if let Some(rule) = verdict["rule"].as_str() {
                matched.insert(rule.to_owned());
            }
        }
        // The corpus exercises every shipped rule, not only the negative path.
        assert_eq!(matched.len(), lazy.len(), "{matched:?}");
    }

    #[test]
    fn ordinary_output_compiles_no_grammar_pattern() {
        let rules = shipped();
        let pytest = rules.iter().find(|rule| rule.id == "pytest").unwrap();
        let required = pytest.report.required.as_ref().unwrap();
        assert!(required.contains(&b"passed".to_vec()), "{required:?}");
        assert!(
            required.iter().all(|literal| literal.len() >= 5),
            "{required:?}"
        );
        let event = json!({"command": "make", "exit_code": 0,
            "output_tail": "cc -O2 -c util.c\ngen11 iters=12 err=9.40e-08 true_res=1.20e-07\n"});
        assert_eq!(classify(&event, &rules).unwrap(), Value::Null);
        for rule in &rules {
            assert!(rule.report.compiled.get().is_none(), "{} compiled", rule.id);
            assert!(
                rule.summary.compiled.get().is_none(),
                "{} summary compiled",
                rule.id
            );
        }
    }

    #[test]
    fn a_report_that_says_failed_fails_under_exit_zero_but_never_passes_non_zero() {
        let rules = shipped();
        let outcome = |output: &str, code: i64| {
            classify(
                &json!({"command": "t", "exit_code": code, "output_tail": output}),
                &rules,
            )
            .unwrap()["outcome"]
                .clone()
        };
        for failing in [
            "ok 1 a\nnot ok 2 b\n1..2",
            "Ran 3 tests in 0.1s\n\nFAILED (failures=1)",
            "===== 1 failed, 2 passed in 0.1s =====",
            "test result: FAILED. 1 passed; 1 failed",
            "Tests:       1 failed, 2 passed, 3 total",
            "summary pass=2 failed=1",
            "--- FAIL: TestX (0.00s)\nFAIL",
        ] {
            assert_eq!(outcome(failing, 0), "fail", "{failing:?}");
        }
        for passing in [
            "ok 1 a\n1..1",
            "Ran 3 tests in 0.1s\n\nOK",
            "===== 3 passed in 0.1s =====",
            "test result: ok. 3 passed; 0 failed",
            "Tests:       3 passed, 3 total",
            "summary pass=3 failed=0",
            "ok  \tpkg\t0.01s\nPASS",
        ] {
            assert_eq!(outcome(passing, 0), "pass", "{passing:?}");
            assert_eq!(outcome(passing, 1), "fail", "{passing:?}");
        }
    }

    #[test]
    fn a_declared_command_in_bash_is_observed_by_exit_code_and_a_pipe_is_not() {
        let rules = vec![Rule::observed("unit", "pytest -q").unwrap()];
        let event = |command: &str, code: i64| json!({"command": command, "exit_code": code, "output_tail": "3 passed\n"});
        let pass = classify(&event(" pytest -q\n", 0), &rules).unwrap();
        assert_eq!(
            (
                pass["rule"].as_str(),
                pass["outcome"].as_str(),
                pass["summary"].as_str()
            ),
            (Some("observed-verify:unit"), Some("pass"), Some("3 passed"))
        );
        assert_eq!(
            classify(&event("pytest -q", 1), &rules).unwrap()["outcome"],
            "fail"
        );
        assert!(classify(&event("pytest -q | tail", 0), &rules)
            .unwrap()
            .is_null());
        assert!(classify(&event("pytest -q -k x", 0), &rules)
            .unwrap()
            .is_null());
    }

    #[test]
    fn cord_verify_is_decided_by_exit_code_without_any_grammar() {
        let event = |code: i64, tail: &str| {
            json!({"command": "python3 tests/check.py", "exit_code": code, "output_tail": tail,
                "verified_by": "cord", "tier": "declared", "output_sha256": "sha256:x"})
        };
        // No rule matches this output, yet Cord's own run is a verification.
        let pass = classify(&event(0, "ok a\nALL OK\n\n"), &shipped()).unwrap();
        assert_eq!(pass["rule"], "cord-verify:declared");
        assert_eq!(
            (pass["outcome"].as_str(), pass["summary"].as_str()),
            (Some("pass"), Some("ALL OK"))
        );
        let fail = classify(&event(3, "FAILURES PRESENT"), &[]).unwrap();
        assert_eq!(fail["outcome"], "fail");
        // Text never overrides Cord's exit code, in either direction.
        assert_eq!(
            classify(&event(0, "===== 1 failed ====="), &shipped()).unwrap()["outcome"],
            "pass"
        );
        assert_eq!(
            classify(&event(1, "===== 3 passed ====="), &shipped()).unwrap()["outcome"],
            "fail"
        );
    }

    #[test]
    fn explicit_reuse_and_host_reference_do_not_become_executions() {
        let mut event = json!({"kind":"tool","work_id":"work-0123456789abcdef0123456789abcdef",
            "command":"pytest", "exit_code":0, "verified_by":"cord", "tier":"declared", "duration_ms":12,
            "cord_verification":{"schema":"cord-verification/v1","source":"cord_mcp","attribution":"explicit",
                "role":"execution","observation_id":"o1","execution_id":"o1","receipt_duration_ms":12}});
        assert_eq!(classify(&event, &[]).unwrap()["outcome"], "pass");
        event["cord_verification"]["role"] = json!("reuse");
        event["duration_ms"] = json!(0);
        assert!(classify(&event, &[]).unwrap().is_null());
        event["cord_verification"]["role"] = json!("execution");
        event["duration_ms"] = json!(12);
        event["kind"] = json!("verification_observation");
        assert!(classify(&event, &[]).unwrap().is_null());
    }

    #[test]
    fn classify_uses_first_multiline_grammar_group_one_and_exit_code_only() {
        let command = "界".repeat(205);
        let result = classify(
            &json!({
                "command": command,
                "exit_code": 7,
                "output_tail": "noise\nRESULT: 12 passed\n",
                "output_sha256": "sha256:abc",
                "ts": "2026-09-20T01:02:03Z"
            }),
            &rules(),
        )
        .unwrap();
        assert_eq!(result["rule"], "first");
        assert_eq!(result["summary"], "12 passed");
        assert_eq!(result["outcome"], "fail");
        assert_eq!(result["command"].as_str().unwrap().chars().count(), 200);
        assert_eq!(
            classify(&json!({"command": "x", "output_tail": "RESULT"}), &rules()).unwrap(),
            Value::Null
        );
    }

    #[test]
    fn fold_chunk_boundaries_preserve_order_and_filtered_later_changes() {
        let events = vec![
            json!({"kind":"tool","ts":"2","command":"test","exit_code":0,
                   "output_tail":"RESULT: pass","files":["verified"]}),
            json!({"kind":"tool","ts":"1","files":["older-timestamp"]}),
            json!({"kind":"tool","ts":"3","files":["later"],"save":true,
                   "capsule_sha256":"sha256:saved"}),
        ];
        for split in 0..=events.len() {
            let mut fold = SessionFold::default();
            for chunk in [&events[..split], &events[split..]] {
                for event in chunk {
                    fold.apply(event, &rules(), Some("1")).unwrap();
                }
            }
            let facts = fold.finish(&Map::new()).unwrap();
            assert_eq!(facts["tool_calls"], 2);
            assert_eq!(facts["files"], json!(["verified", "later"]));
            assert_eq!(
                facts["changed_after_last_verification"],
                json!(["older-timestamp", "later"])
            );
            assert_eq!(facts["agent_saves"][0]["capsule_sha256"], "sha256:saved");
        }
    }

    #[test]
    fn filtered_tail_error_is_cleared_only_by_a_later_accepted_verification() {
        let verified = json!({"kind":"tool","ts":"2","command":"test","exit_code":0,
                              "output_tail":"RESULT: pass"});
        let bad = json!({"kind":"tool","ts":"1","files":"invalid"});
        for superseded in [false, true] {
            let mut fold = SessionFold::default();
            fold.apply(&verified, &rules(), Some("1")).unwrap();
            fold.apply(&bad, &rules(), Some("1")).unwrap();
            if superseded {
                fold.apply(&verified, &rules(), Some("1")).unwrap();
            }
            assert_eq!(fold.finish(&Map::new()).is_ok(), superseded);
        }
        let mut fold = SessionFold::default();
        // An unfiltered invalid event still fails immediately, not at finish.
        assert!(fold.apply(&bad, &rules(), None).is_err());
    }

    #[test]
    fn derive_filters_since_but_tracks_same_second_changes_by_position() {
        let session = json!({
            "meta": {"session_id": "s1", "end_kind": "killed"},
            "events": [
                {"ts": "2026-09-20T01:00:00Z", "kind": "tool", "files": ["old"]},
                {"ts": "2026-09-20T01:00:01Z", "kind": "tool", "command": "test", "exit_code": 0,
                 "output_tail": "RESULT: pass", "output_sha256": "sha256:one", "files": ["a"]},
                {"ts": "2026-09-20T01:00:01Z", "kind": "tool", "files": ["b", "a"],
                 "save": true, "capsule_sha256": "sha256:save"}
            ]
        });
        let result = derive(&session, &rules(), Some("2026-09-20T01:00:00Z")).unwrap();
        assert_eq!(result["tool_calls"], 2);
        assert_eq!(result["files"], json!(["a", "b"]));
        assert_eq!(result["changed_after_last_verification"], json!(["b", "a"]));
        assert_eq!(result["agent_saves"][0]["capsule_sha256"], "sha256:save");
        assert_eq!(derive(&Value::Null, &rules(), None).unwrap(), Value::Null);
    }

    #[test]
    fn stage_reports_verification_changes_and_killed_session() {
        let line = stage(
            &json!({
                "session_id": "s1",
                "end_kind": "killed",
                "last_verification": {"command": "cargo test", "outcome": "pass", "summary": "4 passed", "interrupted": true},
                "changed_after_last_verification": ["a", "b"]
            }),
            Some("owner note"),
        )
        .unwrap();
        assert!(line.contains("verified `cargo test` → pass (4 passed) [interrupted]"));
        assert!(line.contains("since then 2 file(s) changed: a, b"));
        assert!(line.contains("session s1 was killed"));
        assert!(line.ends_with("the agent has not summarised this stretch"));
    }

    #[test]
    fn evidence_matches_python_zero_and_negative_slice_limits() {
        let derived = json!({
            "session_id": "s1",
            "verifications": [
                {"ts": "2026-09-20T01:02:03Z", "command": "one", "outcome": "pass", "summary": "", "output_sha256": "sha256:1"},
                {"ts": "2026-09-20T02:03:04Z", "command": "two", "outcome": "fail", "summary": "bad"},
                {"ts": "2026-09-20T03:04:05Z", "command": "three", "outcome": "pass", "summary": "good"}
            ]
        });
        assert_eq!(evidence(&derived, 0).unwrap().as_array().unwrap().len(), 3);
        let negative = evidence(&derived, -1).unwrap();
        assert_eq!(negative.as_array().unwrap().len(), 2);
        assert!(negative[0]["locator"]
            .as_str()
            .unwrap()
            .contains("#02:03:04 two"));
        assert_eq!(evidence(&derived, 1).unwrap().as_array().unwrap().len(), 1);
    }
}
