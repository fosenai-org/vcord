//! Explicit task identity, including an inherited process binding; no registry
//! or attribution guesses from a workspace, host session, or recent selection.
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, path::Path};

const PROCESS_WORK_ID: &str = "CORD_PLG_WORK_ID";

/// Resolve an explicit request against the task bound by the launching process.
/// Missing binding preserves the legacy default exactly; a malformed or
/// conflicting binding must never fall back to that default.
pub fn process_work_id(explicit: Option<&str>) -> Result<Option<String>, String> {
    let bound = match std::env::var(PROCESS_WORK_ID) {
        Ok(id) => Some(id),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => return Err("work_id_binding_invalid".into()),
    };
    resolve_work_id(explicit, bound.as_deref()).map(|work| work.id().map(str::to_owned))
}

/// Decode the task argument before resolving it against the process binding.
pub(crate) fn request_work_id(
    args: &serde_json::Map<String, Value>,
) -> Result<Option<String>, String> {
    let explicit = match args.get("work_id") {
        None => None,
        Some(Value::String(id)) => Some(id.as_str()),
        Some(_) => return Err("work_id must be a valid task id".into()),
    };
    process_work_id(explicit)
}

fn resolve_work_id<'a>(
    explicit: Option<&'a str>,
    bound: Option<&'a str>,
) -> Result<Selection<'a>, String> {
    let requested = Selection::parse(explicit)?;
    let binding = Selection::parse(bound).map_err(|_| "work_id_binding_invalid")?;
    if binding.id().is_none() {
        return Ok(requested);
    }
    if explicit.is_some() && requested != binding {
        return Err("work_id_binding_conflict".into());
    }
    Ok(binding)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Selection<'a> {
    Default,
    Work(&'a str),
}

impl<'a> Selection<'a> {
    pub fn parse(id: Option<&'a str>) -> Result<Self, String> {
        match id {
            None => Ok(Self::Default),
            Some(s)
                if s.len() == 37
                    && s.starts_with("work-")
                    && s[5..]
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) =>
            {
                Ok(Self::Work(s))
            }
            Some(_) => Err("work_id_invalid".into()),
        }
    }

    pub fn from_value(value: &'a Value) -> Result<Self, String> {
        match value.get("work_id") {
            None => Ok(Self::Default),
            Some(Value::String(id)) => Self::parse(Some(id)),
            Some(_) => Err("work_id_invalid".into()),
        }
    }

    pub fn id(self) -> Option<&'a str> {
        match self {
            Self::Default => None,
            Self::Work(id) => Some(id),
        }
    }

    pub fn event_matches(self, event: &Value) -> bool {
        event["attribution"] != "unassigned"
            && event.get("attribution_error").is_none()
            && Selection::from_value(event).is_ok_and(|selected| selected == self)
    }

    /// Default keys retain their exact existing bytes and storage locations.
    pub fn scope(self, world_scope: &str) -> Result<String, String> {
        Self::parse(self.id())?;
        Ok(match self {
            Self::Default => world_scope.to_owned(),
            Self::Work(id) => format!(
                "{:x}",
                Sha256::digest(format!("cord-work-selection/v1\0{world_scope}\0{id}").as_bytes())
            ),
        })
    }
}

pub fn new_id() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|e| format!("work_id_unavailable:{e}"))?;
    Ok(format!(
        "work-{}",
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    ))
}

pub fn require_registered(
    prefix: &Path,
    workspace: &Path,
    work: Selection<'_>,
) -> Result<(), String> {
    if work == Selection::Default {
        return Ok(());
    }
    let scope = crate::git_basis::observe_scope(workspace)?;
    crate::checkpoint_store::read_selected_for_scope_for_work(prefix, scope.stable(), work)?
        .ok_or("work_id_unknown")?;
    Ok(())
}

/// A resolved task and its resource locator are deliberately separate. This is
/// a connection value, not another current pointer or a claim of user authority.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskContext {
    pub work_id: String,
    pub workspace: std::path::PathBuf,
    pub storage_work_id: Option<String>,
    pub generation: Option<String>,
    identity: Value,
    anchor_digest: String,
}

/// Derive a legacy default task's stable identity from its independent root.
/// A normal save does not change it; fresh/closed-to-new work does. Full chain
/// validation is owned by the existing selected-snapshot reader.
pub fn default_generation(prefix: &Path, snapshot: &Value) -> Result<String, String> {
    crate::checkpoint_store::generation::resolve(prefix, snapshot)
}

