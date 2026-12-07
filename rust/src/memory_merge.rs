//! Pure composition for incremental `memory save --merge` requests.
//!
//! The caller supplies the current raw field projection and a bounded partial
//! JSON request. This module performs no selection, publication, workflow, or
//! file-system work. In particular, it never adds `closed`; lifecycle decisions
//! remain with the checkpoint preparation path.
//!
//! This candidate intentionally tightens three Python coercions. An
//! `unresolved_done.index` must be a non-negative JSON integer (not a boolean,
//! float, or numeric string), and evidence `locator`, `sha256`, and `note`
//! values are never converted from other JSON types. A completion must name
//! `index`, `text` or both (then they must name the same item); extra
//! completion/evidence keys are rejected.
//! Resulting constraint and obligation lists larger than 32, and a declared
//! evidence list larger than 32, are rejected explicitly as
//! `field_overflow:<field>`. New completion evidence is validated before the
//! history window. Inherited evidence that completions push past 32 keeps the
//! newest 32 (the older refs stay in the checkpoint history).
//! Completion selectors name items of the list as it was before the save
//! (several indices in one save do not shift each other); text matches
//! whitespace-collapsed and ASCII-case-insensitively, else the one item it is
//! a prefix of (or that is a prefix of it), at least 24 characters.
//! Empty addition/completion arrays are true no-ops: unlike the inherited
//! Python behavior, they preserve unknown fields and existing provenance.

use crate::checkpoint_fields;
use crate::checkpoint_format::parse_exact;
use serde_json::{Map, Value};

const FIELDS: [&str; 6] = [
    "objective",
    "constraints",
    "stage",
    "unresolved",
    "evidenceRefs",
    "next",
];
const OPS: [&str; 5] = [
    "stage_note",
    "unresolved_add",
    "unresolved_done",
    "constraints_add",
    "phase",
];
pub(crate) const LIST_LIMIT: usize = 32;

fn py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

fn unknown() -> Value {
    let mut out = Map::new();
    out.insert("state".into(), Value::String("unknown".into()));
    out.insert("reason".into(), Value::String("not_provided".into()));
    Value::Object(out)
}

