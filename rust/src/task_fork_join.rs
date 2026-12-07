//! Explicit same-world task composition. Immutable capsule edges are the only
//! relationship record; the existing publisher remains the only selection writer.
use crate::{
    checkpoint_format as format, checkpoint_prepare as prepare, checkpoint_save as save,
    checkpoint_store as store, checkpoint_workflow as workflow, git_basis,
    work_selection::Selection,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

fn encode(cap: &Value) -> Result<Vec<u8>, String> {
    let mut raw = format::python_json(cap, false, false)?;
    raw.push(b'\n');
    format::parse_capsule(&raw)?;
    Ok(raw)
}

// Only the primary, same-task history is traversed here. The store separately
// validates each loaded capsule and its edges, with bounded graph reads.
fn chain(prefix: &Path, cap: &Value) -> Result<Vec<Value>, String> {
    let _span = crate::timing::span("fork_join.chain");
    let header = |cap: &Value| json!({"lineage":cap["lineage"],"work_id":cap["work_id"],"open":cap["fields"]["unresolved"]});
    let mut out = vec![header(cap)];
    let mut bytes = 0usize;
    for _ in 0..store::TASK_HISTORY_NODES {
        let last = out.last().ok_or("capsule_lineage_invalid")?;
        if !matches!(last["lineage"]["kind"].as_str(), Some("resume" | "join")) {
            return Ok(out);
        }
        let sha = last["lineage"]["parent_capsule_sha256"]
            .as_str()
            .ok_or("capsule_lineage_invalid")?;
        let parent = store::read_verified_digest(prefix, sha)?;
        crate::timing::count("fork_join.chain_reads", 1);
        bytes += serde_json::to_vec(&parent)
            .map_err(|e| e.to_string())?
            .len();
        if bytes > 129 * 16 * 1024 * 1024 {
            return Err("capsule_lineage_too_large".into());
        }
        out.push(header(&parent));
    }
    Err("capsule_lineage_too_deep".into())
}

fn origin(prefix: &Path, cap: &Value) -> Result<Option<(String, Value)>, String> {
    let _span = crate::timing::span("fork_join.origin");
    if let Some((_, root)) = store::generation::publication_root(prefix, cap) {
        crate::timing::count("fork_join.generation_roots", 1);
        return fork_base(prefix, &root);
    }
    if matches!(cap["lineage"]["kind"].as_str(), Some("resume" | "join")) {
        crate::timing::count("fork_join.chain_fallbacks", 1);
    }
    let history = chain(prefix, cap)?;
    fork_base(prefix, history.last().ok_or("capsule_lineage_invalid")?)
}

// `first` is the lineage root: a capsule or its chain header (same lineage).
fn fork_base(prefix: &Path, first: &Value) -> Result<Option<(String, Value)>, String> {
    if first["lineage"]["kind"] != "fork" {
        return Ok(None);
    }
    let sha = first["lineage"]["parent_capsule_sha256"]
        .as_str()
        .ok_or("capsule_lineage_invalid")?;
    Ok(Some((
        sha.to_owned(),
        store::read_verified_digest(prefix, sha)?,
    )))
}

fn consumed(prefix: &Path, cap: &Value) -> Result<BTreeMap<String, BTreeSet<String>>, String> {
    consumed_from(chain(prefix, cap)?.iter())
}

fn consumed_from<'a>(
    history: impl Iterator<Item = &'a Value>,
) -> Result<BTreeMap<String, BTreeSet<String>>, String> {
    let mut result: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for old in history {
        if let Some(children) = old["lineage"]["children"].as_array() {
            for child in children {
                result
                    .entry(
                        child["work_id"]
                            .as_str()
                            .ok_or("capsule_lineage_invalid")?
                            .into(),
                    )
                    .or_default()
                    .insert(
                        child["capsule_sha256"]
                            .as_str()
                            .ok_or("capsule_lineage_invalid")?
                            .into(),
                    );
            }
        }
    }
    Ok(result)
}