/// As `default_generation`, stopping at a known `(digest, generation)` anchor
/// so a bound reader walks only the saves since it bound (C package, hooks).
pub fn default_generation_from(
    prefix: &Path,
    snapshot: &Value,
    anchor: Option<(&str, &str)>,
) -> Result<String, String> {
    match anchor {
        Some(_) => generation_since(prefix, snapshot, anchor),
        None => default_generation(prefix, snapshot),
    }
}

/// Resolve observed saves against the report's frozen selected capsule, not
/// whichever pointer is current when presentation runs. Digest validity and a
/// matching optional work_id alone do not establish task membership: defaults
/// in separate workspaces (or separate generations) both have no work_id.
/// Walk the already validated primary task chain once; fork/adopt and a fresh
/// independent root stop attribution, and join children remain provenance.
/// This is a per-query view, never another selection or persistent registry.
pub(crate) fn saved_capsules_in_task(
    prefix: &Path,
    selected_digest: Option<&str>,
    work: Selection<'_>,
    candidates: impl Iterator<Item = String>,
) -> Result<std::collections::HashMap<String, Value>, String> {
    saved_capsules_in_task_within(
        prefix,
        selected_digest,
        work,
        candidates,
        crate::checkpoint_store::TASK_HISTORY_NODES,
        crate::checkpoint_store::TASK_HISTORY_BYTES as usize,
    )
}

/// The walk with explicit node and byte budgets: production passes the shared
/// task-history limits; tests reach the limits without multi-thousand-node fixtures.
fn saved_capsules_in_task_within(
    prefix: &Path,
    selected_digest: Option<&str>,
    work: Selection<'_>,
    candidates: impl Iterator<Item = String>,
    max_nodes: usize,
    max_bytes: usize,
) -> Result<std::collections::HashMap<String, Value>, String> {
    use std::collections::{HashMap, HashSet};
    // A walk that cannot be completed is not "not in this task": every abnormal
    // stop is an explicit `task_history_unavailable:*`. Display callers show it
    // as unknown; authorization callers refuse with it (never a quiet empty set).
    const UNAVAILABLE: &str = "task_history_unavailable";
    let mut pending: HashSet<_> = candidates.collect();
    let mut found = HashMap::new();
    if pending.is_empty() {
        return Ok(found);
    }
    let Some(mut digest) = selected_digest.map(str::to_owned) else {
        return Ok(found);
    };
    let mut cap = crate::checkpoint_store::read_verified_digest(prefix, &digest)
        .map_err(|_| format!("{UNAVAILABLE}:selected_unreadable"))?;
    if Selection::from_value(&cap).ok() != Some(work) {
        return Ok(found);
    }
    if cap.get("task_address").is_some() {
        return crate::checkpoint_store::read_task_members(prefix, &digest, pending)
            .map_err(|e| format!("{UNAVAILABLE}:members:{e}"));
    }
    // Reject unrelated resources before walking history. Fingerprint rotation
    // at the same locality is allowed only if the actual validated chain
    // reaches that save; matching paths on their own never grants membership.
    // A candidate that cannot be read cannot be judged either way.
    let mut kept = HashSet::new();
    for d in pending {
        let candidate = crate::checkpoint_store::read_verified_digest(prefix, &d)
            .map_err(|_| format!("{UNAVAILABLE}:candidate_unreadable"))?;
        if Selection::from_value(&candidate).ok() == Some(work)
            && crate::checkpoint_store::same_physical_locality(
                &candidate["workspace_identity"],
                &cap["workspace_identity"],
            )
        {
            kept.insert(d);
        }
    }
    let mut pending = kept;
    let mut remaining = max_bytes;
    let mut seen = HashSet::new();
    for _ in 0..max_nodes {
        if !seen.insert(digest.clone()) {
            return Err(format!("{UNAVAILABLE}:cycle"));
        }
        if pending.remove(&digest) {
            found.insert(digest.clone(), cap.clone());
        }
        // Normal ends: everything found, or the task's root (fork/adopt or a
        // fresh root is not resume/join), or a primary edge that changes selection.
        if pending.is_empty() || !matches!(cap["lineage"]["kind"].as_str(), Some("resume" | "join"))
        {
            return Ok(found);
        }
        let parent = cap["lineage"]["parent_capsule_sha256"]
            .as_str()
            .ok_or_else(|| format!("{UNAVAILABLE}:lineage_invalid"))?;
        digest = parent.to_owned();
        let raw = crate::checkpoint_store::read_verified_raw(prefix, &digest)
            .map_err(|_| format!("{UNAVAILABLE}:parent_unreadable"))?;
        remaining = remaining
            .checked_sub(raw.len())
            .ok_or_else(|| format!("{UNAVAILABLE}:byte_limit"))?;
        let parent = crate::checkpoint_format::parse_stored_capsule(&raw)
            .map_err(|_| format!("{UNAVAILABLE}:parent_invalid"))?;
        if Selection::from_value(&parent).ok() != Some(work) {
            return Ok(found);
        }
        cap = parent;
    }
    Err(format!("{UNAVAILABLE}:node_limit"))
}

