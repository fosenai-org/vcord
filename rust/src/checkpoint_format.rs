//! Structural validation at the INTERNAL prepared-capsule storage seam.
//!
//! This is not basis verification, workflow adjudication, installer ownership,
//! or protected-handoff admission. Those owners must authorize construction
//! before any future production caller may use the publication primitive.
//! Only validated v3 capsules are admitted here.  Workflow and closed lifecycle
//! metadata use the existing data shapes; fresh selections and legacy capsules
//! remain explicit unsupported inputs, never silently downgraded.
use crate::checkpoint_workflow;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

pub const FIELDS: [&str; 6] = [
    "objective",
    "constraints",
    "stage",
    "unresolved",
    "evidenceRefs",
    "next",
];
const IDENTITY: [&str; 7] = [
    "repository_common_dir",
    "repository_fingerprint",
    "workspace",
    "worktree_git_dir",
    "branch_ref",
    "head",
    "dirty_fingerprint",
];

pub fn digest(raw: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(raw))
}
pub fn valid_digest(v: &Value) -> bool {
    v.as_str()
        .is_some_and(|s| s.len() == 71 && s.starts_with("sha256:") && hex(&s[7..], 64))
}
fn hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn keys(v: &Value, expected: &[&str]) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() == expected.len() && expected.iter().all(|k| o.contains_key(*k)))
}
fn nonempty(v: &Value) -> bool {
    v.as_str().is_some_and(|s| !s.is_empty())
}
fn text(v: &Value) -> bool {
    v.as_str()
        .is_some_and(|s| !s.trim_matches(py_space).is_empty())
}
fn py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

pub fn validate_identity(v: &Value) -> Result<(), String> {
    if !keys(v, &IDENTITY)
        || IDENTITY
            .iter()
            .filter(|k| !matches!(**k, "branch_ref" | "dirty_fingerprint"))
            .any(|k| !nonempty(&v[*k]))
        || !valid_digest(&v["repository_fingerprint"])
        || !valid_digest(&v["dirty_fingerprint"])
        || !(v["branch_ref"].is_null() || v["branch_ref"].is_string())
        || !v["head"].as_str().is_some_and(|s| hex(s, 40))
    {
        return Err("capsule_identity_invalid".into());
    }
    Ok(())
}
/// All immutable lineage edges, with HEAD binding on the primary edge only.
/// Work/world relationships are checked by the store against the actual parents.
pub fn lineage_parents(capsule: &Value) -> Result<Vec<(&str, Option<&str>)>, String> {
    let lin = &capsule["lineage"];
    let kind = lin["kind"].as_str().ok_or("capsule_lineage_invalid")?;
    let expected: &[&str] = if kind == "resume" && lin.get("relocation_plan").is_some() {
        if !valid_digest(&lin["relocation_plan"]) {
            return Err("capsule_lineage_invalid".into());
        }
        &[
            "kind",
            "parent_capsule_sha256",
            "parent_head",
            "relocation_plan",
        ]
    } else if kind == "join" {
        &["kind", "parent_capsule_sha256", "parent_head", "children"]
    } else {
        &["kind", "parent_capsule_sha256", "parent_head"]
    };
    if !keys(lin, expected) {
        return Err("capsule_lineage_invalid".into());
    }
    if kind == "independent" {
        return if lin["parent_capsule_sha256"].is_null() && lin["parent_head"].is_null() {
            Ok(Vec::new())
        } else {
            Err("capsule_lineage_invalid".into())
        };
    }
    if !matches!(kind, "resume" | "fork" | "join" | "adopt")
        || !valid_digest(&lin["parent_capsule_sha256"])
        || !lin["parent_head"].as_str().is_some_and(|s| hex(s, 40))
    {
        return Err("capsule_lineage_invalid".into());
    }
    let work = crate::work_selection::Selection::from_value(capsule)?;
    if matches!(kind, "fork" | "join" | "adopt") && work.id().is_none() {
        return Err("work_id_required".into());
    }
    let primary = lin["parent_capsule_sha256"].as_str().unwrap();
    let mut parents = vec![(primary, lin["parent_head"].as_str())];
    if kind == "join" {
        let children = lin["children"]
            .as_array()
            .ok_or("capsule_lineage_invalid")?;
        if !(1..=2).contains(&children.len()) {
            return Err("capsule_lineage_invalid".into());
        }
        let mut works = BTreeSet::new();
        let mut digests = BTreeSet::from([primary]);
        for child in children {
            let id = child["work_id"].as_str().ok_or("capsule_lineage_invalid")?;
            crate::work_selection::Selection::parse(Some(id))?;
            if !keys(child, &["work_id", "capsule_sha256"])
                || Some(id) == work.id()
                || !works.insert(id)
                || !valid_digest(&child["capsule_sha256"])
            {
                return Err("capsule_lineage_invalid".into());
            }
            let digest = child["capsule_sha256"].as_str().unwrap();
            if !digests.insert(digest) {
                return Err("capsule_lineage_invalid".into());
            }
            parents.push((digest, None));
        }
    }
    Ok(parents)
}