fn projected_list(value: Option<&Value>) -> Vec<Value> {
    let Some(value) = value else {
        return Vec::new();
    };
    if let Some(items) = value.as_array() {
        return items.clone();
    }
    value
        .as_object()
        .filter(|object| object.get("state").and_then(Value::as_str) == Some("known"))
        .and_then(|object| object.get("value"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn additions(partial: &Map<String, Value>, key: &str) -> Result<Option<Vec<Value>>, String> {
    let Some(value) = partial.get(key) else {
        return Ok(None);
    };
    let items = value
        .as_array()
        .ok_or_else(|| format!("field_invalid:{key}"))?;
    if items.iter().any(|item| {
        item.as_str()
            .is_none_or(|text| text.trim_matches(py_space).is_empty())
    }) {
        return Err(format!("field_invalid:{key}"));
    }
    Ok(Some(items.clone()))
}

fn checked_index(value: &Value) -> Result<usize, String> {
    let number = value
        .as_number()
        .ok_or_else(|| "index_not_integer".to_string())?;
    let spelling = number.to_string();
    if spelling
        .bytes()
        .any(|byte| matches!(byte, b'.' | b'e' | b'E'))
    {
        return Err("index_not_integer".into());
    }
    if spelling.starts_with('-') {
        return Err("index_out_of_range".into());
    }
    spelling
        .parse::<usize>()
        .map_err(|_| "index_out_of_range".into())
}

fn optional_evidence_text(
    evidence: &Map<String, Value>,
    key: &str,
) -> Result<Option<String>, String> {
    let Some(value) = evidence.get(key) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let text = value
        .as_str()
        .ok_or_else(|| format!("field_invalid:unresolved_done.evidence.{key}"))?;
    if text.is_empty() {
        Ok(None)
    } else {
        Ok(Some(text.into()))
    }
}

fn completion_evidence(done: &Map<String, Value>) -> Result<Value, String> {
    let evidence = done
        .get("evidence")
        .and_then(Value::as_object)
        .ok_or_else(|| "evidence_required".to_string())?;
    if evidence
        .keys()
        .any(|key| !matches!(key.as_str(), "locator" | "sha256" | "note"))
    {
        return Err("field_invalid:unresolved_done.evidence".into());
    }
    let locator = evidence
        .get("locator")
        .ok_or_else(|| "evidence_required".to_string())?
        .as_str()
        .ok_or_else(|| "field_invalid:unresolved_done.evidence.locator".to_string())?;
    if locator.trim_matches(py_space).is_empty() {
        return Err("evidence_required".into());
    }

    let mut out = Map::new();
    out.insert(
        "locator".into(),
        Value::String(locator.trim_matches(py_space).into()),
    );
    if let Some(digest) = optional_evidence_text(evidence, "sha256")? {
        out.insert("sha256".into(), Value::String(digest));
    }
    if let Some(note) = optional_evidence_text(evidence, "note")? {
        out.insert("note".into(), Value::String(note));
    }
    Ok(Value::Object(out))
}

/// Items are stored whitespace-collapsed and truncated; an agent's copy is
/// compared the same way, ignoring ASCII case.
fn match_key(text: &str) -> String {
    checkpoint_fields::normalized(text, 500).to_ascii_lowercase()
}

fn same_item(stored: &str, text: &str) -> bool {
    stored == text || match_key(stored) == match_key(text)
}

/// Shortest prefix that may stand for a whole item (an agent shortening or
/// extending the item's text).
const PREFIX_MIN: usize = 24;

/// The one open item `text` names: an exact match (whitespace and ASCII case
/// aside), else the only item that is a prefix of `text` or has `text` as a
/// prefix, at least `PREFIX_MIN` characters long. Never a guess between two.
fn find_item(open: &[Value], text: &str) -> Option<usize> {
    let stored = |index: usize| open[index].as_str().unwrap_or_default();
    if let Some(index) = (0..open.len()).find(|&index| same_item(stored(index), text)) {
        return Some(index);
    }
    let wanted = match_key(text);
    let prefixed: Vec<usize> = (0..open.len())
        .filter(|&index| {
            let key = match_key(stored(index));
            let shorter = key.chars().count().min(wanted.chars().count());
            shorter >= PREFIX_MIN && (key.starts_with(&wanted) || wanted.starts_with(&key))
        })
        .collect();
    match prefixed.as_slice() {
        [only] => Some(*only),
        _ => None,
    }
}

fn apply_completions(
    partial: &Map<String, Value>,
    out: &mut Map<String, Value>,
    provenance: &mut Map<String, Value>,
) -> Result<(), String> {
    let Some(value) = partial.get("unresolved_done") else {
        return Ok(());
    };
    let done = value
        .as_array()
        .ok_or_else(|| "field_invalid:unresolved_done".to_string())?;
    if done.is_empty() {
        return Ok(());
    }
    let open = projected_list(out.get("unresolved"));
    let mut evidence = projected_list(out.get("evidenceRefs"));
    let inherited_evidence_count = evidence.len();
    let mut closing: Vec<usize> = Vec::new();

    for item in done {
        let item = item
            .as_object()
            .ok_or_else(|| "field_invalid:unresolved_done".to_string())?;
        if item
            .keys()
            .any(|key| !matches!(key.as_str(), "index" | "text" | "evidence"))
        {
            return Err("field_invalid:unresolved_done".into());
        }
        let has_index = item.contains_key("index");
        let has_text = item.contains_key("text");
        if !has_index && !has_text {
            return Err("field_invalid:unresolved_done".into());
        }
        let text = match item.get("text") {
            None => None,
            Some(value) => Some(
                value
                    .as_str()
                    .ok_or_else(|| "field_invalid:unresolved_done.text".to_string())?,
            ),
        };
        let completed_evidence = completion_evidence(item)?;

        // Every selector names an item of the list as it was before this
        // save: closing several items by index in one save must not shift the
        // later indices.
        let index = if let Some(index) = item.get("index") {
            let index = checked_index(index)?;
            if index >= open.len() {
                return Err("index_out_of_range".into());
            }
            // With both given, they must name the same item.
            if let Some(text) = text {
                if !open[index]
                    .as_str()
                    .is_some_and(|stored| same_item(stored, text))
                {
                    return Err("unresolved_item_not_found".into());
                }
            }
            index
        } else {
            find_item(&open, text.unwrap_or_default())
                .ok_or_else(|| "unresolved_item_not_found".to_string())?
        };
        if !closing.contains(&index) {
            closing.push(index);
        }
        evidence.push(completed_evidence);
    }
    checkpoint_fields::bounded_evidence(&Value::Array(
        evidence[inherited_evidence_count..].to_vec(),
    ))?;
    let unresolved: Vec<Value> = open
        .into_iter()
        .enumerate()
        .filter(|(index, _)| !closing.contains(index))
        .map(|(_, item)| item)
        .collect();

    out.insert("unresolved".into(), Value::Array(unresolved));
    out.insert("evidenceRefs".into(), Value::Array(evidence));
    provenance.insert("unresolved".into(), Value::String("declared".into()));
    provenance.insert("evidenceRefs".into(), Value::String("declared".into()));
    Ok(())
}

fn check_list_limit(out: &Map<String, Value>, field: &str) -> Result<(), String> {
    if projected_list(out.get(field)).len() > LIST_LIMIT {
        return Err(format!("field_overflow:{field}"));
    }
    Ok(())
}

/// Compose one incremental memory request without publishing it.
///
/// `base` is the trusted raw field projection from the selected parent. Known
/// values may already be unwrapped; known/unknown field wrappers are also
/// preserved and understood when applying list operations. The returned object
/// contains raw fields, complete provenance, and only explicitly requested
/// `phase`/`carry_over` controls.
pub fn compose(base: &Value, partial_raw: &[u8]) -> Result<Value, String> {
    compose_trimming(base, partial_raw).map(|(fields, _)| fields)
}

/// `compose`, also returning how many of the oldest evidence refs were left
/// out to stay within the list limit. Evidence the agent did not restate grows
/// with every completion; the older refs stay in the checkpoint history, so
/// the continuation keeps the newest instead of refusing the save. A declared
/// `evidenceRefs` list over the limit is still refused.
pub fn compose_trimming(base: &Value, partial_raw: &[u8]) -> Result<(Value, usize), String> {
    if partial_raw.len() > 8192 {
        return Err("summary_too_large".into());
    }
    let partial = parse_exact(partial_raw).map_err(|error| {
        if error == "duplicate_json_key" {
            error
        } else {
            "fields_json_invalid".into()
        }
    })?;
    let partial = partial
        .as_object()
        .ok_or_else(|| "fields_json_invalid".to_string())?;
    let base = base
        .as_object()
        .ok_or_else(|| "base_fields_invalid".to_string())?;

    let mut unknown_keys: Vec<_> = partial
        .keys()
        .filter(|key| {
            !FIELDS.contains(&key.as_str())
                && !OPS.contains(&key.as_str())
                && key.as_str() != "carry_over"
        })
        .cloned()
        .collect();
    if !unknown_keys.is_empty() {
        unknown_keys.sort();
        return Err(format!("fields_unknown_key:{}", unknown_keys.join(",")));
    }

    let mut out = Map::new();
    let mut provenance = Map::new();
    for field in FIELDS {
        if let Some(value) = partial.get(field) {
            // A later operation must not erase an invalid new declaration.
            checkpoint_fields::bounded(field, Some(value))?;
            out.insert(field.into(), value.clone());
            provenance.insert(field.into(), Value::String("declared".into()));
        } else if let Some(value) = base.get(field) {
            out.insert(field.into(), value.clone());
            provenance.insert(field.into(), Value::String("inherited".into()));
        } else {
            out.insert(field.into(), unknown());
            provenance.insert(field.into(), Value::String("declared".into()));
        }
    }

    for (operation, field) in [
        ("constraints_add", "constraints"),
        ("unresolved_add", "unresolved"),
    ] {
        let Some(additions) = additions(partial, operation)? else {
            continue;
        };
        checkpoint_fields::bounded(field, Some(&Value::Array(additions.clone())))?;
        if additions.is_empty() {
            continue;
        }
        let original = projected_list(out.get(field));
        let mut merged = original.clone();
        merged.extend(
            additions
                .into_iter()
                .filter(|candidate| !original.contains(candidate)),
        );
        out.insert(field.into(), Value::Array(merged));
        provenance.insert(field.into(), Value::String("declared".into()));
    }

    apply_completions(partial, &mut out, &mut provenance)?;

    if let Some(note) = partial.get("stage_note") {
        let note = note
            .as_str()
            .filter(|text| !text.trim_matches(py_space).is_empty())
            .ok_or_else(|| "field_invalid:stage_note".to_string())?;
        out.insert("stage".into(), Value::String(note.into()));
        provenance.insert("stage".into(), Value::String("declared".into()));
    }

    out.insert("provenance".into(), Value::Object(provenance));
    if let Some(phase) = partial.get("phase") {
        if phase.as_str().is_none_or(|text| text.is_empty()) {
            return Err("fields_json_invalid".into());
        }
        out.insert("phase".into(), phase.clone());
    }
    if let Some(carry_over) = partial.get("carry_over") {
        if !carry_over.is_boolean() {
            return Err("fields_json_invalid".into());
        }
        out.insert("carry_over".into(), carry_over.clone());
    }

    let mut trimmed = 0;
    if !partial.contains_key("evidenceRefs") {
        let evidence = projected_list(out.get("evidenceRefs"));
        if evidence.len() > LIST_LIMIT {
            trimmed = evidence.len() - LIST_LIMIT;
            out.insert(
                "evidenceRefs".into(),
                Value::Array(evidence[trimmed..].to_vec()),
            );
        }
    }
    for field in ["constraints", "unresolved", "evidenceRefs"] {
        check_list_limit(&out, field)?;
    }

    let result = Value::Object(out);
    let encoded = serde_json::to_vec(&result).map_err(|_| "fields_json_invalid".to_string())?;
    checkpoint_fields::parse_request_bounded(&encoded, checkpoint_fields::COMPOSED_LIMIT)?;
    Ok((result, trimmed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn inherits_overrides_and_marks_complete_provenance() {
        let base = json!({
            "objective":"goal", "constraints":["keep"], "stage":"old",
            "unresolved":{"state":"unknown","reason":"waiting"},
            "evidenceRefs":[], "next":{"kind":"instruction","text":"old next"}
        });
        let got = compose(
            &base,
            br#"{"objective":"new goal","stage_note":"half way","next":"run tests","phase":"verify","carry_over":true}"#,
        )
        .unwrap();
        assert_eq!(got["objective"], "new goal");
        assert_eq!(got["constraints"], json!(["keep"]));
        assert_eq!(got["stage"], "half way");
        assert_eq!(got["unresolved"]["state"], "unknown");
        assert_eq!(got["next"], "run tests");
        assert_eq!(got["phase"], "verify");
        assert_eq!(got["carry_over"], true);
        assert!(got.get("closed").is_none());
        assert_eq!(
            got["provenance"],
            json!({
                "objective":"declared", "constraints":"inherited", "stage":"declared",
                "unresolved":"inherited", "evidenceRefs":"inherited", "next":"declared"
            })
        );
    }

    #[test]
    fn empty_base_gets_explicit_unknown_fields() {
        let got = compose(&json!({}), br#"{"stage_note":"started"}"#).unwrap();
        for field in [
            "objective",
            "constraints",
            "unresolved",
            "evidenceRefs",
            "next",
        ] {
            assert_eq!(
                got[field],
                json!({"state":"unknown","reason":"not_provided"})
            );
            assert_eq!(got["provenance"][field], "declared");
        }
        assert_eq!(got["stage"], "started");
    }

    #[test]
    fn empty_operations_preserve_inherited_unknown_and_known_fields() {
        let bases = [
            json!({}),
            json!({
                "constraints":{"state":"unknown","reason":"rules pending"},
                "unresolved":{"state":"unknown","reason":"review pending"},
                "evidenceRefs":{"state":"unknown","reason":"checks pending"}
            }),
            json!({"constraints":["keep"],"unresolved":["open"],"evidenceRefs":[{"locator":"test"}]}),
            json!({"constraints":[],"unresolved":[],"evidenceRefs":[]}),
            json!({
                "constraints":{"state":"known","value":["keep"]},
                "unresolved":{"state":"known","value":["open"]},
                "evidenceRefs":{"state":"known","value":[{"locator":"test"}]}
            }),
        ];
        for base in bases {
            let expected = compose(&base, b"{}").unwrap();
            for partial in [
                json!({"constraints_add":[]}),
                json!({"unresolved_add":[]}),
                json!({"unresolved_done":[]}),
                json!({"constraints_add":[],"unresolved_add":[],"unresolved_done":[]}),
            ] {
                let raw = serde_json::to_vec(&partial).unwrap();
                assert_eq!(compose(&base, &raw).unwrap(), expected, "{partial}");
            }
            for field in ["constraints", "unresolved", "evidenceRefs"] {
                if let Some(value) = base.get(field) {
                    assert_eq!(expected[field], *value);
                    assert_eq!(expected["provenance"][field], "inherited");
                }
            }
        }
    }

    #[test]
    fn empty_operations_preserve_explicit_overrides_and_declared_provenance() {
        let base =
            json!({"constraints":["old"],"unresolved":["old"],"evidenceRefs":[{"locator":"old"}]});
        for fields in [
            json!({
                "constraints":{"state":"unknown","reason":"rules pending"},
                "unresolved":{"state":"unknown","reason":"review pending"},
                "evidenceRefs":{"state":"unknown","reason":"checks pending"}
            }),
            json!({"constraints":["new"],"unresolved":["new"],"evidenceRefs":[{"locator":"new"}]}),
            json!({"constraints":[],"unresolved":[],"evidenceRefs":[]}),
        ] {
            let expected = compose(&base, &serde_json::to_vec(&fields).unwrap()).unwrap();
            let mut partial = fields.clone();
            for operation in ["constraints_add", "unresolved_add", "unresolved_done"] {
                partial[operation] = json!([]);
            }
            let result = compose(&base, &serde_json::to_vec(&partial).unwrap()).unwrap();
            assert_eq!(result, expected);
            for field in ["constraints", "unresolved", "evidenceRefs"] {
                assert_eq!(result[field], fields[field]);
                assert_eq!(result["provenance"][field], "declared");
            }
        }
    }

    #[test]
    fn additions_deduplicate_only_against_original_lists() {
        let base = json!({"constraints":["k1"], "unresolved":["u1"]});
        let got = compose(
            &base,
            br#"{"constraints_add":["k1","k2","k2"],"unresolved_add":["u1","u2","u2"]}"#,
        )
        .unwrap();
        assert_eq!(got["constraints"], json!(["k1", "k2", "k2"]));
        assert_eq!(got["unresolved"], json!(["u1", "u2", "u2"]));
        assert_eq!(got["provenance"]["constraints"], "declared");
        assert_eq!(got["provenance"]["unresolved"], "declared");
    }

    #[test]
    fn completions_close_items_and_append_typed_evidence() {
        let base = json!({
            "unresolved":{"state":"known","value":["a","b","c"]},
            "evidenceRefs":{"state":"known","value":[{"locator":"old"}]}
        });
        let got = compose(
            &base,
            br#"{"unresolved_done":[
                {"index":1,"evidence":{"locator":" tests/b.rs ","note":"green"}},
                {"text":"c","evidence":{"locator":"tests/c.rs","sha256":"sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}
            ]}"#,
        )
        .unwrap();
        assert_eq!(got["unresolved"], json!(["a"]));
        assert_eq!(got["evidenceRefs"].as_array().unwrap().len(), 3);
        assert_eq!(got["evidenceRefs"][1]["locator"], "tests/b.rs");
        assert_eq!(got["evidenceRefs"][2]["locator"], "tests/c.rs");
        assert_eq!(got["provenance"]["evidenceRefs"], "declared");
    }

    #[test]
    fn rejects_python_index_and_evidence_coercions() {
        for index in [json!(true), json!(1.0), json!("1")] {
            let raw = serde_json::to_vec(&json!({
                "unresolved":["a","b"],
                "unresolved_done":[{"index":index,"evidence":{"locator":"x"}}]
            }))
            .unwrap();
            assert_eq!(compose(&json!({}), &raw).unwrap_err(), "index_not_integer");
        }
        for (evidence, reason) in [
            (
                json!({"locator":7}),
                "field_invalid:unresolved_done.evidence.locator",
            ),
            (
                json!({"locator":"x","note":7}),
                "field_invalid:unresolved_done.evidence.note",
            ),
            (
                json!({"locator":"x","sha256":7}),
                "field_invalid:unresolved_done.evidence.sha256",
            ),
        ] {
            let raw = serde_json::to_vec(&json!({
                "unresolved":["a"],
                "unresolved_done":[{"index":0,"evidence":evidence}]
            }))
            .unwrap();
            assert_eq!(compose(&json!({}), &raw).unwrap_err(), reason);
        }
    }

    #[test]
    fn completion_selectors_index_text_or_both_when_consistent() {
        let close = |item: Value| {
            let raw =
                serde_json::to_vec(&json!({"unresolved":["a  b", "c"], "unresolved_done":[item]}))
                    .unwrap();
            compose(&json!({}), &raw)
        };
        // Both, naming the same item: accepted. Text compares as stored
        // (whitespace collapsed), so a copy with different spacing matches.
        for item in [
            json!({"index":0,"text":"a  b","evidence":{"locator":"x"}}),
            json!({"text":"a\n b","evidence":{"locator":"x"}}),
        ] {
            let got = close(item).unwrap();
            assert_eq!(got["unresolved"], json!(["c"]), "{got}");
        }
        // Both, naming different items: refused, nothing closed.
        assert_eq!(
            close(json!({"index":1,"text":"a b","evidence":{"locator":"x"}})).unwrap_err(),
            "unresolved_item_not_found"
        );
    }

    #[test]
    fn completions_past_the_evidence_limit_keep_the_newest_refs() {
        // Seen in the continuity benchmark: long work closed items until the
        // inherited evidence passed 32 and every later close was refused.
        let base = json!({
            "unresolved":["u"],
            "evidenceRefs":(0..32).map(|n| json!({"locator":format!("e{n}")})).collect::<Vec<_>>()
        });
        let raw = serde_json::to_vec(
            &json!({"unresolved_done":[{"text":"u","evidence":{"locator":"new"}}]}),
        )
        .unwrap();
        let (got, trimmed) = compose_trimming(&base, &raw).unwrap();
        assert_eq!(trimmed, 1);
        let refs = got["evidenceRefs"].as_array().unwrap();
        assert_eq!(refs.len(), 32);
        assert_eq!(refs[0]["locator"], "e1");
        assert_eq!(refs[31]["locator"], "new");
        assert_eq!(got["unresolved"], json!([]));
    }

    #[test]
    fn several_indices_name_the_list_as_it_was_before_the_save() {
        // Seen in the continuity benchmark: closing [0, 2] removed item 0,
        // then read index 2 from the shortened list.
        let raw = serde_json::to_vec(&json!({
            "unresolved":["a", "b", "c", "d"],
            "unresolved_done":[
                {"index":0,"text":"a","evidence":{"locator":"x"}},
                {"index":2,"text":"c","evidence":{"locator":"y"}},
                {"index":2,"evidence":{"locator":"y"}}
            ]
        }))
        .unwrap();
        let got = compose(&json!({}), &raw).unwrap();
        assert_eq!(got["unresolved"], json!(["b", "d"]));
    }

    #[test]
    fn text_matches_ignoring_case_or_as_a_unique_long_prefix() {
        let open = json!([
            "Add CRC-32 checksums to SSTable data blocks and verify them on read",
            "Add CRC-32 checksums to the WAL records",
            "short"
        ]);
        let close = |text: &str| {
            let raw = serde_json::to_vec(&json!({
                "unresolved": open, "unresolved_done":[{"text":text,"evidence":{"locator":"x"}}]
            }))
            .unwrap();
            compose(&json!({}), &raw)
        };
        // ASCII case and whitespace aside.
        let got = close("add crc-32 checksums to the  WAL records").unwrap();
        assert_eq!(got["unresolved"].as_array().unwrap().len(), 2);
        // The agent shortened the item: the one item it is a prefix of.
        let got = close("Add CRC-32 checksums to SSTable data blocks").unwrap();
        assert_eq!(
            got["unresolved"][0],
            "Add CRC-32 checksums to the WAL records"
        );
        // The agent extended the item.
        let got = close("Add CRC-32 checksums to the WAL records (done, tests pass)").unwrap();
        assert_eq!(got["unresolved"][0], open[0]);
        // A prefix shared by two items, or a short one, names neither.
        assert_eq!(
            close("Add CRC-32 checksums to").unwrap_err(),
            "unresolved_item_not_found"
        );
        assert_eq!(close("sho").unwrap_err(), "unresolved_item_not_found");
    }

    #[test]
    fn a_small_change_saves_when_the_inherited_state_exceeds_the_request_limit() {
        // Seen in the continuity benchmark: auto-saves grew the continuation
        // past 8 KB, and every later agent save was refused as too large.
        let long = |n: usize| format!("{n}: {}", "evidence note ".repeat(30));
        let base = json!({
            "objective": "o".repeat(900),
            "constraints": (0..20).map(long).collect::<Vec<_>>(),
            "unresolved": (0..20).map(long).collect::<Vec<_>>(),
        });
        assert!(serde_json::to_vec(&base).unwrap().len() > 8192);
        let got = compose(&base, br#"{"stage_note":"done"}"#).unwrap();
        assert_eq!(got["stage"], "done");
        // The request itself is still limited.
        let big = serde_json::to_vec(&json!({"stage_note": "x".repeat(9000)})).unwrap();
        assert_eq!(compose(&base, &big).unwrap_err(), "summary_too_large");
    }

    #[test]
    fn refuses_missing_completion_selectors() {
        for item in [
            json!({"evidence":{"locator":"x"}}),
            json!({"text":"missing","evidence":{"locator":"x"}}),
        ] {
            let raw = serde_json::to_vec(&json!({
                "unresolved":["a"], "unresolved_done":[item]
            }))
            .unwrap();
            let reason = compose(&json!({}), &raw).unwrap_err();
            assert!(matches!(
                reason.as_str(),
                "field_invalid:unresolved_done" | "unresolved_item_not_found"
            ));
        }
    }

    #[test]
    fn rejects_every_list_overflow_before_normalizer_truncation() {
        for (base, partial, reason) in [
            (
                json!({"constraints":(0..32).map(|n| format!("k{n}")).collect::<Vec<_>>() }),
                json!({"constraints_add":["extra"]}),
                "field_overflow:constraints",
            ),
            (
                json!({"unresolved":(0..32).map(|n| format!("u{n}")).collect::<Vec<_>>() }),
                json!({"unresolved_add":["extra"]}),
                "field_overflow:unresolved",
            ),
            (
                json!({}),
                json!({"evidenceRefs":(0..33).map(|n| json!({"locator":format!("e{n}")})).collect::<Vec<_>>()}),
                "field_overflow:evidenceRefs",
            ),
        ] {
            let raw = serde_json::to_vec(&partial).unwrap();
            assert_eq!(compose(&base, &raw).unwrap_err(), reason);
        }
    }

    #[test]
    fn rejects_malformed_unknown_and_invalid_result_fields() {
        let oversized = vec![b' '; 8193];
        let cases: Vec<(&[u8], &str)> = vec![
            (b"not json", "fields_json_invalid"),
            (br#"{"x":1,"x":2}"#, "duplicate_json_key"),
            (br#"{"z":1,"a":2}"#, "fields_unknown_key:a,z"),
            (
                br#"{"constraints_add":"x"}"#,
                "field_invalid:constraints_add",
            ),
            (
                br#"{"unresolved_add":[""]}"#,
                "field_invalid:unresolved_add",
            ),
            (br#"{"stage_note":false}"#, "field_invalid:stage_note"),
            (br#"{"phase":false}"#, "fields_json_invalid"),
            (br#"{"carry_over":1}"#, "fields_json_invalid"),
            (br#"{"objective":false}"#, "field_invalid:objective"),
            (br#"{"closed":true}"#, "fields_unknown_key:closed"),
            (&oversized, "summary_too_large"),
        ];
        for (raw, reason) in cases {
            assert_eq!(compose(&json!({}), raw).unwrap_err(), reason, "{raw:?}");
        }
        assert_eq!(
            compose(&json!([]), b"{}").unwrap_err(),
            "base_fields_invalid"
        );
    }
}
