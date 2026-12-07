//! Assemble auto-save fields, not a capsule or a successful save.
//!
//! Mirrors the existing `memory save --auto` composition in `bin/cord-plg`.
//! Selection, basis validation, schema validation, capsule publishing, pointer
//! rollback, workflow and ledger remain the existing product's responsibility.
use crate::derive;
use serde_json::{json, Map, Value};

pub fn compose(base: &Value, derived: &Value, note: Option<&str>) -> Result<Value, String> {
    compose_parts(
        base,
        derive::stage(derived, note)?,
        derive::evidence(derived, 8)?,
    )
}

/// The database view contains display/evidence windows, not the full history.
pub(crate) fn compose_projection(
    base: &Value,
    projection: &Value,
    changed_count: u64,
    note: Option<&str>,
) -> Result<Value, String> {
    let verifications = projection["verifications"]
        .as_array()
        .ok_or("fold projection verifications must be an array")?;
    if verifications.len() > 8 {
        return Err("fold projection evidence window exceeded".into());
    }
    compose_parts(
        base,
        derive::stage_projection(projection, changed_count, note)?,
        derive::evidence(projection, 8)?,
    )
}

fn compose_parts(base: &Value, stage: String, new_evidence: Value) -> Result<Value, String> {
    let base = base.as_object().ok_or("auto-save base must be an object")?;
    let mut fields = Map::new();
    let mut provenance = Map::new();
    for key in ["objective", "constraints", "unresolved", "next"] {
        match base.get(key) {
            Some(value) => {
                fields.insert(key.into(), value.clone());
                provenance.insert(key.into(), json!("inherited"));
            }
            None => {
                fields.insert(
                    key.into(),
                    json!({"state":"unknown","reason":"auto_save_no_agent_summary"}),
                );
                provenance.insert(key.into(), json!("derived"));
            }
        }
    }
    let mut evidence = base
        .get("evidenceRefs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    // Python intentionally compares with the original inherited set; it does
    // not add newly derived references to that set during this composition.
    let inherited_keys: Vec<_> = evidence
        .iter()
        .filter(|v| v.is_object())
        .map(|v| {
            (
                v.get("locator").cloned().unwrap_or(Value::Null),
                v.get("sha256").cloned().unwrap_or(Value::Null),
            )
        })
        .collect();
    let new_evidence = new_evidence
        .as_array()
        .ok_or("derived evidence must be an array")?;
    for reference in new_evidence {
        let key = (
            reference.get("locator").cloned().unwrap_or(Value::Null),
            reference.get("sha256").cloned().unwrap_or(Value::Null),
        );
        if !inherited_keys.contains(&key) {
            evidence.push(reference.clone());
        }
    }
    let evidence_origin = if !new_evidence.is_empty() || evidence.is_empty() {
        "derived"
    } else {
        "inherited"
    };
    // This is the current product's evidence window, not a new retention rule.
    let first = evidence.len().saturating_sub(32);
    fields.insert(
        "evidenceRefs".into(),
        Value::Array(evidence[first..].to_vec()),
    );
    provenance.insert("evidenceRefs".into(), json!(evidence_origin));
    fields.insert("stage".into(), Value::String(stage));
    provenance.insert("stage".into(), json!("derived"));
    fields.insert("provenance".into(), Value::Object(provenance));
    Ok(Value::Object(fields))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_invents_knowledge_or_closes_obligations() {
        let base = json!({"objective":"ship", "constraints":["no model calls"],
            "unresolved":["needs live proof"],"next":{"state":"unknown","reason":"owner"}});
        let out = compose(&base, &Value::Null, None).unwrap();
        for key in ["objective", "constraints", "unresolved", "next"] {
            assert_eq!(out[key], base[key]);
            assert_eq!(out["provenance"][key], "inherited");
        }
        assert!(out.get("capsule_sha256").is_none());
        assert!(out.get("result").is_none());
        assert_eq!(
            compose(&json!({}), &Value::Null, None).unwrap()["objective"]["state"],
            "unknown"
        );
    }

    #[test]
    fn composition_does_not_mutate_its_base() {
        let base = json!({"evidenceRefs":[{"locator":"prior"}]});
        let before = base.clone();
        let out = compose(&base, &Value::Null, Some("at stop")).unwrap();
        assert_eq!(base, before);
        assert_eq!(out["provenance"]["evidenceRefs"], "inherited");
        assert!(out["stage"].as_str().unwrap().contains("at stop"));
    }

    #[test]
    fn bounded_projection_preserves_count_evidence_and_reasons() {
        let base = json!({"objective":"ship", "constraints":["why: no model judgement"],
            "unresolved":["WHY keep raw evidence"], "next":"verify, not infer",
            "evidenceRefs":[{"locator":"original rationale", "note":"do not lose why"}]});
        let files: Vec<_> = (0..15).map(|i| json!(format!("file-{i}"))).collect();
        let verifications: Vec<_> = (0..12)
            .map(|i| {
                json!({
            "command":format!("test {i}"), "outcome":"pass", "summary":"accepted",
            "ts":format!("2026-09-22T00:00:{i:02}Z")})
            })
            .collect();
        let complete = json!({"session_id":"s", "end_kind":"killed", "tool_calls":27,
            "files":files, "last_verification":verifications.last(),
            "verifications":verifications, "changed_after_last_verification":files});
        let mut projected = complete.clone();
        projected["files"] = json!(&files[..6]);
        projected["changed_after_last_verification"] = json!(&files[..6]);
        projected["verifications"] = json!(&verifications[4..]);
        let expected = compose(&base, &complete, Some("on stop")).unwrap();
        let actual = compose_projection(&base, &projected, 15, Some("on stop")).unwrap();
        assert_eq!(actual, expected);
        assert!(actual["stage"]
            .as_str()
            .unwrap()
            .contains("15 file(s) changed"));
        for key in ["objective", "constraints", "unresolved", "next"] {
            assert_eq!(actual[key], base[key]);
        }
        assert!(compose_projection(&base, &projected, 3, None).is_err());
        projected["verifications"] = json!(verifications);
        assert!(compose_projection(&base, &projected, 15, None).is_err());
    }
}