pub fn scope_digest(identity: &Value) -> Result<String, String> {
    validate_identity(identity)?;
    let stable = json!({"repository_common_dir":identity["repository_common_dir"],
        "repository_fingerprint":identity["repository_fingerprint"],
        "workspace":identity["workspace"],"worktree_git_dir":identity["worktree_git_dir"]});
    stable_scope_digest(&stable)
}

/// Selection scope is not a complete observed basis. Keep it distinct rather
/// than inventing HEAD/dirty values just to find a workspace's pointer.
pub fn stable_scope_digest(stable: &Value) -> Result<String, String> {
    if !keys(
        stable,
        &[
            "repository_common_dir",
            "repository_fingerprint",
            "workspace",
            "worktree_git_dir",
        ],
    ) || ["repository_common_dir", "workspace", "worktree_git_dir"]
        .iter()
        .any(|key| !nonempty(&stable[*key]))
        || !valid_digest(&stable["repository_fingerprint"])
    {
        return Err("workspace_scope_invalid".into());
    }
    Ok(digest(&python_json(stable, false, false)?)[7..].to_owned())
}

/// Parse without accepting a duplicate key at any nesting level. serde_json's
/// default Value parser otherwise silently replaces duplicate entries.
pub fn parse_exact(raw: &[u8]) -> Result<Value, String> {
    let value: Value = serde_json::from_slice(raw).map_err(|_| "json_invalid".to_string())?;
    let mut scan = Scanner { raw, pos: 0 };
    scan.value()?;
    Ok(value)
}
struct Scanner<'a> {
    raw: &'a [u8],
    pos: usize,
}
impl Scanner<'_> {
    fn ws(&mut self) {
        while self.raw.get(self.pos).is_some_and(u8::is_ascii_whitespace) {
            self.pos += 1;
        }
    }
    fn string(&mut self) -> Result<String, String> {
        let start = self.pos;
        self.pos += 1;
        while let Some(&b) = self.raw.get(self.pos) {
            self.pos += 1;
            if b == b'\\' {
                self.pos += 1;
            } else if b == b'"' {
                return serde_json::from_slice(&self.raw[start..self.pos])
                    .map_err(|_| "json_invalid".into());
            }
        }
        Err("json_invalid".into())
    }
    fn value(&mut self) -> Result<(), String> {
        self.ws();
        match self.raw.get(self.pos) {
            Some(b'{') => {
                self.pos += 1;
                self.ws();
                let mut seen = BTreeSet::new();
                if self.raw.get(self.pos) == Some(&b'}') {
                    self.pos += 1;
                    return Ok(());
                }
                loop {
                    self.ws();
                    if !seen.insert(self.string()?) {
                        return Err("duplicate_json_key".into());
                    }
                    self.ws();
                    self.pos += 1; // colon, already syntax-validated
                    self.value()?;
                    self.ws();
                    let closing = self.raw.get(self.pos) == Some(&b'}');
                    self.pos += 1;
                    if closing {
                        break;
                    }
                }
            }
            Some(b'[') => {
                self.pos += 1;
                self.ws();
                if self.raw.get(self.pos) == Some(&b']') {
                    self.pos += 1;
                    return Ok(());
                }
                loop {
                    self.value()?;
                    self.ws();
                    let closing = self.raw.get(self.pos) == Some(&b']');
                    self.pos += 1;
                    if closing {
                        break;
                    }
                }
            }
            Some(b'"') => {
                self.string()?;
            }
            Some(_) => {
                while self
                    .raw
                    .get(self.pos)
                    .is_some_and(|b| !b.is_ascii_whitespace() && !b",]}".contains(b))
                {
                    self.pos += 1;
                }
            }
            None => return Err("json_invalid".into()),
        }
        Ok(())
    }
}

