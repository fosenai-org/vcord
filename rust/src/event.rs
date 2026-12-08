//! Pure host-tool-event normalization.
//!
//! This is the Rust projection of `plg-session.py::tool_event`; it does not
//! write session state or dispatch any command. Normal host JSON is kept at
//! semantic parity with Python, including Python-style truthiness and scalar
//! string conversion. Truthy arrays/objects in fields that Python would try
//! to use as strings or mappings are treated as malformed and return `Err`
//! instead of manufacturing a plausible event. Symlink loops and non-UTF-8
//! symlink targets are likewise reported as unsupported malformed inputs.

use regex::Regex;
use serde_json::{Map, Number, Value};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf, MAIN_SEPARATOR};
use std::sync::OnceLock;

const TAIL_BYTES: usize = 512;
const COMMAND_CHARS: usize = 500;
const MAX_SYMLINKS: usize = 40;
const SAVE_TOOLS: [&str; 5] = [
    "memory_save",
    "loop_score",
    "loop_select",
    "loop_propose",
    "loop_init",
];

/// Reduce a normal PostToolUse payload to the facts retained by a session.
pub fn tool_event(host: &Value, workspace: &str) -> Result<Value, String> {
    let host = host
        .as_object()
        .ok_or_else(|| "host event must be a JSON object".to_string())?;
    let name = py_or_empty_string(host.get("tool_name"), "tool_name")?;
    let response = host.get("tool_response");

    let mut event = Map::new();
    event.insert("kind".into(), Value::String("tool".into()));
    event.insert("name".into(), Value::String(name.clone()));

    if matches!(
        name.as_str(),
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit"
    ) {
        let input = input_object(host.get("tool_input"), &name)?;
        let file = py_or(input.get("file_path"), input.get("notebook_path"));
        if py_truthy(file) {
            let file = file
                .and_then(Value::as_str)
                .ok_or_else(|| "edit path must be a string".to_string())?;
            event.insert(
                "files".into(),
                Value::Array(vec![Value::String(relative_realpath(file, workspace)?)]),
            );
        }
    } else if name == "Bash" {
        let input = input_object(host.get("tool_input"), &name)?;
        let command = py_or_empty_string(input.get("command"), "tool_input.command")?;
        event.insert(
            "command".into(),
            Value::String(command.chars().take(COMMAND_CHARS).collect()),
        );

        let error = host.get("error");
        let failure = matches!(host.get("hook_event_name"), Some(Value::String(s)) if s == "PostToolUseFailure")
            || matches!(error, Some(Value::String(_)));
        if failure {
            let error = failure_text(error)?;
            let exit = exit_code_regex().captures(&error);
            let (exit_code, output) = match exit {
                Some(captures) => {
                    let digits = captures.get(1).expect("capture 1 exists").as_str();
                    let code = digits.parse::<u64>().map_err(|_| {
                        "exit code exceeds serde_json's supported integer range".to_string()
                    })?;
                    let end = captures.get(0).expect("full match exists").end();
                    (Number::from(code), &error[end..])
                }
                None => (Number::from(1), error.as_str()),
            };
            event.insert("exit_code".into(), Value::Number(exit_code));
            add_output(&mut event, output);
            if py_truthy(host.get("is_interrupt")) {
                event.insert("interrupted".into(), Value::Bool(true));
            }
        } else if let Some(response) = response.and_then(Value::as_object) {
            let stdout = py_or_empty_string(response.get("stdout"), "tool_response.stdout")?;
            let mut output = stdout;
            if py_truthy(response.get("stderr")) {
                output.push('\n');
                output.push_str(&py_scalar_string(
                    response.get("stderr").expect("truthy value exists"),
                    "tool_response.stderr",
                )?);
            }
            event.insert("exit_code".into(), Value::Number(Number::from(0)));
            add_output(&mut event, &output);
            if py_truthy(response.get("interrupted")) {
                event.insert("interrupted".into(), Value::Bool(true));
            }
        }

        // Host return time is not a background execution's complete time.
        let response = response.and_then(Value::as_object);
        if let Some(id) = response
            .and_then(|r| r.get("backgroundTaskId"))
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            event.insert("background_task_id".into(), Value::String(id.into()));
        }
        let background = py_truthy(input.get("run_in_background"))
            || response.is_some_and(|r| {
                [
                    "backgroundTaskId",
                    "backgroundedByUser",
                    "backgroundedByTurnAbort",
                    "backgroundedToDeliverMessage",
                    "timedOutAfterMs",
                ]
                .iter()
                .any(|key| py_truthy(r.get(*key)))
            });
        let interrupted =
            py_truthy(host.get("is_interrupt")) || py_truthy(event.get("interrupted"));
        let terminal = if failure {
            error
                .and_then(Value::as_str)
                .is_some_and(|e| exit_code_regex().is_match(e))
        } else {
            response.is_some_and(|r| {
                r.get("exit_code").is_some_and(Value::is_i64)
                    || (r.get("stdout").is_some_and(Value::is_string)
                        && r.get("stderr").is_some_and(Value::is_string)
                        && r.get("interrupted") == Some(&Value::Bool(false)))
            })
        };
        let status = if !host.get("duration_ms").is_some_and(Value::is_u64) {
            "unknown"
        } else if background || interrupted {
            "partial"
        } else if terminal {
            "complete"
        } else {
            "unknown"
        };
        event.insert("duration_status".into(), Value::String(status.into()));

        // Search the complete command, not the retained 500-character prefix.
        let calls = shell_calls(&command, true);
        if calls.save {
            event.insert("save".into(), Value::Bool(true));
        }
        if calls.start {
            event.insert("start".into(), Value::Bool(true));
        }
    } else if let Some(receipt) = name
        .ends_with("__verify")
        .then(|| verify_receipt(response))
        .transpose()?
        .flatten()
    {
        if receipt.get("recording").is_some() {
            // Versioned receipts are references, even when malformed or not
            // recorded. The hook resolves the original; never re-run legacy
            // receipt/grammar classification on a failed reference.
            event.insert(
                "kind".into(),
                Value::String("verification_observation".into()),
            );
            event.insert("verification_receipt".into(), receipt);
        } else {
            // Cord ran the command itself: the real exit code (no pipe) and the
            // digest of the full output, not a tail the agent's command produced.
            let command = receipt["command"].as_str().expect("validated receipt");
            event.insert(
                "command".into(),
                Value::String(command.chars().take(COMMAND_CHARS).collect()),
            );
            event.insert("exit_code".into(), receipt["exit_code"].clone());
            let tail = receipt["output_tail"].as_str().expect("validated receipt");
            let bytes = tail.as_bytes();
            let start = bytes.len().saturating_sub(TAIL_BYTES);
            event.insert(
                "output_tail".into(),
                Value::String(String::from_utf8_lossy(&bytes[start..]).into_owned()),
            );
            event.insert("output_sha256".into(), receipt["output_sha256"].clone());
            event.insert("verified_by".into(), Value::String("cord".into()));
            event.insert("tier".into(), receipt["tier"].clone());
        }
    } else if name.ends_with("memory_start") {
        // W5 step 4 (T2): a start that selected a published capsule is an
        // observation of it; the hook decides whether it succeeded.
        event.insert("start".into(), Value::Bool(true));
        // observe_start decodes and validates the complete receipt once, before
        // projecting observation fields. Do not discard failure facts here.
    } else if SAVE_TOOLS.iter().any(|suffix| name.ends_with(suffix))
        && !((name == "memory_save" || name.ends_with("__memory_save"))
            && host
                .get("tool_input")
                .and_then(Value::as_object)
                .is_some_and(crate::input::report_only))
    {
        event.insert("save".into(), Value::Bool(true));
        if let Some(response) = response {
            if let Some(response) = response.as_object() {
                let direct = response.get("capsule_sha256");
                let sha = if py_truthy(direct) {
                    direct
                } else {
                    let structured = response.get("structuredContent");
                    if py_truthy(structured) {
                        Some(
                            structured
                                .and_then(Value::as_object)
                                .ok_or_else(|| {
                                    "tool_response.structuredContent must be an object".to_string()
                                })?
                                .get("capsule_sha256")
                                .unwrap_or(&Value::Null),
                        )
                    } else {
                        None
                    }
                };
                if py_truthy(sha) {
                    event.insert(
                        "capsule_sha256".into(),
                        sha.expect("truthy value exists").clone(),
                    );
                }
            } else if let Some(response) = response.as_str() {
                if let Some(found) = capsule_digest_regex().find(response) {
                    event.insert(
                        "capsule_sha256".into(),
                        Value::String(found.as_str().to_string()),
                    );
                }
            }
        }
    }

    if let Some(duration) = host.get("duration_ms").filter(|value| !value.is_null()) {
        event.insert("duration_ms".into(), duration.clone());
    }

    Ok(Value::Object(event))
}

