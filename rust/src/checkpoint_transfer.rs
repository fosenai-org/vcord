//! Explicit first adoption into a receiving world. Transport is not selection,
//! and historical claims do not become current verification on adoption.
use crate::{
    checkpoint_format as format, checkpoint_prepare as prepare, checkpoint_save as save,
    checkpoint_store as store, checkpoint_workflow as workflow, git_basis,
    work_selection::Selection,
};
use serde_json::{json, Value};
use std::path::Path;

fn source_linear(prefix: &Path, source: &Value) -> Result<(), String> {
    let mut cap = source.clone();
    let mut remaining = 129 * 16 * 1024 * 1024usize;
    for _ in 0..crate::checkpoint_store::TASK_HISTORY_NODES {
        match cap["lineage"]["kind"].as_str() {
            Some("independent") => return Ok(()),
            Some("resume") => {}
            _ => return Err("transfer_task_relations_unsupported".into()),
        }
        let digest = cap["lineage"]["parent_capsule_sha256"]
            .as_str()
            .ok_or("capsule_lineage_invalid")?;
        let raw = store::read_verified_raw(prefix, digest)?;
        remaining = remaining
            .checked_sub(raw.len())
            .ok_or("capsule_lineage_too_large")?;
        cap = format::parse_capsule(&raw)?;
    }
    Err("capsule_lineage_too_deep".into())
}

fn already_adopted(prefix: &Path, selected: &Value, source: &str) -> Result<bool, String> {
    let mut cap = selected["capsule"].clone();
    let mut remaining = 129 * 16 * 1024 * 1024usize;
    for _ in 0..crate::checkpoint_store::TASK_HISTORY_NODES {
        if cap["lineage"]["kind"] == "adopt" {
            return Ok(cap["lineage"]["parent_capsule_sha256"] == source);
        }
        if !matches!(cap["lineage"]["kind"].as_str(), Some("resume" | "join")) {
            return Ok(false);
        }
        let digest = cap["lineage"]["parent_capsule_sha256"]
            .as_str()
            .ok_or("capsule_lineage_invalid")?;
        let raw = store::read_verified_raw(prefix, digest)?;
        remaining = remaining
            .checked_sub(raw.len())
            .ok_or("capsule_lineage_too_large")?;
        cap = format::parse_capsule(&raw)?;
    }
    Err("capsule_lineage_too_deep".into())
}

/// Management caller supplies an exact imported digest and the receiving
/// workspace's locally selected workflow. No remote command or locator runs.
pub fn apply(
    prefix: &Path,
    workspace: &Path,
    operation: &Value,
    now: &str,
) -> Result<Value, String> {
    prepare::admission(prefix)?;
    let object = operation.as_object().ok_or("transfer_adopt_invalid")?;
    if object.len() != 3
        || operation["kind"] != "adopt"
        || !format::valid_digest(&operation["source"])
        || operation["workflow_spec"].as_str().is_none()
        || object
            .keys()
            .any(|key| !["kind", "source", "workflow_spec"].contains(&key.as_str()))
    {
        return Err("transfer_adopt_invalid".into());
    }
    let source_digest = operation["source"]
        .as_str()
        .ok_or("capsule_digest_invalid")?;
    let source = store::read_verified_digest(prefix, source_digest)?;
    if source.get("project_ref").is_some() {
        return Err("transfer_project_closure_unsupported".into());
    }
    let work = Selection::from_value(&source)?;
    let work_id = work.id().ok_or("work_id_required")?;
    crate::work_selection::process_work_id(Some(work_id))?;
    let observed = git_basis::projection_observation(workspace, None)?;
    let identity = &observed["identity"];
    let workspace = Path::new(
        identity["workspace"]
            .as_str()
            .ok_or("workspace_identity_invalid")?,
    );
    let selected = match store::read_selected_snapshot_for_work(prefix, identity, work) {
        Err(reason) if reason == "work_id_unknown" => None,
        result => result?,
    };
    if let Some(selected) = selected {
        if !already_adopted(prefix, &selected, source_digest)? {
            return Err("transfer_selection_conflict".into());
        }
        return Ok(json!({"capsule_sha256":selected["digest"],
            "capsule_path":store::capsule_read_path(prefix, selected["digest"].as_str().ok_or("capsule_digest_invalid")?)?,
            "work_id":work_id,"workspace":workspace,"task_operation":"adopt","already_adopted":true}));
    }
    source_linear(prefix, &source)?;
    if source["basis_provider"] != "git"
        || observed["facts"]["basis"] != "git"
        || observed["facts"]["dirty"] != 0
        || source["workspace_identity"]["head"] != identity["head"]
        || source["workspace_identity"]["dirty_fingerprint"] != identity["dirty_fingerprint"]
        || format::scope_digest(&source["workspace_identity"])? == format::scope_digest(identity)?
    {
        return Err("transfer_basis_mismatch".into());
    }
    let spec_id = operation["workflow_spec"]
        .as_str()
        .ok_or("workflow_spec_invalid")?;
    if workflow::spec_id(workspace)?.as_deref() != Some(spec_id) {
        return Err("workflow_spec_mismatch".into());
    }
    let spec = workflow::load_spec(prefix, spec_id)?.ok_or("workflow_spec_unavailable")?;
    let first = &spec["phases"][0];
    if first["terminal"] == true {
        return Err("transfer_initial_phase_invalid".into());
    }
    let mut cap = source.clone();
    for key in [
        "task_address",
        "workflow",
        "closed",
        "touched_files",
        "provenance",
        "field_basis",
    ] {
        cap.as_object_mut().ok_or("capsule_schema")?.remove(key);
    }
    cap["workspace_identity"] = identity.clone();
    cap["lineage"] = json!({"kind":"adopt","parent_capsule_sha256":source_digest,
        "parent_head":source["workspace_identity"]["head"]});
    cap["summary"] = json!("Task adopted into this workspace; current verification is required.");
    for name in ["stage", "evidenceRefs"] {
        cap["fields"][name] =
            json!({"state":"unknown","reason":"requires_current_world_verification"});
    }
    cap["provenance"] = json!({"objective":"inherited","constraints":"inherited",
        "unresolved":"inherited","next":"inherited"});
    let decision = workflow::adjudicate(
        &spec,
        &json!({
            "parent_workflow":null,"fields":cap["fields"],"parent_fields":null,
            "touched":[],"requested":first["name"],"carry_over":false,
            "head":identity["head"],"parent_sha":null
        }),
    )?;
    if !decision["report"]["refused"].is_null() || decision["report"]["terminal"] == true {
        return Err("transfer_initial_phase_blocked".into());
    }
    cap["workflow"] = decision["workflow"].clone();
    let mut raw = format::python_json(&cap, false, false)?;
    raw.push(b'\n');
    format::parse_capsule(&raw)?;
    if git_basis::identity(workspace)? != *identity
        || workflow::load_spec(prefix, spec_id)?.as_ref() != Some(&spec)
        || workflow::spec_id(workspace)?.as_deref() != Some(spec_id)
    {
        return Err("workspace_changed_during_preparation".into());
    }
    let mut result = save::publish_created_task(prefix, &raw, "task_adopt", now)?;
    result["task_operation"] = json!("adopt");
    result["source_capsule_sha256"] = json!(source_digest);
    result["already_adopted"] = json!(false);
    Ok(result)
}