const V2_SCHEMA: &str = "cord-plg-workspace-checkpoint/v2";
const V2_KEYS: [&str; 10] = [
    "schema_version",
    "kind",
    "workspace_identity",
    "lineage",
    "summary",
    "instruction_trust",
    "binding",
    "call_id",
    "receipt",
    "native_effect",
];

/// A capsule read back from the store, as the current schema. A v2 capsule
/// (summary only; plain-text and empty saves wrote it) reads as v3 with every
/// field unknown, `not_provided`. Its bytes and digest are what is stored and
/// checked; nothing writes v2 again. Anything else is `parse_capsule`.
pub fn parse_stored_capsule(raw: &[u8]) -> Result<Value, String> {
    parse_stored_shape(parse_exact(raw)?)
}

// Native storage admission and parent inspection share one exact parse. None
// preserves the legacy digest-only parent rule; callers still decide whether
// a retired object is an admissible parent or an unavailable task history.
pub(crate) fn parse_native_stored(raw: &[u8]) -> Result<Option<Value>, String> {
    let shape = parse_exact(raw)?;
    if is_retired_shape(&shape) {
        Ok(None)
    } else {
        parse_stored_shape(shape).map(Some)
    }
}

pub(crate) fn is_retired_shape(shape: &Value) -> bool {
    matches!(
        shape["schema_version"].as_str(),
        Some("cord-plg-workspace-checkpoint/v1" | "cord-plg-workspace-fresh-selection/v1")
    )
}

fn parse_stored_shape(shape: Value) -> Result<Value, String> {
    if shape["schema_version"] != V2_SCHEMA {
        return validate_capsule(shape);
    }
    let object = shape.as_object().ok_or("capsule_schema")?;
    if object.len() != V2_KEYS.len() || V2_KEYS.iter().any(|k| !object.contains_key(*k)) {
        return Err("capsule_schema".into());
    }
    let mut upgraded = object.clone();
    upgraded.insert(
        "schema_version".into(),
        Value::String(CAPSULE_SCHEMA_V3.into()),
    );
    let fields: serde_json::Map<String, Value> = FIELDS
        .iter()
        .map(|name| {
            (
                (*name).to_string(),
                serde_json::json!({"state":"unknown","reason":"not_provided"}),
            )
        })
        .collect();
    upgraded.insert("fields".into(), Value::Object(fields));
    // The same validation as any v3 capsule (identity, lineage, no Core claims).
    let encoded = serde_json::to_vec(&Value::Object(upgraded)).map_err(|e| e.to_string())?;
    parse_capsule(&encoded)
}

const CAPSULE_SCHEMA_V3: &str = "cord-plg-workspace-checkpoint/v3";

pub fn parse_capsule(raw: &[u8]) -> Result<Value, String> {
    validate_capsule(parse_exact(raw)?)
}

