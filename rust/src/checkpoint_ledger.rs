//! Projection-only checkpoint ledger records.
//!
//! This ports the existing `plg-ledger.sh` checkpoint line.  It does not own
//! checkpoint publication, parent loading, workflow authority, or rollback.

use crate::checkpoint_format::{
    digest, lineage_parents, python_json, validate_fields, validate_identity,
};
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

const SCHEMA_V3: &str = "cord-plg-workspace-checkpoint/v3";
const FIELD_NAMES: [&str; 6] = [
    "objective",
    "constraints",
    "stage",
    "unresolved",
    "evidenceRefs",
    "next",
];

#[derive(Clone)]
struct Counts {
    unresolved: Option<usize>,
    constraints: Option<usize>,
    evidence: Option<usize>,
    stage: String,
    objective: String,
    known: usize,
}

fn object<'a>(value: &'a Value, name: &str) -> Result<&'a Map<String, Value>, String> {
    value
        .as_object()
        .ok_or_else(|| format!("{name} must be a JSON object"))
}

fn field_count(fields: &Map<String, Value>, name: &str) -> Result<Option<usize>, String> {
    let field = object(
        fields
            .get(name)
            .ok_or_else(|| format!("missing field: {name}"))?,
        name,
    )?;
    match field.get("state").and_then(Value::as_str) {
        Some("known") => Ok(field.get("value").and_then(Value::as_array).map(Vec::len)),
        Some("unknown") => Ok(None),
        _ => Err(format!("invalid field state: {name}")),
    }
}

fn short_python_hash(value: &Value) -> Result<String, String> {
    let encoded = python_json(value, true, true)?;
    let hashed = digest(&encoded);
    let hex = hashed
        .strip_prefix("sha256:")
        .ok_or_else(|| "checkpoint digest must use sha256".to_string())?;
    Ok(hex.chars().take(12).collect())
}

fn counts(capsule: &Value) -> Result<Counts, String> {
    let capsule = normal_v3(capsule, "capsule")?;
    let fields = object(
        capsule
            .get("fields")
            .ok_or_else(|| "capsule fields missing".to_string())?,
        "capsule fields",
    )?;
    if fields.len() != FIELD_NAMES.len()
        || FIELD_NAMES.iter().any(|name| !fields.contains_key(*name))
    {
        return Err("capsule fields are not normal v3 fields".to_string());
    }
    let known = FIELD_NAMES
        .iter()
        .filter(|name| {
            fields
                .get(**name)
                .and_then(Value::as_object)
                .and_then(|field| field.get("state"))
                .and_then(Value::as_str)
                == Some("known")
        })
        .count();
    Ok(Counts {
        unresolved: field_count(fields, "unresolved")?,
        constraints: field_count(fields, "constraints")?,
        evidence: field_count(fields, "evidenceRefs")?,
        stage: short_python_hash(&fields["stage"])?,
        objective: short_python_hash(&fields["objective"])?,
        known,
    })
}

fn normal_v3<'a>(value: &'a Value, name: &str) -> Result<&'a Map<String, Value>, String> {
    let capsule = object(value, name)?;
    if capsule.get("schema_version").and_then(Value::as_str) != Some(SCHEMA_V3)
        || capsule.get("kind").and_then(Value::as_str) != Some("workspace_continuation")
    {
        return Err(format!("{name} is not a normal v3 checkpoint"));
    }
    let identity = object(
        capsule
            .get("workspace_identity")
            .ok_or_else(|| format!("{name} workspace identity missing"))?,
        "workspace identity",
    )?;
    validate_identity(&Value::Object(identity.clone()))?;
    lineage_parents(value).map_err(|_| format!("{name} lineage is invalid"))?;
    validate_fields(
        capsule
            .get("fields")
            .ok_or_else(|| format!("{name} fields missing"))?,
    )?;
    Ok(capsule)
}

