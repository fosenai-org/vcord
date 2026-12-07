//! Native ordinary structured save chain, shared by installed dispatch and parity tests.
//!
//! Raw fields -> real Git basis -> exact selected parent -> workflow/closure ->
//! existing CAS publisher. The ordinary-only adapter remains a restricted subset;
//! the lifecycle adapter also supports explicit reopen and new work after close.
//! Prefix-marker recognition is not authentication of an Owner or Core authority.
use crate::{
    checkpoint_fields, checkpoint_format, checkpoint_save, checkpoint_store, checkpoint_workflow,
    git_basis, work_selection::Selection,
};
use serde_json::{json, Map, Value};
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

/// Ephemeral composition input, not persisted state or an alternate ledger.
#[derive(Clone, Debug, PartialEq)]
pub struct CompositionBinding {
    pub digest: Option<String>,
    pub generation: i64,
    pub new_work: bool,
    pub parent_spec: Option<Value>,
}

pub fn composition_binding(
    prefix: &Path,
    snapshot: Option<&Value>,
    explicit_phase: bool,
) -> Result<CompositionBinding, String> {
    let parent = snapshot.map(|s| &s["capsule"]);
    let parent_spec = match parent.and_then(|p| p["workflow"]["spec"].as_str()) {
        Some(id) => checkpoint_workflow::load_spec(prefix, id)?,
        None => None,
    };
    let retired = snapshot.is_some_and(|s| s["retired"] == true);
    let finished = parent.is_some_and(|p| p.get("closed").is_some())
        || parent.is_some_and(|p| {
            parent_spec.as_ref().is_some_and(|spec| {
                spec["phases"].as_array().is_some_and(|phases| {
                    phases.iter().any(|phase| {
                        phase["name"] == p["workflow"]["phase"] && phase["terminal"] == true
                    })
                })
            })
        });
    if finished && !explicit_phase && parent.is_some_and(|p| p.get("work_id").is_some()) {
        return Err("work_closed".into());
    }
    Ok(CompositionBinding {
        generation: snapshot_generation(snapshot)?,
        digest: snapshot
            .and_then(|s| s["digest"].as_str())
            .map(str::to_owned),
        new_work: retired || !explicit_phase && finished,
        parent_spec,
    })
}

/// Internal candidate for ordinary `memory save` only, not `--auto`/`--merge`.
pub fn save_ordinary(
    prefix: &Path,
    workspace: &Path,
    raw: &[u8],
    now: &str,
) -> Result<Value, String> {
    let _timing = crate::timing::span("prepare.save_ordinary");
    save(prefix, workspace, raw, now, false, None, "agent")
}

/// Internal declared-save lifecycle candidate; still not auto/merge or installed.
pub fn save_lifecycle(
    prefix: &Path,
    workspace: &Path,
    raw: &[u8],
    now: &str,
) -> Result<Value, String> {
    save(prefix, workspace, raw, now, true, None, "agent")
}

/// Installed declared save using the existing caller-origin diagnostic field.
/// `start --fresh` where the selection here belongs to an earlier identity at
/// the same place (the repository's root history was rewritten): record the
/// Owner's new work as a finished, empty continuation for the current identity,
/// so the next save starts a new line instead of refusing. The earlier
/// selection is kept, unread and unchanged; returns (published, its digest and
/// read path) or `None` when there is no such selection.
pub fn acknowledge_new_work(
    prefix: &Path,
    workspace: &Path,
    now: &str,
) -> Result<Option<(Value, String, std::path::PathBuf)>, String> {
    admission(prefix)?;
    let observed = git_basis::inspect(workspace, None)?;
    let identity = &observed["identity"];
    let Some((digest, path)) = checkpoint_store::mismatched_selection(prefix, identity)? else {
        return Ok(None);
    };
    let unknown = json!({"state":"unknown","reason":"not_provided"});
    let capsule = json!({
        "schema_version":"cord-plg-workspace-checkpoint/v3",
        "kind":"workspace_continuation", "workspace_identity":identity,
        "lineage":{"kind":"independent","parent_head":null,"parent_capsule_sha256":null},
        "fields":{"objective":unknown,"constraints":unknown,"stage":unknown,
            "unresolved":unknown,"evidenceRefs":unknown,"next":unknown},
        "summary":"New work here; the earlier work (another repository history at this place) is kept.",
        "basis_provider":if crate::dataset_basis::owns(identity) { crate::dataset_basis::NAME } else { "git" },
        "instruction_trust":"untrusted_navigation",
        "binding":"not_run", "call_id":"not_run", "receipt":"not_run", "native_effect":"not_run",
        "closed":{"head":identity["head"],"carry_over":false}
    });
    let mut raw = checkpoint_format::python_json(&capsule, false, false)?;
    raw.push(b'\n');
    checkpoint_format::parse_capsule(&raw)?;
    let result = crate::checkpoint_save::publish_acknowledged(prefix, &raw, "start_fresh", now)?;
    Ok(Some((result, digest, path)))
}

/// The explicit fresh path checks the same fence again under the publication lock.
pub(crate) fn fresh_after_registration(
    prefix: &Path,
    workspace: &Path,
    now: &str,
) -> Result<(), String> {
    admission(prefix)?;
    let identity = git_basis::identity(workspace)?;
    let (fence, summary) = if let Some((fence, _)) =
        checkpoint_store::repo_task::resolver::default_fence(prefix, &identity)?
    {
        (
            fence,
            "New local work; the registered task remains separately addressable.",
        )
    } else if let Some(fence) = checkpoint_store::default_relocation_fence(prefix, &identity)? {
        (
            fence,
            "New local work; the relocated task remains at its destination.",
        )
    } else {
        return Ok(());
    };
    let unknown = json!({"state":"unknown","reason":"not_provided"});
    let capsule = json!({
        "schema_version":"cord-plg-workspace-checkpoint/v3",
        "kind":"workspace_continuation", "workspace_identity":identity,
        "lineage":{"kind":"independent","parent_head":null,"parent_capsule_sha256":null},
        "fields":{"objective":unknown,"constraints":unknown,"stage":unknown,
            "unresolved":unknown,"evidenceRefs":unknown,"next":unknown},
        "summary":summary,
        "basis_provider":"git", "instruction_trust":"untrusted_navigation",
        "binding":"not_run", "call_id":"not_run", "receipt":"not_run", "native_effect":"not_run",
        "closed":{"head":identity["head"],"carry_over":false}
    });
    let raw = serde_json::to_vec(&capsule).map_err(|e| e.to_string())?;
    if git_basis::identity(workspace)? != identity {
        return Err("workspace_changed_during_preparation".into());
    }
    checkpoint_save::publish_registered_fresh(prefix, &raw, &fence, now)?;
    Ok(())
}

/// Explicit creation registers a random task by publishing its first capsule.
/// No default pointer or other task is closed, inherited, or replaced.
pub fn new_task(prefix: &Path, workspace: &Path, now: &str) -> Result<Value, String> {
    admission(prefix)?;
    let observed = git_basis::inspect(workspace, None)?;
    let identity = &observed["identity"];
    let unknown = json!({"state":"unknown","reason":"not_provided"});
    let capsule = json!({
        "schema_version":"cord-plg-workspace-checkpoint/v3",
        "kind":"workspace_continuation", "workspace_identity":identity,
        "work_id":crate::work_selection::new_id()?,
        "lineage":{"kind":"independent","parent_head":null,"parent_capsule_sha256":null},
        "fields":{"objective":unknown,"constraints":unknown,"stage":unknown,
            "unresolved":unknown,"evidenceRefs":unknown,"next":unknown},
        "summary":"New task; its objective and constraints have not been supplied.",
        "basis_provider":if crate::dataset_basis::owns(identity) { crate::dataset_basis::NAME } else { "git" },
        "instruction_trust":"untrusted_navigation",
        "binding":"not_run", "call_id":"not_run", "receipt":"not_run", "native_effect":"not_run"
    });
    let mut raw = checkpoint_format::python_json(&capsule, false, false)?;
    raw.push(b'\n');
    checkpoint_format::parse_capsule(&raw)?;
    if git_basis::inspect(workspace, None)?["identity"] != *identity {
        return Err("workspace_changed_during_preparation".into());
    }
    if crate::dataset_basis::owns(identity) {
        checkpoint_save::publish_created_task(prefix, &raw, "new_task", now)
    } else {
        checkpoint_save::publish_repository_task(prefix, &raw, "new_task", now)
    }
}

