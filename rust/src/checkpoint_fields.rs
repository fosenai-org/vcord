//! Isolated request normalization for prepared workspace checkpoints.
//!
//! This module only parses and bounds the user-supplied request. It does not
//! select a basis, adjudicate workflow state, publish a capsule, or dispatch
//! to the production path.

use crate::checkpoint_format::parse_exact;
use serde_json::{Map, Value};

const FIELD_NAMES: [&str; 6] = [
    "objective",
    "constraints",
    "stage",
    "unresolved",
    "evidenceRefs",
    "next",
];
const REQUEST_KEYS: [&str; 14] = [
    "objective",
    "constraints",
    "stage",
    "unresolved",
    "evidenceRefs",
    "next",
    "summary",
    "phase",
    "carry_over",
    "closed",
    "workflow_spec",
    "provenance",
    "structure_delta",
    "project_ref",
];

fn py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

pub(crate) fn normalized(text: &str, limit: usize) -> String {
    text.split(py_space)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(limit)
        .collect()
}

fn checked_length(name: &str, text: String, limit: usize) -> Result<String, String> {
    if text.chars().count() > limit {
        return Err(format!("field_too_long:{name}:{limit}"));
    }
    Ok(text)
}

fn checked_text(name: &str, text: &str, limit: usize) -> Result<String, String> {
    checked_length(name, normalized(text, limit + 1), limit)
}

fn unknown(reason: &str) -> Value {
    let mut out = Map::new();
    out.insert("state".into(), Value::String("unknown".into()));
    out.insert("reason".into(), Value::String(reason.into()));
    Value::Object(out)
}

fn known(value: Value) -> Value {
    let mut out = Map::new();
    out.insert("state".into(), Value::String("known".into()));
    out.insert("value".into(), value);
    Value::Object(out)
}

enum FieldInput<'a> {
    Missing,
    Unknown(String),
    Value(&'a Value),
}

fn field_input<'a>(value: &'a Value, name: &str) -> Result<FieldInput<'a>, String> {
    if value.is_null() {
        return Ok(FieldInput::Missing);
    }
    if let Some(object) = value.as_object() {
        match object.get("state").and_then(Value::as_str) {
            Some("unknown") => {
                let reason = object.get("reason").and_then(Value::as_str).unwrap_or("");
                if reason.trim_matches(py_space).is_empty() {
                    return Err(format!("field_unknown_needs_reason:{name}"));
                }
                return Ok(FieldInput::Unknown(checked_text(
                    &format!("{name}.reason"),
                    reason,
                    200,
                )?));
            }
            Some("known") => {
                return Ok(object
                    .get("value")
                    .map(FieldInput::Value)
                    .unwrap_or(FieldInput::Value(&Value::Null)))
            }
            _ => {}
        }
    }
    Ok(FieldInput::Value(value))
}