fn counts_json(counts: &Counts) -> Value {
    json!({
        "unresolved": counts.unresolved,
        "constraints": counts.constraints,
        "evidence": counts.evidence,
        "stage": counts.stage,
        "objective": counts.objective,
        "known": counts.known,
    })
}

fn known_strings(capsule: &Value, name: &str) -> Result<HashSet<String>, String> {
    let fields = object(&normal_v3(capsule, "capsule")?["fields"], "capsule fields")?;
    let field = object(
        fields
            .get(name)
            .ok_or_else(|| format!("missing field: {name}"))?,
        name,
    )?;
    if field.get("state").and_then(Value::as_str) != Some("known") {
        return Ok(HashSet::new());
    }
    let values = field
        .get("value")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("known {name} must be an array"))?;
    values
        .iter()
        .map(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("known {name} entries must be strings"))
        })
        .collect()
}

/// Build the existing checkpoint projection record without reading or writing storage.
///
/// `parent` has already been read and validated by the caller. `prefix` is retained in
/// the API because parent lookup belongs to the surrounding checkpoint publication flow.
#[allow(clippy::too_many_arguments)]
pub fn record(
    _prefix: &Path,
    capsule: &Value,
    raw: &[u8],
    parent: Option<&Value>,
    origin: &str,
    now: &str,
    refused: Option<&str>,
) -> Result<Value, String> {
    let cap = normal_v3(capsule, "capsule")?;
    if origin.is_empty() || now.is_empty() {
        return Err("origin and now must be provided".to_string());
    }
    let identity = object(&cap["workspace_identity"], "workspace identity")?;
    let workspace = identity
        .get("workspace")
        .and_then(Value::as_str)
        .ok_or_else(|| "workspace identity is invalid".to_string())?;
    let head = identity
        .get("head")
        .and_then(Value::as_str)
        .ok_or_else(|| "workspace head is invalid".to_string())?;
    let lineage = object(&cap["lineage"], "lineage")?;
    let lineage_kind = lineage
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| "lineage kind is invalid".to_string())?;
    let schema = cap
        .get("schema_version")
        .and_then(Value::as_str)
        .ok_or_else(|| "checkpoint schema is invalid".to_string())?;
    let workflow = match cap.get("workflow") {
        Some(value) => Some(object(value, "workflow")?),
        None => None,
    };
    let workflow_record = if workflow.is_some() || refused.is_some() {
        Some(json!({
            "spec": workflow.and_then(|value| value.get("spec")).cloned(),
            "phase": workflow.and_then(|value| value.get("phase")).cloned(),
            "refused": refused,
        }))
    } else {
        None
    };
    let current = counts(capsule)?;
    let mut rec = json!({
        "kind": "checkpoint",
        "save_outcome_version": 1,
        "origin": origin,
        "capsule_sha256": digest(raw),
        "schema": schema,
        "workflow": workflow_record,
        "workspace": workspace,
        "head": head.chars().take(12).collect::<String>(),
        "lineage": lineage_kind,
        "parent_capsule_sha256": lineage.get("parent_capsule_sha256").cloned().unwrap_or(Value::Null),
        "fields": counts_json(&current),
        "ts": now,
    });

    if let Some(id) = cap.get("work_id") {
        rec["work_id"] = id.clone();
    }
    if let Some(children) = lineage.get("children") {
        rec["lineage_children"] = children.clone();
    }
    if let Some(parent) = parent {
        let before = counts(parent)?;
        let parent_cap = normal_v3(parent, "parent")?;
        let parent_identity = object(
            &parent_cap["workspace_identity"],
            "parent workspace identity",
        )?;
        let parent_head = parent_identity
            .get("head")
            .and_then(Value::as_str)
            .ok_or_else(|| "parent workspace head is invalid".to_string())?;
        let parent_workflow = match parent_cap.get("workflow") {
            Some(value) => Some(object(value, "parent workflow")?),
            None => None,
        };
        let closed = known_strings(parent, "unresolved")?
            .difference(&known_strings(capsule, "unresolved")?)
            .count();
        let evidence_added =
            current.evidence.unwrap_or(0) as i64 - before.evidence.unwrap_or(0) as i64;
        let delta = json!({
            "stage_moved": current.stage != before.stage,
            "objective_changed": current.objective != before.objective,
            "phase_from": parent_workflow.and_then(|value| value.get("phase")).cloned(),
            "phase_to": workflow.and_then(|value| value.get("phase")).cloned(),
            "unresolved": current.unresolved.unwrap_or(0) as i64 - before.unresolved.unwrap_or(0) as i64,
            "constraints": current.constraints.unwrap_or(0) as i64 - before.constraints.unwrap_or(0) as i64,
            "head_moved": head.chars().take(12).collect::<String>() != parent_head.chars().take(12).collect::<String>(),
            "obligations_closed": closed,
            "evidence_added": evidence_added,
            "closed_without_evidence": closed > 0 && evidence_added <= 0 && current.evidence.unwrap_or(0) == 0,
        });
        rec.as_object_mut()
            .ok_or_else(|| "ledger record construction failed".to_string())?
            .insert("delta".to_string(), delta);
    }
    Ok(rec)
}