/// Normalize only supported start envelopes, keeping all failure and digest
/// facts until a unique receipt has been selected. Plain display text is not
/// recursively searched. Limits are per response, including decoded strings.
pub(crate) fn start_receipt(response: &Value) -> Option<Value> {
    #[derive(Default)]
    struct Candidates {
        receipt: Option<Value>,
        digests: Vec<Value>,
        invalid: bool,
        nodes: usize,
        text_bytes: usize,
    }
    impl Candidates {
        fn visit(&mut self, value: &Value, depth: usize, content_block: bool) {
            self.nodes += 1;
            if self.invalid || depth > 8 || self.nodes > 256 {
                self.invalid = true;
                return;
            }
            match value {
                Value::String(text) => {
                    self.text_bytes = self.text_bytes.saturating_add(text.len());
                    if self.text_bytes > 1024 * 1024 {
                        self.invalid = true;
                        return;
                    }
                    if let Ok(decoded) =
                        crate::checkpoint_format::parse_exact(text.trim().as_bytes())
                    {
                        // A JSON string of arbitrary prose is not another envelope.
                        if decoded.is_object() || decoded.is_array() {
                            self.visit(&decoded, depth + 1, false);
                        }
                    } else {
                        // Compact receipt plus human tail: examine every JSON line,
                        // not just the first. An unparseable JSON-looking line is
                        // unknown, not permission to ignore a possible failure.
                        for line in text.lines().map(str::trim) {
                            if line.starts_with('{') || line.starts_with('[') {
                                match crate::checkpoint_format::parse_exact(line.as_bytes()) {
                                    Ok(decoded) => self.visit(&decoded, depth + 1, false),
                                    Err(_) => self.invalid = true,
                                }
                                if self.invalid {
                                    break;
                                }
                            }
                        }
                    }
                }
                Value::Array(blocks) => {
                    for block in blocks {
                        self.visit(block, depth + 1, true);
                        if self.invalid {
                            break;
                        }
                    }
                }
                Value::Object(object) => {
                    if reported_failure(object)
                        || object
                            .get("result")
                            .and_then(Value::as_str)
                            .is_some_and(|result| result != "ready")
                        || object
                            .get("exit_code")
                            .is_some_and(|code| !code.is_null() && code.as_i64() != Some(0))
                    {
                        self.invalid = true;
                        return;
                    }
                    if let Some(digest) = object.get("capsule_sha256").filter(|d| !d.is_null()) {
                        self.digests.push(digest.clone());
                    }
                    if object.contains_key("result") && object.contains_key("task") {
                        if self.receipt.as_ref().is_some_and(|old| old != value) {
                            self.invalid = true;
                            return;
                        }
                        self.receipt = Some(value.clone());
                    }
                    for key in ["structuredContent", "content"] {
                        if let Some(inner) = object.get(key) {
                            self.visit(inner, depth + 1, false);
                        }
                    }
                    if content_block {
                        if let Some(text) = object.get("text") {
                            self.visit(text, depth + 1, false);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let mut found = Candidates::default();
    found.visit(response, 0, false);
    let receipt = found.receipt?;
    if found.invalid
        || found
            .digests
            .iter()
            .any(|d| *d != receipt["task"]["capsule_sha256"])
    {
        return None;
    }
    Some(receipt)
}

/// Inspect only documented host/result wrappers. A prior valid digest can be
/// present beside a failed status, so digest shape alone is never success.
pub(crate) fn reported_failure(object: &Map<String, Value>) -> bool {
    if ["isError", "is_error", "interrupted", "is_interrupt"]
        .iter()
        .any(|key| py_truthy(object.get(*key)))
        || object.get("ok") == Some(&Value::Bool(false))
        || object.get("error").is_some_and(|value| !value.is_null())
        || object
            .get("result")
            .and_then(Value::as_str)
            .is_some_and(|value| matches!(value, "failed" | "error" | "blocked" | "inconclusive"))
    {
        return true;
    }
    for wrapper in ["structuredContent", "result"] {
        if object
            .get(wrapper)
            .and_then(Value::as_object)
            .is_some_and(reported_failure)
        {
            return true;
        }
    }
    false
}

/// Live/export projection only: old host events cannot prove completion from
/// a number alone. Native executions retain their existing receipt authority.
pub(crate) fn duration_status(event: &Value) -> &'static str {
    if !event["duration_ms"].is_u64() {
        return "unknown";
    }
    if crate::verification_events::is_execution(event) {
        return "complete";
    }
    if event["name"] != "Bash" {
        return "unknown";
    }
    match event["duration_status"].as_str() {
        Some("partial") => "partial",
        Some("complete")
            if event.get("background_task_id").is_none() && event["interrupted"] != true =>
        {
            "complete"
        }
        Some("complete") => "partial",
        _ => "unknown",
    }
}

const VERIFY_KIND: &str = "cord-plg-verify";

/// The receipt of Cord's own `verify` tool, as the host hands it to a hook: an
/// object (itself, or under structuredContent / content[0].text), a content
/// list, or text whose first line is the receipt. None when it is not one; a
/// claimed receipt that is malformed is an error, never a verification.
pub(crate) fn verify_receipt(response: Option<&Value>) -> Result<Option<Value>, String> {
    let mut response = response;
    let mut found: Option<Value> = None;
    if let Some(object) = response.and_then(Value::as_object) {
        if object.get("kind").and_then(Value::as_str) == Some(VERIFY_KIND) {
            found = Some(Value::Object(object.clone()));
        } else if let Some(structured) = object.get("structuredContent").filter(|v| v.is_object()) {
            found = Some(structured.clone());
        } else if let Some(content) = object.get("content").filter(|v| v.is_array()) {
            response = Some(content);
        }
    }
    let text = match response {
        Some(Value::Array(blocks)) => blocks
            .iter()
            .find_map(|block| block.as_object()?.get("text")?.as_str()),
        Some(Value::String(text)) => Some(text.as_str()),
        _ => None,
    };
    if found.is_none() {
        if let Some(text) = text {
            let first = text.split('\n').next().unwrap_or_default();
            match serde_json::from_str::<Value>(first) {
                Ok(value) => found = Some(value),
                Err(_) => return Ok(None),
            }
        }
    }
    let Some(receipt) =
        found.filter(|value| value.get("kind").and_then(Value::as_str) == Some(VERIFY_KIND))
    else {
        return Ok(None);
    };
    if receipt.get("recording").is_some() {
        return Ok(Some(receipt));
    }
    let sha = receipt
        .get("output_sha256")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let valid = matches!(
        receipt.get("tier").and_then(Value::as_str),
        Some("agent" | "declared")
    ) && receipt
        .get("command")
        .and_then(Value::as_str)
        .is_some_and(|c| !c.is_empty())
        && receipt.get("exit_code").is_some_and(|code| code.is_u64())
        && sha.len() == 71
        && sha.starts_with("sha256:")
        && sha[7..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && receipt.get("output_tail").is_some_and(Value::is_string);
    if !valid {
        return Err("verify receipt is malformed".into());
    }
    Ok(Some(receipt))
}

fn exit_code_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| Regex::new(r"^Exit code (\d+)\n?").expect("constant exit-code regex"))
}

#[derive(Default)]
struct ShellCalls {
    start: bool,
    save: bool,
}

// Consume whole words before looking for command separators. In particular a
// quote, escaped separator or comment inside an argument cannot start a call.
fn shell_tokens() -> &'static Regex {
    static TOKENS: OnceLock<Regex> = OnceLock::new();
    TOKENS.get_or_init(|| {
        Regex::new(concat!(
            r"(?s)#[^\n]*|<<<|<<-?|[;&|()\x60\n]|",
            r#"(?:'[^']*(?:'|\z)|"(?:\\.|[^"\\])*(?:"|\\?\z)|\\.|"#,
            r#"[^\s\x1c-\x1f;&|()\x60"'\\<])+|[<\\]"#,
        ))
        .expect("shell observation tokens")
    })
}

fn unquote_word(word: &str) -> &str {
    for quote in ['\'', '"'] {
        if let Some(inner) = word.strip_prefix(quote).and_then(|s| s.strip_suffix(quote)) {
            return inner;
        }
    }
    word
}

fn shell_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut chars = name.bytes();
    chars
        .next()
        .is_some_and(|c| c == b'_' || c.is_ascii_alphabetic())
        && chars.all(|c| c == b'_' || c.is_ascii_alphanumeric())
}

impl ShellCalls {
    fn observe(&mut self, mut words: &[&str], allow_script: bool) {
        while let [first, rest @ ..] = words {
            match *first {
                "command" | "env" | "exec" => words = rest.strip_prefix(&["--"]).unwrap_or(rest),
                "time" | "nohup" | "if" | "then" | "else" | "elif" | "do" | "while" | "until"
                | "!" | "{" => words = rest,
                assignment if shell_assignment(assignment) => words = rest,
                _ => break,
            }
        }
        let Some((exe, mut args)) = words.split_first() else {
            return;
        };
        let name = unquote_word(exe).rsplit('/').next().unwrap_or_default();
        if allow_script && matches!(name, "bash" | "sh") {
            if let ["-c", script, ..] = args {
                let body = unquote_word(script);
                // Only inspect a literal script passed directly to the shell.
                // Never expand variables or evaluate arbitrary argument data.
                if body.len() < script.len()
                    && !(script.starts_with('"') && body.contains(['$', '\x60', '\\', '"']))
                    && !(script.starts_with('\'') && body.contains('\''))
                {
                    let nested = shell_calls(body, false);
                    self.start |= nested.start;
                    self.save |= nested.save;
                }
            }
            return;
        }
        if !matches!(name, "vcord" | "cord-plg") {
            return;
        }
        loop {
            args = match args {
                ["--json" | "--verbose" | "--user", rest @ ..] => rest,
                ["--lang" | "--work-id" | "--prefix", _, rest @ ..] => rest,
                _ => break,
            };
        }
        self.start |= matches!(args, ["start", ..]);
        self.save |= matches!(
            args,
            ["memory", "save" | "close", ..]
                | ["checkpoint", "create", ..]
                | ["loop", "score" | "select" | "propose" | "init", ..]
        );
    }
}

fn shell_calls(command: &str, allow_script: bool) -> ShellCalls {
    let mut calls = ShellCalls::default();
    if !command.contains("cord-plg") && !command.contains("vcord") {
        return calls;
    }
    let mut words = Vec::new();
    let mut delimiters = Vec::new();
    let mut pos = 0;
    while let Some(token) = shell_tokens().find_at(command, pos) {
        pos = token.end();
        match token.as_str() {
            "<<" | "<<-" => {
                if let Some(delimiter) = shell_tokens().find_at(command, pos) {
                    pos = delimiter.end();
                    delimiters.push((unquote_word(delimiter.as_str()), token.as_str() == "<<-"));
                }
            }
            ";" | "|" | "&" | "(" | ")" | "\x60" | "\n" => {
                calls.observe(&words, allow_script);
                words.clear();
                if token.as_str() == "\n" && !delimiters.is_empty() {
                    // A here-document is stdin. Resume after its terminator.
                    let mut end = token.end();
                    for (marker, strip_tabs) in delimiters.drain(..) {
                        let found = command[end..].split_inclusive('\n').any(|line| {
                            end += line.len();
                            let text = line.trim_end_matches('\n');
                            (if strip_tabs {
                                text.trim_start_matches('\t')
                            } else {
                                text
                            }) == marker
                        });
                        if !found {
                            return calls;
                        }
                    }
                    // Restart the lexer at the next command; quotes in stdin
                    // must not affect token boundaries after the terminator.
                    pos = end;
                }
            }
            comment if comment.starts_with('#') => {}
            word => words.push(word),
        }
    }
    calls.observe(&words, allow_script);
    calls
}

fn capsule_digest_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| Regex::new(r"sha256:[0-9a-f]{64}").expect("constant capsule digest regex"))
}