/// The stable id of a default-task generation (public for the hook binding).
pub fn default_generation_id(generation: &str) -> String {
    generation_id(generation)
}

fn generation_since(
    prefix: &Path,
    snapshot: &Value,
    anchor: Option<(&str, &str)>,
) -> Result<String, String> {
    if let Some(generation) = crate::checkpoint_store::generation::check_health(prefix, snapshot)? {
        return Ok(generation);
    }
    let _timing = crate::timing::span("work.default_generation");
    let mut remaining = crate::checkpoint_store::TASK_HISTORY_BYTES as usize;
    let mut digest = snapshot["digest"]
        .as_str()
        .ok_or("task_context_snapshot_invalid")?
        .to_owned();
    let mut capsule = snapshot["capsule"].clone();
    for _ in 0..crate::checkpoint_store::TASK_HISTORY_NODES {
        if let Some((known, generation)) = anchor {
            if digest == known {
                return Ok(generation.to_owned());
            }
        }
        if !matches!(capsule["lineage"]["kind"].as_str(), Some("resume" | "join")) {
            return Ok(digest);
        }
        digest = capsule["lineage"]["parent_capsule_sha256"]
            .as_str()
            .ok_or("task_context_lineage_invalid")?
            .to_owned();
        let raw = crate::checkpoint_store::read_verified_raw(prefix, &digest)?;
        remaining = remaining
            .checked_sub(raw.len())
            .ok_or("task_context_lineage_too_large")?;
        capsule = crate::checkpoint_format::parse_stored_capsule(&raw)?;
    }
    Err("task_context_lineage_too_large".into())
}

pub(crate) fn generation_id(generation: &str) -> String {
    let hash = format!(
        "{:x}",
        Sha256::digest(format!("cord-default-task/v1\0{generation}"))
    );
    format!("work-{}", &hash[..32])
}

impl TaskContext {
    /// A pre-registration default binding follows only its proven canonical
    /// generation. It never follows a fresh default or changes attachment.
    pub(crate) fn refresh_registration(&mut self, prefix: &Path) -> Result<(), String> {
        if self.storage_work_id.is_some() {
            return Ok(());
        }
        let Some(snapshot) = promoted_binding(
            prefix,
            &self.identity,
            &self.work_id,
            self.generation.as_deref(),
            Some(&self.anchor_digest),
        )?
        else {
            return Ok(());
        };
        self.storage_work_id = Some(self.work_id.clone());
        self.anchor_digest = snapshot["digest"]
            .as_str()
            .ok_or("task_context_snapshot_invalid")?
            .into();
        Ok(())
    }
    /// An observation is of this task only if its capsule is in this selected
    /// primary chain. Shared storage ids or identical structures are not identity.
    /// `Ok(None)`: the capsule is not on this chain. `Err`: membership could
    /// not be established (the walk was incomplete); callers must not treat it as either.
    pub(crate) fn observed_capsule(
        &self,
        prefix: &Path,
        digest: &str,
    ) -> Result<Option<Value>, String> {
        let Ok(work) = Selection::parse(self.storage_work_id.as_deref()) else {
            return Ok(None);
        };
        Ok(saved_capsules_in_task(
            prefix,
            Some(&self.anchor_digest),
            work,
            std::iter::once(digest.to_owned()),
        )?
        .remove(digest))
    }

    /// Select from an explicitly supplied location, never by recency. Reading
    /// history/details does not call this binding operation.
    pub fn select(
        prefix: &Path,
        workspace: &Path,
        requested: Option<&str>,
    ) -> Result<Self, String> {
        Self::select_mode(prefix, workspace, requested, false)
    }

    /// Explicit diagnostics do not populate derived state or repair selection.
    pub fn select_readonly(
        prefix: &Path,
        workspace: &Path,
        requested: Option<&str>,
    ) -> Result<Self, String> {
        Self::select_mode(prefix, workspace, requested, true)
    }