fn reject_symlink(path: &Path, name: &str) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err(format!("{name} must not be a symbolic link"))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("cannot inspect {name}: {error}")),
    }
}

fn require_regular_file_or_missing(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err("ledger file must not be a symbolic link".to_string())
        }
        Ok(metadata) if metadata.is_file() => Ok(()),
        Ok(_) => Err("ledger file must be a regular file".to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("cannot inspect ledger file: {error}")),
    }
}

/// Retain a refused operation before it executes, without inventing a
/// verification event or task transition. MCP and native CLI share this write.
pub fn record_unexecuted_refusal(
    prefix: &Path,
    ws: &Path,
    work: crate::work_selection::Selection<'_>,
    origin: &str,
    reason: &str,
    now: &str,
    duration_ms: u64,
) -> Value {
    let world = crate::git_basis::observe_scope(ws)
        .ok()
        .map(|scope| scope.workspace().to_owned());
    let mut row = json!({"kind":"refusal", "origin":origin, "reason":reason,
        "ts":now, "workspace":world, "command_executed":false,
        "duration_ms":duration_ms});
    if let Some(id) = work.id() {
        row["work_id"] = json!(id);
    }
    // Reuse the existing append-only ledger. A persistence error is visible,
    // never silently reported as a retained refusal or a verification receipt.
    let recorded =
        crate::checkpoint_prepare::owned_prefix(prefix).and_then(|_| append(prefix, &row));
    let recording = match recorded {
        Ok(()) => json!({"status":"recorded"}),
        Err(_) => json!({"status":"failed", "reason":"refusal_recording_unavailable"}),
    };
    json!({"result":"failed", "reason_class":reason, "reason":reason,
        "command_executed":false, "duration_ms":row["duration_ms"], "recording":recording})
}

/// Fixed exported categories only: raw errors can contain paths or user keys.
pub fn record_refusal(prefix: &Path, origin: &str, reason: &str, now: &str) {
    record_refusal_context(prefix, origin, reason, now, None)
}

pub fn record_refusal_for_work(
    prefix: &Path,
    origin: &str,
    reason: &str,
    now: &str,
    workspace: &Path,
    work: crate::work_selection::Selection<'_>,
) {
    record_refusal_context(
        prefix,
        origin,
        reason,
        now,
        work.id().map(|id| (workspace, id)),
    )
}