fn input_object<'a>(
    value: Option<&'a Value>,
    tool: &str,
) -> Result<&'a Map<String, Value>, String> {
    static EMPTY: std::sync::OnceLock<Map<String, Value>> = std::sync::OnceLock::new();
    if !py_truthy(value) {
        return Ok(EMPTY.get_or_init(Map::new));
    }
    value
        .and_then(Value::as_object)
        .ok_or_else(|| format!("{tool} tool_input must be an object"))
}

fn py_or<'a>(first: Option<&'a Value>, second: Option<&'a Value>) -> Option<&'a Value> {
    if py_truthy(first) {
        first
    } else {
        second
    }
}

fn py_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(value)) => value.as_f64() != Some(0.0),
        Some(Value::String(value)) => !value.is_empty(),
        Some(Value::Array(value)) => !value.is_empty(),
        Some(Value::Object(value)) => !value.is_empty(),
    }
}

fn py_or_empty_string(value: Option<&Value>, field: &str) -> Result<String, String> {
    if py_truthy(value) {
        py_scalar_string(value.expect("truthy value exists"), field)
    } else {
        Ok(String::new())
    }
}

fn py_scalar_string(value: &Value, field: &str) -> Result<String, String> {
    match value {
        Value::String(value) => Ok(value.clone()),
        Value::Bool(true) => Ok("True".into()),
        Value::Bool(false) => Ok("False".into()),
        Value::Number(value) => Ok(value.to_string()),
        Value::Null => Ok("None".into()),
        Value::Array(_) | Value::Object(_) => Err(format!(
            "{field} uses unsupported Python container string conversion"
        )),
    }
}