    fn select_mode(
        prefix: &Path,
        workspace: &Path,
        requested: Option<&str>,
        readonly: bool,
    ) -> Result<Self, String> {
        let read = if readonly {
            crate::checkpoint_store::read_selected_scope_readonly
        } else {
            crate::checkpoint_store::read_selected_for_scope_for_work
        };
        Selection::parse(requested)?;
        let scope = crate::git_basis::observe_scope(workspace)?;
        let workspace = scope.workspace().to_owned();
        if let Some(id) = requested {
            match read(prefix, scope.stable(), Selection::Work(id)) {
                Ok(Some(snapshot)) => {
                    let registered = snapshot["capsule"].get("task_address").is_some();
                    let identity = if registered {
                        crate::git_basis::identity(&workspace)?
                    } else {
                        snapshot["capsule"]["workspace_identity"].clone()
                    };
                    return Ok(Self {
                        work_id: id.to_owned(),
                        workspace,
                        storage_work_id: Some(id.to_owned()),
                        generation: snapshot["capsule"]["task_address"]["generation"]
                            .as_str()
                            .map(str::to_owned),
                        identity,
                        anchor_digest: snapshot["digest"]
                            .as_str()
                            .ok_or("task_context_snapshot_invalid")?
                            .to_owned(),
                    });
                }
                Ok(None) => {}
                Err(e) if e == "work_id_unknown" => {}
                Err(e) => return Err(e),
            }
        }
        // Default aliases are derived, not published as duplicate selections.
        let snapshot = read(prefix, scope.stable(), Selection::Default)?
            .ok_or("task_context_no_saved_task")?;
        if crate::checkpoint_store::parent_finished(prefix, &snapshot["capsule"])? {
            return Err("task_context_no_active_task".into());
        }
        let generation = if readonly {
            crate::checkpoint_store::generation::resolve_readonly(prefix, &snapshot)?
        } else {
            default_generation(prefix, &snapshot)?
        };
        let id = generation_id(&generation);
        if requested.is_some_and(|requested| requested != id) {
            return Err("work_id_unknown".into());
        }
        Ok(Self {
            work_id: id,
            workspace,
            storage_work_id: None,
            generation: Some(generation),
            identity: snapshot["capsule"]["workspace_identity"].clone(),
            anchor_digest: snapshot["digest"]
                .as_str()
                .ok_or("task_context_snapshot_invalid")?
                .to_owned(),
        })
    }

    /// Retain the existing selection lock while a caller acts on this
    /// particular default head. A historical member of the chain is stale.
    pub(crate) fn lock_current_default(
        &self,
        prefix: &Path,
    ) -> Result<crate::checkpoint_store::ReadSelectionLock, String> {
        let lock = crate::checkpoint_store::read_selection_lock(prefix, None)?;
        let snapshot = crate::checkpoint_store::read_selected_snapshot_locked_for_work(
            prefix,
            &self.identity,
            Selection::Default,
            &lock,
        )?
        .ok_or("task_context_selection_missing")?;
        if self.storage_work_id.is_some()
            || snapshot["digest"] != self.anchor_digest
            || snapshot["capsule"].get("task_address").is_some()
            || crate::checkpoint_store::parent_finished(prefix, &snapshot["capsule"])?
        {
            return Err("task_binding_receipt_not_current".into());
        }
        Ok(lock)
    }

    /// The selected capsule digest this context was built from.
    pub fn anchor_digest(&self) -> &str {
        &self.anchor_digest
    }