fn record_refusal_context(
    prefix: &Path,
    origin: &str,
    reason: &str,
    now: &str,
    context: Option<(&Path, &str)>,
) {
    let category = reason.split(':').next().unwrap_or("");
    // These task decisions are made before publication, unlike storage errors
    // whose visible outcome may be unknown. Export only fixed reason classes.
    let task_refusal = matches!(
        category,
        "task_operation_needs_explicit_parent"
            | "task_operation_invalid"
            | "task_children_invalid"
            | "task_not_derived_from_parent"
            | "task_field_conflict"
            | "child_selection_conflict"
            | "child_history_rewind"
            | "child_obligation_reopened_requires_parent_decision"
            | "parent_task_closed"
            | "child_tasks_not_returned"
            | "fork_initial_phase_blocked"
    );
    let category = match category {
        "fields_json_invalid"
        | "fields_unknown_key"
        | "field_invalid"
        | "field_too_long"
        | "field_overflow"
        | "field_unknown_needs_reason"
        | "duplicate_json_key"
        | "evidence_required"
        | "index_out_of_range"
        | "unresolved_item_not_found"
        | "unresolved_source_unknown"
        | "unresolved_source_ambiguous"
        | "backed_by_unknown_check"
        | "backed_by_unknown_run"
        | "backed_by_item_not_found"
        | "backed_by_ambiguous"
        | "interpretation_item_not_found"
        | "interpretation_ambiguous"
        | "summary_too_large"
        | "workflow_phase_needs_fields"
        | "protected_handoff_active"
        | "protected_handoff_unverifiable"
        | "checkpoint_store_unix_permission_denied"
        | "checkpoint_storage_permission_denied"
        | "checkpoint_storage_unavailable"
        | "checkpoint_storage_unavailable_or_invalid"
        | "workspace_checkpoint_invalid"
        | "prefix_unavailable"
        | "prefix_not_canonical"
        | "nothing_to_save"
        | "phase_invalid" => category,
        "work_closed" => category,
        _ if task_refusal => category,
        _ => "other",
    };
    let origin = match origin {
        "memory_save" | "memory_save_merge" | "mcp_save" | "mcp_save_merge"
        | "checkpoint_create" | "agent" | "auto_save" | "hook_auto_save" | "memory_close"
        | "memory_revoke" | "mcp_revoke" | "ui_close" | "ui_revoke" | "ui_phase" => origin,
        _ => "other",
    };
    // Refusal telemetry must not provision a prefix or follow a prefix symlink.
    if crate::checkpoint_prepare::owned_prefix(prefix).is_err() {
        return;
    }
    let certain = task_refusal
        || matches!(
            category,
            "fields_json_invalid"
                | "fields_unknown_key"
                | "field_invalid"
                | "field_too_long"
                | "field_overflow"
                | "field_unknown_needs_reason"
                | "duplicate_json_key"
                | "evidence_required"
                | "index_out_of_range"
                | "unresolved_item_not_found"
                | "unresolved_source_unknown"
                | "unresolved_source_ambiguous"
                | "summary_too_large"
                | "workflow_phase_needs_fields"
                | "protected_handoff_active"
                | "protected_handoff_unverifiable"
                | "checkpoint_store_unix_permission_denied"
                | "nothing_to_save"
                | "phase_invalid"
                | "work_closed"
        );
    let mut row = json!({"kind":if certain {"refusal"} else {"save_error"}, "save_outcome_version":1,
        "origin":origin, "reason":category, "ts":now});
    if let Some((workspace, id)) = context {
        row["work_id"] = json!(id);
        row["workspace"] = json!(crate::git_basis::observe_scope(workspace)
            .ok()
            .map(|s| s.workspace().to_path_buf()));
    }
    let _ = append(prefix, &row);
}

/// Append a compact UTF-8 JSON line to the existing projection ledger.
///
/// The caller deliberately ignores this error after successful capsule publication.
/// Whether the ledger already holds a `checkpoint` row for this capsule digest
/// (codex #342 F4: a reconciled publication is recorded once).
pub fn has_record_for(prefix: &Path, digest: &str) -> Result<bool, String> {
    let path = prefix.join("ledger").join("projections.jsonl");
    if !path.exists() {
        return Ok(false);
    }
    let raw = fs::read_to_string(&path).map_err(|e| format!("cannot read ledger: {e}"))?;
    Ok(raw.lines().any(|line| {
        serde_json::from_str::<Value>(line)
            .ok()
            .is_some_and(|r| r["kind"] == "checkpoint" && r["capsule_sha256"] == digest)
    }))
}