fn valid_digest(text: &str) -> bool {
    text.len() == 71
        && text.starts_with("sha256:")
        && text[7..]
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn finite_metric(value: &Value) -> bool {
    let Some(number) = value.as_number() else {
        return false;
    };
    let spelling = number.to_string();
    if !spelling
        .bytes()
        .any(|byte| matches!(byte, b'.' | b'e' | b'E'))
    {
        return true;
    }
    spelling
        .parse::<f64>()
        .is_ok_and(|number| number.is_finite())
}

pub(crate) fn bounded(name: &str, input: Option<&Value>) -> Result<Value, String> {
    let null = Value::Null;
    let input = field_input(input.unwrap_or(&null), name)?;
    let value = match input {
        FieldInput::Missing => return Ok(unknown("not_provided")),
        FieldInput::Unknown(reason) => return Ok(unknown(&reason)),
        FieldInput::Value(value) => value,
    };

    match name {
        "constraints" | "unresolved" => {
            let items = value
                .as_array()
                .ok_or_else(|| format!("field_invalid:{name}"))?;
            if items.len() > 32 {
                return Err(format!("field_overflow:{name}"));
            }
            if items.iter().any(|item| {
                item.as_str()
                    .is_none_or(|text| text.trim_matches(py_space).is_empty())
            }) {
                return Err(format!("field_invalid:{name}"));
            }
            Ok(known(Value::Array(
                items
                    .iter()
                    .map(|item| checked_text(name, item.as_str().unwrap(), 500).map(Value::String))
                    .collect::<Result<Vec<_>, _>>()?,
            )))
        }
        "objective" | "stage" => {
            let text = value
                .as_str()
                .filter(|text| !text.trim_matches(py_space).is_empty())
                .ok_or_else(|| format!("field_invalid:{name}"))?;
            Ok(known(Value::String(checked_text(name, text, 1000)?)))
        }
        "evidenceRefs" => bounded_evidence(value),
        "next" => bounded_next(value),
        _ => Err(format!("field_invalid:{name}")),
    }
}

// Also validate completion evidence before an inherited-history window can
// omit it. New declarations have not yet been preserved in any old capsule.
pub(crate) fn bounded_evidence(value: &Value) -> Result<Value, String> {
    let refs = value
        .as_array()
        .ok_or_else(|| "field_invalid:evidenceRefs".to_string())?;
    let mut out = Vec::new();
    for reference in refs {
        let object = reference
            .as_object()
            .ok_or_else(|| "field_invalid:evidenceRefs".to_string())?;
        let locator = object
            .get("locator")
            .and_then(Value::as_str)
            .filter(|text| !text.trim_matches(py_space).is_empty())
            .ok_or_else(|| "field_invalid:evidenceRefs".to_string())?;
        let mut item = Map::new();
        item.insert(
            "locator".into(),
            Value::String(checked_length(
                "evidenceRefs.locator",
                locator.trim_matches(py_space).into(),
                500,
            )?),
        );

        if let Some(digest) = object.get("sha256").filter(|value| !value.is_null()) {
            let digest = digest
                .as_str()
                .filter(|text| valid_digest(text))
                .ok_or_else(|| "field_invalid:evidenceRefs.sha256".to_string())?;
            item.insert("sha256".into(), Value::String(digest.into()));
        }
        if let Some(note) = object.get("note").and_then(Value::as_str) {
            if !note.trim_matches(py_space).is_empty() {
                item.insert(
                    "note".into(),
                    Value::String(checked_text("evidenceRefs.note", note, 300)?),
                );
            }
        }
        if let Some(metric) = object.get("metric").filter(|value| !value.is_null()) {
            if !finite_metric(metric) {
                return Err("field_invalid:evidenceRefs.metric".into());
            }
            item.insert("metric".into(), metric.clone());
        }
        out.push(Value::Object(item));
    }
    if refs.len() > 32 {
        return Err("field_overflow:evidenceRefs".into());
    }
    Ok(known(Value::Array(out)))
}

fn bounded_next(value: &Value) -> Result<Value, String> {
    let owned;
    let value = if let Some(text) = value.as_str() {
        let mut object = Map::new();
        object.insert("kind".into(), Value::String("instruction".into()));
        object.insert("text".into(), Value::String(text.into()));
        owned = Value::Object(object);
        &owned
    } else {
        value
    };
    let object = value
        .as_object()
        .ok_or_else(|| "field_invalid:next".to_string())?;
    let kind = object
        .get("kind")
        .and_then(Value::as_str)
        .filter(|kind| matches!(*kind, "instruction" | "human_action"))
        .ok_or_else(|| "field_invalid:next".to_string())?;
    let text = object
        .get("text")
        .and_then(Value::as_str)
        .filter(|text| !text.trim_matches(py_space).is_empty())
        .ok_or_else(|| "field_invalid:next".to_string())?;
    let mut out = Map::new();
    out.insert("kind".into(), Value::String(kind.into()));
    out.insert(
        "text".into(),
        Value::String(checked_text("next", text, 1000)?),
    );
    Ok(known(Value::Object(out)))
}

fn valid_provenance(value: &Value) -> bool {
    value.as_object().is_some_and(|object| {
        !object.is_empty()
            && object.keys().all(|key| FIELD_NAMES.contains(&key.as_str()))
            && object.values().all(|value| {
                value
                    .as_str()
                    .is_some_and(|origin| matches!(origin, "derived" | "declared" | "inherited"))
            })
    })
}

/// Parse one bounded structured checkpoint request.
///
/// Plain summaries intentionally remain on the candidate legacy-v2 path; this
/// isolated v3 normalizer never silently upgrades them.
/// What an agent may send in one request.
pub const REQUEST_LIMIT: usize = 8192;
/// A request Cord composed itself (a merge, an auto-save): the inherited state
/// plus the change. Its size is bounded by the per-field limits (32 items, 500
/// or 1000 characters each), not by what one agent request may carry; checking
/// it against the request limit refused small changes once the state grew.
pub const COMPOSED_LIMIT: usize = 256 * 1024;

pub fn parse_request(raw: &[u8]) -> Result<Value, String> {
    parse_request_bounded(raw, REQUEST_LIMIT)
}

pub fn parse_request_bounded(raw: &[u8], limit: usize) -> Result<Value, String> {
    if raw.len() > limit {
        return Err("summary_too_large".into());
    }
    let text = std::str::from_utf8(raw).map_err(|_| "summary_invalid_utf8".to_string())?;
    let text = text.trim_matches(py_space);
    if !text.starts_with('{') {
        return Err("candidate_legacy_summary_unsupported".into());
    }
    let request = parse_exact(text.as_bytes()).map_err(|error| {
        if error == "duplicate_json_key" {
            error
        } else {
            "fields_json_invalid".into()
        }
    })?;
    let object = request
        .as_object()
        .ok_or_else(|| "fields_json_invalid".to_string())?;

    let phase = match object.get("phase") {
        None => Value::Null,
        Some(value) if value.as_str().is_some_and(|text| !text.is_empty()) => value.clone(),
        Some(_) => return Err("fields_json_invalid".into()),
    };
    let carry_over = match object.get("carry_over") {
        None => false,
        Some(value) => value
            .as_bool()
            .ok_or_else(|| "fields_json_invalid".to_string())?,
    };
    let close_request = match object.get("closed") {
        None => false,
        Some(value) => value
            .as_bool()
            .ok_or_else(|| "fields_json_invalid".to_string())?,
    };
    let workflow_spec = match object.get("workflow_spec") {
        None => Value::Null,
        Some(value) if value.as_str().is_some_and(|text| !text.is_empty()) && !phase.is_null() => {
            value.clone()
        }
        Some(_) => return Err("fields_json_invalid".into()),
    };
    let provenance = match object.get("provenance") {
        None | Some(Value::Null) => Value::Null,
        Some(value) if valid_provenance(value) => value.clone(),
        Some(_) => return Err("fields_json_invalid".into()),
    };

    let mut unknown_keys: Vec<_> = object
        .keys()
        .filter(|key| !REQUEST_KEYS.contains(&key.as_str()))
        .cloned()
        .collect();
    if !unknown_keys.is_empty() {
        unknown_keys.sort();
        return Err(format!("fields_unknown_key:{}", unknown_keys.join(",")));
    }

    let mut fields = Map::new();
    for name in FIELD_NAMES {
        fields.insert(name.into(), bounded(name, object.get(name))?);
    }

    let summary = match object.get("summary") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => normalized(text, usize::MAX),
        Some(_) => return Err("fields_json_invalid".into()),
    };
    let summary = if summary.is_empty() {
        let mut parts = Vec::new();
        if fields["objective"]["state"] == "known" {
            parts.push(format!(
                "Objective: {}",
                fields["objective"]["value"]
                    .as_str()
                    .expect("bounded objective is text")
            ));
        }
        if fields["next"]["state"] == "known" {
            parts.push(format!(
                "Next: {}",
                fields["next"]["value"]["text"]
                    .as_str()
                    .expect("bounded next text is text")
            ));
        }
        if parts.is_empty() {
            "Structured continuation; see fields.".into()
        } else {
            parts.join(" ")
        }
    } else {
        summary
    };

    let mut out = Map::new();
    out.insert("fields".into(), Value::Object(fields));
    out.insert(
        "summary".into(),
        Value::String(checked_length("summary", summary, 2048)?),
    );
    out.insert("phase".into(), phase);
    out.insert("workflow_spec".into(), workflow_spec);
    out.insert("carry_over".into(), Value::Bool(carry_over));
    out.insert("close_request".into(), Value::Bool(close_request));
    out.insert("provenance".into(), provenance);
    // Checked where it is applied (task_structure), against the parent.
    // Present only when sent, so an ordinary request normalizes as before.
    if let Some(reference) = object.get("project_ref") {
        crate::checkpoint_store::project::validate_ref(reference)?;
        out.insert("project_ref".into(), reference.clone());
    }
    if let Some(delta) = object.get("structure_delta") {
        out.insert("structure_delta".into(), delta.clone());
    }
    Ok(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalizes_ordinary_and_workflow_requests() {
        let raw = br#"{
          "objective":"  ship\u001c safely  ",
          "constraints":["  one\t two  "],
          "stage":{"state":"unknown","reason":"  waiting\n owner "},
          "unresolved":[],
          "evidenceRefs":[{"locator":"  file:///x  ","note":" a\n b ","metric":2.5}],
          "next":"  run\t tests ",
          "phase":"verify","workflow_spec":"loop/v0","carry_over":true,"closed":true,
          "provenance":{"objective":"declared"}
        }"#;
        let got = parse_request(raw).unwrap();
        assert_eq!(got["fields"]["objective"]["value"], "ship safely");
        assert_eq!(got["fields"]["constraints"]["value"], json!(["one two"]));
        assert_eq!(got["fields"]["stage"]["reason"], "waiting owner");
        assert_eq!(
            got["fields"]["evidenceRefs"]["value"][0]["locator"],
            "file:///x"
        );
        assert_eq!(got["fields"]["evidenceRefs"]["value"][0]["metric"], 2.5);
        assert_eq!(got["summary"], "Objective: ship safely Next: run tests");
        assert_eq!(got["phase"], "verify");
        assert_eq!(got["workflow_spec"], "loop/v0");
        assert_eq!(got["carry_over"], true);
        assert_eq!(got["close_request"], true);
        assert_eq!(got["provenance"], json!({"objective":"declared"}));
    }

    #[test]
    fn bounds_by_unicode_char_and_list_count() {
        let items: Vec<_> = (0..33)
            .map(|index| Value::String(format!("{index}:{}", "界".repeat(600))))
            .collect();
        let raw = serde_json::to_vec(&json!({
            "objective": "界".repeat(1100),
            "constraints": items,
            "summary": "界".repeat(2200)
        }))
        .unwrap();
        assert!(raw.len() > 8192);
        assert_eq!(parse_request(&raw).unwrap_err(), "summary_too_large");

        let compact = serde_json::to_vec(&json!({
            "objective": "界".repeat(1001),
            "constraints": (0..33).map(|n| n.to_string()).collect::<Vec<_>>()
        }))
        .unwrap();
        assert_eq!(
            parse_request(&compact).unwrap_err(),
            "field_too_long:objective:1000"
        );
        for field in ["constraints", "unresolved", "evidenceRefs"] {
            let item = if field == "evidenceRefs" {
                json!({"locator":"x"})
            } else {
                json!("x")
            };
            let raw = serde_json::to_vec(&json!({field:vec![item.clone();32]})).unwrap();
            assert_eq!(
                parse_request(&raw).unwrap()["fields"][field]["value"]
                    .as_array()
                    .unwrap()
                    .len(),
                32
            );
            let raw = serde_json::to_vec(&json!({field:vec![item;33]})).unwrap();
            assert_eq!(
                parse_request(&raw).unwrap_err(),
                format!("field_overflow:{field}")
            );
        }
    }

    #[test]
    fn declared_text_limits_refuse_loss_and_keep_existing_whitespace_rules() {
        let request = |field: &str, text: String| match field {
            "constraints" | "unresolved" => json!({field:[text]}),
            "evidenceRefs.locator" => json!({"evidenceRefs":[{"locator":text}]}),
            "evidenceRefs.note" => json!({"evidenceRefs":[{"locator":"proof", "note":text}]}),
            _ => json!({field:text}),
        };
        for (field, limit) in [
            ("objective", 1000),
            ("stage", 1000),
            ("next", 1000),
            ("constraints", 500),
            ("unresolved", 500),
            ("evidenceRefs.locator", 500),
            ("evidenceRefs.note", 300),
            ("summary", 2048),
        ] {
            let text = format!("\u{1c} {} \u{3000}", "界".repeat(limit));
            let raw = serde_json::to_vec(&request(field, text)).unwrap();
            assert!(parse_request(&raw).is_ok(), "{field}");
            let raw = serde_json::to_vec(&request(field, "界".repeat(limit + 1))).unwrap();
            assert_eq!(
                parse_request(&raw).unwrap_err(),
                format!("field_too_long:{field}:{limit}")
            );
        }
        for field in FIELD_NAMES {
            let raw =
                serde_json::to_vec(&json!({field:{"state":"unknown","reason":"界".repeat(201)}}))
                    .unwrap();
            assert_eq!(
                parse_request(&raw).unwrap_err(),
                format!("field_too_long:{field}.reason:200")
            );
        }
        // Display normalization keeps its independent, intentional truncation contract.
        assert_eq!(normalized("abc def", 3), "abc");
    }

    #[test]
    fn nulls_become_unknown_and_large_integers_survive() {
        let got = parse_request(
            br#"{"objective":null,"evidenceRefs":[{"locator":"x","metric":123456789012345678901234567890}],"closed":false}"#,
        )
        .unwrap();
        assert_eq!(
            got["fields"]["objective"],
            json!({"state":"unknown","reason":"not_provided"})
        );
        assert_eq!(
            got["fields"]["evidenceRefs"]["value"][0]["metric"].to_string(),
            "123456789012345678901234567890"
        );
        assert!(got["phase"].is_null());
        assert!(got["workflow_spec"].is_null());
        assert!(got["provenance"].is_null());
        assert_eq!(got["close_request"], false);
    }

    #[test]
    fn rejects_invalid_and_legacy_candidates_with_exact_reasons() {
        let cases: &[(&[u8], &str)] = &[
            (b"plain summary", "candidate_legacy_summary_unsupported"),
            (b"\xff", "summary_invalid_utf8"),
            (br#"{"a":1,"a":2}"#, "duplicate_json_key"),
            (br#"{"z":1,"a":2}"#, "fields_unknown_key:a,z"),
            (br#"{"phase":null}"#, "fields_json_invalid"),
            (br#"{"workflow_spec":"loop/v0"}"#, "fields_json_invalid"),
            (br#"{"provenance":{}}"#, "fields_json_invalid"),
            (br#"{"closed":"true"}"#, "fields_json_invalid"),
            (br#"{"closed":1}"#, "fields_json_invalid"),
            (br#"{"closed":{}}"#, "fields_json_invalid"),
            (br#"{"closed":null}"#, "fields_json_invalid"),
            (
                br#"{"objective":{"state":"unknown","reason":"\u001c"}}"#,
                "field_unknown_needs_reason:objective",
            ),
            (
                br#"{"evidenceRefs":[{"locator":"x","metric":true}]}"#,
                "field_invalid:evidenceRefs.metric",
            ),
            (
                br#"{"evidenceRefs":[{"locator":"x","metric":1e400}]}"#,
                "field_invalid:evidenceRefs.metric",
            ),
        ];
        for (raw, reason) in cases {
            assert_eq!(parse_request(raw).unwrap_err(), *reason, "{raw:?}");
        }
    }

    #[test]
    fn implementation_has_no_python_process_escape() {
        let source = include_str!("checkpoint_fields.rs");
        for forbidden in [
            ["python", "3"].concat(),
            ["std", "::", "process"].concat(),
            ["Command", "::"].concat(),
        ] {
            assert!(!source.contains(&forbidden));
        }
    }
}