    pub fn storage_selection(&self) -> Selection<'_> {
        self.storage_work_id
            .as_deref()
            .map(Selection::Work)
            .unwrap_or(Selection::Default)
    }

    /// Recheck the selected generation before use; a stale connection may not
    /// follow a replacement default task, even at the same filesystem path.
    pub fn snapshot(&self, prefix: &Path) -> Result<Value, String> {
        // A bound read uses the selected store locator, not cwd or Git. The
        // immutable record and its lineage still go through the one validator.
        let snapshot = crate::checkpoint_store::read_selected_snapshot_for_work(
            prefix,
            &self.identity,
            self.storage_selection(),
        )?
        .ok_or("task_context_selection_missing")?;
        if let Some(expected) = &self.generation {
            let current = if snapshot["capsule"].get("task_address").is_some() {
                crate::checkpoint_store::generation::check_health(prefix, &snapshot)?;
                snapshot["capsule"]["task_address"]["generation"]
                    .as_str()
                    .ok_or("task_context_generation_changed")?
                    .to_owned()
            } else {
                generation_since(prefix, &snapshot, Some((&self.anchor_digest, expected)))?
            };
            if &current != expected {
                return Err("task_context_generation_changed".into());
            }
        }
        Ok(snapshot)
    }

    pub fn validate(&self, prefix: &Path) -> Result<(), String> {
        self.snapshot(prefix).map(|_| ())
    }

    pub fn require_active(&self, prefix: &Path) -> Result<(), String> {
        let snapshot = self.snapshot(prefix)?;
        if crate::checkpoint_store::parent_finished(prefix, &snapshot["capsule"])? {
            return Err("task_context_task_closed".into());
        }
        Ok(())
    }

    /// Task lookup happens first. Resource availability never changes binding.
    /// Cwd drift is safe for metadata, but executing in another world requires
    /// a separate resource attachment protocol (not inferred here).
    pub fn require_resource(&self, requested: &Path) -> Result<(), String> {
        let scope = crate::git_basis::observe_scope(requested)
            .map_err(|_| "task_context_resource_unavailable")?;
        if scope.workspace() != self.workspace
            || crate::checkpoint_format::stable_scope_digest(scope.stable())?
                != crate::checkpoint_format::scope_digest(&self.identity)?
        {
            return Err("task_context_resource_mismatch".into());
        }
        Ok(())
    }

    pub fn as_value(&self) -> Value {
        serde_json::json!({"work_id":self.work_id,
            "binding":"mcp_connection","trusted_user_input":false})
    }

    /// D1: the binding as a connection carries it across processes: every
    /// field `import` re-verifies, nothing derived. Not a display value.
    pub fn export(&self) -> Value {
        serde_json::json!({"state": "bound", "work_id": self.work_id,
            "workspace": self.workspace, "storage_work_id": self.storage_work_id,
            "generation": self.generation, "identity": self.identity,
            "anchor_digest": self.anchor_digest})
    }

    /// D1: rebuild a binding from what `export` wrote, admitting it only when
    /// the store still backs every claim: the ids agree with each other, the
    /// anchor capsule is readable, belongs to that task and that scope, and
    /// the anchor is still on the selected primary chain. A binding that
    /// fails is not repaired and never falls back to the default task; the
    /// caller refuses the call as `task_context_binding_invalid`.
    pub fn import(prefix: &Path, binding: &Value) -> Result<Self, String> {
        const INVALID: &str = "task_context_binding_invalid";
        let text = |key: &str| binding[key].as_str().map(str::to_owned);
        let work_id = text("work_id").ok_or(INVALID)?;
        let workspace = text("workspace").ok_or(INVALID)?;
        let storage_work_id = match &binding["storage_work_id"] {
            Value::Null => None,
            Value::String(id) => Some(id.clone()),
            _ => return Err(INVALID.into()),
        };
        let generation = match &binding["generation"] {
            Value::Null => None,
            Value::String(g) => Some(g.clone()),
            _ => return Err(INVALID.into()),
        };
        let identity = binding["identity"].clone();
        if !identity.is_object() {
            return Err(INVALID.into());
        }
        let anchor_digest = text("anchor_digest").ok_or(INVALID)?;
        let storage = Selection::parse(storage_work_id.as_deref()).map_err(|_| INVALID)?;
        match (&storage_work_id, &generation) {
            (Some(id), None) if *id == work_id => {}
            (Some(id), Some(g)) if *id == work_id && generation_id(g) == work_id => {}
            (None, Some(generation)) if generation_id(generation) == work_id => {}
            _ => return Err(INVALID.into()),
        }
        let capsule = crate::checkpoint_store::read_verified_digest(prefix, &anchor_digest)
            .map_err(|_| INVALID)?;
        let registered = capsule.get("task_address").is_some();
        let same_attachment_domain = if registered {
            crate::checkpoint_format::validate_identity(&identity).map_err(|_| INVALID)?;
            crate::checkpoint_store::repo_task::repo_key(&identity).map_err(|_| INVALID)?
                == capsule["task_address"]["repo_key"]
        } else {
            capsule["workspace_identity"] == identity
        };
        if Selection::from_value(&capsule).map_err(|_| INVALID)? != storage
            || !same_attachment_domain
            || identity["workspace"].as_str() != Some(workspace.as_str())
        {
            return Err(INVALID.into());
        }
        let context = Self {
            work_id,
            workspace: std::path::PathBuf::from(workspace),
            storage_work_id,
            generation,
            identity,
            anchor_digest,
        };
        // A transported cutoff is a claim, not a trusted generation anchor.
        // Resolve its root independently through the existing derived reader.
        if let Some(expected) = &context.generation {
            let anchor = serde_json::json!({"digest": context.anchor_digest, "capsule": capsule});
            let observed = if registered {
                crate::checkpoint_store::generation::check_health(prefix, &anchor)
                    .map_err(|_| INVALID)?;
                anchor["capsule"]["task_address"]["generation"]
                    .as_str()
                    .ok_or(INVALID)?
                    .to_owned()
            } else {
                crate::checkpoint_store::generation::resolve_import(prefix, &anchor)
                    .map_err(|_| INVALID)?
            };
            if observed != *expected {
                return Err(INVALID.into());
            }
        }
        // Validate a registration transition without selecting it. The next
        // call must explicitly memory_start the canonical id to adopt it.
        let mut checked = context.clone();
        checked.refresh_registration(prefix).map_err(|_| INVALID)?;
        let selected = crate::checkpoint_store::read_selected_snapshot_readonly_for_work(
            prefix,
            &checked.identity,
            checked.storage_selection(),
        )
        .map_err(|_| INVALID)?
        .ok_or(INVALID)?;
        // Same id/scope is insufficient: a detached capsule is not an ancestor
        // of the selected task. The shared reader stops as soon as it finds it.
        if !saved_capsules_in_task(
            prefix,
            selected["digest"].as_str(),
            checked.storage_selection(),
            std::iter::once(context.anchor_digest.clone()),
        )?
        .contains_key(&context.anchor_digest)
        {
            return Err(INVALID.into());
        }
        Ok(context)
    }
}