pub fn append(prefix: &Path, record: &Value) -> Result<(), String> {
    let _timing = crate::timing::span("ledger.append");
    if !record.is_object() {
        return Err("ledger record must be a JSON object".to_string());
    }
    let directory = prefix.join("ledger");
    reject_symlink(&directory, "ledger directory")?;
    if !directory.exists() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700);
            builder
                .create(&directory)
                .map_err(|error| format!("cannot create ledger directory: {error}"))?;
        }
        #[cfg(not(unix))]
        fs::create_dir(&directory)
            .map_err(|error| format!("cannot create ledger directory: {error}"))?;
    }
    reject_symlink(&directory, "ledger directory")?;
    if !fs::metadata(&directory)
        .map_err(|error| format!("cannot inspect ledger directory: {error}"))?
        .is_dir()
    {
        return Err("ledger directory is not a directory".to_string());
    }

    let path = directory.join("projections.jsonl");
    require_regular_file_or_missing(&path)?;
    let mut options = OpenOptions::new();
    options.write(true).append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options
        .open(&path)
        .map_err(|error| format!("cannot open ledger file: {error}"))?;
    if !file
        .metadata()
        .map_err(|error| format!("cannot inspect opened ledger file: {error}"))?
        .is_file()
    {
        return Err("opened ledger file is not a regular file".to_string());
    }
    let mut line = python_json(record, false, false)?;
    line.push(b'\n');
    let guard = match crate::ledger_projection::lock(&file) {
        Ok(guard) => guard,
        Err(e) => {
            eprintln!("Cord ledger coverage lock unavailable: {e}");
            None
        }
    };
    let coverage = guard
        .as_ref()
        .map(|_| crate::ledger_projection::before_append(prefix, &file));
    // Preserve append semantics. The hint is a disposable change signal; a
    // reader syncs source bytes before publishing a durable derived view.
    (&file)
        .write_all(&line)
        .map_err(|error| format!("cannot append ledger record: {error}"))?;
    if let Some(coverage) = coverage {
        crate::ledger_projection::after_append(prefix, &file, coverage, line.len() as u64);
    } else {
        // The old hint's stamp no longer matches the source. Never bless bytes
        // appended without the coverage lock by refreshing that old stamp.
        crate::timing::count("ledger.coverage_skipped", 1);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    fn temp_prefix() -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "cord-plg-checkpoint-ledger-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        path
    }

    #[test]
    fn refusal_observation_respects_ownership_and_unknown_outcomes() {
        let prefix = fs::canonicalize(temp_prefix()).unwrap();
        record_refusal(&prefix, "memory_save", "evidence_required", "now");
        assert!(!prefix.join("ledger").exists());
        fs::write(
            prefix.join("owner"),
            "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\n",
        )
        .unwrap();
        record_refusal(
            &prefix,
            "memory_save",
            "selection_pointer_rollback_failed:SECRET",
            "now",
        );
        record_refusal(&prefix, "SECRET", "fields_unknown_key:SECRET", "now");
        let path = prefix.join("ledger/projections.jsonl");
        let raw = fs::read_to_string(&path).unwrap();
        let rows: Vec<Value> = raw
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(rows[0]["kind"], "save_error");
        assert_eq!(rows[1]["kind"], "refusal");
        assert_eq!(rows[1]["origin"], "other");
        assert!(!raw.contains("SECRET"));
        let alias = prefix.join("alias");
        std::os::unix::fs::symlink(&prefix, &alias).unwrap();
        record_refusal(&alias.join("."), "memory_save", "evidence_required", "now");
        assert_eq!(fs::read_to_string(&path).unwrap(), raw);
        fs::remove_dir_all(prefix).unwrap();
    }

    #[test]
    fn task_refusals_keep_fixed_categories_and_unknown_errors_stay_errors() {
        let prefix = fs::canonicalize(temp_prefix()).unwrap();
        fs::write(
            prefix.join("owner"),
            "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\n",
        )
        .unwrap();
        for reason in [
            "task_field_conflict:objective",
            "task_field_conflict:constraints",
            "task_not_derived_from_parent",
            "child_selection_conflict",
            "child_tasks_not_returned",
            "task_unexpected_storage_failure:SECRET",
        ] {
            record_refusal(&prefix, "agent", reason, "now");
        }
        let raw = fs::read_to_string(prefix.join("ledger/projections.jsonl")).unwrap();
        let rows: Vec<Value> = raw
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows.len(), 6);
        for (row, reason) in rows.iter().zip([
            "task_field_conflict",
            "task_field_conflict",
            "task_not_derived_from_parent",
            "child_selection_conflict",
            "child_tasks_not_returned",
            "other",
        ]) {
            assert_eq!(row["reason"], reason);
            assert_eq!(
                row["kind"],
                if reason == "other" {
                    "save_error"
                } else {
                    "refusal"
                }
            );
        }
        assert!(!raw.contains("SECRET"));
        fs::remove_dir_all(prefix).unwrap();
    }

    fn capsule(stage: &str, unresolved: &[&str], evidence: usize, head: &str) -> Value {
        let evidence_refs: Vec<Value> = (0..evidence)
            .map(|index| json!({"locator": format!("e{index}")}))
            .collect();
        json!({
            "schema_version": SCHEMA_V3,
            "kind": "workspace_continuation",
            "workspace_identity": {
                "repository_common_dir": "/repo/.git",
                "repository_fingerprint": format!("sha256:{}", "1".repeat(64)),
                "workspace": "/work",
                "worktree_git_dir": "/repo/.git/worktrees/work",
                "branch_ref": "refs/heads/work",
                "head": head,
                "dirty_fingerprint": format!("sha256:{}", "2".repeat(64))
            },
            "lineage": {
                "kind": "resume",
                "parent_capsule_sha256": format!("sha256:{}", "3".repeat(64)),
                "parent_head": "a".repeat(40)
            },
            "fields": {
                "objective": {"state": "known", "value": "ship"},
                "constraints": {"state": "known", "value": ["safe"]},
                "stage": {"state": "known", "value": stage},
                "unresolved": {"state": "known", "value": unresolved},
                "evidenceRefs": {"state": "known", "value": evidence_refs},
                "next": {"state": "known", "value": {"kind": "instruction", "text": "continue"}}
            }
        })
    }

    #[test]
    fn record_matches_checkpoint_counts_hashes_and_delta() {
        let parent = capsule("build", &["one", "two"], 0, &"a".repeat(40));
        let current = capsule("ship", &["two"], 1, &"b".repeat(40));
        let rec = record(
            Path::new("/unused"),
            &current,
            b"capsule\n",
            Some(&parent),
            "checkpoint_create",
            "2026-09-20T00:00:00Z",
            Some("phase refused"),
        )
        .unwrap();
        assert_eq!(
            rec["capsule_sha256"],
            "sha256:743b53fd8cd8fa66f27679f01874cce21d5edeebc45c3261908d8ea8eddacff3"
        );
        assert_eq!(rec["fields"]["stage"], "ccd7b7d83e4c");
        assert_eq!(rec["fields"]["objective"], "ccd7b7d83e4c");
        assert_eq!(rec["delta"]["stage_moved"], true);
        assert_eq!(rec["delta"]["unresolved"], -1);
        assert_eq!(rec["delta"]["obligations_closed"], 1);
        assert_eq!(rec["delta"]["evidence_added"], 1);
        assert_eq!(rec["workflow"]["refused"], "phase refused");
    }

    #[test]
    fn raw_hash_unicode_ascii_hash_and_negative_counts_are_exact() {
        let mut parent = capsule("旧阶段", &["一", "二", "三"], 2, &"a".repeat(40));
        let mut current = capsule("阶段🦀", &["三"], 0, &"a".repeat(40));
        parent["fields"]["objective"]["value"] = json!("目标界");
        current["fields"]["objective"]["value"] = json!("目标界");
        let raw = b"{ exact published bytes, not capsule reserialization }\n";
        let rec = record(
            Path::new("/unused"),
            &current,
            raw,
            Some(&parent),
            "auto_save",
            "2026-09-20T00:00:01Z",
            None,
        )
        .unwrap();
        assert_eq!(rec["capsule_sha256"], digest(raw));
        assert_ne!(
            rec["capsule_sha256"],
            digest(&python_json(&current, false, false).unwrap())
        );
        assert_eq!(rec["fields"]["stage"], "ae7de4da44f3");
        assert_eq!(rec["fields"]["objective"], "c27312fff6b6");
        assert_eq!(rec["delta"]["unresolved"], -2);
        assert_eq!(rec["delta"]["evidence_added"], -2);
        assert_eq!(rec["delta"]["obligations_closed"], 2);
        assert_eq!(rec["delta"]["closed_without_evidence"], true);
    }

    #[test]
    fn outside_normal_v3_is_an_error() {
        assert!(record(
            Path::new("/unused"),
            &json!([]),
            b"[]",
            None,
            "checkpoint_create",
            "now",
            None,
        )
        .is_err());
    }

    #[test]
    fn append_writes_one_compact_json_line() {
        let prefix = temp_prefix();
        append(&prefix, &json!({"kind": "checkpoint", "text": "你好"})).unwrap();
        let bytes = fs::read(prefix.join("ledger/projections.jsonl")).unwrap();
        assert_eq!(
            bytes,
            b"{\"kind\":\"checkpoint\",\"text\":\"\xe4\xbd\xa0\xe5\xa5\xbd\"}\n"
        );
        fs::remove_dir_all(prefix).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn append_rejects_static_directory_and_file_symlinks() {
        use std::os::unix::fs::symlink;

        let directory_prefix = temp_prefix();
        let target = temp_prefix();
        symlink(&target, directory_prefix.join("ledger")).unwrap();
        assert!(append(&directory_prefix, &json!({"kind": "checkpoint"})).is_err());
        fs::remove_file(directory_prefix.join("ledger")).unwrap();
        fs::remove_dir_all(directory_prefix).unwrap();

        let file_prefix = temp_prefix();
        fs::create_dir(file_prefix.join("ledger")).unwrap();
        let target_file = target.join("target.jsonl");
        fs::write(&target_file, b"sentinel\n").unwrap();
        symlink(&target_file, file_prefix.join("ledger/projections.jsonl")).unwrap();
        assert!(append(&file_prefix, &json!({"kind": "checkpoint"})).is_err());
        assert_eq!(fs::read(&target_file).unwrap(), b"sentinel\n");
        fs::remove_dir_all(file_prefix).unwrap();
        fs::remove_dir_all(target).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn append_rejects_fifo_without_waiting_for_a_reader() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::time::{Duration, Instant};

        let prefix = temp_prefix();
        fs::create_dir(prefix.join("ledger")).unwrap();
        let fifo = prefix.join("ledger/projections.jsonl");
        let fifo_name = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo_name.as_ptr(), 0o600) }, 0);

        let started = Instant::now();
        assert!(append(&prefix, &json!({"kind": "checkpoint"})).is_err());
        assert!(started.elapsed() < Duration::from_secs(1));

        fs::remove_dir_all(prefix).unwrap();
    }
}