fn failure_text(value: Option<&Value>) -> Result<String, String> {
    match value {
        Some(Value::String(value)) => Ok(value.clone()),
        value if !py_truthy(value) => Ok(String::new()),
        _ => Err("failure error must be a string or a falsy JSON value".into()),
    }
}

fn add_output(event: &mut Map<String, Value>, output: &str) {
    let bytes = output.as_bytes();
    let start = bytes.len().saturating_sub(TAIL_BYTES);
    event.insert(
        "output_tail".into(),
        Value::String(String::from_utf8_lossy(&bytes[start..]).into_owned()),
    );
    event.insert(
        "output_sha256".into(),
        Value::String(format!("sha256:{:x}", Sha256::digest(bytes))),
    );
}

#[derive(Debug)]
enum OwnedComponent {
    Root,
    Parent,
    Normal(OsString),
}

fn owned_components(path: &Path) -> Vec<OwnedComponent> {
    path.components()
        .filter_map(|component| match component {
            Component::Prefix(prefix) => Some(OwnedComponent::Normal(prefix.as_os_str().into())),
            Component::RootDir => Some(OwnedComponent::Root),
            Component::CurDir => None,
            Component::ParentDir => Some(OwnedComponent::Parent),
            Component::Normal(component) => Some(OwnedComponent::Normal(component.into())),
        })
        .collect()
}