fn inherited_touched(observed: &Value, parent: Option<&Value>) -> Value {
    let touched = observed["touched_files"].clone();
    if touched.as_array().is_some_and(Vec::is_empty) {
        if let Some(inherited) = parent.and_then(|p| p.get("touched_files")) {
            return inherited.clone();
        }
    }
    touched
}

/// The basis a stage or evidence list inherited by this save was concluded
/// on, when it is not this save's own basis: a save that only changes the
/// next step must not make the parent's conclusions current again. The
/// parent's recorded basis for the field is carried; otherwise the parent's
/// own identity is the basis. Nothing is recorded when the bases agree.
fn inherited_field_basis(capsule: &Value, parent: Option<&Value>) -> Option<Value> {
    let parent = parent?;
    let own = &capsule["workspace_identity"];
    let mut out = Map::new();
    for name in ["stage", "evidenceRefs"] {
        let carried = capsule["provenance"][name] == "inherited"
            || (name == "evidenceRefs" && appended_to(&parent["fields"], &capsule["fields"]));
        if !carried {
            continue;
        }
        let mut basis = match parent["field_basis"].get(name) {
            Some(recorded) => recorded.clone(),
            None => json!({"head":parent["workspace_identity"]["head"],
                "dirty_fingerprint":parent["workspace_identity"]["dirty_fingerprint"]}),
        };
        let mut resource_moved = false;
        if capsule.get("task_address").is_some() {
            if let (Ok(saved_scope), Ok(own_scope)) = (
                checkpoint_format::scope_digest(&parent["workspace_identity"]),
                checkpoint_format::scope_digest(own),
            ) {
                if basis.get("resource_scope").is_none() {
                    basis["resource_scope"] = json!(saved_scope);
                }
                resource_moved = basis["resource_scope"] != own_scope;
            }
        }
        if basis["head"] != own["head"]
            || basis["dirty_fingerprint"] != own["dirty_fingerprint"]
            || resource_moved
        {
            out.insert(name.into(), basis);
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

/// Closing an obligation appends its evidence to the parent's list and marks
/// the list declared, but the entries before the appended ones were not
/// re-checked: the whole list conservatively keeps the parent's basis (the
/// new entries may read as unverified; the old ones must not read as fresh).
fn appended_to(parent_fields: &Value, fields: &Value) -> bool {
    let known = |f: &Value| {
        (f["evidenceRefs"]["state"] == "known")
            .then(|| f["evidenceRefs"]["value"].as_array().cloned())
            .flatten()
    };
    match (known(parent_fields), known(fields)) {
        (Some(before), Some(now)) => {
            !before.is_empty() && now.len() > before.len() && now[..before.len()] == before[..]
        }
        _ => false,
    }
}

/// Prepare a read-only no-field-change phase request. The selected
/// capsule is that request's parent (not its grandparent), and touched files
/// use the same current observation/inheritance as prepare_for_work below.
#[allow(clippy::too_many_arguments)]
pub(crate) fn projection_request(
    prefix: &Path,
    workspace: &Path,
    spec: &Value,
    cap: &Value,
    digest: &str,
    requested: Option<&str>,
    work: Selection<'_>,
) -> Result<Value, String> {
    let observed = git_basis::inspect(workspace, cap["workspace_identity"]["head"].as_str())?;
    if let Some(reason) =
        git_basis::basis_lost(workspace, &cap["workspace_identity"], &observed["identity"])?
    {
        return Err(format!("inheritance_basis_lost:{reason}"));
    }
    let mut request = json!({
        "parent_workflow":cap["workflow"],"fields":cap["fields"],
        "parent_fields":cap["fields"],"touched":inherited_touched(&observed, Some(cap)),
        "requested":requested,"carry_over":cap["workflow"]["carry_over"] == true,
        "head":observed["identity"]["head"],"parent_sha":digest
    });
    let required = checkpoint_workflow::required_verifications(spec);
    if !required.is_empty() {
        request["verification_conditions"] =
            crate::work_context::required_conditions(prefix, spec, &cap["fields"], work)?;
        request["verification_results"] = crate::verify_record::required_results_at(
            prefix,
            workspace,
            &required,
            work,
            &request["verification_conditions"],
        );
    }
    let full = crate::verify_record::full_unverified(prefix, workspace);
    if !full.is_empty() {
        request["full_unverified"] = json!(full);
    }
    if git_basis::identity(workspace)? != observed["identity"] {
        return Err("workspace_changed_during_preparation".into());
    }
    Ok(request)
}

pub(crate) fn completion_projection(
    prefix: &Path,
    workspace: &Path,
    spec: &Value,
    cap: &Value,
    digest: &str,
    work: Selection<'_>,
) -> Result<Value, String> {
    let request = projection_request(prefix, workspace, spec, cap, digest, None, work)?;
    let mut result = checkpoint_workflow::current_completion(spec, &request)?;
    let pending = crate::task_fork_join::completion_blockers(prefix, cap)?;
    if !pending.is_empty() {
        result["eligible"] = json!(false);
        result["status"] = json!("blocked");
        result["refused"] = json!("child_tasks_not_returned");
        result["blocking"]
            .as_array_mut()
            .ok_or("workflow_report_invalid")?
            .extend(pending.into_iter().map(Value::String));
    }
    Ok(result)
}

pub fn save_declared(
    prefix: &Path,
    workspace: &Path,
    raw: &[u8],
    now: &str,
    origin: &str,
) -> Result<Value, String> {
    let _timing = crate::timing::span("prepare.save_declared");
    save_declared_for_work(prefix, workspace, raw, now, origin, Selection::Default)
}

pub fn save_declared_for_work(
    prefix: &Path,
    workspace: &Path,
    raw: &[u8],
    now: &str,
    origin: &str,
    work: Selection<'_>,
) -> Result<Value, String> {
    admission(prefix)?;
    let coverage = crate::session::capture_declared_for_work(prefix, workspace, work)?;
    let mut result = prepare_for_work(prefix, workspace, raw, true, None, None, work)?
        .publish(prefix, now, origin)?;
    crate::session::acknowledge_declared(prefix, coverage, &mut result);
    Ok(result)
}

/// Bind inherited fields to the exact selected bytes used to compose them.
/// Also binds the inheritance decision and its mutable installed-spec basis.
pub fn save_bound(
    prefix: &Path,
    workspace: &Path,
    raw: &[u8],
    now: &str,
    binding: &CompositionBinding,
    first: Option<&Value>,
    origin: &str,
) -> Result<Value, String> {
    save_bound_for_work(
        prefix,
        workspace,
        raw,
        now,
        binding,
        first,
        origin,
        Selection::Default,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn save_bound_for_work(
    prefix: &Path,
    workspace: &Path,
    raw: &[u8],
    now: &str,
    binding: &CompositionBinding,
    first: Option<&Value>,
    origin: &str,
    work: Selection<'_>,
) -> Result<Value, String> {
    prepare_for_work(prefix, workspace, raw, true, Some(binding), first, work)?
        .publish(prefix, now, origin)
}

fn save(
    prefix: &Path,
    workspace: &Path,
    raw: &[u8],
    now: &str,
    lifecycle: bool,
    inherited_snapshot: Option<&CompositionBinding>,
    origin: &str,
) -> Result<Value, String> {
    prepare(prefix, workspace, raw, lifecycle, inherited_snapshot, None)?
        .publish(prefix, now, origin)
}

/// A validated candidate is not a visible checkpoint. Keep the existing
/// publisher as the only selection writer, including on recovery.
pub(crate) struct PreparedSave {
    pub raw: Vec<u8>,
    pub expected: Option<String>,
    pub expected_generation: i64,
    new_work: bool,
    structure_changed: bool,
    workflow_report: Option<Value>,
    close_refused: bool,
    // Per-candidate injection exists only in unit-test builds.
    #[cfg(test)]
    publication_fault: checkpoint_store::Fault,
}

impl PreparedSave {
    pub(crate) fn publish(self, prefix: &Path, now: &str, origin: &str) -> Result<Value, String> {
        // Combined plan G (#379 F1): the basis this candidate was composed on
        // must still be the workspace's basis when it is published. A branch
        // switch or reset after the last observation refuses the save and
        // leaves the selection where it was. This narrows the window to the
        // publisher itself; it is not a transaction with Git.
        let cap = checkpoint_format::parse_capsule(&self.raw)?;
        let composed = &cap["workspace_identity"];
        if let Some(top) = composed["workspace"].as_str() {
            let now_identity = git_basis::inspect(Path::new(top), None)?["identity"].clone();
            if &now_identity != composed {
                return Err("workspace_changed_during_preparation".into());
            }
        }
        #[cfg(test)]
        let fault = self.publication_fault;
        #[cfg(not(test))]
        let fault = checkpoint_store::Fault::None;
        let published = checkpoint_save::publish_lifecycle_prepared(
            prefix,
            &self.raw,
            self.expected.as_deref(),
            fault,
            origin,
            now,
            self.new_work,
            self.workflow_report
                .as_ref()
                .and_then(|r| r["refused"].as_str()),
        );
        let mut result = match published {
            Ok(result) => result,
            // The publisher's own rollback failed: whether the save took effect
            // is read from the pointer, not guessed; the caller then neither
            // retries an applied save nor overwrites a later one.
            Err(error) if error.starts_with("selection_pointer_rollback_failed") => {
                let mut result = checkpoint_store::reconcile_publication(
                    prefix,
                    &self.raw,
                    self.expected.as_deref(),
                )
                .map_err(|outcome| format!("{outcome} (after: {error})"))?;
                // The confirmed publication gets the same ledger record as a
                // normal one (codex #342 F4); a failure to record never undoes it.
                let _ =
                    checkpoint_save::finish_reconciled(prefix, &self.raw, &mut result, origin, now);
                result
            }
            Err(error) => return Err(error),
        };
        if self.structure_changed {
            let zh = std::env::var("CORD_PLG_LANG").as_deref() == Ok("zh");
            if let Some(notice) =
                crate::task_structure::saved_proposal_notice(&cap["structure"], zh)
            {
                result["proposal_notice"] = json!(notice);
            }
        }
        if let Some(mut report) = self.workflow_report {
            // Publication already succeeded. Observe this exact capsule through
            // the same read-only completion query as start/task report; a failed
            // observation cannot turn a saved continuation into a failed save.
            let completion = saved_completion_projection(prefix, &self.raw, &result);
            if completion["eligible"] != true {
                if let Some(target) = completion["completion_phase"].as_str() {
                    if let Some(next) = report["can_advance_to"].as_array_mut() {
                        next.retain(|phase| phase.as_str() != Some(target));
                    }
                } else {
                    // Without an observed target, no advancement hint is safe.
                    report["can_advance_to"] = json!([]);
                }
            }
            report["current_completion"] = completion;
            result["workflow"] = report;
        }
        if self.close_refused {
            result["close_refused"] = json!(true);
        }
        Ok(result)
    }
}

fn saved_completion_projection(prefix: &Path, raw: &[u8], published: &Value) -> Value {
    let observe = || -> Result<Value, String> {
        let cap = checkpoint_format::parse_capsule(raw)?;
        let workspace = cap["workspace_identity"]["workspace"]
            .as_str()
            .ok_or("workspace_identity_invalid")?;
        let digest = published["capsule_sha256"]
            .as_str()
            .ok_or("capsule_digest_invalid")?;
        let work = Selection::parse(cap["work_id"].as_str())?;
        let id = cap["workflow"]["spec"]
            .as_str()
            .ok_or("workflow_parent_invalid")?;
        let spec =
            checkpoint_workflow::load_spec(prefix, id)?.ok_or("workflow_spec_unavailable")?;
        completion_projection(prefix, Path::new(workspace), &spec, &cap, digest, work)
    };
    observe().unwrap_or_else(|reason| checkpoint_workflow::completion_unavailable(&reason))
}

fn prepare(
    prefix: &Path,
    workspace: &Path,
    raw: &[u8],
    lifecycle: bool,
    inherited_snapshot: Option<&CompositionBinding>,
    first: Option<&Value>,
) -> Result<PreparedSave, String> {
    prepare_for_work(
        prefix,
        workspace,
        raw,
        lifecycle,
        inherited_snapshot,
        first,
        Selection::Default,
    )
}

pub(crate) fn prepare_for_work(
    prefix: &Path,
    workspace: &Path,
    raw: &[u8],
    lifecycle: bool,
    inherited_snapshot: Option<&CompositionBinding>,
    first: Option<&Value>,
    work: Selection<'_>,
) -> Result<PreparedSave, String> {
    admission(prefix)?;
    // Agent input is capped where it enters (stdin, merge partial); here the
    // request may be composed by Cord from the inherited state.
    let request = checkpoint_fields::parse_request_bounded(raw, checkpoint_fields::COMPOSED_LIMIT)?;
    if !lifecycle
        && (!request["phase"].is_null()
            || !request["workflow_spec"].is_null()
            || request["close_request"] == true
            || request["carry_over"] == true)
    {
        return Err("candidate_workflow_save_unsupported".into());
    }
    // A caller that already observed the workspace (and composed from that
    // observation) hands it in: observing again here would only repeat the
    // same Git queries. The reobservation below still guards the whole window
    // from that first observation to publication.
    let first = match first {
        Some(observed) => observed.clone(),
        None => git_basis::inspect(workspace, None)?,
    };
    // Work selected in a retired format is replaced by new work (independent,
    // over its digest); it is never continued or rewritten.
    let snapshot = checkpoint_store::read_selected_snapshot_allow_retired_for_work(
        prefix,
        &first["identity"],
        work,
    )?;
    if let Ok(expected) = std::env::var("CORD_PLG_EXPECT_TASK_GENERATION") {
        if !expected.is_empty() {
            let current = snapshot.as_ref().ok_or("task_context_generation_changed")?;
            let matches = if current["capsule"].get("task_address").is_some() {
                checkpoint_store::generation::check_health(prefix, current)?;
                current["capsule"]["task_address"]["generation"].as_str() == Some(expected.as_str())
            } else {
                work.id().is_none()
                    && crate::work_selection::default_generation(prefix, current)? == expected
            };
            if !matches {
                return Err("task_context_generation_changed".into());
            }
            if crate::checkpoint_store::parent_finished(prefix, &current["capsule"])? {
                return Err("task_context_task_closed".into());
            }
        }
    }
    let retired = snapshot.as_ref().is_some_and(|s| s["retired"] == true);
    let selected = snapshot.as_ref().map(|s| &s["capsule"]);
    let expected = snapshot.as_ref().and_then(|s| s["digest"].as_str());
    let expected_generation = snapshot_generation(snapshot.as_ref())?;
    if inherited_snapshot.is_some_and(|bound| bound.digest.as_deref() != expected) {
        return Err("composition_selection_conflict".into());
    }
    if let Some(bound) = inherited_snapshot {
        let current = composition_binding(prefix, snapshot.as_ref(), !request["phase"].is_null())?;
        if &current != bound {
            return Err("composition_lifecycle_conflict".into());
        }
    }
    if !lifecycle
        && selected.is_some_and(|p| p.get("workflow").is_some() || p.get("closed").is_some())
    {
        return Err("candidate_workflow_save_unsupported".into());
    }
    // The selected object is the CAS token even when it is finished and nothing
    // is inherited. Dropping the expected digest would lose concurrent writes.
    let new_work = retired
        || lifecycle
            && (request["phase"].is_null() || !request["workflow_spec"].is_null())
            && match selected {
                Some(parent) => checkpoint_store::parent_finished(prefix, parent)?,
                None => false,
            };
    if work.id().is_some() && new_work {
        return Err("work_closed".into());
    }
    if inherited_snapshot.is_some_and(|bound| bound.new_work != new_work) {
        return Err("composition_lifecycle_conflict".into());
    }
    let parent = if new_work { None } else { selected };
    let parent_head = parent.and_then(|p| p["workspace_identity"]["head"].as_str());
    let observed = git_basis::inspect(workspace, parent_head)?;
    if observed["identity"] != first["identity"] {
        return Err("workspace_changed_during_preparation".into());
    }
    if inherited_snapshot.is_some() {
        if let Some(parent) = parent {
            // Combined plan G: continuation, not managed execution.
            if let Some(reason) =
                checkpoint_store::continuation_lost(prefix, parent, &observed["identity"])?
            {
                return Err(format!("inheritance_basis_lost:{reason}"));
            }
        }
    }
    let lineage = match (parent_head, if new_work { None } else { expected }) {
        (Some(head), Some(hash)) => {
            json!({"kind":"resume","parent_head":head,"parent_capsule_sha256":hash})
        }
        (None, None) => {
            json!({"kind":"independent","parent_head":null,"parent_capsule_sha256":null})
        }
        _ => return Err("capsule_lineage_invalid".into()),
    };
    let mut capsule = json!({
        "schema_version":"cord-plg-workspace-checkpoint/v3",
        "kind":"workspace_continuation", "workspace_identity":observed["identity"],
        "lineage":lineage, "fields":request["fields"], "summary":request["summary"],
        "basis_provider":if crate::dataset_basis::owns(&observed["identity"]) { crate::dataset_basis::NAME } else { "git" },
        "instruction_trust":"untrusted_navigation",
        "binding":"not_run", "call_id":"not_run", "receipt":"not_run", "native_effect":"not_run"
    });
    if let Some(id) = work.id() {
        capsule["work_id"] = json!(id);
    }
    if let Some(address) = parent.and_then(|p| p.get("task_address")) {
        capsule["task_address"] = address.clone();
    }
    let touched = inherited_touched(&observed, parent);
    if touched.as_array().is_some_and(|v| !v.is_empty()) {
        capsule["touched_files"] = touched.clone();
    }
    if !request["provenance"].is_null() {
        capsule["provenance"] = request["provenance"].clone();
    }
    if let Some(basis) = inherited_field_basis(&capsule, parent) {
        capsule["field_basis"] = basis;
    }
    if let Some(reference) = request.get("project_ref") {
        checkpoint_store::project::validate_adoption(prefix, reference)?;
        capsule["project_ref"] = reference.clone();
    } else if let Some(reference) = parent.and_then(|p| p.get("project_ref")) {
        capsule["project_ref"] = reference.clone();
    }
    // The task structure is inherited unchanged unless this save carries a
    // change set; a change set applies to the parent's structure only if it
    // was read at the parent's revision (task_structure::apply).
    let parent_structure = parent.and_then(|p| p.get("structure"));
    let mut structure = if request["structure_delta"].is_null() {
        parent_structure.cloned()
    } else {
        let workspace_path = workspace.to_str().ok_or("workspace_path_invalid")?;
        // A source outside the active candidates (its session ended and was
        // folded) is read cold only when a change must place it (W5 §33.5).
        let locator = crate::session::SourceLocator::new(prefix, workspace_path, work.id());
        let prompts = locator.prompts()?;
        Some(crate::task_structure::apply_at(
            parent_structure,
            &request["structure_delta"],
            &crate::task_structure::UserWords::recorded(&prompts, &locator),
            &crate::resource_basis::Observer::new(workspace),
            // The parent this preparation selected; a new work has none.
            if new_work { None } else { expected },
        )?)
    };
    // Legacy recovery needs the registration transition, not just a capsule
    // holding the same relation/revision. Keep this walk bounded; an unreadable
    // or out-of-window predecessor leaves the basis unknown. Do not cross a
    // fork/join/adoption into another task's history.
    if let Some(structure) = structure.as_mut() {
        let needs = structure["relations"].as_array().is_some_and(|rs| {
            rs.iter().any(|r| {
                r["accepted"] != "revoked" && !r.get("basis").is_some_and(Value::is_object)
            })
        });
        if needs {
            let mut chain = Vec::new();
            let mut cursor = parent.cloned();
            for _ in 0..64 {
                let Some(c) = cursor else { break };
                let next = if c["lineage"]["kind"] == "resume" {
                    c["lineage"]["parent_capsule_sha256"]
                        .as_str()
                        .and_then(|sha| checkpoint_store::read_verified_digest(prefix, sha).ok())
                } else {
                    None
                };
                chain.push(c);
                cursor = next;
            }
            crate::task_structure::recover_bases(structure, &chain);
        }
    }
    if let Some(structure) = structure {
        capsule["structure"] = structure;
    }
    // Step 4d: the task's latest recorded checks with the code they ran on;
    // absent when there are none, so a capsule without checks is unchanged.
    if let Some(experience) = (!new_work)
        .then_some(workspace)
        .and_then(|ws| ws.to_str())
        .and_then(|ws| crate::session::native_executions_for_work(prefix, ws, work).ok())
        .and_then(|executions| crate::task_structure::experience_from(&executions))
    {
        capsule["experience"] = experience;
    }
    let mut workflow_report = None;
    let mut close = request["close_request"] == true;
    let parent_wf = parent.and_then(|p| p.get("workflow"));
    if !request["phase"].is_null() || parent_wf.is_some() {
        if let Some(wf) = parent_wf {
            if !request["workflow_spec"].is_null() && request["workflow_spec"] != wf["spec"] {
                return Err("workflow_spec_mismatch".into());
            }
        }
        let spec_id = match parent_wf
            .and_then(|p| p["spec"].as_str())
            .or(request["workflow_spec"].as_str())
        {
            Some(id) => Some(id.to_owned()),
            None => checkpoint_workflow::spec_id(workspace)?,
        };
        let spec = match spec_id.as_deref() {
            Some(id) => checkpoint_workflow::load_spec(prefix, id)?,
            None => None,
        };
        if parent_wf.is_some() && inherited_snapshot.is_some_and(|bound| bound.parent_spec != spec)
        {
            return Err("composition_lifecycle_conflict".into());
        }
        if let Some(spec) = spec {
            let mut adjudication_request = json!({
                "parent_workflow":parent_wf,
                "fields":request["fields"],
                "parent_fields":parent.and_then(|p| p.get("fields")),
                "touched":touched,
                "requested":request["phase"],
                "carry_over":request["carry_over"],
                "head":observed["identity"]["head"],
                "parent_sha":if new_work { None } else { expected },
            });
            let required = checkpoint_workflow::required_verifications(&spec);
            if !required.is_empty() {
                adjudication_request["verification_conditions"] =
                    crate::work_context::required_conditions(
                        prefix,
                        &spec,
                        &request["fields"],
                        work,
                    )?;
                adjudication_request["verification_results"] =
                    crate::verify_record::required_results_at(
                        prefix,
                        workspace,
                        &required,
                        work,
                        &adjudication_request["verification_conditions"],
                    );
            }
            // Verify tiers: finishing needs a pass of each declared full
            // command on the current code. Only asked when a phase is.
            if !request["phase"].is_null() {
                let missing = crate::verify_record::full_unverified(prefix, workspace);
                if !missing.is_empty() {
                    adjudication_request["full_unverified"] = json!(missing);
                }
            }
            let mut adjudication = checkpoint_workflow::adjudicate(&spec, &adjudication_request)?;
            if adjudication["report"]["terminal"] == true {
                let pending = crate::task_fork_join::completion_blockers(prefix, &capsule)?;
                if !pending.is_empty() {
                    adjudication["workflow"] = parent_wf.cloned().unwrap_or(Value::Null);
                    adjudication["report"]["phase"] = parent_wf
                        .map(|wf| wf["phase"].clone())
                        .unwrap_or(Value::Null);
                    adjudication["report"]["terminal"] = json!(false);
                    adjudication["report"]["refused"] = json!("child_tasks_not_returned");
                    adjudication["report"]["blocking"] = json!(pending);
                }
            }
            if !adjudication["workflow"].is_null() {
                capsule["workflow"] = adjudication["workflow"].clone();
            }
            let report = &adjudication["report"];
            if report["terminal"] == true
                && report["refused"].is_null()
                && report["requested"] == report["phase"]
                && parent_wf.map(|p| &p["phase"]) != Some(&report["phase"])
            {
                close = true;
            }
            if !report.is_null() {
                workflow_report = Some(report.clone());
            }
        } else {
            workflow_report = Some(json!({"spec":spec_id,
                "phase":parent_wf.map(|p| &p["phase"]), "requested":request["phase"],
                "refused":"workflow_spec_invalid", "blocking":[]}));
            if let Some(wf) = parent_wf {
                capsule["workflow"] = wf.clone();
            }
        }
    }
    // Explicit completion cannot bypass a selected workflow by omitting phase.
    // Keep the attempted save and feedback; only refuse closing. Carry-over is
    // an explicit handoff (also used by Owner start --fresh), not goal success.
    if close && request["carry_over"] != true {
        if let Some(report) = workflow_report
            .as_mut()
            .filter(|r| r["terminal"] != true || !r["refused"].is_null())
        {
            close = false;
            if report["refused"].is_null() {
                report["refused"] = json!("workflow_close_requires_terminal");
            }
            report["blocking"]
                .as_array_mut()
                .ok_or("workflow_report_invalid")?
                .push(json!("close_requires_terminal_phase"));
        }
    }
    if close
        && !request["phase"].is_null()
        && workflow_report
            .as_ref()
            .is_some_and(|r| !r["phase"].is_null() && r["terminal"] != true)
    {
        close = false;
    }
    if close {
        let unresolved = &request["fields"]["unresolved"];
        let open = unresolved["state"] == "known"
            && unresolved["value"]
                .as_array()
                .is_some_and(|a| !a.is_empty());
        if open && request["carry_over"] != true {
            return Err("close_needs_carry_over".into());
        }
        capsule["closed"] = json!({"head":observed["identity"]["head"],
            "carry_over":request["carry_over"] == true});
    } else if let Some(closed) = parent.and_then(|p| p.get("closed")) {
        // Preserve prior completion on an unrelated refused request, but not
        // when the native adjudicator has invalidated terminal conditions and
        // actually returned this task to its existing repair phase.
        let reopened = !request["phase"].is_null()
            && workflow_report.as_ref().is_some_and(|r| {
                r["refused"].is_null() && r["phase"] == request["phase"] && r["terminal"] == false
            });
        let invalidated = workflow_report.as_ref().is_some_and(|r| {
            r["from"].is_string()
                && r["from"] != r["phase"]
                && r["terminal"] == false
                && r["refused"] == "phase_blocked"
        });
        if !reopened && !invalidated {
            capsule["closed"] = closed.clone();
        }
    }
    let close_refused = request["close_request"] == true && !close;
    // Do not silently change float spellings/content hashes. The current
    // canonical encoder explicitly refuses floats until parity is implemented.
    let mut bytes = checkpoint_format::python_json(&capsule, false, false)?;
    bytes.push(b'\n');
    checkpoint_format::parse_capsule(&bytes)?;
    admission(prefix)?;
    if let Some(bound) = inherited_snapshot {
        let current = composition_binding(prefix, snapshot.as_ref(), !request["phase"].is_null())?;
        if &current != bound {
            return Err("composition_lifecycle_conflict".into());
        }
    }
    Ok(PreparedSave {
        raw: bytes,
        expected: expected.map(str::to_owned),
        expected_generation,
        new_work,
        structure_changed: !request["structure_delta"].is_null(),
        workflow_report,
        close_refused,
        #[cfg(test)]
        publication_fault: checkpoint_store::Fault::None,
    })
}

fn snapshot_generation(snapshot: Option<&Value>) -> Result<i64, String> {
    match snapshot.and_then(|s| s.get("generation")) {
        None => Ok(0), // legacy file format or genuinely empty selection
        Some(value) => value
            .as_i64()
            .filter(|g| *g > 0)
            .ok_or_else(|| "selection_generation_invalid".into()),
    }
}

/// Recognize the installed-prefix marker and require absence of protected work.
/// This does not validate a Core receipt; any active protected pointer refuses.
pub(crate) fn admission(prefix: &Path) -> Result<(), String> {
    owned_prefix(prefix)?;
    protected_admission(prefix)
}

/// Read-only installer ownership check, also used before failure telemetry.
pub(crate) fn owned_prefix(prefix: &Path) -> Result<(), String> {
    if !prefix.is_absolute() || fs::canonicalize(prefix).ok().as_deref() != Some(prefix) {
        return Err("prefix_not_canonical".into());
    }
    let meta = fs::symlink_metadata(prefix).map_err(|_| "prefix_unavailable")?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err("prefix_not_directory".into());
    }
    let path = prefix.join("owner");
    let before = fs::symlink_metadata(&path).map_err(|_| "prefix_not_owned")?;
    if !before.is_file() || before.file_type().is_symlink() || before.len() > 65536 {
        return Err("prefix_not_owned".into());
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
        .map_err(|_| "prefix_not_owned")?;
    let actual = file.metadata().map_err(|_| "prefix_not_owned")?;
    if !actual.is_file() || actual.dev() != before.dev() || actual.ino() != before.ino() {
        return Err("prefix_not_owned".into());
    }
    let mut bytes = Vec::new();
    file.take(65537)
        .read_to_end(&mut bytes)
        .map_err(|_| "prefix_not_owned")?;
    if bytes.len() > 65536 {
        return Err("prefix_not_owned".into());
    }
    let marker = std::str::from_utf8(&bytes).map_err(|_| "prefix_not_owned")?;
    if !marker.lines().any(|s| s == "kind=cord-plg-prefix")
        || !marker.lines().any(|s| s == "installer=cord-plg-plg-0")
    {
        return Err("prefix_not_owned".into());
    }
    Ok(())
}

fn protected_admission(prefix: &Path) -> Result<(), String> {
    let handoffs = prefix.join("handoffs");
    match fs::symlink_metadata(&handoffs) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Ok(m)
            if m.is_dir()
                && !m.file_type().is_symlink()
                && m.permissions().mode() & 0o7777 == 0o700 => {}
        _ => return Err("protected_handoff_unverifiable".into()),
    }
    match fs::symlink_metadata(handoffs.join("active.json")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => Err("candidate_protected_handoff_unsupported".into()),
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;
    use std::{
        env,
        time::{Duration, Instant},
    };

    /// Uninstalled worker: freeze a real prepared candidate before releasing
    /// two independent processes into the mandatory store path.
    #[test]
    fn selection_worker() {
        let Some(prefix) = env::var_os("CORD_PLG_SELECTION_TEST_PREFIX") else {
            return;
        };
        let workspace = env::var_os("CORD_PLG_SELECTION_TEST_WORKSPACE").unwrap();
        let fields = env::var_os("CORD_PLG_SELECTION_TEST_FIELDS").unwrap();
        let raw = fs::read(fields).unwrap();
        let prepared = prepare(
            Path::new(&prefix),
            Path::new(&workspace),
            &raw,
            true,
            None,
            None,
        )
        .unwrap();
        if let Some(ready) = env::var_os("CORD_PLG_SELECTION_TEST_READY") {
            let gate = env::var_os("CORD_PLG_SELECTION_TEST_GATE").unwrap();
            fs::write(
                ready,
                serde_json::to_vec(&json!({"digest":prepared.expected,
                "generation":prepared.expected_generation,
                "target":checkpoint_format::digest(&prepared.raw)}))
                .unwrap(),
            )
            .unwrap();
            let start = Instant::now();
            while !Path::new(&gate).exists() {
                assert!(
                    start.elapsed() < Duration::from_secs(40),
                    "selection worker gate timeout"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let result = prepared.publish(Path::new(&prefix), "2026-09-23T00:00:00Z", "selection_test");
        let value = match result {
            Ok(result) => json!({"ok":true,"result":result}),
            Err(error) => json!({"ok":false,"error":error}),
        };
        println!("SELECTION_RESULT={value}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkpoint_store::{tests::test_prefix, Fault};
    use std::process::Command;

    #[test]
    fn proposal_budget_refusal_publishes_neither_add_nor_lift() {
        let root = test_prefix("proposal-budget-publication");
        let prefix = root.join("prefix");
        let workspace = root.join("workspace");
        fs::create_dir(&prefix).unwrap();
        fs::create_dir(&workspace).unwrap();
        fs::write(
            prefix.join("owner"),
            "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\n",
        )
        .unwrap();
        for args in [
            vec!["init", "-q"],
            vec![
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-qm",
                "fixture",
            ],
        ] {
            assert!(Command::new("git")
                .arg("-C")
                .arg(&workspace)
                .args(args)
                .status()
                .unwrap()
                .success());
        }
        let workspace = fs::canonicalize(workspace).unwrap();
        let prefix = fs::canonicalize(prefix).unwrap();
        let raw = |delta: Value| {
            serde_json::to_vec(&json!({"objective":"budget publication",
            "constraints":[],"stage":"test","unresolved":[],"evidenceRefs":[],"next":"continue",
            "structure_delta":delta}))
            .unwrap()
        };
        let now = "2026-01-01T00:00:00Z";
        save_declared(&prefix, &workspace, &raw(Value::Null), now, "agent").unwrap();
        crate::session::open(
            &prefix,
            "budget-session",
            workspace.to_str().unwrap(),
            "test",
            None,
            now,
        )
        .unwrap();
        let quote = "Do not modify anything under tests/.";
        let prompt = format!("> context\n{quote}");
        for (text, ts) in [
            (&prompt, "2026-01-01T00:00:01Z"),
            (&"lift r1.1".to_string(), "2026-01-01T00:00:02Z"),
        ] {
            crate::session::record(
                &prefix,
                "budget-session",
                &json!({"kind":"prompt","text":text,
                "sha256":checkpoint_format::digest(text.as_bytes())}),
                ts,
            )
            .unwrap();
        }
        let add = json!({"kind":"boundary","text":quote,"quote":quote,"paths":["tests/"]});
        let original = save_declared(
            &prefix,
            &workspace,
            &raw(json!({"read_revision":0,"changes":[add.clone()]})),
            now,
            "agent",
        )
        .unwrap();
        let digest = original["capsule_sha256"].as_str().unwrap();
        let selected = checkpoint_store::read_verified_digest(&prefix, digest).unwrap();
        assert_eq!(
            selected["structure"]["relations"][0]["accepted"],
            "proposed"
        );
        fn published_files(
            root: &Path,
            at: &Path,
            out: &mut std::collections::BTreeMap<std::path::PathBuf, Vec<u8>>,
        ) {
            for entry in fs::read_dir(at).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    published_files(root, &path, out);
                } else if matches!(
                    path.file_name().and_then(|s| s.to_str()),
                    Some("capsule.json" | "active.json")
                ) {
                    out.insert(
                        path.strip_prefix(root).unwrap().to_owned(),
                        fs::read(path).unwrap(),
                    );
                }
            }
        }
        let store = prefix.join("workspace-checkpoints");
        let mut before = std::collections::BTreeMap::new();
        published_files(&store, &store, &mut before);
        let lift = json!({"op":"revoke","target":"r1.1","quote":"lift r1.1"});
        for changes in [
            json!([add.clone()]),
            json!([lift.clone(), add.clone()]),
            json!([add.clone(), lift.clone()]),
        ] {
            let answer = crate::session::with_test_source_budget(0, || {
                save_declared(
                    &prefix,
                    &workspace,
                    &raw(json!({"read_revision":1,"changes":changes})),
                    now,
                    "agent",
                )
            });
            assert!(answer
                .unwrap_err()
                .starts_with("structure_history_unavailable:"));
            let mut after = std::collections::BTreeMap::new();
            published_files(&store, &store, &mut after);
            assert_eq!(
                after, before,
                "refusal must not publish any capsule or advance any selection"
            );
            assert_eq!(
                checkpoint_store::read_verified_digest(&prefix, digest).unwrap(),
                selected
            );
        }
        // The test-only allowance is restored; the same independent user lift
        // succeeds through the very same save/publish coordinator.
        let lifted = save_declared(
            &prefix,
            &workspace,
            &raw(json!({"read_revision":1,"changes":[lift]})),
            now,
            "agent",
        )
        .unwrap();
        let cap = checkpoint_store::read_verified_digest(
            &prefix,
            lifted["capsule_sha256"].as_str().unwrap(),
        )
        .unwrap();
        assert_eq!(cap["structure"]["relations"][0]["accepted"], "revoked");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_lift_of_an_unknown_source_that_fails_leaves_no_place_behind() {
        // SR-6b-4 (review of #429): the exception keeps the place it found
        // with the relation's own source. When the cold read runs out of its
        // allowance, or the publication fails after the candidate was
        // prepared, nothing of that may be visible: the selection, the
        // selected capsule and the relation's source stay as they were.
        let root = test_prefix("unknown-source-lift-failures");
        let prefix = root.join("prefix");
        let workspace = root.join("workspace");
        fs::create_dir(&prefix).unwrap();
        fs::create_dir(&workspace).unwrap();
        fs::write(
            prefix.join("owner"),
            "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\n",
        )
        .unwrap();
        for args in [
            vec!["init", "-q"],
            vec![
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-qm",
                "fixture",
            ],
        ] {
            assert!(Command::new("git")
                .arg("-C")
                .arg(&workspace)
                .args(args)
                .status()
                .unwrap()
                .success());
        }
        let workspace = fs::canonicalize(workspace).unwrap();
        let prefix = fs::canonicalize(prefix).unwrap();
        let raw = |delta: Value| {
            serde_json::to_vec(&json!({"objective":"unknown source lift",
            "constraints":[],"stage":"test","unresolved":[],"evidenceRefs":[],"next":"continue",
            "structure_delta":delta}))
            .unwrap()
        };
        let now = "2026-01-01T00:00:00Z";
        save_declared(&prefix, &workspace, &raw(Value::Null), now, "agent").unwrap();
        let say = |session: &str, text: &str, ts: &str| -> String {
            let sha = checkpoint_format::digest(text.as_bytes());
            crate::session::record(
                &prefix,
                session,
                &json!({"kind":"prompt","text":text,"sha256":sha}),
                ts,
            )
            .unwrap();
            sha
        };
        let ws = workspace.to_str().unwrap();
        crate::session::open(&prefix, "old", ws, "test", None, now).unwrap();
        let words = "Report after every slice.";
        say("old", words, "2026-01-01T00:00:01Z");
        save_declared(
            &prefix,
            &workspace,
            &raw(json!({"read_revision":0,"changes":[
                {"kind":"requirement","text":"Report each slice","quote":words}]})),
            now,
            "agent",
        )
        .unwrap();
        let pasted = format!("{words}\n<pasted_content id=\"p\">\nnotes\n</pasted_content>");
        let pasted_sha = say("old", &pasted, "2026-01-01T00:00:02Z");
        // The old shape: the same relation, registered as the user's from the
        // message that carries pasted material, with no place recorded. It is
        // published by the production publisher from a prepared candidate.
        let mut candidate =
            prepare(&prefix, &workspace, &raw(Value::Null), true, None, None).unwrap();
        let mut capsule = checkpoint_format::parse_capsule(&candidate.raw).unwrap();
        {
            let relation = &mut capsule["structure"]["relations"][0];
            assert_eq!(relation["accepted"], "accepted");
            assert_eq!(relation["source"]["kind"], "user");
            let source = relation["source"].as_object_mut().unwrap();
            source.insert("prompt_sha256".into(), json!(pasted_sha));
            source.remove("session");
            source.remove("line");
        }
        let mut bytes = serde_json::to_vec(&capsule).unwrap();
        bytes.push(b'\n');
        checkpoint_format::parse_capsule(&bytes).unwrap();
        candidate.raw = bytes;
        let old_shape = candidate.publish(&prefix, now, "agent").unwrap();
        let old_digest = old_shape["capsule_sha256"].as_str().unwrap().to_owned();
        // The source's session ends and is folded; the lift comes later, from another one.
        // The session ends and a later publication folds it (the production
        // fold: the session's projection bound to a successful publication).
        crate::session::end(&prefix, "old", "stopped", "2026-01-01T00:00:03Z").unwrap();
        crate::session::with_file_projection_for_work(
            &prefix,
            "old",
            ws,
            &[],
            "rules",
            |_, _| Ok(json!({"capsule_sha256": old_digest})),
            Selection::Default,
            crate::session::Fold::Always,
        )
        .unwrap();
        crate::session::open(&prefix, "new", ws, "test", None, "2026-01-01T00:00:04Z").unwrap();
        say("new", "lift r1.1", "2026-01-01T00:00:05Z");
        // It has left the active candidates: its words are read cold from here on.
        assert!(
            !crate::session::SourceLocator::new(&prefix, ws, None)
                .prompts()
                .unwrap()
                .iter()
                .any(|p| p.5 == "old"),
            "the old session must be folded for this test to mean anything"
        );
        save_declared(&prefix, &workspace, &raw(Value::Null), now, "agent").unwrap();
        let identity = git_basis::inspect(&workspace, None).unwrap()["identity"].clone();
        let selected = || {
            checkpoint_store::read_selected_snapshot_allow_retired_for_work(
                &prefix,
                &identity,
                Selection::Default,
            )
            .unwrap()
            .unwrap()["digest"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let head = selected();
        let unchanged = |why: &str| {
            assert_eq!(selected(), head, "{why}");
            let cap = checkpoint_store::read_verified_digest(&prefix, &head).unwrap();
            let relation = &cap["structure"]["relations"][0];
            assert_eq!(relation["accepted"], "accepted", "{why}");
            assert!(relation["source"]["session"].is_null(), "{why}");
            assert!(relation["source"]["line"].is_null(), "{why}");
            assert_eq!(
                relation["source"]["prompt_sha256"],
                json!(pasted_sha),
                "{why}"
            );
        };
        unchanged("before any lift");
        let lift = raw(json!({"read_revision":1,"changes":[
            {"op":"revoke","target":"r1.1","quote":"lift r1.1"}]}));
        // The cold read runs out of its allowance: refused as incomplete.
        let starved = crate::session::with_test_source_budget(0, || {
            save_declared(&prefix, &workspace, &lift, now, "agent")
        });
        assert!(
            starved
                .as_ref()
                .unwrap_err()
                .starts_with("structure_source_incomplete:byte_limit:"),
            "{starved:?}"
        );
        unchanged("after a starved cold read");
        // The candidate is prepared (the place is in it) and its publication fails.
        let mut candidate = prepare(&prefix, &workspace, &lift, true, None, None).unwrap();
        let prepared = checkpoint_format::parse_capsule(&candidate.raw).unwrap();
        assert_eq!(prepared["structure"]["relations"][0]["accepted"], "revoked");
        assert_eq!(
            prepared["structure"]["relations"][0]["source"]["session"],
            "old"
        );
        candidate.publication_fault = Fault::AfterScoped;
        let failed = candidate.publish(&prefix, now, "agent");
        assert!(failed.unwrap_err().contains("fault_after_scoped"));
        unchanged("after a failed publication");
        // The same lift then succeeds through the same coordinator.
        let lifted = save_declared(&prefix, &workspace, &lift, now, "agent").unwrap();
        let cap = checkpoint_store::read_verified_digest(
            &prefix,
            lifted["capsule_sha256"].as_str().unwrap(),
        )
        .unwrap();
        let relation = &cap["structure"]["relations"][0];
        assert_eq!(relation["accepted"], "revoked");
        assert_eq!(relation["source"]["session"], "old");
        assert_eq!(relation["revoked"]["source"]["session"], "new");
        // The old-shape capsule is as it was published.
        let old = checkpoint_store::read_verified_digest(&prefix, &old_digest).unwrap();
        assert!(old["structure"]["relations"][0]["source"]["session"].is_null());
        fs::remove_dir_all(root).unwrap();
    }

    /// SR-6b-2a: a settlement proposal whose publication fails leaves the
    /// selection and every member as they were, with no mark; the same
    /// proposal then passes through the same coordinator.
    #[test]
    fn a_settlement_proposal_whose_publication_fails_leaves_no_mark() {
        let root = test_prefix("settle-publication-failure");
        let prefix = root.join("prefix");
        let workspace = root.join("workspace");
        fs::create_dir(&prefix).unwrap();
        fs::create_dir(&workspace).unwrap();
        fs::write(
            prefix.join("owner"),
            "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\n",
        )
        .unwrap();
        for args in [
            vec!["init", "-q"],
            vec![
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-qm",
                "fixture",
            ],
        ] {
            assert!(Command::new("git")
                .arg("-C")
                .arg(&workspace)
                .args(args)
                .status()
                .unwrap()
                .success());
        }
        let workspace = fs::canonicalize(workspace).unwrap();
        let prefix = fs::canonicalize(prefix).unwrap();
        let raw = |delta: Value| {
            serde_json::to_vec(&json!({"objective":"settle publication",
            "constraints":[],"stage":"test","unresolved":[],"evidenceRefs":[],"next":"continue",
            "structure_delta":delta}))
            .unwrap()
        };
        let now = "2026-01-01T00:00:00Z";
        save_declared(&prefix, &workspace, &raw(Value::Null), now, "agent").unwrap();
        let ws = workspace.to_str().unwrap();
        crate::session::open(&prefix, "s", ws, "test", None, now).unwrap();
        for (i, text) in ["Install it once.", "Run the batch once."]
            .iter()
            .enumerate()
        {
            crate::session::record(
                &prefix,
                "s",
                &json!({"kind":"prompt","text":text,
                    "sha256":checkpoint_format::digest(text.as_bytes())}),
                &format!("2026-01-01T00:00:0{}Z", i + 1),
            )
            .unwrap();
        }
        save_declared(
            &prefix,
            &workspace,
            &raw(json!({"read_revision":0,"changes":[
                {"kind":"requirement","text":"install once","quote":"Install it once."},
                {"kind":"requirement","text":"one batch","quote":"Run the batch once."}]})),
            now,
            "agent",
        )
        .unwrap();
        let identity = git_basis::inspect(&workspace, None).unwrap()["identity"].clone();
        let selected = || {
            checkpoint_store::read_selected_snapshot_allow_retired_for_work(
                &prefix,
                &identity,
                Selection::Default,
            )
            .unwrap()
            .unwrap()["digest"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let head = selected();
        let propose = raw(json!({"read_revision":1,"changes":[
            {"op":"settle_propose","reason":"done","members":[
                {"target":"r1.1","item":"installed"},{"target":"r1.2","item":"the batch ran"}]}]}));
        let mut candidate = prepare(&prefix, &workspace, &propose, true, None, None).unwrap();
        // Control: the candidate does carry the marks, born at the selected parent.
        let prepared = checkpoint_format::parse_capsule(&candidate.raw).unwrap();
        for i in 0..2 {
            assert_eq!(
                prepared["structure"]["relations"][i]["settle_proposed"]["instance"]["parent"],
                json!(head)
            );
        }
        candidate.publication_fault = Fault::AfterScoped;
        let failed = candidate.publish(&prefix, now, "agent");
        assert!(failed.unwrap_err().contains("fault_after_scoped"));
        assert_eq!(selected(), head);
        let cap = checkpoint_store::read_verified_digest(&prefix, &head).unwrap();
        for i in 0..2 {
            let relation = &cap["structure"]["relations"][i];
            assert_eq!(relation["accepted"], "accepted");
            assert_eq!(relation["applicable"], true);
            assert!(relation.get("settle_proposed").is_none());
        }
        // The retry is the same proposal at the same parent, and it lands.
        let done = save_declared(&prefix, &workspace, &propose, now, "agent").unwrap();
        let cap = checkpoint_store::read_verified_digest(
            &prefix,
            done["capsule_sha256"].as_str().unwrap(),
        )
        .unwrap();
        assert_eq!(selected(), done["capsule_sha256"].as_str().unwrap());
        for i in 0..2 {
            let relation = &cap["structure"]["relations"][i];
            assert_eq!(relation["accepted"], "accepted");
            assert_eq!(
                relation["settle_proposed"]["instance"]["parent"],
                json!(head)
            );
            assert_eq!(relation["settle_proposed"]["of"], 2);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn prepared_publish_reconciles_rollback_failure_and_records_parent_delta() {
        for fault in [
            Fault::None,
            Fault::AfterScoped,
            Fault::AfterScopedRollbackFailure,
        ] {
            let root = test_prefix("prepared-reconcile");
            let prefix = root.join("prefix");
            let workspace = root.join("workspace");
            fs::create_dir(&prefix).unwrap();
            fs::create_dir(&workspace).unwrap();
            fs::write(
                prefix.join("owner"),
                "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\n",
            )
            .unwrap();
            let git = |args: &[&str]| {
                let out = Command::new("git")
                    .arg("-C")
                    .arg(&workspace)
                    .args(args)
                    .output()
                    .unwrap();
                assert!(
                    out.status.success(),
                    "{}",
                    String::from_utf8_lossy(&out.stderr)
                );
            };
            git(&["init", "-q"]);
            git(&[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-qm",
                "base",
            ]);
            let request = |open: Value, stage: &str| {
                serde_json::to_vec(&json!({
                    "objective":"preserve publication outcome", "constraints":[],
                    "unresolved":open, "stage":stage, "evidenceRefs":[], "next":"review"
                }))
                .unwrap()
            };
            let first = prepare(
                &prefix,
                &workspace,
                &request(json!(["check result"]), "before"),
                true,
                None,
                None,
            )
            .unwrap();
            let first_digest = checkpoint_format::digest(&first.raw);
            first
                .publish(&prefix, "2026-10-27T00:00:00Z", "agent")
                .unwrap();
            let mut candidate = prepare(
                &prefix,
                &workspace,
                &request(json!([]), "after"),
                true,
                None,
                None,
            )
            .unwrap();
            assert_eq!(candidate.expected.as_deref(), Some(first_digest.as_str()));
            let candidate_raw = candidate.raw.clone();
            let digest = checkpoint_format::digest(&candidate_raw);
            candidate.publication_fault = fault;
            // Exercise the production coordinator itself; do not call reconcile
            // or finish_reconciled from this test.
            let published = candidate.publish(&prefix, "2026-10-27T00:00:01Z", "agent");
            let identity = git_basis::inspect(&workspace, None).unwrap()["identity"].clone();
            let selected = checkpoint_store::read_selected_snapshot_allow_retired_for_work(
                &prefix,
                &identity,
                Selection::Default,
            )
            .unwrap()
            .unwrap();
            let rows: Vec<Value> = fs::read_to_string(prefix.join("ledger/projections.jsonl"))
                .unwrap()
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect();
            let recorded: Vec<&Value> = rows
                .iter()
                .filter(|r| r["kind"] == "checkpoint" && r["capsule_sha256"] == digest)
                .collect();
            if fault == Fault::AfterScoped {
                assert!(published.unwrap_err().contains("fault_after_scoped"));
                assert_eq!(selected["digest"], first_digest);
                assert!(
                    recorded.is_empty(),
                    "rolled-back candidate must not be recorded as published"
                );
                assert_eq!(rows.len(), 1);
            } else {
                let result = published.unwrap();
                assert_eq!(result["capsule_sha256"], digest);
                assert_eq!(selected["digest"], digest);
                assert_eq!(
                    checkpoint_store::read_verified_raw(&prefix, &digest).unwrap(),
                    candidate_raw
                );
                assert!(result.get("parent_capsule").is_none());
                if fault == Fault::AfterScopedRollbackFailure {
                    assert_eq!(result["reconciled"], "applied_after_rollback_failure");
                } else {
                    assert!(result.get("reconciled").is_none());
                }
                assert_eq!(recorded.len(), 1);
                assert_eq!(rows.len(), 2);
                assert_eq!(recorded[0]["parent_capsule_sha256"], first_digest);
                assert_eq!(recorded[0]["delta"]["obligations_closed"], 1);
                assert_eq!(recorded[0]["delta"]["unresolved"], -1);
                assert_eq!(recorded[0]["delta"]["stage_moved"], true);
                assert_eq!(recorded[0]["origin"], "agent");
                assert_eq!(recorded[0]["ts"], "2026-10-27T00:00:01Z");
            }
            fs::remove_dir_all(root).unwrap();
        }
    }
}

#[cfg(test)]
mod field_basis_tests {
    use super::*;

    fn identity(head: &str, dirty: &str) -> Value {
        json!({"head":head,"dirty_fingerprint":dirty})
    }

    #[test]
    fn carried_fields_keep_the_parent_basis_only_when_it_differs() {
        let h1 = "1".repeat(40);
        let h2 = "2".repeat(40);
        let parent = json!({"workspace_identity":identity(&h1,"d1")});
        let mut cap = json!({"workspace_identity":identity(&h2,"d2"),
            "provenance":{"stage":"inherited","evidenceRefs":"declared","next":"declared"}});
        let basis = inherited_field_basis(&cap, Some(&parent)).unwrap();
        assert_eq!(basis, json!({"stage":identity(&h1,"d1")}));
        // the grandparent's basis travels with the field, unchanged
        let mid = json!({"workspace_identity":identity(&h2,"d2"),"field_basis":basis});
        cap["workspace_identity"] = identity(&h2, "d3");
        cap["provenance"]["evidenceRefs"] = json!("inherited");
        let again = inherited_field_basis(&cap, Some(&mid)).unwrap();
        assert_eq!(again["stage"], identity(&h1, "d1"));
        assert_eq!(again["evidenceRefs"], identity(&h2, "d2"));
        // an appended evidence list (a closed obligation) keeps the parent's basis
        let parent = json!({"workspace_identity":identity(&h1,"d1"),
            "fields":{"evidenceRefs":{"state":"known","value":[{"locator":"a"}]}}});
        let appended = json!({"workspace_identity":identity(&h2,"d2"),
            "provenance":{"stage":"declared","evidenceRefs":"declared"},
            "fields":{"evidenceRefs":{"state":"known","value":[{"locator":"a"},{"locator":"b"}]}}});
        assert_eq!(
            inherited_field_basis(&appended, Some(&parent)).unwrap(),
            json!({"evidenceRefs":identity(&h1,"d1")})
        );
        let replaced = json!({"workspace_identity":identity(&h2,"d2"),
            "provenance":{"stage":"declared","evidenceRefs":"declared"},
            "fields":{"evidenceRefs":{"state":"known","value":[{"locator":"b"}]}}});
        assert!(inherited_field_basis(&replaced, Some(&parent)).is_none());
        // same basis: nothing to record; no parent: nothing to record
        cap["workspace_identity"] = identity(&h1, "d1");
        assert!(inherited_field_basis(&cap, Some(&parent)).is_none());
        assert!(inherited_field_basis(&cap, None).is_none());
    }
}