/// A legacy family can be registered individually only after all its links
/// are closed and returned. Uses the same immutable fork/join evidence and
/// finished predicate as ordinary publication, with one remaining byte budget.
pub(crate) fn registration_family(
    prefix: &Path,
    primary: &[(String, Value)],
    provenance: &[(String, Value)],
    remaining: &mut u64,
) -> Result<Vec<Value>, String> {
    let (head, cap) = primary.first().ok_or("task_registration_history_empty")?;
    let work = Selection::from_value(cap)?;
    if work == Selection::Default {
        return Ok(Vec::new());
    }
    let peers = store::other_work_snapshots_within(
        prefix,
        &cap["workspace_identity"],
        work,
        remaining,
        false,
    )?;
    let mut histories = BTreeMap::new();
    let mut nodes_left = store::TASK_HISTORY_NODES;
    for peer in &peers {
        let digest = peer["digest"].as_str().ok_or("task_relative_unavailable")?;
        let chain = store::read_task_chain_within(prefix, digest, nodes_left, *remaining)?;
        *remaining = remaining
            .checked_sub(chain.read_bytes)
            .ok_or("task_registration_too_large")?;
        nodes_left = nodes_left
            .checked_sub(chain.nodes.len())
            .ok_or("task_registration_family_too_large")?;
        if chain.nodes.first().map(|(_, c)| c) != Some(&peer["capsule"]) {
            return Err("task_registration_family_changed".into());
        }
        histories.insert(
            peer["capsule"]["work_id"]
                .as_str()
                .ok_or("work_id_invalid")?,
            chain.nodes,
        );
    }
    let mut origin_id = |history: &[(String, Value)]| -> Result<Option<String>, String> {
        let root = &history.last().ok_or("capsule_lineage_invalid")?.1;
        if root["lineage"]["kind"] != "fork" {
            return Ok(None);
        }
        let sha = root["lineage"]["parent_capsule_sha256"]
            .as_str()
            .ok_or("capsule_lineage_invalid")?;
        let parent = primary
            .iter()
            .chain(provenance)
            .chain(histories.values().flatten())
            .find(|(d, _)| d == sha)
            .map(|(_, c)| c);
        // A fork root's direct parent was validated by the common reader;
        // its work id can also be found among peers' histories.
        if let Some(parent) = parent {
            return Ok(parent["work_id"].as_str().map(str::to_owned));
        }
        // An unrelated peer can fork from a history no longer selected here.
        // Use the same bounded reader, never infer its parent from a label.
        let extra = store::read_task_chain_within(prefix, sha, nodes_left, *remaining)?;
        *remaining = remaining
            .checked_sub(extra.read_bytes)
            .ok_or("task_registration_too_large")?;
        nodes_left = nodes_left
            .checked_sub(extra.nodes.len())
            .ok_or("task_registration_family_too_large")?;
        Ok(
            extra.nodes.first().ok_or("task_relative_unavailable")?.1["work_id"]
                .as_str()
                .map(str::to_owned),
        )
    };
    let mut blockers = BTreeSet::new();
    let mut finished = Vec::new();
    let own_closed = store::parent_finished(prefix, cap)?;
    if let Some(parent_id) = origin_id(primary)? {
        let parent = histories
            .get(parent_id.as_str())
            .ok_or("task_relative_unavailable")?;
        finished.extend([cap.clone(), parent[0].1.clone()]);
        let seen = consumed_from(parent.iter().map(|(_, c)| c))?;
        if !own_closed
            || !store::parent_finished(prefix, &parent[0].1)?
            || !seen
                .get(work.id().unwrap())
                .is_some_and(|s| s.contains(head))
        {
            blockers.insert(parent_id);
        }
    }
    let seen = consumed_from(primary.iter().map(|(_, c)| c))?;
    for (id, history) in &histories {
        if origin_id(history)?.as_deref() == work.id() {
            finished.extend([cap.clone(), history[0].1.clone()]);
            if !own_closed
                || !store::parent_finished(prefix, &history[0].1)?
                || !seen.get(*id).is_some_and(|s| s.contains(&history[0].0))
            {
                blockers.insert((*id).to_owned());
            }
        }
    }
    if !blockers.is_empty() {
        return Err(format!(
            "task_registration_family_open:{}",
            blockers.into_iter().collect::<Vec<_>>().join(",")
        ));
    }
    Ok(finished)
}

fn peer<'a>(peers: &'a [Value], id: &Value) -> Result<&'a Value, String> {
    peers
        .iter()
        .find(|s| s["capsule"]["work_id"] == *id)
        .ok_or_else(|| "task_relative_unavailable".into())
}

fn direct_child(prefix: &Path, cap: &Value, parent: &Value) -> Result<Value, String> {
    let (_, base) = origin(prefix, cap)?.ok_or("task_not_derived_from_parent")?;
    if base["work_id"] != parent["work_id"] {
        return Err("task_not_derived_from_parent".into());
    }
    Ok(base)
}