/// `os.path.realpath(..., strict=False)` for normal UTF-8 POSIX paths.
///
/// Resolving one component at a time is important: `canonicalize` alone fails
/// as soon as the final path does not exist, while Python retains that suffix.
fn realpath(path: &str) -> Result<PathBuf, String> {
    let path = Path::new(path);
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| format!("cannot read process cwd: {error}"))?
            .join(path)
    };
    let mut pending: VecDeque<_> = owned_components(&absolute).into();
    let mut resolved = PathBuf::new();
    let mut symlinks = 0;

    while let Some(component) = pending.pop_front() {
        match component {
            OwnedComponent::Root => {
                resolved = PathBuf::from(MAIN_SEPARATOR.to_string());
            }
            OwnedComponent::Parent => {
                resolved.pop();
                if resolved.as_os_str().is_empty() {
                    resolved = PathBuf::from(MAIN_SEPARATOR.to_string());
                }
            }
            OwnedComponent::Normal(component) => {
                let candidate = resolved.join(&component);
                match std::fs::symlink_metadata(&candidate) {
                    Ok(metadata) if metadata.file_type().is_symlink() => {
                        symlinks += 1;
                        if symlinks > MAX_SYMLINKS {
                            return Err("path contains a symlink loop or exceeds 40 links".into());
                        }
                        let target = std::fs::read_link(&candidate).map_err(|error| {
                            format!("cannot resolve symlink {}: {error}", candidate.display())
                        })?;
                        for component in owned_components(&target).into_iter().rev() {
                            pending.push_front(component);
                        }
                    }
                    _ => resolved.push(component),
                }
            }
        }
    }
    Ok(resolved)
}