// All byte inputs still pass parse_exact, including duplicate-key rejection.
// Reuse the decoded v3 object when the stored-reader already inspected it.
fn validate_capsule(c: Value) -> Result<Value, String> {
    let required = [
        "schema_version",
        "kind",
        "workspace_identity",
        "lineage",
        "summary",
        "instruction_trust",
        "binding",
        "call_id",
        "receipt",
        "native_effect",
        "fields",
    ];
    let optional = [
        "basis_provider",
        "touched_files",
        "provenance",
        "workflow",
        "closed",
        "work_id",
        "structure",
        "experience",
        "field_basis",
        "project_ref",
        "task_address",
    ];
    let o = c.as_object().ok_or("capsule_schema")?;
    if c["schema_version"] != "cord-plg-workspace-checkpoint/v3"
        || c["kind"] != "workspace_continuation"
        || required.iter().any(|k| !o.contains_key(*k))
    {
        return Err("capsule_schema".into());
    }
    if o.keys()
        .any(|k| !required.contains(&k.as_str()) && !optional.contains(&k.as_str()))
    {
        return Err("candidate_capsule_variant_unsupported".into());
    }
    if c["instruction_trust"] != "untrusted_navigation" || !c["summary"].is_string() {
        return Err("capsule_schema".into());
    }
    if ["binding", "call_id", "receipt", "native_effect"]
        .iter()
        .any(|k| c[*k] != "not_run")
    {
        return Err("capsule_claims_core_truth".into());
    }
    crate::work_selection::Selection::from_value(&c)?;
    validate_identity(&c["workspace_identity"])?;
    lineage_parents(&c)?;
    crate::checkpoint_store::repo_task::address::validate(&c)?;
    if let Some(structure) = c.get("structure") {
        crate::task_structure::validate(structure)?;
    }
    if let Some(reference) = c.get("project_ref") {
        crate::checkpoint_store::project::validate_ref(reference)?;
    }
    if let Some(experience) = c.get("experience") {
        crate::task_structure::validate_experience(experience)?;
    }
    if let Some(provider) = c.get("basis_provider") {
        if provider != "git" && provider != crate::dataset_basis::NAME {
            return Err("candidate_basis_provider_unsupported".into());
        }
    }
    if c.get("touched_files").is_some() && c.get("basis_provider").is_none() {
        return Err("capsule_schema".into());
    }
    if c.get("workflow").is_some() && c.get("basis_provider").is_none() {
        return Err("capsule_schema".into());
    }
    if let Some(touched) = c.get("touched_files") {
        let entries = touched.as_array().ok_or("capsule_schema")?;
        let mut seen = BTreeSet::new();
        if entries.len() > 4096 {
            return Err("capsule_schema".into());
        }
        for e in entries {
            let path = e["path"].as_str().ok_or("capsule_schema")?;
            if !keys(e, &["path", "sha256"])
                || path.is_empty()
                || path.starts_with('/')
                || path.split('/').any(|p| p == "..")
                || !seen.insert(path)
                || !(e["sha256"].is_null() || valid_digest(&e["sha256"]))
            {
                return Err("capsule_schema".into());
            }
        }
    }
    // The basis an inherited stage/evidence was concluded on when it differs
    // from this capsule's own (checkpoint_prepare::inherited_field_basis).
    if let Some(basis) = c.get("field_basis") {
        let b = basis.as_object().ok_or("capsule_schema")?;
        if b.is_empty()
            || b.iter().any(|(k, v)| {
                !matches!(k.as_str(), "stage" | "evidenceRefs")
                    || !v.as_object().is_some_and(|o| {
                        (o.len() == 2
                            || (o.len() == 3
                                && c.get("task_address").is_some()
                                && o.get("resource_scope")
                                    .and_then(Value::as_str)
                                    .is_some_and(|s| hex(s, 64))))
                            && o.get("head")
                                .and_then(Value::as_str)
                                .is_some_and(|h| hex(h, 40))
                            && o.get("dirty_fingerprint")
                                .and_then(Value::as_str)
                                .is_some_and(|d| !d.is_empty())
                    })
            })
        {
            return Err("capsule_schema".into());
        }
    }
    if let Some(prov) = c.get("provenance") {
        let p = prov.as_object().ok_or("capsule_schema")?;
        if p.is_empty()
            || p.iter().any(|(k, v)| {
                !FIELDS.contains(&k.as_str())
                    || !matches!(v.as_str(), Some("derived" | "declared" | "inherited"))
            })
        {
            return Err("capsule_schema".into());
        }
    }
    if c.get("workflow")
        .is_some_and(|workflow| !checkpoint_workflow::valid_workflow(workflow))
        || c.get("closed").is_some_and(|closed| !valid_closed(closed))
    {
        return Err("capsule_schema".into());
    }
    validate_fields(&c["fields"])?;
    Ok(c)
}