pub(crate) fn completion_blockers(prefix: &Path, cap: &Value) -> Result<Vec<String>, String> {
    let work = Selection::from_value(cap)?;
    if work == Selection::Default {
        return Ok(vec![]);
    }
    let seen = consumed(prefix, cap)?;
    let mut blockers = vec![];
    for child in store::other_work_snapshots(prefix, &cap["workspace_identity"], work)? {
        if origin(prefix, &child["capsule"])?.is_some_and(|(_, p)| p["work_id"] == cap["work_id"]) {
            let id = child["capsule"]["work_id"]
                .as_str()
                .ok_or("work_id_invalid")?;
            if !store::parent_finished(prefix, &child["capsule"])?
                || !seen
                    .get(id)
                    .is_some_and(|s| child["digest"].as_str().is_some_and(|d| s.contains(d)))
            {
                blockers.push(format!("child_not_returned:{id}"));
            }
        }
    }
    Ok(blockers)
}

/// Called under the existing global selection lock, before any publication.
/// All readers used below are lock-free; never acquire the same flock twice.
pub(crate) fn check_publication(prefix: &Path, cap: &Value) -> Result<(), String> {
    let _span = crate::timing::span("fork_join.check_publication");
    let work = Selection::from_value(cap)?;
    if work == Selection::Default {
        return Ok(());
    }
    let peers = store::other_work_snapshots(prefix, &cap["workspace_identity"], work)?;
    if let Some((base_sha, parent)) = origin(prefix, cap)? {
        let current = peer(&peers, &parent["work_id"])?;
        if store::parent_finished(prefix, &current["capsule"])? {
            return Err("parent_task_closed".into());
        }
        if cap["lineage"]["kind"] == "fork" && current["digest"] != base_sha {
            return Err("checkpoint_conflict".into());
        }
    }
    if let Some(children) = cap["lineage"]["children"].as_array() {
        for edge in children {
            let child = peer(&peers, &edge["work_id"])?;
            if child["digest"] != edge["capsule_sha256"] {
                return Err("child_selection_conflict".into());
            }
            direct_child(prefix, &child["capsule"], cap)?;
        }
    }
    if store::parent_finished(prefix, cap)? && !completion_blockers(prefix, cap)?.is_empty() {
        return Err("child_tasks_not_returned".into());
    }
    Ok(())
}

fn open(cap: &Value) -> Result<Vec<Value>, String> {
    cap["fields"]["unresolved"]["value"]
        .as_array()
        .cloned()
        .ok_or_else(|| "task_obligations_unknown".into())
}

pub fn apply(
    prefix: &Path,
    workspace: &Path,
    operation: &Value,
    now: &str,
    work: Selection<'_>,
) -> Result<Value, String> {
    apply_with_fault(prefix, workspace, operation, now, work, store::Fault::None)
}