/// Shared proof check for connection and hook bindings made before an explicit
/// default-task registration. Neither a matching label nor a new default is enough.
pub(crate) fn promoted_binding(
    prefix: &Path,
    identity: &Value,
    id: &str,
    generation: Option<&str>,
    anchor: Option<&str>,
) -> Result<Option<Value>, String> {
    let read = if identity.as_object().is_some_and(|o| o.len() == 4) {
        crate::checkpoint_store::read_selected_scope_readonly
    } else {
        crate::checkpoint_store::read_selected_snapshot_readonly_for_work
    };
    let selected = match read(prefix, identity, Selection::Work(id)) {
        Ok(value) => value,
        Err(e) if e == "work_id_unknown" => None,
        Err(e) => return Err(e),
    };
    let Some(snapshot) = selected else {
        return Ok(None);
    };
    let cap = &snapshot["capsule"];
    if cap.get("task_address").is_none() {
        return Ok(None);
    }
    let Some(actual) = cap["task_address"]["generation"].as_str() else {
        return Err("task_context_generation_changed".into());
    };
    if generation_id(actual) != id || generation.is_some_and(|g| g != actual) {
        return Err("task_context_generation_changed".into());
    }
    if let Some(a) = anchor {
        // An incomplete walk is reported as such, not as a changed generation.
        if !saved_capsules_in_task(
            prefix,
            snapshot["digest"].as_str(),
            Selection::Work(id),
            std::iter::once(a.into()),
        )?
        .contains_key(a)
        {
            return Err("task_context_generation_changed".into());
        }
    }
    Ok(Some(snapshot))
}