pub(crate) fn valid_closed(value: &Value) -> bool {
    value.as_object().is_some_and(|closed| {
        closed.len() == 2
            && closed.contains_key("head")
            && closed.contains_key("carry_over")
            && closed["head"].is_string()
            && closed["carry_over"].is_boolean()
    })
}

pub fn validate_fields(fields: &Value) -> Result<(), String> {
    if !keys(fields, &FIELDS) {
        return Err("capsule_fields_invalid".into());
    }
    for name in FIELDS {
        let f = &fields[name];
        if f["state"] == "unknown" {
            if !keys(f, &["state", "reason"]) || !f["reason"].is_string() {
                return Err("capsule_fields_invalid".into());
            }
            continue;
        }
        if f["state"] != "known" || !keys(f, &["state", "value"]) {
            return Err("capsule_fields_invalid".into());
        }
        let v = &f["value"];
        let valid = match name {
            "objective" | "stage" => text(v),
            "constraints" | "unresolved" => v.as_array().is_some_and(|a| a.iter().all(text)),
            "next" => {
                text(v)
                    || v.is_object()
                        && matches!(v["kind"].as_str(), Some("instruction" | "human_action"))
                        && text(&v["text"])
            }
            "evidenceRefs" => v.as_array().is_some_and(|a| {
                a.iter().all(|r| {
                    r.is_object()
                        && text(&r["locator"])
                        && (r["sha256"].is_null() || valid_digest(&r["sha256"]))
                        && (r["metric"].is_null()
                            || r["metric"].is_number()
                                && r["metric"].as_f64().is_some_and(f64::is_finite))
                })
            }),
            _ => false,
        };
        if !valid {
            return Err("capsule_fields_invalid".into());
        }
    }
    Ok(())
}