/// Workshop-only publication fault seam; no installed command accepts a fault.
#[doc(hidden)]
pub fn apply_with_fault(
    prefix: &Path,
    workspace: &Path,
    operation: &Value,
    now: &str,
    work: Selection<'_>,
    fault: store::Fault,
) -> Result<Value, String> {
    prepare::admission(prefix)?;
    work.id().ok_or("task_operation_needs_explicit_parent")?;
    let object = operation.as_object().ok_or("task_operation_invalid")?;
    let kind = operation["kind"].as_str().ok_or("task_operation_invalid")?;
    let allowed = match kind {
        "fork" => &["kind", "expected_parent"][..],
        "join" => &["kind", "expected_parent", "children"][..],
        _ => return Err("task_operation_invalid".into()),
    };
    if object.len() != allowed.len() || object.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err("task_operation_invalid".into());
    }
    let observed = git_basis::inspect(workspace, None)?;
    let selected = store::read_selected_snapshot_for_work(prefix, &observed["identity"], work)?
        .ok_or("work_not_found")?;
    if selected["digest"] != operation["expected_parent"] {
        if kind == "join"
            && chain(prefix, &selected["capsule"])?.iter().any(|cap| {
                cap["lineage"]["kind"] == "join"
                    && cap["lineage"]["parent_capsule_sha256"] == operation["expected_parent"]
                    && cap["lineage"]["children"] == operation["children"]
            })
        {
            return already_joined(prefix, workspace, &selected, work);
        }
        return Err("checkpoint_conflict".into());
    }
    let parent = &selected["capsule"];
    if store::parent_finished(prefix, parent)? {
        return Err("work_closed".into());
    }
    if let Some(reason) = git_basis::basis_lost(
        workspace,
        &parent["workspace_identity"],
        &observed["identity"],
    )? {
        return Err(format!("inheritance_basis_lost:{reason}"));
    }
    let mut result = if kind == "fork" {
        let mut child = parent.clone();
        child
            .as_object_mut()
            .ok_or("capsule_schema")?
            .remove("task_address");
        child
            .as_object_mut()
            .ok_or("capsule_schema")?
            .remove("workflow");
        child
            .as_object_mut()
            .ok_or("capsule_schema")?
            .remove("touched_files");
        child["work_id"] = json!(crate::work_selection::new_id()?);
        child["workspace_identity"] = observed["identity"].clone();
        child["lineage"] = json!({"kind":"fork","parent_capsule_sha256":selected["digest"],"parent_head":parent["workspace_identity"]["head"]});
        if let Some(spec_id) = parent["workflow"]["spec"].as_str() {
            let spec = workflow::load_spec(prefix, spec_id)?.ok_or("workflow_spec_unavailable")?;
            let request = json!({"parent_workflow":null,"fields":child["fields"],"parent_fields":null,
                "touched":[],"requested":spec["phases"][0]["name"],"carry_over":false,
                "head":observed["identity"]["head"],"parent_sha":null});
            let adjudicated = workflow::adjudicate(&spec, &request)?;
            if !adjudicated["report"]["refused"].is_null() {
                return Err("fork_initial_phase_blocked".into());
            }
            child["workflow"] = adjudicated["workflow"].clone();
        }
        let raw = encode(&child)?;
        if git_basis::identity(workspace)? != observed["identity"] {
            return Err("workspace_changed_during_preparation".into());
        }
        if parent.get("task_address").is_some() {
            save::publish_repository_task(prefix, &raw, "task_fork", now)?
        } else {
            save::publish_created_task(prefix, &raw, "task_fork", now)?
        }
    } else {
        let children = operation["children"]
            .as_array()
            .filter(|c| !c.is_empty() && c.len() <= 2)
            .ok_or("task_children_invalid")?;
        let consumed = consumed(prefix, parent)?;
        let mut pending = open(parent)?;
        let mut changed = false;
        let mut ids = BTreeSet::new();
        for edge in children {
            let id = edge["work_id"].as_str().ok_or("work_id_invalid")?;
            let sha = edge["capsule_sha256"]
                .as_str()
                .ok_or("capsule_digest_invalid")?;
            if edge.as_object().is_none_or(|e| e.len() != 2)
                || !ids.insert(id)
                || Some(id) == work.id()
            {
                return Err("task_children_invalid".into());
            }
            let child_work = Selection::parse(Some(id))?;
            let child =
                store::read_selected_snapshot_for_work(prefix, &observed["identity"], child_work)?
                    .ok_or("work_not_found")?;
            if child["digest"] != sha {
                return Err("child_selection_conflict".into());
            }
            let base = direct_child(prefix, &child["capsule"], parent)?;
            for field in ["objective", "constraints"] {
                if child["capsule"]["fields"][field] != base["fields"][field] {
                    return Err(format!("task_field_conflict:{field}"));
                }
            }
            let previous = consumed.get(id);
            if previous.is_some_and(|s| s.contains(sha)) {
                continue;
            }
            changed = true;
            let history = chain(prefix, &child["capsule"])?;
            let mut accounted = open(&base)?;
            if let Some(previous) = previous {
                for old_sha in previous {
                    if !history
                        .iter()
                        .any(|c| c["lineage"]["parent_capsule_sha256"] == *old_sha)
                    {
                        return Err("child_history_rewind".into());
                    }
                    for item in open(&store::read_verified_digest(prefix, old_sha)?)? {
                        if !accounted.contains(&item) {
                            accounted.push(item);
                        }
                    }
                }
            }
            for item in open(&child["capsule"])? {
                if accounted.contains(&item) && !open(&base)?.contains(&item) {
                    // A consumed item disappearing and then reappearing is a new,
                    // ambiguous obligation; do not silently treat it as settled.
                    for snapshot in &history {
                        if snapshot["open"]["value"]
                            .as_array()
                            .is_none_or(|items| !items.contains(&item))
                        {
                            return Err("child_obligation_reopened_requires_parent_decision".into());
                        }
                        if previous.is_some_and(|seen| {
                            snapshot["lineage"]["parent_capsule_sha256"]
                                .as_str()
                                .is_some_and(|sha| seen.contains(sha))
                        }) {
                            break;
                        }
                    }
                }
                if !accounted.contains(&item) {
                    let item = json!(format!(
                        "[{id}] {}",
                        item.as_str().ok_or("task_obligations_invalid")?
                    ));
                    if !pending.contains(&item) {
                        pending.push(item);
                    }
                }
            }
        }
        if !changed {
            return already_joined(prefix, workspace, &selected, work);
        }
        let mut fields = parent["fields"].clone();
        fields["unresolved"] = json!({"state":"known","value":pending});
        let raw = format::python_json(&fields, false, false)?;
        let binding = prepare::composition_binding(prefix, Some(&selected), false)?;
        let mut candidate = prepare::prepare_for_work(
            prefix,
            workspace,
            &raw,
            true,
            Some(&binding),
            Some(&observed),
            work,
        )?;
        let mut cap = format::parse_capsule(&candidate.raw)?;
        cap["lineage"]["kind"] = json!("join");
        cap["lineage"]["children"] = json!(children);
        candidate.raw = encode(&cap)?;
        if fault == store::Fault::None {
            candidate.publish(prefix, now, "task_join")?
        } else {
            save::publish_lifecycle_prepared(
                prefix,
                &candidate.raw,
                candidate.expected.as_deref(),
                fault,
                "task_join",
                now,
                false,
                None,
            )?
        }
    };
    result["task_operation"] = json!(kind);
    result["parent_work_id"] = json!(work.id());
    Ok(result)
}