/// Verification attribution for an existing default generation. Legacy
/// unassigned events remain unassigned; no timestamp-based adoption occurs.
pub(crate) fn event_task_id(
    prefix: &Path,
    workspace: &Path,
    work: Selection<'_>,
) -> Option<String> {
    work.id().map(str::to_owned).or_else(|| {
        TaskContext::select(prefix, workspace, None)
            .ok()
            .map(|c| c.work_id)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "work-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "work-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    #[test]
    fn bound_snapshot_needs_no_repository_and_rejects_missing_lineage() {
        use crate::checkpoint_store::{
            self,
            tests::{capsule, raw, test_prefix},
            Fault,
        };
        let prefix = test_prefix("task-context-no-git");
        let mut cap = capsule("/does-not-exist/task-context-world", "root");
        let first = checkpoint_store::publish(&prefix, &raw(&cap), None, Fault::None).unwrap();
        let root = first["capsule_sha256"].as_str().unwrap().to_owned();
        let context = TaskContext {
            work_id: generation_id(&root),
            workspace: std::path::PathBuf::from("/does-not-exist/task-context-world"),
            storage_work_id: None,
            generation: Some(root.clone()),
            identity: cap["workspace_identity"].clone(),
            anchor_digest: root.clone(),
        };
        assert_eq!(context.snapshot(&prefix).unwrap()["digest"], root);
        assert!(context.require_resource(&context.workspace).is_err());
        cap["lineage"] = serde_json::json!({"kind":"resume","parent_capsule_sha256":root,
            "parent_head":cap["workspace_identity"]["head"]});
        cap["summary"] = serde_json::json!("later save");
        let second =
            checkpoint_store::publish(&prefix, &raw(&cap), Some(&root), Fault::None).unwrap();
        assert_eq!(
            context.snapshot(&prefix).unwrap()["digest"],
            second["capsule_sha256"]
        );
        std::fs::remove_file(
            prefix
                .join("workspace-checkpoints")
                .join(&root[7..])
                .join("capsule.json"),
        )
        .unwrap();
        assert!(
            context.snapshot(&prefix).is_err(),
            "missing source must not fall back"
        );
        std::fs::remove_dir_all(prefix).unwrap();
    }

    #[test]
    fn observed_saves_use_frozen_primary_task_chain() {
        use crate::checkpoint_store::{
            self,
            tests::{capsule, raw, test_prefix},
            Fault,
        };
        let prefix = test_prefix("report-save-membership");
        let mut cap = capsule("/report-source-a", "root");
        let first = checkpoint_store::publish(&prefix, &raw(&cap), None, Fault::None).unwrap();
        let root = first["capsule_sha256"].as_str().unwrap().to_owned();
        cap["lineage"] = serde_json::json!({"kind":"resume", "parent_capsule_sha256":root,
            "parent_head":cap["workspace_identity"]["head"]});
        cap["summary"] = serde_json::json!("later save");
        let second =
            checkpoint_store::publish(&prefix, &raw(&cap), Some(&root), Fault::None).unwrap();
        let later = second["capsule_sha256"].as_str().unwrap().to_owned();
        let foreign = checkpoint_store::publish(
            &prefix,
            &raw(&capsule("/report-source-b", "root")),
            None,
            Fault::None,
        )
        .unwrap();
        let other = foreign["capsule_sha256"].as_str().unwrap().to_owned();
        let candidates = vec![root.clone(), later.clone(), other.clone()];
        let frozen = saved_capsules_in_task(
            &prefix,
            Some(&root),
            Selection::Default,
            candidates.clone().into_iter(),
        )
        .unwrap();
        assert_eq!(
            frozen.len(),
            1,
            "a later same-task save cannot enter a frozen report"
        );
        assert!(frozen.contains_key(&root));
        let current = saved_capsules_in_task(
            &prefix,
            Some(&later),
            Selection::Default,
            candidates.into_iter(),
        )
        .unwrap();
        assert_eq!(current.len(), 2);
        assert!(current.contains_key(&root) && current.contains_key(&later));
        assert!(!current.contains_key(&other));
        assert!(saved_capsules_in_task(
            &prefix,
            None,
            Selection::Default,
            [root.clone()].into_iter()
        )
        .unwrap()
        .is_empty());
        // A walk that cannot finish is unknown, never "not in this task".
        let missing = "sha256:".to_owned() + &"0".repeat(64);
        assert!(saved_capsules_in_task(
            &prefix,
            Some(&later),
            Selection::Default,
            [missing].into_iter()
        )
        .unwrap_err()
        .starts_with("task_history_unavailable:candidate_unreadable"));
        let root_file = prefix
            .join("workspace-checkpoints")
            .join(&root[7..])
            .join("capsule.json");
        let kept = std::fs::read(&root_file).unwrap();
        std::fs::remove_file(&root_file).unwrap();
        assert!(
            saved_capsules_in_task(
                &prefix,
                Some(&later),
                Selection::Default,
                [root.clone()].into_iter()
            )
            .is_err(),
            "an unreadable candidate or ancestor must not read as not-in-task"
        );
        std::fs::write(&root_file, &kept).unwrap();
        // Reading the head verifies its parent, so even a candidate at the head
        // is unknown while that parent is missing (never reported as absent).
        std::fs::remove_file(&root_file).unwrap();
        assert_eq!(
            saved_capsules_in_task(
                &prefix,
                Some(&later),
                Selection::Default,
                [later.clone()].into_iter()
            )
            .unwrap_err(),
            "task_history_unavailable:selected_unreadable"
        );
        std::fs::write(&root_file, &kept).unwrap();
        std::fs::remove_dir_all(prefix).unwrap();
    }

    #[test]
    fn missing_ancestor_is_unavailable_not_absent() {
        use crate::checkpoint_store::{
            self,
            tests::{capsule, raw, test_prefix},
            Fault,
        };
        let prefix = test_prefix("report-save-missing-ancestor");
        let mut cap = capsule("/report-source-c", "root");
        let first = checkpoint_store::publish(&prefix, &raw(&cap), None, Fault::None).unwrap();
        let root = first["capsule_sha256"].as_str().unwrap().to_owned();
        let mut parent = root.clone();
        let mut chain = vec![root.clone()];
        for n in 0..3 {
            cap["lineage"] = serde_json::json!({"kind":"resume","parent_capsule_sha256":parent,
                "parent_head":cap["workspace_identity"]["head"]});
            cap["summary"] = serde_json::json!(format!("save {n}"));
            let next =
                checkpoint_store::publish(&prefix, &raw(&cap), Some(&parent), Fault::None).unwrap();
            parent = next["capsule_sha256"].as_str().unwrap().to_owned();
            chain.push(parent.clone());
        }
        // root <- mid <- next <- top: the head and the candidate stay readable,
        // the walk meets the missing node part way.
        let (mid, top) = (chain[1].clone(), chain[3].clone());
        // The node and byte budgets are structural: reaching them is unknown,
        // never "not in this task", and the report gives up on them at once.
        let node = saved_capsules_in_task_within(
            &prefix,
            Some(&top),
            Selection::Default,
            [root.clone()].into_iter(),
            2,
            usize::MAX,
        )
        .unwrap_err();
        assert_eq!(node, "task_history_unavailable:node_limit");
        let byte = saved_capsules_in_task_within(
            &prefix,
            Some(&top),
            Selection::Default,
            [root.clone()].into_iter(),
            64,
            1,
        )
        .unwrap_err();
        assert_eq!(byte, "task_history_unavailable:byte_limit");
        for reason in [&node, &byte] {
            let fields =
                crate::hook_runtime::unreadable_saves_fields(&[], Selection::Default, reason);
            assert_eq!(
                fields.get("saves_given_up"),
                Some(&serde_json::json!(true)),
                "{reason}"
            );
        }
        assert!(saved_capsules_in_task_within(
            &prefix,
            Some(&top),
            Selection::Default,
            [root.clone()].into_iter(),
            64,
            usize::MAX
        )
        .unwrap()
        .contains_key(&root));
        let all = saved_capsules_in_task(
            &prefix,
            Some(&top),
            Selection::Default,
            [root.clone()].into_iter(),
        )
        .unwrap();
        assert!(all.contains_key(&root));
        std::fs::remove_file(
            prefix
                .join("workspace-checkpoints")
                .join(&mid[7..])
                .join("capsule.json"),
        )
        .unwrap();
        assert_eq!(
            saved_capsules_in_task(
                &prefix,
                Some(&top),
                Selection::Default,
                [root.clone()].into_iter()
            )
            .unwrap_err(),
            "task_history_unavailable:parent_unreadable"
        );
        // The authorization entry (confirmation membership, start-binding
        // receipts) gets the same error, never Ok(None) = "not in this task".
        let context = TaskContext {
            work_id: generation_id(&root),
            workspace: std::path::PathBuf::from("/report-source-c"),
            storage_work_id: None,
            generation: Some(root.clone()),
            identity: cap["workspace_identity"].clone(),
            anchor_digest: top.clone(),
        };
        assert_eq!(
            context.observed_capsule(&prefix, &root).unwrap_err(),
            "task_history_unavailable:parent_unreadable"
        );
        assert_eq!(
            context.observed_capsule(&prefix, &top).unwrap().map(|_| ()),
            Some(())
        );
        std::fs::remove_dir_all(prefix).unwrap();
    }

    #[test]
    fn process_binding_preserves_default_and_explicit_selection() {
        assert_eq!(resolve_work_id(None, None), Ok(Selection::Default));
        assert_eq!(resolve_work_id(Some(A), None), Ok(Selection::Work(A)));
        assert_eq!(resolve_work_id(None, Some(A)), Ok(Selection::Work(A)));
        assert_eq!(resolve_work_id(Some(A), Some(A)), Ok(Selection::Work(A)));
    }

    #[test]
    fn process_binding_never_silently_switches_or_falls_back() {
        assert_eq!(
            resolve_work_id(Some(B), Some(A)),
            Err("work_id_binding_conflict".into())
        );
        for invalid in [
            "",
            "work-ABC",
            "../escape",
            " work-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ] {
            assert_eq!(
                resolve_work_id(None, Some(invalid)),
                Err("work_id_binding_invalid".into())
            );
            assert_eq!(
                resolve_work_id(Some(A), Some(invalid)),
                Err("work_id_binding_invalid".into())
            );
        }
        assert_eq!(
            resolve_work_id(Some("invalid"), Some(A)),
            Err("work_id_invalid".into())
        );
    }
}