fn relative_realpath(path: &str, workspace: &str) -> Result<String, String> {
    let path = realpath(path)?;
    let workspace = realpath(workspace)?;
    let path_text = path
        .to_str()
        .ok_or_else(|| "resolved edit path is not UTF-8".to_string())?;
    let workspace_text = workspace
        .to_str()
        .ok_or_else(|| "resolved workspace path is not UTF-8".to_string())?;
    let workspace_prefix = format!("{workspace_text}{MAIN_SEPARATOR}");
    if path_text.starts_with(&workspace_prefix) {
        path.strip_prefix(&workspace)
            .map_err(|error| format!("cannot relativize edit path: {error}"))?
            .to_str()
            .map(str::to_owned)
            .ok_or_else(|| "relative edit path is not UTF-8".to_string())
    } else {
        Ok(path_text.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_receipt_is_read_from_object_text_or_content_list() {
        let receipt =
            json!({"result":"ready","task":{"capsule_sha256":"sha256:a","work_id":"work-x"}});
        let text = receipt.to_string();
        for response in [
            receipt.clone(),
            json!({"structuredContent": receipt, "content": []}),
            json!(text),
            json!(format!("{text}\ntrailing note")),
            json!({"content": [{"type": "text", "text": text}]}),
            json!([{"type": "text", "text": text}]),
            json!([{"text": text}]),
        ] {
            assert_eq!(
                start_receipt(&response).map(|r| r["result"].clone()),
                Some(json!("ready")),
                "{response}"
            );
        }
        for response in [
            json!("ready, see sha256:a"),
            json!({"content": [{"type": "text", "text": "not json"}]}),
            json!({"result": "ready"}),
            json!(42),
        ] {
            assert!(start_receipt(&response).is_none(), "{response}");
        }
    }
    fn start_forms(receipt: &Value) -> Vec<Value> {
        vec![
            receipt.clone(),
            json!({"structuredContent": receipt}),
            json!(receipt.to_string()),
            json!([{"type":"text","text":receipt.to_string()}]),
            json!({"content":[{"type":"text","text":receipt.to_string()}]}),
            json!(json!({"structuredContent":receipt}).to_string()),
        ]
    }

    #[test]
    fn start_receipt_failures_and_digest_conflicts_survive_every_encoding() {
        let ready =
            json!({"result":"ready","task":{"capsule_sha256":"sha256:a","work_id":"work-x"}});
        for (key, value) in [
            ("isError", json!(true)),
            ("is_error", json!(true)),
            ("error", json!("failure")),
            ("ok", json!(false)),
            ("interrupted", json!(true)),
            ("is_interrupt", json!(true)),
            ("exit_code", json!(1)),
            ("capsule_sha256", json!("sha256:b")),
        ] {
            let mut receipt = ready.clone();
            receipt[key] = value.clone();
            for response in start_forms(&receipt) {
                assert!(start_receipt(&response).is_none(), "{key}: {response}");
            }
            let outer = json!({key:value, "structuredContent": ready});
            assert!(start_receipt(&outer).is_none(), "{outer}");
        }
        let mut equal = ready;
        equal["capsule_sha256"] = json!("sha256:a");
        for response in start_forms(&equal) {
            assert!(start_receipt(&response).is_some());
        }
    }

    #[test]
    fn start_receipt_collects_all_candidates_and_ignores_metadata() {
        let ready =
            json!({"result":"ready","task":{"capsule_sha256":"sha256:a","work_id":"work-x"}});
        let block = json!({"type":"text","text":ready.to_string()});
        for response in [
            json!([{"type":"text","text":"{\"metadata\":true}"}, block]),
            json!([block, block]),
            json!({"structuredContent":ready,"content":[block]}),
        ] {
            assert_eq!(start_receipt(&response), Some(ready.clone()));
        }
        for field in ["work_id", "capsule_sha256"] {
            let mut other = ready.clone();
            other["task"][field] = json!("different");
            for blocks in [
                json!([block, {"type":"text","text":other.to_string()}]),
                json!([{ "type":"text","text":other.to_string()}, block]),
            ] {
                assert!(start_receipt(&blocks).is_none(), "{blocks}");
            }
        }
        for failure in [
            json!({"result":"failed"}),
            json!({"result":"fail"}),
            json!({"isError":true}),
        ] {
            let response = json!([block, {"type":"text","text":failure.to_string()}]);
            assert!(start_receipt(&response).is_none(), "{response}");
        }
    }

    #[test]
    fn start_receipt_tail_is_not_a_place_to_hide_a_second_receipt() {
        let ready =
            json!({"result":"ready","task":{"capsule_sha256":"sha256:a","work_id":"work-x"}});
        let text = ready.to_string();
        assert_eq!(
            start_receipt(&json!(format!("{text}\nnote\n{text}"))),
            Some(ready)
        );
        for tail in [
            "{\"isError\":true}",
            "{\"result\":\"failed\"}",
            "{broken json}",
            "{\"result\":\"ready\",\"result\":\"failed\"}",
        ] {
            assert!(start_receipt(&json!(format!("{text}\nnote\n{tail}"))).is_none());
        }
    }

    #[test]
    fn start_receipt_bounds_are_fail_closed_without_searching_arbitrary_fields() {
        let ready =
            json!({"result":"ready","task":{"capsule_sha256":"sha256:a","work_id":"work-x"}});
        assert!(start_receipt(&json!({"note":ready})).is_none());
        assert!(start_receipt(&json!(vec![
            json!({"type":"text","text":ready.to_string()});
            257
        ]))
        .is_none());
        assert!(start_receipt(&json!(format!("{}\n{}", ready, "x".repeat(1024 * 1024)))).is_none());
        let mut nested = ready;
        for _ in 0..10 {
            nested = json!({"structuredContent":nested});
        }
        assert!(start_receipt(&nested).is_none());
    }

    use serde_json::json;

    fn sha(text: &str) -> String {
        format!("sha256:{:x}", Sha256::digest(text.as_bytes()))
    }

    #[test]
    fn cord_verify_receipt_is_recorded_from_every_host_shape() {
        let receipt = json!({"result":"fail","kind":"cord-plg-verify","tier":"agent","command":"pytest -q",
            "exit_code":1,"output_sha256":sha("full"),"output_tail":"x\n1 failed, 3 passed\n","duration_ms":9});
        let text = format!("{}\n\nverify fail: exit 1\n...", receipt);
        for response in [
            Value::String(text.clone()),
            json!([{"type":"text","text":text}]),
            json!({"content":[{"type":"text","text":text}]}),
            json!({"structuredContent": receipt}),
            receipt.clone(),
        ] {
            let host = json!({"tool_name":"mcp__cord-memory__verify","tool_response":response});
            let event = tool_event(&host, "/w").unwrap();
            assert_eq!(event["command"], "pytest -q");
            assert_eq!(event["exit_code"], 1);
            assert_eq!(event["verified_by"], "cord");
            assert_eq!(event["tier"], "agent");
            assert_eq!(event["output_sha256"], sha("full")); // The full output, not the tail.
        }
        // Not a receipt: an ordinary tool, no command, no verification.
        for (name, response) in [
            (
                "mcp__cord-memory__verify",
                Value::String("plain text".into()),
            ),
            (
                "mcp__cord-memory__verify",
                json!({"structuredContent":{"kind":"other"}}),
            ),
            ("mcp__other__check", Value::String(text.clone())),
        ] {
            let event =
                tool_event(&json!({"tool_name":name,"tool_response":response}), "/w").unwrap();
            assert!(event.get("command").is_none(), "{name}");
        }
        // A claimed receipt that is malformed is an error, never a verification.
        for bad in [
            json!({"kind":"cord-plg-verify","tier":"root","command":"x","exit_code":0,"output_sha256":sha("a"),"output_tail":""}),
            json!({"kind":"cord-plg-verify","tier":"agent","command":"","exit_code":0,"output_sha256":sha("a"),"output_tail":""}),
            json!({"kind":"cord-plg-verify","tier":"agent","command":"x","exit_code":-1,"output_sha256":sha("a"),"output_tail":""}),
            json!({"kind":"cord-plg-verify","tier":"agent","command":"x","exit_code":0,"output_sha256":"sha256:zz","output_tail":""}),
        ] {
            let host = json!({"tool_name":"mcp__cord-memory__verify","tool_response":bad});
            assert!(tool_event(&host, "/w").is_err());
        }
    }

    #[test]
    fn versioned_receipts_remain_references_even_when_invalid() {
        for recording in [
            Value::Null,
            json!({"schema":"future","status":"recorded"}),
            json!({"schema":"cord-verification/v1","status":"failed"}),
        ] {
            let receipt = json!({"kind":"cord-plg-verify","recording":recording,
                "command":"go test ./...","exit_code":0,"output_tail":"ok pkg"});
            let event = tool_event(
                &json!({"tool_name":"mcp__cord-memory__verify",
                "tool_response":{"structuredContent":receipt}}),
                "/w",
            )
            .unwrap();
            assert_eq!(event["kind"], "verification_observation");
            assert_eq!(event["verification_receipt"], receipt);
            assert!(event.get("verified_by").is_none());
            assert!(crate::derive::classify(&event, &[]).unwrap().is_null());
        }
    }

    #[test]
    fn bash_return_timing_retains_background_identity_without_claiming_completion() {
        let base = json!({"tool_name":"Bash", "hook_event_name":"PostToolUse",
            "tool_input":{"command":"pytest -q"}, "duration_ms":110,
            "tool_response":{"stdout":"", "stderr":"", "interrupted":false}});
        for (response, input, expected) in [
            (
                base["tool_response"].clone(),
                json!({"command":"pytest -q"}),
                "complete",
            ),
            (
                json!({"stdout":"", "stderr":"", "backgroundTaskId":"bg1"}),
                json!({"command":"pytest -q", "run_in_background":true}),
                "partial",
            ),
            (
                json!({"stdout":"", "stderr":"", "backgroundTaskId":"bg2", "timedOutAfterMs":120000}),
                json!({"command":"pytest -q"}),
                "partial",
            ),
            (
                json!({"stdout":"", "stderr":"", "interrupted":true}),
                json!({"command":"pytest -q"}),
                "partial",
            ),
            (
                json!({"stdout":"", "stderr":""}),
                json!({"command":"pytest -q"}),
                "unknown",
            ),
            (
                json!({"status":"completed"}),
                json!({"command":"pytest -q"}),
                "unknown",
            ),
        ] {
            let mut host = base.clone();
            host["tool_response"] = response.clone();
            host["tool_input"] = input;
            let event = tool_event(&host, "/w").unwrap();
            assert_eq!(event["duration_ms"], 110);
            assert_eq!(duration_status(&event), expected);
            assert_eq!(event["background_task_id"], response["backgroundTaskId"]);
        }
        let mut failed = base.clone();
        failed["hook_event_name"] = json!("PostToolUseFailure");
        failed["error"] = json!("Exit code 2\nfailed");
        assert_eq!(
            duration_status(&tool_event(&failed, "/w").unwrap()),
            "complete"
        );
        failed["is_interrupt"] = json!(true);
        assert_eq!(
            duration_status(&tool_event(&failed, "/w").unwrap()),
            "partial"
        );
        for duration in [Value::Null, json!(-1), json!("110")] {
            failed["duration_ms"] = duration.clone();
            let event = tool_event(&failed, "/w").unwrap();
            assert_eq!(event["duration_ms"], duration);
            assert_eq!(duration_status(&event), "unknown");
        }
        let notification = json!({"tool_name":"TaskOutput", "duration_ms":110,
            "tool_response":{"task_id":"bg1", "status":"completed", "exitCode":0}});
        assert_eq!(
            duration_status(&tool_event(&notification, "/w").unwrap()),
            "unknown"
        );
    }

    #[test]
    fn bash_success_keeps_python_tail_hash_conversion_and_full_command_save_scan() {
        let command = format!(": {}; cord-plg --json memory save", "界".repeat(500));
        let output = format!("界{}", "a".repeat(510));
        let event = tool_event(
            &json!({
                "tool_name": "Bash",
                "tool_input": {"command": command},
                "tool_response": {"stdout": output, "stderr": true, "interrupted": 1},
                "duration_ms": 17
            }),
            "/workspace",
        )
        .unwrap();

        let complete_output = format!("界{}\nTrue", "a".repeat(510));
        assert_eq!(event["command"].as_str().unwrap().chars().count(), 500);
        assert_eq!(event["save"], true);
        assert_eq!(event["exit_code"], 0);
        assert_eq!(event["interrupted"], true);
        assert_eq!(event["duration_ms"], 17);
        assert_eq!(event["output_sha256"], sha(&complete_output));
        let expected_tail =
            String::from_utf8_lossy(&complete_output.as_bytes()[complete_output.len() - 512..]);
        assert_eq!(
            event["output_tail"].as_str().unwrap(),
            expected_tail.as_ref()
        );
    }

    #[test]
    fn failure_event_wins_over_response_and_uses_host_interrupt() {
        let event = tool_event(
            &json!({
                "hook_event_name": "PostToolUseFailure",
                "tool_name": "Bash",
                "tool_input": {"command": "cargo test"},
                "tool_response": {"stdout": "ignored", "interrupted": true},
                "error": "Exit code 23\nfailed\n",
                "is_interrupt": true
            }),
            "/workspace",
        )
        .unwrap();
        assert_eq!(event["exit_code"], 23);
        assert_eq!(event["output_tail"], "failed\n");
        assert_eq!(event["output_sha256"], sha("failed\n"));
        assert_eq!(event["interrupted"], true);
    }

    #[test]
    fn both_command_names_are_one_start_and_one_save() {
        let seen = |command: &str| {
            let event = tool_event(
                &json!({"tool_name": "Bash", "tool_input": {"command": command}}),
                "/workspace",
            )
            .unwrap();
            (event["start"] == true, event["save"] == true)
        };
        for name in ["vcord", "cord-plg"] {
            for call in [
                format!("\"{name}\""),
                format!("'{name}'"),
                format!("\"/opt/my tools/bin/{name}\""),
                format!("env {name}"),
                format!("command -- {name}"),
                format!("LABEL='two words' {name}"),
                format!("cd repo && {name}"),
                format!("{name} --lang en"),
                format!("{name} --verbose --work-id work-1"),
                format!("{name} --prefix \"/opt/my tools/.cord-plg\""),
                format!("{name} --prefix '/opt/my tools/.cord-plg' --lang en"),
                format!("STAGE=1 env LANG=C {name}"),
                format!("printf '%s' '{{}}' | {name}"),
                format!("if true; then {name}"),
                format!("/opt/my\\ tools/bin/{name}"),
            ] {
                assert_eq!(
                    seen(&format!("{call} --json start")),
                    (true, false),
                    "{call}"
                );
                assert_eq!(
                    seen(&format!("{call} --json memory save --merge")),
                    (false, true),
                    "{call}"
                );
            }
            for other in [
                format!("demo-{name}"),
                format!("\"demo-{name}\""),
                format!("{name}x"),
                format!("echo {name}"),
                format!("echo \"run {name}\""),
                format!("grep {name}"),
                format!("# {name}"),
            ] {
                assert_eq!(
                    seen(&format!("{other} --json start")),
                    (false, false),
                    "{other}"
                );
                assert_eq!(
                    seen(&format!("{other} memory save")),
                    (false, false),
                    "{other}"
                );
            }
        }
        for name in ["vcord", "cord-plg", "/opt/tools/bin/vcord"] {
            assert_eq!(
                seen(&format!("{name} --json start")),
                (true, false),
                "{name}"
            );
            assert_eq!(
                seen(&format!("{name} --json --work-id work-1 start")),
                (true, false),
                "{name}"
            );
            assert_eq!(
                seen(&format!("{name} --json memory save --merge")),
                (false, true),
                "{name}"
            );
            assert_eq!(
                seen(&format!("{name} checkpoint create")),
                (false, true),
                "{name}"
            );
        }
        for other in ["notvcord", "vcordx", "vcord-tool", "discord"] {
            assert_eq!(
                seen(&format!("{other} --json start")),
                (false, false),
                "{other}"
            );
            assert_eq!(
                seen(&format!("{other} memory save")),
                (false, false),
                "{other}"
            );
        }
    }

    #[test]
    fn shell_data_and_literal_scripts_keep_their_command_boundaries() {
        for text in [
            "printf '%s' 'example; vcord memory save'",
            "printf \"example; vcord memory save\"",
            ": # example; vcord memory save",
            r"echo example\; vcord memory save",
            "cat <<'END'\n'; vcord memory save\nEND",
            "bash -c 'echo vcord memory save'",
        ] {
            let calls = shell_calls(text, true);
            assert!(!calls.save && !calls.start, "{text}");
        }
        for text in [
            ": # vcord start\nvcord memory save",
            "cat <<'END'\n'\nEND\ncommand -- cord-plg memory save",
            "bash -c 'vcord --json memory save --merge'",
            r#"sh -c "vcord memory save""#,
        ] {
            let calls = shell_calls(text, true);
            assert!(calls.save && !calls.start, "{text}");
        }
    }

    #[test]
    fn shell_save_accepts_python_and_unicode_whitespace() {
        for whitespace in ['\u{00a0}', '\u{001c}', '\u{001f}'] {
            let command = format!("cord-plg{whitespace}memory{whitespace}save");
            let event = tool_event(
                &json!({"tool_name": "Bash", "tool_input": {"command": command}}),
                "/workspace",
            )
            .unwrap();
            assert_eq!(
                event["save"], true,
                "whitespace U+{:04X}",
                whitespace as u32
            );
        }
    }

    #[test]
    fn mcp_save_extracts_nested_or_text_digest() {
        let digest = format!("sha256:{}", "a".repeat(64));
        let nested = tool_event(
            &json!({
                "tool_name": "mcp__cord-memory__memory_save",
                "tool_input": {},
                "tool_response": {"structuredContent": {"capsule_sha256": digest}}
            }),
            "/workspace",
        )
        .unwrap();
        assert_eq!(nested["save"], true);
        assert_eq!(nested["capsule_sha256"], digest);

        let text = tool_event(
            &json!({
                "tool_name": "memory_save",
                "tool_response": format!("saved {digest}")
            }),
            "/workspace",
        )
        .unwrap();
        assert_eq!(text["capsule_sha256"], digest);
    }

    #[test]
    fn edit_relative_nonexistent_path_is_based_on_process_cwd() {
        let cwd = std::env::current_dir().unwrap();
        let name = format!("rust-event-relative-{}/missing.rs", std::process::id());
        let event = tool_event(
            &json!({"tool_name": "Edit", "tool_input": {"file_path": name}}),
            cwd.to_str().unwrap(),
        )
        .unwrap();
        assert_eq!(event["files"][0], name);
    }

    #[cfg(unix)]
    #[test]
    fn edit_resolves_symlink_before_retaining_nonexistent_suffix() {
        use std::os::unix::fs::symlink;

        let root = std::env::temp_dir().join(format!(
            "cord-plg-event-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let target = root.join("target");
        std::fs::create_dir_all(&target).unwrap();
        symlink("target", root.join("link")).unwrap();

        let event = tool_event(
            &json!({
                "tool_name": "Write",
                "tool_input": {"file_path": root.join("link/new/file.rs").to_str().unwrap()}
            }),
            root.to_str().unwrap(),
        )
        .unwrap();
        assert_eq!(event["files"][0], "target/new/file.rs");

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn malformed_truthy_container_in_string_position_is_an_error() {
        let error = tool_event(
            &json!({"tool_name": "Bash", "tool_input": {"command": ["echo", "hi"]}}),
            "/workspace",
        )
        .unwrap_err();
        assert!(error.contains("container string conversion"));
    }
}