fn already_joined(
    prefix: &Path,
    workspace: &Path,
    selected: &Value,
    work: Selection<'_>,
) -> Result<Value, String> {
    Ok(
        json!({"capsule_sha256":selected["digest"],"capsule_path":store::capsule_read_path(prefix, selected["digest"].as_str().ok_or("capsule_digest_invalid")?)?,
        "work_id":work.id(),"workspace":workspace,"task_operation":"join","already_joined":true}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt, process::Command};
    #[test]
    fn failed_join_before_pointer_commit_preserves_all_selections() {
        let temp = std::env::temp_dir().join(crate::work_selection::new_id().unwrap());
        fs::create_dir(&temp).unwrap();
        let temp = fs::canonicalize(temp).unwrap();
        let prefix = temp.join("prefix");
        let ws = temp.join("world");
        fs::create_dir(&prefix).unwrap();
        fs::set_permissions(&prefix, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            prefix.join("owner"),
            "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\n",
        )
        .unwrap();
        fs::create_dir(&ws).unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.name", "fixture"],
            vec!["config", "user.email", "fixture@example.test"],
        ] {
            assert!(Command::new("git")
                .args(args)
                .current_dir(&ws)
                .status()
                .unwrap()
                .success());
        }
        fs::write(ws.join("f"), "fixture").unwrap();
        for args in [vec!["add", "f"], vec!["commit", "-qm", "fixture"]] {
            assert!(Command::new("git")
                .args(args)
                .current_dir(&ws)
                .status()
                .unwrap()
                .success());
        }
        let now = "2026-10-12T00:00:00Z";
        let created = prepare::new_task(&prefix, &ws, now).unwrap();
        let id = created["work_id"].as_str().unwrap();
        let parent = Selection::parse(Some(id)).unwrap();
        let fields = json!({"objective":"whole goal","constraints":["keep evidence"],"stage":"work","unresolved":["P"],"evidenceRefs":[],"next":"continue"});
        let saved = prepare::save_declared_for_work(
            &prefix,
            &ws,
            &serde_json::to_vec(&fields).unwrap(),
            now,
            "fixture",
            parent,
        )
        .unwrap();
        let child = apply(
            &prefix,
            &ws,
            &json!({"kind":"fork","expected_parent":saved["capsule_sha256"]}),
            now,
            parent,
        )
        .unwrap();
        let op = json!({"kind":"join","expected_parent":saved["capsule_sha256"],"children":[{"work_id":child["work_id"],"capsule_sha256":child["capsule_sha256"]}]});
        assert_eq!(
            apply_with_fault(&prefix, &ws, &op, now, parent, store::Fault::AfterCapsule)
                .unwrap_err(),
            "fault_after_capsule"
        );
        let identity = git_basis::identity(&ws).unwrap();
        for expected in [&saved, &child] {
            let work = Selection::parse(expected["work_id"].as_str()).unwrap();
            let actual = store::read_selected_snapshot_for_work(&prefix, &identity, work)
                .unwrap()
                .unwrap();
            assert_eq!(actual["digest"], expected["capsule_sha256"]);
        }
        let joined = apply(&prefix, &ws, &op, now, parent).unwrap();
        assert_ne!(joined["capsule_sha256"], saved["capsule_sha256"]);
        assert_eq!(
            apply(&prefix, &ws, &op, now, parent).unwrap()["already_joined"],
            true
        );
        fs::remove_dir_all(temp).unwrap();
    }
}