/// Python-compatible sorted JSON for string/integer projection fields.
/// Floats are deliberately refused here, not rounded into a different digest.
/// Prepared capsule bytes may contain floats: publication preserves those bytes.
pub fn python_json(v: &Value, ascii: bool, spaced: bool) -> Result<Vec<u8>, String> {
    fn encode(v: &Value, ascii: bool, spaced: bool) -> Result<String, String> {
        let comma = if spaced { ", " } else { "," };
        let colon = if spaced { ": " } else { ":" };
        Ok(match v {
            Value::Null => "null".into(),
            Value::Bool(b) => b.to_string(),
            Value::Number(n) => {
                let s = n.to_string();
                if s.contains(['.', 'e', 'E']) {
                    return Err("candidate_float_encoding_unsupported".into());
                }
                s
            }
            Value::String(s) => {
                let quoted = serde_json::to_string(s).map_err(|e| e.to_string())?;
                if !ascii {
                    quoted
                } else {
                    let mut out = String::new();
                    for c in quoted.chars() {
                        if c >= '\u{7f}' {
                            let mut units = [0; 2];
                            for u in c.encode_utf16(&mut units) {
                                out.push_str(&format!("\\u{u:04x}"));
                            }
                        } else {
                            out.push(c);
                        }
                    }
                    out
                }
            }
            Value::Array(a) => format!(
                "[{}]",
                a.iter()
                    .map(|v| encode(v, ascii, spaced))
                    .collect::<Result<Vec<_>, _>>()?
                    .join(comma)
            ),
            Value::Object(o) => {
                let mut entries: Vec<_> = o.iter().collect();
                entries.sort_by_key(|(k, _)| *k);
                format!(
                    "{{{}}}",
                    entries
                        .into_iter()
                        .map(|(k, v)| Ok(format!(
                            "{}{colon}{}",
                            encode(&Value::String(k.clone()), ascii, spaced)?,
                            encode(v, ascii, spaced)?
                        )))
                        .collect::<Result<Vec<_>, String>>()?
                        .join(comma)
                )
            }
        })
    }
    Ok(encode(v, ascii, spaced)?.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stored_v2_capsule_reads_as_v3_with_unknown_fields() {
        let v2 = serde_json::json!({
            "schema_version":"cord-plg-workspace-checkpoint/v2","kind":"workspace_continuation",
            "workspace_identity":{"branch_ref":"refs/heads/main","dirty_fingerprint":format!("sha256:{}", "a".repeat(64)),
                "head":"b".repeat(40),"repository_common_dir":"/w/.git","repository_fingerprint":format!("sha256:{}", "c".repeat(64)),
                "workspace":"/w","worktree_git_dir":"/w/.git"},
            "lineage":{"kind":"independent","parent_capsule_sha256":null,"parent_head":null},
            "summary":"Implement the parser next","instruction_trust":"untrusted_navigation",
            "binding":"not_run","call_id":"not_run","receipt":"not_run","native_effect":"not_run"
        });
        let raw = serde_json::to_vec(&v2).unwrap();
        let got = parse_stored_capsule(&raw).unwrap();
        assert_eq!(got["schema_version"], "cord-plg-workspace-checkpoint/v3");
        assert_eq!(got["summary"], "Implement the parser next");
        for name in FIELDS {
            assert_eq!(got["fields"][name]["state"], "unknown");
        }
        // Only reading upgrades: the writer's parser still refuses v2.
        assert_eq!(parse_capsule(&raw).unwrap_err(), "capsule_schema");
        let mut extra = v2.clone();
        extra["fields"] = serde_json::json!({});
        assert_eq!(
            parse_stored_capsule(&serde_json::to_vec(&extra).unwrap()).unwrap_err(),
            "capsule_schema"
        );
    }

    fn capsule() -> Value {
        let unknown = json!({"state":"unknown","reason":"test"});
        json!({
            "schema_version":"cord-plg-workspace-checkpoint/v3",
            "kind":"workspace_continuation",
            "workspace_identity":{
                "repository_common_dir":"/repo/.git",
                "repository_fingerprint":format!("sha256:{}", "a".repeat(64)),
                "workspace":"/repo/work",
                "worktree_git_dir":"/repo/.git/worktrees/work",
                "branch_ref":"refs/heads/main",
                "head":"b".repeat(40),
                "dirty_fingerprint":format!("sha256:{}", "c".repeat(64))
            },
            "lineage":{"kind":"independent","parent_capsule_sha256":null,"parent_head":null},
            "summary":"test",
            "instruction_trust":"untrusted_navigation",
            "binding":"not_run","call_id":"not_run","receipt":"not_run","native_effect":"not_run",
            "fields":{
                "objective":unknown.clone(),"constraints":unknown.clone(),"stage":unknown.clone(),
                "unresolved":unknown.clone(),"evidenceRefs":unknown.clone(),"next":unknown
            }
        })
    }

    #[test]
    fn stored_v3_reader_preserves_validation_and_exact_json_rejections() {
        let original = capsule();
        let bytes = serde_json::to_vec(&original).unwrap();
        assert_eq!(parse_stored_capsule(&bytes).unwrap(), original);
        for (field, value) in [
            ("receipt", json!("verified")),
            ("fields", json!({})),
            ("lineage", json!({"kind":"resume"})),
            ("work_id", json!(12)),
            ("structure", json!({})),
            ("extra", json!(true)),
        ] {
            let mut changed = original.clone();
            changed[field] = value;
            let bytes = serde_json::to_vec(&changed).unwrap();
            let expected = parse_capsule(&bytes).unwrap_err();
            assert_eq!(
                parse_stored_capsule(&bytes).unwrap_err(),
                expected,
                "{field}"
            );
        }
        for bytes in [
            br#"{"a":1,"a":2}"#.as_slice(),
            br#"{"nested":{"x":1,"\u0078":2}}"#,
        ] {
            assert_eq!(
                parse_stored_capsule(bytes).unwrap_err(),
                "duplicate_json_key"
            );
        }
        let mut trailing = bytes;
        trailing.extend_from_slice(b" {}");
        assert_eq!(parse_stored_capsule(&trailing), parse_capsule(&trailing));
        assert!(parse_stored_capsule(&trailing).is_err());
    }

    #[test]
    fn scope_does_not_forge_a_full_basis_or_change_selection_keys() {
        let identity = capsule()["workspace_identity"].clone();
        let stable = json!({"repository_common_dir":identity["repository_common_dir"],
            "repository_fingerprint":identity["repository_fingerprint"],
            "workspace":identity["workspace"],"worktree_git_dir":identity["worktree_git_dir"]});
        assert_eq!(
            scope_digest(&identity).unwrap(),
            stable_scope_digest(&stable).unwrap()
        );
        assert!(validate_identity(&stable).is_err());
        assert!(stable_scope_digest(&identity).is_err());
        assert!(stable_scope_digest(&json!({})).is_err());
    }

    #[test]
    fn duplicate_keys_are_not_last_writer_wins() {
        for raw in [
            br#"{"a":1,"a":2}"#.as_slice(),
            br#"{"x":[{"a":1,"\u0061":2}]}"#,
        ] {
            assert_eq!(parse_exact(raw).unwrap_err(), "duplicate_json_key");
        }
        assert_eq!(parse_exact(br#"{"a":1,"b":{"a":2}}"#).unwrap()["a"], 1);
    }
    #[test]
    fn ascii_hash_bytes_match_python_spaces_and_surrogates() {
        let v = json!({"value":"界🦀\u{7f}","state":"known"});
        assert_eq!(
            String::from_utf8(python_json(&v, true, true).unwrap()).unwrap(),
            r#"{"state": "known", "value": "\u754c\ud83e\udd80\u007f"}"#
        );
        assert!(python_json(&json!(1.25), false, false).is_err());
    }

    #[test]
    fn workflow_and_closed_are_validated_without_relaxing_v3_shape() {
        let mut value = capsule();
        value["basis_provider"] = json!("git");
        value["workflow"] = json!({
            "spec":"coding/v0","phase":"finish","entered_head":"b".repeat(40)
        });
        value["closed"] = json!({"head":"historical-head","carry_over":false});
        assert!(parse_capsule(&python_json(&value, false, false).unwrap()).is_ok());

        for closed in [
            json!({"head":1,"carry_over":false}),
            json!({"head":"x","carry_over":"false"}),
            json!({"head":"x","carry_over":false,"extra":null}),
        ] {
            let mut invalid = value.clone();
            invalid["closed"] = closed;
            assert_eq!(
                parse_capsule(&python_json(&invalid, false, false).unwrap()).unwrap_err(),
                "capsule_schema"
            );
        }

        let mut workflow_without_basis = value.clone();
        workflow_without_basis
            .as_object_mut()
            .unwrap()
            .remove("basis_provider");
        assert_eq!(
            parse_capsule(&python_json(&workflow_without_basis, false, false).unwrap())
                .unwrap_err(),
            "capsule_schema"
        );
        workflow_without_basis
            .as_object_mut()
            .unwrap()
            .remove("workflow");
        assert!(
            parse_capsule(&python_json(&workflow_without_basis, false, false).unwrap()).is_ok()
        );

        value["workflow"]["phase"] = Value::Null;
        assert_eq!(
            parse_capsule(&python_json(&value, false, false).unwrap()).unwrap_err(),
            "capsule_schema"
        );
    }
}
