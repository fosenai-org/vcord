//! Bounded persistence for already-prepared workspace checkpoint capsules.
//!
//! This module is an internal storage boundary.  Its caller supplies canonical
//! UTF-8 bytes produced by the existing Python checkpoint pipeline.  We still
//! validate the typed v3 capsule, its identity, lineage, content digest, and the
//! selected parent while holding the existing selection lock.  Workflow
//! adjudication and basis policy remain the caller's responsibility; the one
//! lifecycle decision here is whether a selected parent is already finished.
//!
//! File publication uses exclusive writes, atomic replacement and caught-error
//! rollback, without forced disk flushes. Two pointer renames are not atomic across
//! SIGKILL or power loss.  This module owns no production dispatch, workflow
//! adjudication, basis decision, ledger, Binding, CallId, Receipt, or effect.

use crate::work_selection::Selection;
use crate::{checkpoint_format, checkpoint_workflow};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
pub mod generation;
mod management;
mod relocation;
pub(crate) use relocation::default_relocation_fence;
pub use relocation::{apply_relocation, preview_relocation};
pub mod project;
mod query_read;
pub mod repo_task;
#[cfg(test)]
pub(crate) use query_read::read_task_chain;
pub(crate) use query_read::{read_task_chain_within, read_task_members};
mod transfer;
pub use management::query as management_query;
pub use transfer::{import_capsules, import_capsules_with_proofs, read_verified_raw};
pub(crate) use transfer::{registration_proofs_for_transfer, validate_import_proofs};

const POINTER_SCHEMA: &str = "cord-plg-workspace-checkpoint-pointer/v1";
const CAPSULE_SCHEMA: &str = "cord-plg-workspace-checkpoint/v3";
const SCOPE_VERSION: &str = "v1";
const LOCK_NAME: &str = ".selection-scope-v1.lock";
const MAX_POINTER_BYTES: u64 = 16 * 1024;
const MAX_CAPSULE_BYTES: u64 = 16 * 1024 * 1024;
// Preserve the old admitted serialized-byte envelope (depths 0..=128, each
// at most 16 MiB), not its accidental limit on normal save count. This bounds
// one traversal's bytes, not CPU time, filesystem operations, or a full request.
const MAX_LINEAGE_BYTES: u64 = 129 * MAX_CAPSULE_BYTES;
/// One place for the task-history walk limits (design §十二 A2): the node and
/// byte budgets that every whole-chain reader and membership walk shares, and the
/// report's own complete-history admission. These bound strict walks; the
/// write-time fold (B) is what makes normal reads independent of them.
pub(crate) const TASK_HISTORY_NODES: usize = 8192;
pub(crate) const TASK_HISTORY_BYTES: u64 = 512 << 20;
pub(crate) const TASK_REPORT_NODES: usize = 8000;
// A scope miss may inspect old v1 selection pointers to distinguish a genuinely
// new workspace from the same physical checkout after its root fingerprint was
// rewritten.  Keep that exceptional path bounded; an exhausted budget is a
// refusal, never evidence that no prior selection exists.
const MAX_SCOPE_SCAN_ENTRIES: usize = 4096;
const MAX_SCOPE_SCAN_BYTES: u64 = MAX_LINEAGE_BYTES;

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Deterministic fault points used by differential and rollback tests.
///
/// Faults are explicit parameters rather than environment-controlled behavior,
/// so production callers cannot accidentally enable them through ambient state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fault {
    None,
    AfterCapsule,
    AfterScoped,
    /// Inject the same post-scoped publication error as `AfterScoped`, then
    /// make the scoped restore fail before it can change the pointer.  This is
    /// a workshop-only proof that rollback failure retains the referenced new
    /// immutable object and is surfaced explicitly.
    AfterScopedRollbackFailure,
    AfterLegacy,
}

#[derive(Clone, Copy)]
enum PublishKind<'a> {
    Default(Option<&'a str>),
    CreatedTask,
    NewWork(&'a str),
    RegisteredFresh(&'a str),
    /// The Owner's explicit new work in a workspace whose earlier selection
    /// belongs to another identity at the same place (`start --fresh` after a
    /// root rewrite). Only when nothing is selected for this identity yet.
    Acknowledged,
    /// The same continuation carried to this place's current repository
    /// identity (`migrate_identity`): a copy of the parent whose only change
    /// is the repository fingerprint, recorded as a resume of it.
    Rotate(&'a str),
}

impl<'a> PublishKind<'a> {
    fn expected(self) -> Option<&'a str> {
        match self {
            Self::Default(expected) => expected,
            Self::NewWork(expected) | Self::RegisteredFresh(expected) => Some(expected),
            Self::Acknowledged => None,
            Self::CreatedTask => None,
            Self::Rotate(parent) => Some(parent),
        }
    }
}

#[derive(Debug)]
struct PointerRecord {
    raw: Vec<u8>,
    digest: String,
    capsule: Value,
    // Read location only: never serialized back into a persisted pointer.
    read_path: PathBuf,
    /// A record in a retired format (v1 capsule, fresh-selection marker):
    /// `capsule` is its raw object. Never continued; only replaced by new work.
    retired: bool,
}

struct SelectionLock {
    file: File,
}

impl Drop for SelectionLock {
    fn drop(&mut self) {
        // Unlock errors cannot be reported from Drop.  Closing the descriptor
        // releases the lock even if the explicit unlock is interrupted.
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

/// Publish one immutable, already-prepared v3 continuation and advance this
/// workspace's scoped pointer.  The legacy pointer is mirrored only when it is
/// absent or already belongs to the same stable workspace identity.
pub fn publish(
    prefix: &Path,
    raw: &[u8],
    expected: Option<&str>,
    fault: Fault,
) -> Result<Value, String> {
    publish_inner(
        prefix,
        raw,
        PublishKind::Default(expected),
        fault,
        MAX_LINEAGE_BYTES,
    )
}

/// After a publication error whose own rollback failed, the outcome is not
/// known from the error: read the task's current pointer again. The candidate
/// is current: it was published (returned as a normal result, marked
/// `reconciled`). The expected parent (or nothing, for a first save) is still
/// current: not applied, safe to retry (`publication_not_applied`). Anything
/// else: another save won (`checkpoint_conflict`). Never re-applies, never
/// overwrites. (Step 2 measurement, codex 10-27 §3.3.)
pub fn reconcile_publication(
    prefix: &Path,
    raw: &[u8],
    expected: Option<&str>,
) -> Result<Value, String> {
    let prefix = trusted_prefix(prefix)?;
    let root = prefix.join("workspace-checkpoints");
    let capsule = checkpoint_format::parse_capsule(raw)?;
    let scope = capsule_scope(&capsule)?;
    let digest = checkpoint_format::digest(raw);
    let current = load_optional_pointer(&root, &scope_pointer_path(&root, &scope, false)?)?;
    match current {
        Some(record) if record.digest == digest => {
            let capsule_path = root
                .join(digest.trim_start_matches("sha256:"))
                .join("capsule.json");
            let parent_capsule = match capsule["lineage"]["parent_capsule_sha256"].as_str() {
                Some(parent) => read_verified_digest(&prefix, parent)?,
                None => Value::Null,
            };
            let mut result = json!({
                "capsule_path": path_text(&capsule_path)?,
                "capsule_sha256": digest,
                "workspace": capsule_identity(&capsule)?.get("workspace").cloned().unwrap_or(Value::Null),
                "summary": capsule.get("summary").cloned().unwrap_or(Value::Null),
                "parent_capsule": parent_capsule,
                "reconciled": "applied_after_rollback_failure",
            });
            if let Some(id) = Selection::from_value(&capsule)?.id() {
                result["work_id"] = json!(id);
            }
            Ok(result)
        }
        Some(record) if Some(record.digest.as_str()) == expected => {
            Err("publication_not_applied".into())
        }
        None if expected.is_none() => Err("publication_not_applied".into()),
        _ => Err("checkpoint_conflict".into()),
    }
}

/// Register a newly allocated explicit task through the same locked publisher.
pub(crate) fn publish_created_task(prefix: &Path, raw: &[u8]) -> Result<Value, String> {
    publish_inner(
        prefix,
        raw,
        PublishKind::CreatedTask,
        Fault::None,
        MAX_LINEAGE_BYTES,
    )
}

/// Publish the Owner's explicit new work where an earlier identity's selection
/// at the same place would otherwise refuse it (see `PublishKind::Acknowledged`).
/// The earlier selection is neither read as a parent nor changed.
pub fn publish_acknowledged(prefix: &Path, raw: &[u8], fault: Fault) -> Result<Value, String> {
    publish_inner(
        prefix,
        raw,
        PublishKind::Acknowledged,
        fault,
        MAX_LINEAGE_BYTES,
    )
}

pub(crate) fn publish_registered_fresh(
    prefix: &Path,
    raw: &[u8],
    expected: &str,
) -> Result<Value, String> {
    publish_inner(
        prefix,
        raw,
        PublishKind::RegisteredFresh(expected),
        Fault::None,
        MAX_LINEAGE_BYTES,
    )
}

/// The selection an earlier identity left at this workspace's place (same
/// paths, another repository fingerprint): its digest and read path.
pub fn mismatched_selection(
    prefix: &Path,
    identity: &Value,
) -> Result<Option<(String, PathBuf)>, String> {
    let prefix = trusted_prefix(prefix)?;
    let root = prefix.join("workspace-checkpoints");
    if !path_exists(&root)? {
        return Ok(None);
    }
    strict_dir(&root, Some(0o700))?;
    let _lock = acquire_selection_lock(&root)?;
    if let Some(legacy) = load_optional_pointer(&root, &root.join("active.json"))? {
        if !legacy.retired && record_has_mismatched_locality(&legacy, identity) {
            return Ok(Some((legacy.digest, legacy.read_path)));
        }
    }
    mismatched_locality_selection(&root, identity)
}

/// Publish an identity rotation (see `PublishKind::Rotate`).
fn publish_rotation(prefix: &Path, raw: &[u8], parent: &str) -> Result<Value, String> {
    publish_inner(
        prefix,
        raw,
        PublishKind::Rotate(parent),
        Fault::None,
        MAX_LINEAGE_BYTES,
    )
}

/// Every active, current-format selection at the physical place of `current`
/// under another repository fingerprint, except one already carried forward
/// by an identity rotation: (digest, capsule).
fn locality_records(root: &Path, current: &Value) -> Result<Vec<(String, Value)>, String> {
    let mut found = Vec::new();
    let mut all = Vec::new();
    if let Some(legacy) = load_optional_pointer(root, &root.join("active.json"))? {
        if !legacy.retired {
            let scope = capsule_scope(&legacy.capsule)?;
            let path = scope_pointer_path(root, &scope, false)?;
            let mut shadowed = false;
            if path_exists(&path)? {
                let (selected, raw) = load_pointer_head(root, &path, None)?;
                shadowed = relocation::shadows_legacy(root, &selected, &legacy)?;
                if let Some(claim) = repo_task::resolver::fence(root, &selected, &raw, &scope)? {
                    let chain = query_read::read_task_chain_within(
                        root.parent().ok_or("pointer_invalid")?,
                        claim.facts()["source_head"]
                            .as_str()
                            .ok_or("task_registration_invalid")?,
                        TASK_REPORT_NODES,
                        MAX_LINEAGE_BYTES,
                    )?;
                    shadowed = chain
                        .nodes
                        .iter()
                        .any(|(d, c)| d == &legacy.digest && c == &legacy.capsule);
                    if !shadowed {
                        return Err("task_registration_source_mismatch".into());
                    }
                }
            }
            if !shadowed {
                all.push((legacy.digest, legacy.capsule));
            }
        }
    }
    let version = root.join("selections").join(SCOPE_VERSION);
    if path_exists(&version)? {
        strict_dir(&version, Some(0o700))?;
        let mut entries = fs::read_dir(&version)
            .map_err(|e| format!("checkpoint_storage_unavailable: {e}"))?
            .take(MAX_SCOPE_SCAN_ENTRIES + 1)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("checkpoint_storage_unavailable: {e}"))?;
        if entries.len() > MAX_SCOPE_SCAN_ENTRIES {
            return Err("selection_scope_scan_too_large".into());
        }
        entries.sort_by_key(|e| e.file_name());
        let mut remaining = MAX_SCOPE_SCAN_BYTES;
        for entry in entries {
            crate::timing::count("selection.entries_enumerated", 1);
            let pointer = entry.path().join("active.json");
            if !path_exists(&pointer)? {
                continue;
            }
            let (record, _) = load_pointer_head(root, &pointer, Some(&mut remaining))?;
            if !record.retired {
                all.push((record.digest, record.capsule));
            }
        }
    }
    // An old active pointer remains pending even if a new selection already
    // resumes it. Publication and retirement have a crash window; filtering
    // that parent out here would make the repair branch unreachable.
    for (digest, capsule) in all {
        let Ok(saved) = capsule_identity(&capsule) else {
            continue;
        };
        if same_physical_locality(saved, current)
            && saved.get("repository_fingerprint") != current.get("repository_fingerprint")
            && !found.iter().any(|(d, _): &(String, Value)| *d == digest)
        {
            found.push((digest, capsule));
        }
    }
    // Registered heads belong to the common repository, while their capsule
    // keeps the original execution worktree. A management call from a sibling
    // must not mistake that independent location for a different task.
    for (digest, cap) in repo_task::rotation::records(root)? {
        let saved = capsule_identity(&cap)?;
        if saved["repository_common_dir"] == current["repository_common_dir"]
            && saved["repository_fingerprint"] != current["repository_fingerprint"]
            && !found.iter().any(|(d, _)| d == &digest)
        {
            found.push((digest, cap));
        }
    }

    Ok(found)
}

/// Selections at this place grouped by the earlier identity they were saved
/// under, keeping only identities whose recorded HEAD proves the repository
/// here is the same one (`git_basis::proves_same_repository`).
fn rotation_sources(root: &Path, current: &Value) -> Result<Vec<Vec<(String, Value)>>, String> {
    let workspace = Path::new(
        current["workspace"]
            .as_str()
            .ok_or_else(|| "capsule_identity_invalid".to_string())?,
    );
    let mut groups: Vec<(Value, Vec<(String, Value)>)> = Vec::new();
    for (digest, capsule) in locality_records(root, current)? {
        let fingerprint = capsule["workspace_identity"]["repository_fingerprint"].clone();
        match groups.iter_mut().find(|(f, _)| *f == fingerprint) {
            Some((_, members)) => members.push((digest, capsule)),
            None => groups.push((fingerprint, vec![(digest, capsule)])),
        }
    }
    let mut proven = Vec::new();
    for (_, members) in groups {
        let mut all_proven = true;
        for (_, capsule) in &members {
            let head = capsule["workspace_identity"]["head"].as_str().unwrap_or("");
            if !crate::git_basis::proves_same_repository(workspace, head)? {
                all_proven = false;
                break;
            }
        }
        if all_proven {
            proven.push(members);
        }
    }
    Ok(proven)
}

/// Why nothing is selected for `current` although this place has earlier
/// selections: the same repository under another fingerprint (recoverable by
/// `migrate_identity`), several such identities, or another repository.
fn drift_reason(root: &Path, current: &Value) -> String {
    match rotation_sources(root, current).map(|groups| groups.len()) {
        Ok(1) => "workspace_identity_rotated".into(),
        Ok(n) if n > 1 => "workspace_identity_ambiguous".into(),
        _ => "workspace_identity_drift".into(),
    }
}

/// Retire the earlier identity's pointer once its work continues under the
/// new one: the file is renamed beside it (`rotated-<digest>.json`), never
/// deleted, so the old selection stays inspectable and restorable.
fn retire_rotated_pointer(
    root: &Path,
    parent: &Value,
    digest: &str,
    target_scope: &str,
) -> Result<(), String> {
    let _lock = acquire_selection_lock(root)?;
    let path = scope_pointer_path(root, &capsule_scope(parent)?, false)?;
    let Some(record) = load_optional_pointer(root, &path)? else {
        return Ok(());
    };
    if record.digest != digest {
        return Err("checkpoint_conflict".into());
    }
    // Recheck the published target under the same lock as retirement, including
    // its full lineage. A concurrent save may advance it, but not replace it
    // with unrelated work. Repair the compatibility pointer too if publication
    // was interrupted before that pointer was updated.
    let target = load_optional_pointer(root, &scope_pointer_path(root, target_scope, false)?)?
        .ok_or("checkpoint_conflict")?;
    let prefix = root.parent().ok_or("pointer_invalid")?;
    if target.retired || !chain_contains(prefix, &target.digest, digest)? {
        return Err("checkpoint_conflict".into());
    }
    let legacy_path = root.join("active.json");
    if Selection::from_value(parent)? == Selection::Default
        && load_optional_pointer(root, &legacy_path)?.is_some_and(|legacy| legacy.digest == digest)
    {
        atomic_replace(&legacy_path, &target.raw, &mut false)?;
    }
    let retired = path.with_file_name(format!("rotated-{}.json", &digest[7..19]));
    fs::rename(&path, &retired).map_err(|e| format!("checkpoint_storage_unavailable: {e}"))?;
    check_dir(path.parent().ok_or("pointer_invalid")?)
}

/// Whether `ancestor` is on the primary lineage of `head` (bounded).
fn chain_contains(prefix: &Path, head: &str, ancestor: &str) -> Result<bool, String> {
    let mut current = head.to_owned();
    for _ in 0..TASK_HISTORY_NODES {
        if current == ancestor {
            return Ok(true);
        }
        let capsule = read_verified_digest(prefix, &current)?;
        match capsule["lineage"]["parent_capsule_sha256"].as_str() {
            Some(parent) => current = parent.to_owned(),
            None => return Ok(false),
        }
    }
    Ok(false)
}

/// Install the v1/v2 fingerprint choice for `git_basis`: a place whose
/// existing selections are under its v1 fingerprint, with none under v2,
/// keeps v1 until it is migrated. Read-only; any error chooses v2.
pub fn install_identity_resolver(prefix: &Path) {
    let prefix = prefix.to_path_buf();
    crate::git_basis::set_fingerprint_resolver(Box::new(move |v2: &Value, v1: &Value| {
        (|| -> Result<bool, String> {
            let root = trusted_prefix(&prefix)?.join("workspace-checkpoints");
            if !path_exists(&root)? {
                return Ok(false);
            }
            let has = |stable: &Value| -> Result<bool, String> {
                let world = checkpoint_format::stable_scope_digest(stable)?;
                let others = locality_records(
                    &root,
                    &json!({
                    "repository_common_dir": stable["repository_common_dir"],
                    "workspace": stable["workspace"],
                    "worktree_git_dir": stable["worktree_git_dir"],
                    "repository_fingerprint": null}),
                )?;
                Ok(others.iter().any(|(_, capsule)| {
                    capsule_identity(capsule)
                        .and_then(checkpoint_format::scope_digest)
                        .is_ok_and(|w| w == world)
                }))
            };
            Ok(!has(v2)? && has(v1)?)
        })()
        .unwrap_or(false)
    }));
}

/// Preview or apply carrying every selection at this place from the earlier
/// identity it was saved under to the repository's current (v2) identity.
/// Only one earlier identity, proven the same repository by its recorded
/// HEAD, is ever carried; nothing is guessed, nothing is deleted, and the
/// earlier capsules stay readable as the new ones' parents.
pub fn migrate_identity(prefix: &Path, workspace: &Path, apply: bool) -> Result<Value, String> {
    let _local = crate::git_basis::LocalHistoryRead::enter();
    let (target, legacy) = crate::git_basis::fingerprint_candidates(workspace)?;
    let prefix = trusted_prefix(prefix)?;
    let root = prefix.join("workspace-checkpoints");
    let world = checkpoint_format::stable_scope_digest(&target)?;
    let groups = {
        if !path_exists(&root)? {
            return Ok(
                json!({"command":"migrate_identity","result":"not_applicable",
                "reason":"nothing_recorded_here"}),
            );
        }
        let _lock = acquire_selection_lock(&root)?;
        rotation_sources(&root, &target)?
    };
    let sources = match groups.len() {
        0 => {
            let mut reply = json!({"command":"migrate_identity","result":"not_applicable",
                "reason":"no_earlier_identity_of_this_repository_here",
                "target_fingerprint":target["repository_fingerprint"]});
            let _lock = acquire_selection_lock(&root)?;
            let scan = management::relocation_sources(&root, &target, None)?;
            if let Some(refusal) = scan.refusal(None) {
                return Ok(refusal);
            }
            let candidates = scan.groups;
            let elsewhere: usize = candidates
                .iter()
                .filter(|group| group["repository_common_dir"] != target["repository_common_dir"])
                .filter_map(|group| group["members"].as_array())
                .map(Vec::len)
                .sum();
            if !candidates.is_empty() {
                reply = match candidates.as_slice() {
                    [g] if g["source_live"] == false && !apply => relocation::preview_groups(
                        &root,
                        &target,
                        Path::new(g["workspace"].as_str().ok_or("workspace_required")?),
                        &candidates,
                    )?,
                    [g] if g["source_live"] == true => {
                        json!({"command":"migrate_identity","result":"failed","reason":"relocation_source_required"})
                    }
                    [_] => {
                        json!({"command":"migrate_identity","result":"failed","reason":"relocation_requires_reviewed_plan"})
                    }
                    _ => {
                        json!({"command":"migrate_identity","result":"failed","reason":"workspace_identity_ambiguous"})
                    }
                }
            }
            reply["shared_history_elsewhere"] = json!(elsewhere);
            reply["relocation_sources"] = json!(candidates);
            let incomplete = management::incomplete_relocations(&root, &target)?;
            if !incomplete.is_empty() {
                reply["incomplete_relocations"] = json!(incomplete)
            }
            return Ok(reply);
        }
        1 => groups.into_iter().next().unwrap(),
        _ => return Err("workspace_identity_ambiguous".into()),
    };
    let mut items = Vec::new();
    for (digest, capsule) in &sources {
        let work = Selection::from_value(capsule)?;
        items.push(json!({"work_id": work.id(), "capsule_sha256": digest,
            "head": capsule["workspace_identity"]["head"],
            "from_fingerprint": capsule["workspace_identity"]["repository_fingerprint"],
            "to_fingerprint": target["repository_fingerprint"],
            "same_repository_proof": "recorded HEAD present; its roots are this repository's"}));
    }
    let mut result = json!({"command":"migrate_identity", "applied": apply,
        "target_world": world, "legacy_fingerprint": legacy.as_ref().map(|l| l["repository_fingerprint"].clone()),
        "items": items});
    if !apply {
        result["result"] = json!("preview");
        return Ok(result);
    }
    let mut published = Vec::new();
    // Explicit tasks first, so a default continuation never resumes into a
    // world where its tasks are still missing.
    let mut ordered: Vec<&(String, Value)> = sources.iter().collect();
    ordered.sort_by_key(|(_, capsule)| capsule.get("work_id").is_none());
    for (digest, parent) in ordered {
        let work = Selection::from_value(parent)?;
        if parent.get("task_address").is_some() {
            let reply = repo_task::rotation::publish(
                &prefix,
                workspace,
                digest,
                &target["repository_fingerprint"],
                repo_task::source::publication::Fault::None,
            )?;
            published.push(reply["capsule_sha256"].clone());
            continue;
        }
        let target_scope = work.scope(&world)?;
        let existing =
            load_optional_pointer(&root, &scope_pointer_path(&root, &target_scope, false)?)?;
        if let Some(existing) = existing {
            // An interrupted earlier run: the work already continues here.
            if chain_contains(&prefix, &existing.digest, digest)? {
                retire_rotated_pointer(&root, parent, digest, &target_scope)?;
                published.push(json!({"repaired": digest}));
                continue;
            }
            return Err("checkpoint_conflict".into());
        }
        let mut child = parent.clone();
        child["workspace_identity"]["repository_fingerprint"] =
            target["repository_fingerprint"].clone();
        child["lineage"] = json!({"kind":"resume", "parent_capsule_sha256": digest,
            "parent_head": parent["workspace_identity"]["head"]});
        let mut raw = checkpoint_format::python_json(&child, false, false)?;
        raw.push(b'\n');
        checkpoint_format::parse_capsule(&raw)?;
        let reply = publish_rotation(&prefix, &raw, digest)?;
        retire_rotated_pointer(&root, parent, digest, &target_scope)?;
        published.push(reply["capsule_sha256"].clone());
    }
    result["result"] = json!("pass");
    result["published"] = json!(published);
    Ok(result)
}

/// Publish independent new work over one selected, finished continuation.
///
/// The expected digest and finished predicate are both rechecked while holding
/// the same selection lock used by ordinary publication.  The finished capsule
/// remains content-addressed and readable, but it is deliberately not returned
/// as `parent_capsule`: independent work has no inherited ledger delta.
pub fn publish_new_work(
    prefix: &Path,
    raw: &[u8],
    expected: &str,
    fault: Fault,
) -> Result<Value, String> {
    publish_inner(
        prefix,
        raw,
        PublishKind::NewWork(expected),
        fault,
        MAX_LINEAGE_BYTES,
    )
}

fn publish_inner(
    prefix: &Path,
    raw: &[u8],
    kind: PublishKind<'_>,
    fault: Fault,
    lineage_byte_budget: u64,
) -> Result<Value, String> {
    let prefix = trusted_prefix(prefix)?;
    crate::session_sqlite::ensure_file_store(&prefix)?;
    if raw.len() as u64 > MAX_CAPSULE_BYTES {
        return Err("capsule_too_large".into());
    }
    let capsule = checkpoint_format::parse_capsule(raw)?;
    require_supported_capsule(&capsule)?;
    let registered = capsule.get("task_address").is_some();
    let identity = capsule_identity(&capsule)?;
    let work = Selection::from_value(&capsule)?;
    let scope = work.scope(&checkpoint_format::scope_digest(identity)?)?;
    let digest = checkpoint_format::digest(raw);
    require_digest(&digest)?;
    if let Some(value) = kind.expected() {
        require_digest(value)?;
    }

    let root = prefix.join("workspace-checkpoints");
    ensure_private_dir(&root)?;
    if work != Selection::Default {
        // Before the lock: fork/join admission below then needs no chain walk.
        generation::warm(&prefix, &capsule);
    }
    let _lock = acquire_selection_lock(&root)?;

    // Validate every visible pointer before mutating anything.  The scoped
    // pointer is authoritative for this workspace; the legacy pointer is only
    // a compatibility sticky note, but malformed legacy state still fails
    // closed before an independent workspace publishes.
    let repository_path = repo_task::resolver::head_path(&root, identity, work)?;
    if registered {
        let claim = repo_task::resolver::node_claim(&root, &capsule)?;
        if repository_path.as_ref() != Some(&root.join(claim.head_path())) {
            return Err("task_registration_selection_missing".into());
        }
        if !matches!(kind, PublishKind::Default(_)) {
            return Err("task_registration_operation_unsupported".into());
        }
    } else if repository_path.is_some() {
        // A legacy composer cannot create a shadow selection beside the
        // repository head, even if it supplies the same explicit id.
        return Err("task_registration_address_required".into());
    }
    let scoped_path = match repository_path {
        Some(path) => path,
        None => scope_pointer_path(&root, &scope, false)?,
    };
    let scoped = if registered {
        repo_task::resolver::read(&root, identity, work, true)?
    } else {
        load_optional_pointer(&root, &scoped_path)?
    };
    if let Some(record) = &scoped {
        if !registered && record_scope(record)?.as_deref() != Some(scope.as_str()) {
            if !matches!(kind, PublishKind::RegisteredFresh(_)) {
                return Err("scoped_pointer_identity_mismatch".into());
            }
            // The one explicit fresh operation is checked below under this
            // same lock. Ordinary saves cannot use the exception.
        }
    }
    let legacy_path = root.join("active.json");
    let legacy = if work == Selection::Default {
        load_optional_pointer(&root, &legacy_path)?
    } else {
        None
    };
    let legacy_owned = match &legacy {
        Some(record) => legacy_owned(record, &scope, identity)?,
        None => false,
    };

    let selected = scoped
        .as_ref()
        .or(if legacy_owned { legacy.as_ref() } else { None });
    if work.id().is_some()
        && selected.is_none()
        && !matches!(kind, PublishKind::CreatedTask | PublishKind::Rotate(_))
    {
        return Err("work_id_unknown".into());
    }
    if work == Selection::Default
        && selected.is_none()
        && !matches!(kind, PublishKind::Acknowledged | PublishKind::Rotate(_))
    {
        if legacy
            .as_ref()
            .is_some_and(|record| record_has_mismatched_locality(record, identity))
            || has_mismatched_locality_selection(&root, identity)?
        {
            return Err(drift_reason(&root, identity));
        }
    }
    let parent_capsule = match kind {
        PublishKind::CreatedTask => {
            if work.id().is_none() {
                return Err("work_id_required".into());
            }
            if selected.is_some() {
                return Err("work_id_exists".into());
            }
            if !matches!(capsule["lineage"]["kind"].as_str(), Some("fork" | "adopt")) {
                validate_compare_and_swap(&root, &capsule, &scope, None, None)?;
            }
            Value::Null
        }
        PublishKind::Default(expected) => {
            if selected.is_some_and(|record| record.retired) {
                return Err(CHECKPOINT_FORMAT_RETIRED.into());
            }
            validate_compare_and_swap(&root, &capsule, &scope, selected, expected)?;
            selected
                .map(|record| record.capsule.clone())
                .unwrap_or(Value::Null)
        }
        PublishKind::NewWork(expected) => {
            if work.id().is_some() {
                return Err("work_closed".into());
            }
            validate_new_work_compare_and_swap(&prefix, &capsule, &scope, selected, expected)?;
            Value::Null
        }
        PublishKind::RegisteredFresh(expected) => {
            if work != Selection::Default
                || capsule["lineage"]["kind"] != "independent"
                || capsule.get("task_address").is_some()
                || capsule.get("structure").is_some()
                || capsule.get("project_ref").is_some()
                || capsule.get("workflow").is_some()
                || capsule["fields"]
                    .as_object()
                    .is_none_or(|fields| fields.values().any(|v| v["state"] != "unknown"))
            {
                return Err("task_registration_fresh_invalid".into());
            }
            let record = selected.ok_or("checkpoint_conflict")?;
            if record.digest != expected {
                return Err("checkpoint_conflict".into());
            }
            if record.capsule.get("relocation_plan").is_some() {
                relocation::verify_published_default(&root, identity, record, &scoped_path)?;
            } else {
                let (_, marker) = load_pointer_head(&root, &scoped_path, None)?;
                let claim = repo_task::resolver::fence(&root, record, &marker, &scope)?
                    .ok_or("task_registration_fresh_invalid")?;
                let id = claim.facts()["work_id"]
                    .as_str()
                    .ok_or("task_registration_invalid")?;
                let head = repo_task::resolver::read(&root, identity, Selection::Work(id), true)?
                    .ok_or("task_registration_pending:recover_registration")?;
                repo_task::resolver::original_claim(&root, &head.capsule, Some(claim.digest()))?;
            }
            Value::Null
        }
        PublishKind::Acknowledged => {
            if selected.is_some() || capsule["lineage"]["kind"] != "independent" {
                return Err("checkpoint_conflict".into());
            }
            Value::Null
        }
        PublishKind::Rotate(parent_digest) => {
            if selected.is_some() {
                return Err("checkpoint_conflict".into());
            }
            if capsule["lineage"]["kind"] != "resume"
                || capsule["lineage"]["parent_capsule_sha256"].as_str() != Some(parent_digest)
            {
                return Err("checkpoint_lineage_mismatch".into());
            }
            let parent = read_verified_digest(&prefix, parent_digest)?;
            if !is_rotation_copy(&parent, &capsule) {
                return Err("identity_rotation_not_a_copy".into());
            }
            let source = load_optional_pointer(
                &root,
                &scope_pointer_path(&root, &capsule_scope(&parent)?, false)?,
            )?;
            if !source.is_some_and(|record| !record.retired && record.digest == parent_digest) {
                return Err("checkpoint_conflict".into());
            }
            parent
        }
    };

    // The new object is validated with its edge to the parent while the same
    // flock protects the optimistic compare-and-swap.
    validate_lineage_matching(
        &root,
        &capsule,
        raw,
        &digest,
        lineage_byte_budget,
        None,
        Some(1),
        None,
    )?;

    // One lock covers primary CAS and cross-task current/closure admission.
    crate::task_fork_join::check_publication(&prefix, &capsule)?;
    let pointer_raw = pointer_bytes(&root, &digest)?;
    let mut created_capsule = false;
    let mut created_entry = false;
    let mut created_scope_dirs = Vec::new();
    let mut scoped_changed = false;
    let mut legacy_changed = false;

    let operation = (|| -> Result<(), String> {
        let entry = root.join(digest.trim_start_matches("sha256:"));
        created_entry = ensure_private_dir(&entry)?;
        let capsule_path = entry.join("capsule.json");
        if path_exists(&capsule_path)? {
            let existing = read_private_file(&capsule_path, MAX_CAPSULE_BYTES)?;
            if existing != raw {
                return Err("capsule_conflict".into());
            }
        } else {
            write_exclusive(&capsule_path, raw)?;
            created_capsule = true;
            check_dir(&entry)?;
            check_dir(&root)?;
        }

        inject(fault, Fault::AfterCapsule)?;

        let publication_path = if registered {
            scoped_path.clone()
        } else {
            scope_pointer_path_create(&root, &scope, &mut created_scope_dirs)?
        };
        atomic_replace(&publication_path, &pointer_raw, &mut scoped_changed)?;
        inject(fault, Fault::AfterScoped)?;

        let legacy_rotated = match (kind, &legacy) {
            (PublishKind::Rotate(parent), Some(record)) => record.digest == parent,
            _ => false,
        };
        if work == Selection::Default && (legacy.is_none() || legacy_owned || legacy_rotated) {
            atomic_replace(&legacy_path, &pointer_raw, &mut legacy_changed)?;
        }
        inject(fault, Fault::AfterLegacy)?;
        Ok(())
    })();

    if let Err(original) = operation {
        let mut rollback_error = None;

        if legacy_changed {
            if let Err(error) = restore_pointer(
                &legacy_path,
                legacy.as_ref().map(|record| record.raw.as_slice()),
                &pointer_raw,
            ) {
                rollback_error = Some(error);
            }
        }
        if scoped_changed {
            if fault == Fault::AfterScopedRollbackFailure {
                if rollback_error.is_none() {
                    rollback_error = Some("injected_scoped_restore_failure".into());
                }
            } else {
                if let Err(error) = restore_pointer(
                    &scoped_path,
                    scoped.as_ref().map(|record| record.raw.as_slice()),
                    &pointer_raw,
                ) {
                    if rollback_error.is_none() {
                        rollback_error = Some(error);
                    }
                }
            }
        }

        // A new immutable object may be removed only after every changed
        // pointer is known to have rolled back.  If pointer rollback failed,
        // the object is retained because a surviving pointer may reference it.
        if rollback_error.is_none() {
            if created_capsule {
                let entry = root.join(digest.trim_start_matches("sha256:"));
                let capsule_path = entry.join("capsule.json");
                match read_private_file(&capsule_path, MAX_CAPSULE_BYTES) {
                    Ok(bytes) if bytes == raw => {
                        if let Err(error) = remove_file_checked(&capsule_path) {
                            rollback_error = Some(error);
                        }
                    }
                    Ok(_) => rollback_error = Some("rollback_capsule_changed".into()),
                    Err(error) => rollback_error = Some(error),
                }
                if rollback_error.is_none() && created_entry {
                    if let Err(error) = remove_empty_dir_checked(&entry) {
                        rollback_error = Some(error);
                    }
                }
            }
            if rollback_error.is_none() {
                for directory in created_scope_dirs.iter().rev() {
                    if let Err(error) = remove_empty_dir_checked(directory) {
                        rollback_error = Some(error);
                        break;
                    }
                }
            }
        }

        if let Some(error) = rollback_error {
            return Err(format!(
                "selection_pointer_rollback_failed: {original}; rollback_failed: {error}"
            ));
        }
        return Err(original);
    }

    generation::published(&prefix, &digest, &capsule, raw.len() as u64);

    let capsule_path = root
        .join(digest.trim_start_matches("sha256:"))
        .join("capsule.json");
    let workspace = identity
        .get("workspace")
        .cloned()
        .ok_or_else(|| "capsule_identity_invalid".to_string())?;
    let summary = capsule
        .get("summary")
        .cloned()
        .ok_or_else(|| "capsule_schema".to_string())?;
    let mut result = json!({
        "capsule_path": path_text(&capsule_path)?,
        "capsule_sha256": digest,
        "workspace": workspace,
        "summary": summary,
        "parent_capsule": parent_capsule,
    });
    if let Some(id) = work.id() {
        result["work_id"] = json!(id);
    }
    Ok(result)
}

/// Read the selected v3 continuation for `identity`, validating the pointer,
/// exact capsule digest, complete lineage, modes, and path containment under the
/// existing selection flock.  The returned value is the capsule only.
pub fn read_selected(prefix: &Path, identity: &Value) -> Result<Option<Value>, String> {
    Ok(read_selected_snapshot(prefix, identity)?.map(|snapshot| snapshot["capsule"].clone()))
}

/// Capture the verified parent and its original byte digest together. Never
/// reserialize a parent to infer its identity; formatting is part of its hash.
/// Work selected in a retired format is refused (`checkpoint_format_retired`).
pub fn read_selected_snapshot(prefix: &Path, identity: &Value) -> Result<Option<Value>, String> {
    read_selected_snapshot_for_work(prefix, identity, Selection::Default)
}

pub fn read_selected_snapshot_for_work(
    prefix: &Path,
    identity: &Value,
    work: Selection<'_>,
) -> Result<Option<Value>, String> {
    refuse_retired(read_selected_snapshot_allow_retired_for_work(
        prefix, identity, work,
    )?)
}

/// As `read_selected_snapshot`, but a retired selection is returned (with
/// `"retired": true` and its raw object as `capsule`) for the two callers that
/// may replace it: explicit new work (`start --fresh`) and a save.
pub fn read_selected_snapshot_allow_retired(
    prefix: &Path,
    identity: &Value,
) -> Result<Option<Value>, String> {
    read_selected_snapshot_allow_retired_for_work(prefix, identity, Selection::Default)
}

pub fn read_selected_snapshot_allow_retired_for_work(
    prefix: &Path,
    identity: &Value,
    work: Selection<'_>,
) -> Result<Option<Value>, String> {
    let scope = work.scope(&checkpoint_format::scope_digest(identity)?)?;
    read_selected_scope(prefix, &scope, identity, work)
}

/// Observe through a read-only mount, holding the existing selection lock.
/// Missing or altered locks fail; this never creates or chmods store material.
pub fn read_selected_snapshot_readonly_for_work(
    prefix: &Path,
    identity: &Value,
    work: Selection<'_>,
) -> Result<Option<Value>, String> {
    let lock = read_selection_lock(prefix, None)?;
    read_selected_snapshot_locked_for_work(prefix, identity, work, &lock)
}

/// A trusted business adapter can retain the same open-file description until
/// its effect and world publication end. Closing our duplicate must NOT unlock
/// the parent's descriptor (unlike SelectionLock's explicit LOCK_UN).
pub(crate) struct ReadSelectionLock(File);

pub(crate) fn read_selection_lock(
    prefix: &Path,
    inherited: Option<RawFd>,
) -> Result<ReadSelectionLock, String> {
    let prefix = trusted_prefix(prefix)?;
    let root = prefix.join("workspace-checkpoints");
    strict_dir(&root, Some(0o700))?;
    let path = root.join(LOCK_NAME);
    let file = if let Some(fd) = inherited {
        if fd < 3 {
            return Err("checkpoint_lock_fd_invalid".into());
        }
        let duplicate = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
        if duplicate < 0 {
            return Err("checkpoint_lock_fd_invalid".into());
        }
        unsafe { File::from_raw_fd(duplicate) }
    } else {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
            .map_err(|e| format!("checkpoint_lock_unavailable: {e}"))?
    };
    validate_open_regular(&path, &file, 0o600)?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(format!(
            "checkpoint_lock_unavailable: {}",
            std::io::Error::last_os_error()
        ));
    }
    validate_open_regular(&path, &file, 0o600)?;
    Ok(ReadSelectionLock(file))
}

pub(crate) fn read_selected_snapshot_locked_for_work(
    prefix: &Path,
    identity: &Value,
    work: Selection<'_>,
    lock: &ReadSelectionLock,
) -> Result<Option<Value>, String> {
    let prefix = trusted_prefix(prefix)?;
    let root = prefix.join("workspace-checkpoints");
    strict_dir(&root, Some(0o700))?;
    validate_open_regular(&root.join(LOCK_NAME), &lock.0, 0o600)?;
    let scope = work.scope(&checkpoint_format::scope_digest(identity)?)?;
    refuse_retired(read_selected_scope_observed(
        &prefix, &scope, identity, work, false,
    )?)
}

/// Registration preparation only: capture the current selection under the
/// existing lock, deferring all parent reads to the complete chain reader
/// outside it. This result cannot authorize a continuation or publication.
fn read_registration_source_head_locked(
    prefix: &Path,
    identity: &Value,
    work: Selection<'_>,
    lock: &ReadSelectionLock,
) -> Result<Option<Value>, String> {
    let prefix = trusted_prefix(prefix)?;
    let root = prefix.join("workspace-checkpoints");
    strict_dir(&root, Some(0o700))?;
    validate_open_regular(&root.join(LOCK_NAME), &lock.0, 0o600)?;
    let scope = work.scope(&checkpoint_format::scope_digest(identity)?)?;
    refuse_retired(read_selected_scope_observed_with_parents(
        &prefix, &scope, identity, work, false, false,
    )?)
}

/// The task structure of the capsule selected for `stable` (and `work`), read
/// for a decision: the pointer and that one capsule (digest checked), not the
/// lineage. No lock: pointers are replaced atomically. None when nothing is
/// selected, the selection is retired or belongs elsewhere, or it carries no
/// structure.
pub fn selected_structure(
    prefix: &Path,
    stable: &Value,
    work: Selection<'_>,
) -> Result<Option<Value>, String> {
    selected_structure_with(prefix, stable, work, None)
}

/// As `selected_structure`, also filling `experience` from the same capsule.
pub fn selected_structure_with(
    prefix: &Path,
    stable: &Value,
    work: Selection<'_>,
    experience: Option<&mut Value>,
) -> Result<Option<Value>, String> {
    let Some(capsule) = selected_capsule_light(prefix, stable, work)? else {
        return Ok(None);
    };
    // Step 4d: the task's recorded experience rides on the same light read.
    if let Some(slot) = experience {
        *slot = capsule.get("experience").cloned().unwrap_or(Value::Null);
    }
    // A selected task without a structure yet is `Some(null)`; no task is `None`.
    Ok(Some(
        capsule.get("structure").cloned().unwrap_or(Value::Null),
    ))
}

/// The selected capsule on the same light read as `selected_structure`, for a
/// caller that needs several of its parts (structure, experience, project
/// reference) from one read.
pub fn selected_capsule_light(
    prefix: &Path,
    stable: &Value,
    work: Selection<'_>,
) -> Result<Option<Value>, String> {
    let root = trusted_prefix(prefix)?.join("workspace-checkpoints");
    if let Some(record) = repo_task::resolver::read(&root, stable, work, false)? {
        return Ok(Some(record.capsule));
    }
    let scope = work.scope(&checkpoint_format::stable_scope_digest(stable)?)?;
    let path = scope_pointer_path(&root, &scope, false)?;
    if !path_exists(&path)? {
        return Ok(None);
    }
    let (record, _) = load_pointer_head(&root, &path, None)?;
    if record.retired || record_scope(&record)?.as_deref() != Some(scope.as_str()) {
        return Ok(None);
    }
    Ok(Some(record.capsule))
}

/// Same pointer/digest/lineage validation, without requiring a dirty-file scan
/// from callers that only need admission, not a basis claim.
pub fn read_selected_for_scope(prefix: &Path, stable: &Value) -> Result<Option<Value>, String> {
    read_selected_for_scope_for_work(prefix, stable, Selection::Default)
}

pub fn read_selected_for_scope_for_work(
    prefix: &Path,
    stable: &Value,
    work: Selection<'_>,
) -> Result<Option<Value>, String> {
    let _timing = crate::timing::span("store.read_selected");
    let scope = work.scope(&checkpoint_format::stable_scope_digest(stable)?)?;
    refuse_retired(read_selected_scope(prefix, &scope, stable, work)?)
}

pub(crate) fn read_report_snapshot(
    prefix: &Path,
    stable: &Value,
    work: Selection<'_>,
) -> Result<Option<Value>, String> {
    if work.id().is_some() {
        let root = trusted_prefix(prefix)?.join("workspace-checkpoints");
        if path_exists(&root.join(LOCK_NAME))? {
            let _timing = crate::timing::span("store.read_selected");
            return read_selected_scope_readonly(prefix, stable, work);
        }
    }
    read_selected_for_scope_for_work(prefix, stable, work)
}

/// Scope lookup for diagnostics: reuse validation without creating/chmodding
/// a lock or recovering a selection pointer.
pub(crate) fn read_selected_scope_readonly(
    prefix: &Path,
    stable: &Value,
    work: Selection<'_>,
) -> Result<Option<Value>, String> {
    let _lock = read_selection_lock(prefix, None)?;
    let scope = work.scope(&checkpoint_format::stable_scope_digest(stable)?)?;
    refuse_retired(read_selected_scope_observed(
        prefix, &scope, stable, work, false,
    )?)
}

/// Bounded read-only peers for explicit-task overlap notices, never selection.
pub fn other_work_snapshots(
    prefix: &Path,
    identity: &Value,
    work: Selection<'_>,
) -> Result<Vec<Value>, String> {
    let mut remaining = MAX_SCOPE_SCAN_BYTES;
    other_work_snapshots_within(prefix, identity, work, &mut remaining, true)
}

pub(crate) fn other_work_snapshots_within(
    prefix: &Path,
    identity: &Value,
    work: Selection<'_>,
    remaining: &mut u64,
    parents: bool,
) -> Result<Vec<Value>, String> {
    let _timing = crate::timing::span("store.other_work_snapshots");
    if work == Selection::Default {
        return Ok(vec![]);
    }
    Selection::parse(work.id())?;
    let world = checkpoint_format::scope_digest(identity)?;
    let root = trusted_prefix(prefix)?.join("workspace-checkpoints");
    let mut peers = repo_task::resolver::peers(&root, identity, work, remaining, parents)?;
    if repo_task::resolver::head_path(&root, identity, work)?.is_some() {
        return Ok(peers);
    }
    let directory = root.join("selections").join(SCOPE_VERSION);
    if !path_exists(&directory)? {
        return Ok(peers);
    }
    strict_dir(&directory, Some(0o700))?;
    let mut entries = fs::read_dir(&directory)
        .map_err(|e| format!("checkpoint_storage_unavailable:{e}"))?
        .take(MAX_SCOPE_SCAN_ENTRIES + 1)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("checkpoint_storage_unavailable:{e}"))?;
    if entries.len() > MAX_SCOPE_SCAN_ENTRIES {
        return Err("selection_scope_scan_too_large".into());
    }
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        crate::timing::count("selection.entries_enumerated", 1);
        strict_dir(&entry.path(), Some(0o700))?;
        let pointer = entry.path().join("active.json");
        if !path_exists(&pointer)? {
            continue;
        }
        let (record, raw) = load_pointer_head(&root, &pointer, Some(remaining))?;
        if record.retired {
            continue;
        }
        let other = Selection::from_value(&record.capsule)?;
        if other == Selection::Default
            || other == work
            || checkpoint_format::scope_digest(capsule_identity(&record.capsule)?)? != world
        {
            continue;
        }
        if entry.file_name().to_str() != Some(capsule_scope(&record.capsule)?.as_str()) {
            return Err("scoped_pointer_identity_mismatch".into());
        }
        if parents {
            validate_capsule_and_parents(&root, &record.capsule, &raw, &record.digest)?;
        }
        peers.push(json!({"capsule":record.capsule,"digest":record.digest}));
    }
    Ok(peers)
}

/// Cold registration's peer-set coverage, not an index or content audit.
fn registration_selection_coverage(prefix: &Path) -> Result<Value, String> {
    fn stamp(path: &Path, directory: bool) -> Result<Value, String> {
        if !path_exists(path)? {
            return Ok(Value::Null);
        }
        if directory {
            strict_dir(path, Some(0o700))?;
        }
        let m = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
        if m.file_type().is_symlink() || (!directory && !m.is_file()) {
            return Err("pointer_invalid".into());
        }
        Ok(json!([
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec()
        ]))
    }
    let root = prefix.join("workspace-checkpoints").join("selections");
    let version = root.join(SCOPE_VERSION);
    let mut rows = vec![
        json!(["root", stamp(&root, true)?]),
        json!(["version", stamp(&version, true)?]),
    ];
    if !path_exists(&version)? {
        return Ok(json!(rows));
    }
    let mut entries = fs::read_dir(&version)
        .map_err(|e| e.to_string())?
        .take(MAX_SCOPE_SCAN_ENTRIES + 1)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    if entries.len() > MAX_SCOPE_SCAN_ENTRIES {
        return Err("selection_scope_scan_too_large".into());
    }
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        rows.push(json!([
            path_text(&e.path())?,
            stamp(&e.path(), true)?,
            stamp(&e.path().join("active.json"), false)?
        ]));
    }
    Ok(json!(rows))
}

pub fn relocated_registered_task(reason: &str) -> Option<(String, String)> {
    serde_json::from_str(reason.strip_prefix("task_relocated_registered:")?).ok()
}

fn relocated_reason(destination: &Value) -> Result<String, String> {
    Ok(format!(
        "task_relocated:{}",
        destination.as_str().ok_or("relocation_plan_invalid")?
    ))
}

fn refuse_retired(snapshot: Option<Value>) -> Result<Option<Value>, String> {
    match snapshot {
        Some(s) if s["retired"] == true && s["capsule"].get("relocation_plan").is_some() => {
            Err(relocated_reason(&s["capsule"]["destination"])?)
        }
        Some(s) if s["retired"] == true => Err(CHECKPOINT_FORMAT_RETIRED.into()),
        other => Ok(other),
    }
}

fn read_selected_scope(
    prefix: &Path,
    scope: &str,
    identity: &Value,
    work: Selection<'_>,
) -> Result<Option<Value>, String> {
    read_selected_scope_observed(prefix, scope, identity, work, true)
}

fn read_selected_scope_observed(
    prefix: &Path,
    scope: &str,
    identity: &Value,
    work: Selection<'_>,
    lock: bool,
) -> Result<Option<Value>, String> {
    read_selected_scope_observed_with_parents(prefix, scope, identity, work, lock, true)
}

fn read_selected_scope_observed_with_parents(
    prefix: &Path,
    scope: &str,
    identity: &Value,
    work: Selection<'_>,
    lock: bool,
    validate_parents: bool,
) -> Result<Option<Value>, String> {
    let prefix = trusted_prefix(prefix)?;
    crate::session_sqlite::ensure_file_store(&prefix)?;
    let root = prefix.join("workspace-checkpoints");
    if !path_exists(&root)? {
        return if work == Selection::Default {
            Ok(None)
        } else {
            Err("work_id_unknown".into())
        };
    }
    strict_dir(&root, Some(0o700))?;
    let _lock = if lock {
        Some(acquire_selection_lock(&root)?)
    } else {
        None
    };

    // Source inspection deliberately stays on its exact legacy source. All
    // ordinary explicit readers use the one repository locator first.
    if validate_parents {
        if let Some(record) = repo_task::resolver::read(&root, identity, work, true)? {
            return Ok(Some(
                json!({"capsule":record.capsule,"digest":record.digest,
                "read_path":record.read_path,"retired":false}),
            ));
        }
    }

    let scoped_path = scope_pointer_path(&root, scope, false)?;
    let scoped = if path_exists(&scoped_path)? {
        // The selected capsule must belong to this workspace before its
        // history is walked: a capsule naming another workspace is that, not
        // a broken lineage (as on the compatibility route).
        let (record, capsule_raw) = load_pointer_head(&root, &scoped_path, None)?;
        if validate_parents {
            if let Some(claim) = repo_task::resolver::fence(&root, &record, &capsule_raw, scope)? {
                if let Some(route) =
                    repo_task::resolver::moved_registration(&root, identity, &claim)?
                {
                    return Err(route);
                }
                return Err(format!(
                    "task_registered:select --work-id {}; registration {}",
                    claim.facts()["work_id"].as_str().unwrap(),
                    claim.digest()
                ));
            }
        }
        if record_scope(&record)?.as_deref() != Some(scope) {
            if record.retired
                && record.capsule["source_scope"] == scope
                && record.capsule.get("relocation_plan").is_some()
            {
                return Err(relocated_reason(&record.capsule["destination"])?);
            }
            return Err(if record.retired {
                CHECKPOINT_FORMAT_RETIRED.into()
            } else {
                "checkpoint_workspace_mismatch".into()
            });
        }
        if validate_parents && !record.retired {
            validate_capsule_and_parents(&root, &record.capsule, &capsule_raw, &record.digest)?;
        }
        Some(record)
    } else {
        None
    };
    if let Some(record) = scoped {
        return Ok(Some(
            serde_json::json!({"capsule":record.capsule,"digest":record.digest,
            "read_path":record.read_path,"retired":record.retired}),
        ));
    }

    if work.id().is_some() {
        // Preparation requires an exact existing source; no search for another
        // source and no expensive locality diagnostics while holding its lock.
        if !validate_parents {
            return Err("work_id_unknown".into());
        }
        if locality_records(&root, identity)?
            .iter()
            .any(|(_, capsule)| Selection::from_value(capsule).is_ok_and(|saved| saved == work))
        {
            return Err(drift_reason(&root, identity));
        }
        return Err("work_id_unknown".into());
    }

    // The legacy global pointer belongs to the workspace its record names; a
    // retired v1 capsule names none (see `record_scope`) and is left alone.
    let legacy_path = root.join("active.json");
    let legacy = if validate_parents {
        load_optional_pointer(&root, &legacy_path)?
    } else if path_exists(&legacy_path)? {
        Some(load_pointer_head(&root, &legacy_path, None)?.0)
    } else {
        None
    };
    let selected = match &legacy {
        Some(record) if legacy_owned(record, scope, identity)? => Some(
            serde_json::json!({"capsule":record.capsule,"digest":record.digest,
                "read_path":record.read_path,"retired":record.retired}),
        ),
        _ => None,
    };
    if selected.is_none() && validate_parents {
        if legacy
            .as_ref()
            .is_some_and(|record| record_has_mismatched_locality(record, identity))
            || has_mismatched_locality_selection(&root, identity)?
        {
            return Err(drift_reason(&root, identity));
        }
    }
    Ok(selected)
}

/// Read a referenced immutable capsule by its digest using the same validator.
/// This neither selects it nor gives a rendered locator authority over a path.
pub fn read_verified_digest(prefix: &Path, digest: &str) -> Result<Value, String> {
    transfer::read_verified_object(prefix, digest).map(|(_, capsule)| capsule)
}

/// Continuation has a repository registration, execution still has a concrete
/// resource. Only this verified bridge permits a different worktree here.
pub(crate) fn continuation_relation(
    prefix: &Path,
    parent: &Value,
    actual: &Value,
) -> Result<&'static str, String> {
    if parent.get("task_address").is_some() {
        let root = trusted_prefix(prefix)?.join("workspace-checkpoints");
        let claim = repo_task::resolver::node_claim(&root, parent)?;
        if claim.facts()["repo_key"] != repo_task::repo_key(actual)? {
            return Ok("identity_drift");
        }
        crate::git_basis::registered_relation(&parent["workspace_identity"], actual)
    } else {
        crate::git_basis::basis_relation(&parent["workspace_identity"], actual)
    }
}

pub(crate) fn continuation_lost(
    prefix: &Path,
    parent: &Value,
    actual: &Value,
) -> Result<Option<String>, String> {
    Ok(match continuation_relation(prefix, parent, actual)? {
        "identity_drift" => Some("workspace_identity_drift".into()),
        "unrelated" => Some("workspace_head_unrelated".into()),
        "unverifiable" => Some("workspace_head_unverifiable".into()),
        _ => None,
    })
}

/// Where a stored capsule is read from (the path `start` renders as its
/// source), for a digest already verified with `read_verified_digest`.
pub(crate) fn capsule_read_path(prefix: &Path, digest: &str) -> Result<PathBuf, String> {
    let root = trusted_prefix(prefix)?.join("workspace-checkpoints");
    resolve_capsule_read_path(&root, &capsule_path_for_digest(&root, digest)?, digest)
}

fn validate_compare_and_swap(
    root: &Path,
    capsule: &Value,
    scope: &str,
    selected: Option<&PointerRecord>,
    expected: Option<&str>,
) -> Result<(), String> {
    let lineage = capsule
        .get("lineage")
        .and_then(Value::as_object)
        .ok_or_else(|| "capsule_lineage_invalid".to_string())?;
    match expected {
        None => {
            if selected.is_some() {
                return Err("checkpoint_conflict".into());
            }
            if lineage.get("kind").and_then(Value::as_str) != Some("independent")
                || !lineage
                    .get("parent_capsule_sha256")
                    .is_some_and(Value::is_null)
                || !lineage.get("parent_head").is_some_and(Value::is_null)
            {
                return Err("checkpoint_lineage_mismatch".into());
            }
        }
        Some(expected_digest) => {
            let selected = selected.ok_or_else(|| "checkpoint_conflict".to_string())?;
            if selected.digest != expected_digest {
                return Err("checkpoint_conflict".into());
            }
            let same_registration = capsule.get("task_address").is_some()
                && capsule["task_address"] == selected.capsule["task_address"];
            if capsule_scope(&selected.capsule)? != scope && !same_registration {
                return Err("checkpoint_lineage_mismatch".into());
            }
            if !matches!(
                lineage.get("kind").and_then(Value::as_str),
                Some("resume" | "join")
            ) || lineage.get("parent_capsule_sha256").and_then(Value::as_str)
                != Some(expected_digest)
            {
                return Err("checkpoint_lineage_mismatch".into());
            }
            let selected_head = capsule_identity(&selected.capsule)?
                .get("head")
                .and_then(Value::as_str)
                .ok_or_else(|| "capsule_identity_invalid".to_string())?;
            if lineage.get("parent_head").and_then(Value::as_str) != Some(selected_head) {
                return Err("parent_head_mismatch".into());
            }

            // The lineage parent is content-addressed even when a compatibility
            // pointer reached the selected object through another safe path.
            let parent_path = resolve_capsule_read_path(
                root,
                &capsule_path_for_digest(root, expected_digest)?,
                expected_digest,
            )?;
            if !path_exists(&parent_path)? {
                return Err("parent_capsule_unavailable".into());
            }
        }
    }
    Ok(())
}

fn validate_new_work_compare_and_swap(
    prefix: &Path,
    capsule: &Value,
    scope: &str,
    selected: Option<&PointerRecord>,
    expected: &str,
) -> Result<(), String> {
    let selected = selected.ok_or_else(|| "checkpoint_conflict".to_string())?;
    if selected.digest != expected {
        return Err("checkpoint_conflict".into());
    }
    // A retired v1 capsule has no scope; its ownership was matched by path.
    if record_scope(selected)?.is_some_and(|owner| owner != scope) {
        return Err("checkpoint_lineage_mismatch".into());
    }
    let lineage = capsule
        .get("lineage")
        .and_then(Value::as_object)
        .ok_or_else(|| "capsule_lineage_invalid".to_string())?;
    if lineage.get("kind").and_then(Value::as_str) != Some("independent")
        || !lineage
            .get("parent_capsule_sha256")
            .is_some_and(Value::is_null)
        || !lineage.get("parent_head").is_some_and(Value::is_null)
    {
        return Err("checkpoint_lineage_mismatch".into());
    }
    if !parent_finished(prefix, &selected.capsule)? {
        return Err("checkpoint_parent_not_finished".into());
    }
    Ok(())
}

/// Whether a validated capsule describes finished work.
///
/// A `closed` marker is authoritative for lifecycle v0.  Capsules written
/// before that marker existed are also finished when their validated workflow
/// points at a terminal phase in the currently installed spec.  A missing or
/// invalid spec is not evidence of completion; unsafe spec I/O remains an
/// explicit error from the workflow loader.
pub fn parent_finished(prefix: &Path, capsule: &Value) -> Result<bool, String> {
    let _timing = crate::timing::span("store.parent_finished");
    // Retired records are never continued: new work replaces them.
    if capsule["schema_version"] == RETIRED_FRESH_SELECTION
        || capsule["schema_version"] == RETIRED_V1
    {
        return Ok(true);
    }
    if let Some(closed) = capsule.get("closed") {
        if !checkpoint_format::valid_closed(closed) {
            return Err("capsule_schema".into());
        }
        return Ok(true);
    }
    let Some(workflow) = capsule.get("workflow") else {
        return Ok(false);
    };
    if !checkpoint_workflow::valid_workflow(workflow) {
        return Err("capsule_schema".into());
    }
    let spec_id = workflow["spec"]
        .as_str()
        .ok_or_else(|| "capsule_schema".to_string())?;
    let phase = workflow["phase"]
        .as_str()
        .ok_or_else(|| "capsule_schema".to_string())?;
    let Some(spec) = checkpoint_workflow::load_spec(prefix, spec_id)? else {
        return Ok(false);
    };
    Ok(spec["phases"].as_array().is_some_and(|phases| {
        phases.iter().any(|candidate| {
            candidate.get("name").and_then(Value::as_str) == Some(phase)
                && candidate.get("terminal").and_then(Value::as_bool) == Some(true)
        })
    }))
}

fn require_supported_capsule(capsule: &Value) -> Result<(), String> {
    if capsule.get("schema_version").and_then(Value::as_str) != Some(CAPSULE_SCHEMA) {
        return Err("capsule_schema_unsupported".into());
    }
    if capsule.get("kind").and_then(Value::as_str) != Some("workspace_continuation") {
        return Err("capsule_schema".into());
    }
    Ok(())
}

fn capsule_identity(capsule: &Value) -> Result<&Value, String> {
    capsule
        .get("workspace_identity")
        .ok_or_else(|| "capsule_identity_invalid".into())
}

/// Two identities of the same place and basis that differ only in the
/// repository fingerprint (the roots algorithm or its inputs changed).
fn identity_rotation(parent: &Value, child: &Value) -> bool {
    let (Some(parent), Some(child)) = (parent.as_object(), child.as_object()) else {
        return false;
    };
    parent.get("repository_fingerprint") != child.get("repository_fingerprint")
        && parent.len() == child.len()
        && parent
            .iter()
            .all(|(key, value)| key == "repository_fingerprint" || child.get(key) == Some(value))
}

/// The rotation capsule is the parent with only the fingerprint and the
/// lineage edge changed: a rotation never carries new state.
fn rotation_content(capsule: &Value) -> Value {
    let mut capsule = capsule.clone();
    if let Some(object) = capsule.as_object_mut() {
        object.remove("lineage");
    }
    if let Some(identity) = capsule["workspace_identity"].as_object_mut() {
        for field in relocation::LOCATION {
            identity.remove(field);
        }
    }
    capsule
}

fn is_rotation_copy(parent: &Value, child: &Value) -> bool {
    capsule_identity(parent)
        .ok()
        .zip(capsule_identity(child).ok())
        .is_some_and(|(p, c)| identity_rotation(p, c))
        && rotation_content(parent) == rotation_content(child)
        && child["lineage"]["parent_head"] == parent["workspace_identity"]["head"]
}

fn capsule_scope(capsule: &Value) -> Result<String, String> {
    Selection::from_value(capsule)?.scope(&checkpoint_format::scope_digest(capsule_identity(
        capsule,
    )?)?)
}

pub(crate) fn same_physical_locality(saved: &Value, current: &Value) -> bool {
    ["repository_common_dir", "workspace", "worktree_git_dir"]
        .into_iter()
        .all(|key| saved.get(key) == current.get(key))
}

fn record_has_mismatched_locality(record: &PointerRecord, current: &Value) -> bool {
    if record.capsule.get("work_id").is_some() {
        return false;
    }
    let Some(saved) = record.capsule.get("workspace_identity") else {
        return false;
    };
    same_physical_locality(saved, current)
        && saved.get("repository_fingerprint") != current.get("repository_fingerprint")
}

fn has_mismatched_locality_selection(root: &Path, current: &Value) -> Result<bool, String> {
    Ok(mismatched_locality_selection(root, current)?.is_some())
}

fn mismatched_locality_selection(
    root: &Path,
    current: &Value,
) -> Result<Option<(String, PathBuf)>, String> {
    let selections = root.join("selections");
    let version = selections.join(SCOPE_VERSION);
    if !path_exists(&selections)? {
        return Ok(None);
    }
    strict_dir(&selections, Some(0o700))?;
    if !path_exists(&version)? {
        return Ok(None);
    }
    strict_dir(&version, Some(0o700))?;

    let mut entries = fs::read_dir(&version)
        .map_err(|error| format!("checkpoint_storage_unavailable: {error}"))?
        .take(MAX_SCOPE_SCAN_ENTRIES + 1)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("checkpoint_storage_unavailable: {error}"))?;
    if entries.len() > MAX_SCOPE_SCAN_ENTRIES {
        return Err("selection_scope_scan_too_large".into());
    }
    entries.sort_by_key(|entry| entry.file_name());

    let mut remaining = MAX_SCOPE_SCAN_BYTES;
    for entry in entries {
        crate::timing::count("selection.entries_enumerated", 1);
        let path = entry.path();
        strict_dir(&path, Some(0o700))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| "scoped_pointer_identity_mismatch".to_string())?;
        if name.len() != 64
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err("scoped_pointer_identity_mismatch".into());
        }
        let pointer_path = path.join("active.json");
        if !path_exists(&pointer_path)? {
            continue;
        }
        let (record, capsule_raw) = load_pointer_head(root, &pointer_path, Some(&mut remaining))?;
        if record.retired {
            continue;
        }
        if record.capsule.get("work_id").is_some() {
            continue;
        }
        if capsule_scope(&record.capsule)? != name {
            return Err("scoped_pointer_identity_mismatch".into());
        }
        let saved = capsule_identity(&record.capsule)?;
        if same_physical_locality(saved, current)
            && saved.get("repository_fingerprint") != current.get("repository_fingerprint")
        {
            let budget = remaining
                .checked_add(capsule_raw.len() as u64)
                .ok_or_else(|| "selection_scope_scan_too_large".to_string())?;
            validate_lineage_with_budget(
                root,
                &record.capsule,
                &capsule_raw,
                &record.digest,
                budget,
            )
            .map_err(|error| {
                if error == "capsule_lineage_too_large" {
                    "selection_scope_scan_too_large".to_string()
                } else {
                    error
                }
            })?;
            return Ok(Some((record.digest.clone(), record.read_path.clone())));
        }
    }
    Ok(None)
}

/// Work saved in Git workspaces a few levels under `container` (a directory
/// that is not itself a workspace): (workspace, branch, objective or summary).
/// Read-only and best effort: an unreadable or unverifiable selection is left
/// out, never repaired. A home directory or / is not a container.
pub fn nearby_selections(prefix: &Path, container: &Path) -> Vec<(String, String, String)> {
    let mut rows = vec![];
    let Ok(prefix) = trusted_prefix(prefix) else {
        return rows;
    };
    if crate::session_sqlite::ensure_file_store(&prefix).is_err() {
        return rows;
    }
    let Some(container) = fs::canonicalize(container)
        .ok()
        .and_then(|p| p.to_str().map(|s| s.trim_end_matches('/').to_owned() + "/"))
    else {
        return rows;
    };
    let home = std::env::var_os("HOME")
        .and_then(|h| fs::canonicalize(h).ok())
        .and_then(|p| p.to_str().map(|s| s.trim_end_matches('/').to_owned() + "/"));
    if container == "/" || home.as_deref() == Some(container.as_str()) {
        return rows;
    }
    let root = prefix.join("workspace-checkpoints");
    let Ok(entries) = fs::read_dir(root.join("selections").join(SCOPE_VERSION)) else {
        return rows;
    };
    let mut remaining = MAX_SCOPE_SCAN_BYTES;
    for entry in entries.take(MAX_SCOPE_SCAN_ENTRIES).flatten() {
        let pointer = entry.path().join("active.json");
        if !matches!(path_exists(&pointer), Ok(true)) {
            continue;
        }
        let Ok((record, _)) = load_pointer_head(&root, &pointer, Some(&mut remaining)) else {
            continue;
        };
        if record.retired {
            continue;
        }
        let capsule = &record.capsule;
        let identity = &capsule["workspace_identity"];
        let Some(workspace) = identity["workspace"].as_str() else {
            continue;
        };
        let Some(below) = workspace.strip_prefix(container.as_str()) else {
            continue;
        };
        // Only nearby worktrees, not the whole disk.
        if capsule["kind"] != "workspace_continuation" || below.matches('/').count() > 3 {
            continue;
        }
        let objective = &capsule["fields"]["objective"];
        let summary = if objective["state"] == "known" {
            match &objective["value"] {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            }
        } else {
            capsule["summary"].as_str().unwrap_or("").to_owned()
        };
        let branch = identity["branch_ref"]
            .as_str()
            .unwrap_or("")
            .replace("refs/heads/", "");
        rows.push((
            workspace.to_owned(),
            branch,
            summary.chars().take(90).collect(),
        ));
    }
    rows.sort();
    rows
}

fn load_pointer_head(
    root: &Path,
    path: &Path,
    mut remaining: Option<&mut u64>,
) -> Result<(PointerRecord, Vec<u8>), String> {
    let raw = match remaining.as_deref_mut() {
        Some(budget) => read_scan_file(path, MAX_POINTER_BYTES, budget)?,
        None => read_private_file(path, MAX_POINTER_BYTES)?,
    };
    let pointer = checkpoint_format::parse_exact(&raw).map_err(|error| {
        if error == "duplicate_json_key" {
            error
        } else {
            "pointer_invalid".to_string()
        }
    })?;
    let object = pointer
        .as_object()
        .ok_or_else(|| "pointer_invalid".to_string())?;
    let expected_keys: HashSet<&str> = ["schema_version", "capsule_path", "capsule_sha256"]
        .into_iter()
        .collect();
    let actual_keys: HashSet<&str> = object.keys().map(String::as_str).collect();
    if actual_keys != expected_keys
        || object.get("schema_version").and_then(Value::as_str) != Some(POINTER_SCHEMA)
    {
        return Err("pointer_invalid".into());
    }
    let digest = object
        .get("capsule_sha256")
        .and_then(Value::as_str)
        .ok_or_else(|| "pointer_invalid".to_string())?
        .to_string();
    require_digest(&digest)?;
    let capsule_path = object
        .get("capsule_path")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .ok_or_else(|| "pointer_invalid".to_string())?;
    let capsule_path = resolve_capsule_read_path(root, &capsule_path, &digest)?;
    let capsule_raw = match remaining.as_deref_mut() {
        Some(budget) => read_scan_file(&capsule_path, MAX_CAPSULE_BYTES, budget)?,
        None => read_private_file(&capsule_path, MAX_CAPSULE_BYTES)?,
    };
    if checkpoint_format::digest(&capsule_raw) != digest {
        return Err("capsule_digest_mismatch".into());
    }
    if retired_format(&capsule_raw)? {
        let capsule = checkpoint_format::parse_exact(&capsule_raw)?;
        return Ok((
            PointerRecord {
                raw,
                digest,
                capsule,
                read_path: capsule_path,
                retired: true,
            },
            capsule_raw,
        ));
    }
    let capsule = checkpoint_format::parse_stored_capsule(&capsule_raw)?;
    require_supported_capsule(&capsule)?;
    Ok((
        PointerRecord {
            raw,
            digest,
            capsule,
            read_path: capsule_path,
            retired: false,
        },
        capsule_raw,
    ))
}

fn read_scan_file(path: &Path, limit: u64, remaining: &mut u64) -> Result<Vec<u8>, String> {
    if *remaining == 0 {
        return Err("selection_scope_scan_too_large".into());
    }
    let admitted = limit.min(*remaining);
    let raw = read_private_file(path, admitted).map_err(|error| {
        if admitted < limit && error.starts_with("file_too_large:") {
            "selection_scope_scan_too_large".to_string()
        } else {
            error
        }
    })?;
    *remaining = remaining
        .checked_sub(raw.len() as u64)
        .ok_or_else(|| "selection_scope_scan_too_large".to_string())?;
    Ok(raw)
}

/// Everyday reads and publication verify what current work depends on: the
/// capsule and its edge to the parent (the Python reference does the same).
/// That does not make older history intact — files can later be damaged or
/// deleted — it leaves it unknown until the explicit history check
/// (`cord-plg memory show`, like `git fsck`) runs. Any operation that uses an
/// older capsule verifies that object when it reads it. Re-walking every
/// ancestor on every hook made each save O(history) (242 ancestors: 1.4 s).
fn validate_capsule_and_parents(
    root: &Path,
    capsule: &Value,
    raw: &[u8],
    digest: &str,
) -> Result<(), String> {
    validate_lineage_matching(
        root,
        capsule,
        raw,
        digest,
        MAX_LINEAGE_BYTES,
        None,
        Some(1),
        None,
    )
    .map(|_| ())
}

// The budget parameter is private: tests can exercise exact boundaries without
// multi-GiB fixtures, but no environment or public request can weaken admission.
fn validate_lineage_with_budget(
    root: &Path,
    capsule: &Value,
    raw: &[u8],
    digest: &str,
    byte_budget: u64,
) -> Result<(), String> {
    validate_lineage_matching(root, capsule, raw, digest, byte_budget, None, None, None).map(|_| ())
}

// Retain only identity and edge metadata while traversing history, never all
// historical fields/raw buffers. Shared ancestors are charged/read just once.
fn lineage_header(capsule: &Value, registration_content: bool) -> Result<Value, String> {
    let mut header = json!({"workspace_identity":capsule["workspace_identity"],
        "lineage":capsule["lineage"],
        // Derived from the complete parsed object, not a caller-supplied field.
        // Keep only its digest while walking a bounded history. This is an
        // internal comparison, not Python capsule encoding: stored capsules
        // may contain fractional evidence metrics and must remain readable.
        "rotation_content_sha256": checkpoint_format::digest(
            &serde_json::to_vec(&rotation_content(capsule)).map_err(|e| e.to_string())?) });
    if let Some(work) = capsule.get("work_id") {
        header["work_id"] = work.clone();
    }
    if let Some(address) = capsule.get("task_address") {
        header["task_address"] = address.clone();
    }
    if registration_content {
        header["registered_rotation_sha256"] = json!(checkpoint_format::digest(
            &serde_json::to_vec(&repo_task::address::rotation_content(capsule))
                .map_err(|e| e.to_string())?
        ));
        header["registration_content_sha256"] = json!(checkpoint_format::digest(
            &serde_json::to_vec(&repo_task::address::content(capsule)).map_err(|e| e.to_string())?
        ));
    }
    Ok(header)
}

fn registration_proof(
    root: &Path,
    capsule: &Value,
    remaining: &mut u64,
    proofs: &mut HashMap<String, repo_task::RegistrationClaim>,
) -> Result<(), String> {
    registration_proof_from(root, capsule, remaining, proofs, None)
}

fn registration_proof_from(
    root: &Path,
    capsule: &Value,
    remaining: &mut u64,
    proofs: &mut HashMap<String, repo_task::RegistrationClaim>,
    imported: Option<&std::collections::BTreeMap<String, Vec<u8>>>,
) -> Result<(), String> {
    if let Some(plan) = capsule["lineage"].get("relocation_plan") {
        relocation::check_member_proof(
            root,
            capsule,
            plan.as_str().ok_or("relocation_plan_invalid")?,
            remaining,
        )?;
    }
    if let Some(address) = capsule.get("task_address") {
        let digest = address["proof_sha256"]
            .as_str()
            .ok_or("task_address_invalid")?;
        if !proofs.contains_key(digest) {
            let claim = if let Some(imported) = imported {
                let raw = imported.get(digest).ok_or("transfer_proof_missing")?;
                *remaining = remaining
                    .checked_sub(raw.len() as u64)
                    .ok_or("capsule_lineage_too_large")?;
                repo_task::RegistrationClaim::parse(raw, digest)?
            } else {
                repo_task::address::read_history_claim(root, digest, remaining)?
            };
            proofs.insert(digest.into(), claim);
        }
        proofs[digest].check_node(capsule)?;
    }
    Ok(())
}

fn validate_lineage_matching(
    root: &Path,
    capsule: &Value,
    raw: &[u8],
    digest: &str,
    byte_budget: u64,
    imported: Option<&std::collections::BTreeMap<String, Vec<u8>>>,
    max_edges: Option<usize>,
    imported_proofs: Option<&std::collections::BTreeMap<String, Vec<u8>>>,
) -> Result<(), String> {
    let mut remaining = byte_budget
        .checked_sub(raw.len() as u64)
        .ok_or("capsule_lineage_too_large")?;
    require_digest(digest)?;
    if checkpoint_format::digest(raw) != digest {
        return Err("capsule_digest_mismatch".into());
    }
    require_supported_capsule(capsule)?;
    let mut proofs = HashMap::new();
    registration_proof_from(root, capsule, &mut remaining, &mut proofs, imported_proofs)?;
    let mut headers = HashMap::from([(
        digest.to_owned(),
        Some(lineage_header(
            capsule,
            capsule.get("task_address").is_some(),
        )?),
    )]);
    let mut visiting = HashSet::new();
    let mut done = HashSet::new();
    // Exit frames distinguish an actual cycle from a shared DAG ancestor.
    let mut stack = vec![(digest.to_owned(), 0usize, false)];
    while let Some((node, depth, exit)) = stack.pop() {
        if exit {
            visiting.remove(&node);
            done.insert(node);
            continue;
        }
        if done.contains(&node) {
            continue;
        }
        if !visiting.insert(node.clone()) {
            return Err("capsule_lineage_cycle".into());
        }
        let current = headers[&node]
            .as_ref()
            .ok_or("capsule_lineage_invalid")?
            .clone();
        let parents = checkpoint_format::lineage_parents(&current)?;
        stack.push((node, depth, true));
        if max_edges.is_some_and(|max| depth >= max) {
            continue;
        }
        for (index, (parent_digest, expected_head)) in parents.iter().enumerate().rev() {
            if visiting.contains(*parent_digest) {
                return Err("capsule_lineage_cycle".into());
            }
            if !headers.contains_key(*parent_digest) {
                if headers.len() >= TASK_HISTORY_NODES || remaining == 0 {
                    return Err("capsule_lineage_too_large".into());
                }
                let limit = MAX_CAPSULE_BYTES.min(remaining);
                let parent_raw = if let Some(objects) = imported {
                    let bytes = objects
                        .get(*parent_digest)
                        .ok_or("transfer_closure_incomplete")?;
                    if bytes.len() as u64 > limit {
                        return Err("capsule_lineage_too_large".into());
                    }
                    bytes.clone()
                } else {
                    let loose = capsule_path_for_digest(root, parent_digest)?;
                    let archived = root
                        .join("archive")
                        .join(&parent_digest[7..])
                        .join("capsule.json");
                    if !path_exists(loose.parent().ok_or("pointer_invalid")?)?
                        && !path_exists(&archived)?
                    {
                        return Err("file_unavailable".into());
                    }
                    let path = resolve_capsule_read_path(root, &loose, parent_digest)?;
                    read_private_file(&path, limit).map_err(|error| {
                        if limit < MAX_CAPSULE_BYTES && error.starts_with("file_too_large:") {
                            "capsule_lineage_too_large".to_string()
                        } else {
                            error
                        }
                    })?
                };
                remaining = remaining
                    .checked_sub(parent_raw.len() as u64)
                    .ok_or("capsule_lineage_too_large")?;
                if checkpoint_format::digest(&parent_raw) != *parent_digest {
                    return Err("parent_capsule_digest_mismatch".into());
                }
                let header = match checkpoint_format::parse_native_stored(&parent_raw)? {
                    None => None,
                    Some(parent) => {
                        require_supported_capsule(&parent)?;
                        registration_proof_from(
                            root,
                            &parent,
                            &mut remaining,
                            &mut proofs,
                            imported_proofs,
                        )?;
                        Some(lineage_header(
                            &parent,
                            current.get("task_address").is_some(),
                        )?)
                    }
                };
                headers.insert((*parent_digest).to_owned(), header);
            }
            let Some(parent) = headers[*parent_digest].as_ref() else {
                // Legacy resume history remains digest-only, never a cross-work edge.
                if current["lineage"]["kind"] != "resume"
                    || current["lineage"].get("relocation_plan").is_some()
                    || current.get("task_address").is_some()
                {
                    return Err("checkpoint_lineage_identity_mismatch".into());
                }
                continue;
            };
            let proof = current["task_address"]["proof_sha256"]
                .as_str()
                .and_then(|d| proofs.get(d));
            let parent_proof = parent["task_address"]["proof_sha256"]
                .as_str()
                .and_then(|d| proofs.get(d));
            if !repo_task::address::edge(
                &current,
                parent,
                index,
                proof,
                parent_proof,
                || {
                    let a = current["registered_rotation_sha256"]
                        .as_str()
                        .ok_or("task_registration_content_missing")?;
                    Ok(parent["registered_rotation_sha256"].as_str() == Some(a))
                },
                || {
                    let a = current["registration_content_sha256"]
                        .as_str()
                        .ok_or("task_registration_content_missing")?;
                    Ok(parent["registration_content_sha256"].as_str() == Some(a))
                },
            )? {
                validate_parent_edge(&current, parent, index, *expected_head)?;
            }
            stack.push(((*parent_digest).to_owned(), depth + 1, false));
        }
    }
    if imported.is_some_and(|objects| objects.len() != headers.len()) {
        return Err("transfer_closure_extraneous".into());
    }
    Ok(())
}

fn validate_parent_edge(
    current: &Value,
    parent: &Value,
    index: usize,
    expected_head: Option<&str>,
) -> Result<(), String> {
    validate_parent_edge_with_rotation(current, parent, index, expected_head, || {
        Ok(parent["rotation_content_sha256"] == current["rotation_content_sha256"])
    })
}

// The query reader retains complete nodes, so it can defer the expensive
// rotation-only comparison. Other readers keep their bounded eager headers.
fn validate_parent_edge_with_rotation(
    current: &Value,
    parent: &Value,
    index: usize,
    expected_head: Option<&str>,
    same_rotation_content: impl FnOnce() -> Result<bool, String>,
) -> Result<(), String> {
    crate::timing::count("capsule.edge_checks", 1);
    let world = checkpoint_format::scope_digest(capsule_identity(current)?)?;
    let work = Selection::from_value(current)?;
    let parent_work = Selection::from_value(parent)?;
    let allowed_work = if index > 0 {
        parent_work.id() == current["lineage"]["children"][index - 1]["work_id"].as_str()
    } else if current["lineage"]["kind"] == "fork" {
        parent_work.id().is_some() && parent_work != work
    } else {
        parent_work == work
    };
    let parent_world = checkpoint_format::scope_digest(capsule_identity(parent)?)?;
    let cross_world = parent_world != world
        && ((current["lineage"]["kind"] == "adopt" && work.id().is_some() && parent_work == work)
            || (current["lineage"]["kind"] == "resume"
                && index == 0
                && parent_work == work
                && (identity_rotation(capsule_identity(parent)?, capsule_identity(current)?)
                    || current["lineage"].get("relocation_plan").is_some()
                        && relocation::moved_identity(
                            capsule_identity(parent)?,
                            capsule_identity(current)?,
                        ))
                && same_rotation_content()?));
    if !allowed_work || (parent_world != world && !cross_world) {
        return Err("checkpoint_lineage_identity_mismatch".into());
    }
    if expected_head.is_some_and(|head| parent["workspace_identity"]["head"] != head) {
        return Err("parent_head_mismatch".into());
    }
    Ok(())
}

fn load_optional_pointer(root: &Path, path: &Path) -> Result<Option<PointerRecord>, String> {
    if !path_exists(path)? {
        return Ok(None);
    }
    load_pointer(root, path).map(Some)
}

fn load_pointer(root: &Path, path: &Path) -> Result<PointerRecord, String> {
    let (record, capsule_raw) = load_pointer_head(root, path, None)?;
    if !record.retired {
        validate_capsule_and_parents(root, &record.capsule, &capsule_raw, &record.digest)?;
    }
    Ok(record)
}

const RETIRED_V1: &str = "cord-plg-workspace-checkpoint/v1";
const RETIRED_FRESH_SELECTION: &str = "cord-plg-workspace-fresh-selection/v1";

/// v1 capsules and fresh-selection markers were written by the retired
/// compatibility route. They stay readable bytes, never continued.
fn retired_format(raw: &[u8]) -> Result<bool, String> {
    let shape = checkpoint_format::parse_exact(raw)?;
    Ok(checkpoint_format::is_retired_shape(&shape))
}

fn require_native_format(raw: &[u8]) -> Result<(), String> {
    if retired_format(raw)? {
        return Err(CHECKPOINT_FORMAT_RETIRED.into());
    }
    Ok(())
}

/// Refusal for work selected in a retired format (see `read_selected_snapshot`).
pub const CHECKPOINT_FORMAT_RETIRED: &str = "checkpoint_format_retired";

/// Which workspace scope a pointer record belongs to. A fresh-selection marker
/// carries a full identity; a v1 capsule does not, so it belongs to none.
/// Whether the legacy global pointer's record belongs to this workspace: by
/// scope, or for a retired v1 capsule (no full identity) by its workspace path.
fn legacy_owned(record: &PointerRecord, scope: &str, identity: &Value) -> Result<bool, String> {
    if record.capsule.get("work_id").is_some() {
        return Ok(false);
    }
    if record.retired && record.capsule["schema_version"] == RETIRED_V1 {
        return Ok(record.capsule["workspace"].is_string()
            && record.capsule["workspace"] == identity["workspace"]);
    }
    Ok(record_scope(record)?.as_deref() == Some(scope))
}

fn record_scope(record: &PointerRecord) -> Result<Option<String>, String> {
    if record.retired && record.capsule["schema_version"] == RETIRED_V1 {
        return Ok(None);
    }
    capsule_scope(&record.capsule).map(Some)
}

fn pointer_bytes(root: &Path, digest: &str) -> Result<Vec<u8>, String> {
    let path = capsule_path_for_digest(root, digest)?;
    let mut raw = checkpoint_format::python_json(
        &json!({
            "schema_version": POINTER_SCHEMA,
            "capsule_path": path_text(&path)?,
            "capsule_sha256": digest,
        }),
        true,
        false,
    )
    .map_err(|_| "pointer_invalid".to_string())?;
    raw.push(b'\n');
    Ok(raw)
}

fn capsule_path_for_digest(root: &Path, digest: &str) -> Result<PathBuf, String> {
    require_digest(digest)?;
    Ok(root
        .join(digest.trim_start_matches("sha256:"))
        .join("capsule.json"))
}

/// Resolve storage location, not identity. Preserve existing safe compatibility
/// paths; only a missing exact content-addressed loose locator may fall back.
/// Never rewrite a pointer, and never mask an invalid live object with an archive.
/// This is not a snapshot/GC lock: concurrent relocation may still refuse safely.
pub(crate) fn resolve_capsule_read_path(
    root: &Path,
    path: &Path,
    digest: &str,
) -> Result<PathBuf, String> {
    require_digest(digest)?;
    if path_exists(path)? {
        validate_contained_file_path(root, path)?;
        return Ok(path.to_path_buf());
    }
    let loose = capsule_path_for_digest(root, digest)?;
    // Path equality normalizes some components. Compare serialized paths too:
    // a rendered alias must not gain the authority of a canonical locator.
    if path.as_os_str() != loose.as_os_str() {
        return Err("pointer_invalid".into());
    }
    let entry = loose.parent().ok_or("pointer_invalid")?;
    if path_exists(entry)? {
        strict_dir(entry, Some(0o700))?;
        // A partial live object is damage, not a completed relocation.
        return Err("capsule_live_entry_incomplete".into());
    }
    let archived = root.join("archive").join(&digest[7..]).join("capsule.json");
    validate_contained_file_path(root, &archived)?;
    Ok(archived)
}

fn require_digest(value: &str) -> Result<(), String> {
    let bytes = value.as_bytes();
    if bytes.len() != 71
        || !value.starts_with("sha256:")
        || !bytes[7..]
            .iter()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte))
    {
        return Err("digest_invalid".into());
    }
    Ok(())
}

fn inject(actual: Fault, point: Fault) -> Result<(), String> {
    if actual == point
        || (actual == Fault::AfterScopedRollbackFailure && point == Fault::AfterScoped)
    {
        let reason = match point {
            Fault::AfterCapsule => "fault_after_capsule",
            Fault::AfterScoped => "fault_after_scoped",
            Fault::AfterLegacy => "fault_after_legacy",
            Fault::None | Fault::AfterScopedRollbackFailure => unreachable!(),
        };
        return Err(reason.into());
    }
    Ok(())
}

fn trusted_prefix(prefix: &Path) -> Result<PathBuf, String> {
    strict_dir(prefix, None)?;
    fs::canonicalize(prefix).map_err(|error| format!("prefix_unavailable: {error}"))
}

fn strict_dir(path: &Path, expected_mode: Option<u32>) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("directory_unavailable: {}: {error}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(format!("directory_untrusted: {}", path.display()));
    }
    if let Some(mode) = expected_mode {
        if metadata.mode() & 0o7777 != mode {
            return Err(format!("directory_mode: {}", path.display()));
        }
    }
    Ok(())
}

fn ensure_private_dir(path: &Path) -> Result<bool, String> {
    match fs::create_dir(path) {
        Ok(()) => {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))
                .map_err(|error| format!("directory_mode: {}: {error}", path.display()))?;
            strict_dir(path, Some(0o700))?;
            if let Some(parent) = path.parent() {
                check_dir(parent)?;
            }
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            strict_dir(path, Some(0o700))?;
            Ok(false)
        }
        Err(error) => Err(format!(
            "directory_unavailable: {}: {error}",
            path.display()
        )),
    }
}

fn acquire_selection_lock(root: &Path) -> Result<SelectionLock, String> {
    let path = root.join(LOCK_NAME);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
        .map_err(|error| format!("checkpoint_lock_unavailable: {error}"))?;
    fchmod(file.as_raw_fd(), 0o600)?;
    validate_open_regular(&path, &file, 0o600)?;
    let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
    if result != 0 {
        return Err(format!(
            "checkpoint_lock_unavailable: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(SelectionLock { file })
}

fn scope_pointer_path(root: &Path, scope: &str, create: bool) -> Result<PathBuf, String> {
    let selections = root.join("selections");
    let version = selections.join(SCOPE_VERSION);
    let entry = version.join(scope);
    if create {
        ensure_private_dir(&selections)?;
        ensure_private_dir(&version)?;
        ensure_private_dir(&entry)?;
    } else {
        for directory in [&selections, &version, &entry] {
            if path_exists(directory)? {
                strict_dir(directory, Some(0o700))?;
            } else {
                break;
            }
        }
    }
    Ok(entry.join("active.json"))
}

fn scope_pointer_path_create(
    root: &Path,
    scope: &str,
    created: &mut Vec<PathBuf>,
) -> Result<PathBuf, String> {
    let selections = root.join("selections");
    let version = selections.join(SCOPE_VERSION);
    let entry = version.join(scope);
    for directory in [&selections, &version, &entry] {
        if ensure_private_dir(directory)? {
            created.push(directory.clone());
        }
    }
    Ok(entry.join("active.json"))
}

fn path_exists(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("checkpoint_storage_unavailable: {error}")),
    }
}

fn validate_contained_file_path(root: &Path, path: &Path) -> Result<(), String> {
    if !path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::CurDir | Component::Prefix(_)
            )
        })
        || !path.starts_with(root)
        || path == root
    {
        return Err("pointer_invalid".into());
    }
    let canonical = fs::canonicalize(path).map_err(|_| "pointer_invalid".to_string())?;
    if canonical != path {
        return Err("pointer_invalid".into());
    }
    let mut parent = path.parent();
    while let Some(directory) = parent {
        if directory == root {
            break;
        }
        strict_dir(directory, Some(0o700))?;
        parent = directory.parent();
    }
    if parent != Some(root) {
        return Err("pointer_invalid".into());
    }
    Ok(())
}

// Test-only observation at the real checkpoint read seam, not a second reader.
// Attempts (including refused reads) are visible; production builds have no
// trace storage, environment switch, or change to admission semantics.
#[cfg(test)]
thread_local! {
    static TEST_READ_TRACE: std::cell::RefCell<Option<Vec<(PathBuf, usize)>>> =
        const { std::cell::RefCell::new(None) };
}

fn read_private_file(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    read_private_file_within(path, limit, None)
}

/// `read_private_file` for a caller that spends a budget: `reserve` is given
/// the file's length once the open file has told it and before any of its
/// bytes are read. A refusal reads nothing and is returned as it is.
fn read_private_file_reserving(
    path: &Path,
    limit: u64,
    reserve: &mut dyn FnMut(u64) -> Result<(), String>,
) -> Result<Vec<u8>, String> {
    read_private_file_within(path, limit, Some(reserve))
}

fn read_private_file_within(
    path: &Path,
    limit: u64,
    reserve: Option<&mut dyn FnMut(u64) -> Result<(), String>>,
) -> Result<Vec<u8>, String> {
    #[cfg(test)]
    TEST_READ_TRACE.with(|trace| {
        if let Some(trace) = trace.borrow_mut().as_mut() {
            trace.push((path.to_path_buf(), 0));
        }
    });
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("file_unavailable: {}: {error}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(format!("file_untrusted: {}", path.display()));
    }
    if metadata.mode() & 0o7777 != 0o600 {
        return Err(format!("file_mode: {}", path.display()));
    }
    let canonical = fs::canonicalize(path)
        .map_err(|error| format!("file_unavailable: {}: {error}", path.display()))?;
    if canonical != path {
        return Err(format!("file_not_canonical: {}", path.display()));
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|error| format!("file_unavailable: {}: {error}", path.display()))?;
    validate_open_regular(path, &file, 0o600)?;
    let length = file
        .metadata()
        .map_err(|error| format!("file_unavailable: {}: {error}", path.display()))?
        .len();
    if length > limit {
        return Err(format!("file_too_large: {}", path.display()));
    }
    let limit = match reserve {
        Some(reserve) => {
            reserve(length)?;
            // Nothing past the reserved length is accepted, should the file grow.
            length
        }
        None => limit,
    };
    let mut raw = Vec::with_capacity(length as usize);
    file.take(limit + 1)
        .read_to_end(&mut raw)
        .map_err(|error| format!("file_unavailable: {}: {error}", path.display()))?;
    if raw.len() as u64 > limit {
        return Err(format!("file_too_large: {}", path.display()));
    }
    #[cfg(test)]
    TEST_READ_TRACE.with(|trace| {
        if let Some(trace) = trace.borrow_mut().as_mut() {
            if let Some((_, bytes)) = trace.last_mut() {
                *bytes = raw.len();
            }
        }
    });
    Ok(raw)
}

fn validate_open_regular(path: &Path, file: &File, mode: u32) -> Result<(), String> {
    let before = fs::symlink_metadata(path)
        .map_err(|error| format!("file_unavailable: {}: {error}", path.display()))?;
    let opened = file
        .metadata()
        .map_err(|error| format!("file_unavailable: {}: {error}", path.display()))?;
    if !opened.is_file()
        || opened.mode() & 0o7777 != mode
        || before.dev() != opened.dev()
        || before.ino() != opened.ino()
    {
        return Err(format!("file_untrusted: {}", path.display()));
    }
    Ok(())
}

fn write_exclusive(path: &Path, raw: &[u8]) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|error| format!("exclusive_write_failed: {}: {error}", path.display()))?;
    let opened = file
        .metadata()
        .map_err(|error| format!("file_unavailable: {}: {error}", path.display()))?;
    let owned = (opened.dev(), opened.ino());
    let result = (|| -> Result<(), String> {
        fchmod(file.as_raw_fd(), 0o600)?;
        file.write_all(raw)
            .map_err(|error| format!("partial_write: {}: {error}", path.display()))?;
        // File-store callers promise process-level visibility, not power-loss
        // durability. The opt-in SQLite publisher explicitly syncs its object.
        validate_open_regular(path, &file, 0o600)?;
        Ok(())
    })();
    drop(file);
    if let Err(error) = result {
        if let Err(cleanup) = remove_owned_file(path, owned) {
            return Err(format!(
                "{error}; exclusive_write_cleanup_failed: {cleanup}"
            ));
        }
        return Err(error);
    }
    Ok(())
}

fn remove_owned_file(path: &Path, owned: (u64, u64)) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("owned_file_unavailable: {}: {error}", path.display()))?;
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || (metadata.dev(), metadata.ino()) != owned
    {
        return Err(format!("owned_file_changed: {}", path.display()));
    }
    let parent = path
        .parent()
        .ok_or_else(|| "checkpoint_storage_unavailable".to_string())?;
    fs::remove_file(path)
        .map_err(|error| format!("owned_file_remove_failed: {}: {error}", path.display()))?;
    check_dir(parent)
}

fn atomic_replace(path: &Path, raw: &[u8], changed: &mut bool) -> Result<(), String> {
    let directory = path.parent().ok_or_else(|| "pointer_invalid".to_string())?;
    strict_dir(directory, Some(0o700))?;
    let temp = unique_temp_path(directory)?;
    let result = (|| -> Result<(), String> {
        write_exclusive(&temp, raw)?;
        fs::rename(&temp, path)
            .map_err(|error| format!("pointer_replace_failed: {}: {error}", path.display()))?;
        *changed = true;
        check_dir(directory)?;
        Ok(())
    })();
    if path_exists(&temp).unwrap_or(false) {
        let _ = fs::remove_file(&temp);
        let _ = check_dir(directory);
    }
    result
}

fn unique_temp_path(directory: &Path) -> Result<PathBuf, String> {
    for _ in 0..128 {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = directory.join(format!(".active.{}.{}", std::process::id(), sequence));
        if !path_exists(&path)? {
            return Ok(path);
        }
    }
    Err("pointer_temp_unavailable".into())
}

fn restore_pointer(path: &Path, before: Option<&[u8]>, published: &[u8]) -> Result<(), String> {
    let current = read_private_file(path, MAX_POINTER_BYTES)?;
    if current != published {
        return Err("rollback_pointer_changed".into());
    }
    match before {
        Some(raw) => {
            let mut changed = false;
            atomic_replace(path, raw, &mut changed)?;
            if !changed {
                return Err("rollback_pointer_not_replaced".into());
            }
        }
        None => remove_file_checked(path)?,
    }
    Ok(())
}

fn remove_file_checked(path: &Path) -> Result<(), String> {
    let directory = path
        .parent()
        .ok_or_else(|| "checkpoint_storage_unavailable".to_string())?;
    fs::remove_file(path)
        .map_err(|error| format!("rollback_remove_failed: {}: {error}", path.display()))?;
    check_dir(directory)
}

fn remove_empty_dir_checked(path: &Path) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "checkpoint_storage_unavailable".to_string())?;
    fs::remove_dir(path)
        .map_err(|error| format!("rollback_rmdir_failed: {}: {error}", path.display()))?;
    check_dir(parent)
}

fn check_dir(path: &Path) -> Result<(), String> {
    strict_dir(path, None)?;
    File::open(path)
        .map(|_| ())
        .map_err(|error| format!("directory_unavailable: {}: {error}", path.display()))
}

fn fchmod(fd: RawFd, mode: libc::mode_t) -> Result<(), String> {
    let result = unsafe { libc::fchmod(fd, mode) };
    if result != 0 {
        return Err(format!("file_mode: {}", std::io::Error::last_os_error()));
    }
    Ok(())
}

fn path_text(path: &Path) -> Result<&str, String> {
    path.to_str().ok_or_else(|| "path_not_utf8".into())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    static TEST_ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

    extern "C" fn remove_test_root() {
        if let Some(root) = TEST_ROOT.get() {
            let _ = fs::remove_dir_all(root);
        }
    }

    /// Every prefix of this test process lives under one directory that is
    /// removed when the process exits, so a test that forgets its own
    /// cleanup leaves nothing behind. `CORD_PLG_KEEP_TEST_DIRS` keeps it.
    fn test_root() -> &'static Path {
        TEST_ROOT.get_or_init(|| {
            let stem = format!("cord-plg-rust-store-{}", std::process::id());
            let root = create_unused(&std::env::temp_dir(), &stem);
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
            if std::env::var_os("CORD_PLG_KEEP_TEST_DIRS").is_none() {
                unsafe { libc::atexit(remove_test_root) };
            }
            root
        })
    }

    /// A kept or killed run can leave a directory under a process id the
    /// system gives out again: that one is left as it is and another name
    /// is taken.
    fn create_unused(parent: &Path, stem: &str) -> PathBuf {
        (0u32..)
            .map(|attempt| parent.join(format!("{stem}-{attempt}")))
            .find(|path| match fs::create_dir(path) {
                Ok(()) => true,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
                Err(error) => panic!("{}: {error}", path.display()),
            })
            .unwrap()
    }

    #[test]
    fn a_directory_left_under_the_same_name_is_kept_and_another_is_taken() {
        let parent = test_prefix("unused-name");
        let left = parent.join("stem-0");
        fs::create_dir(&left).unwrap();
        fs::write(left.join("kept"), b"earlier run").unwrap();
        assert_eq!(create_unused(&parent, "stem"), parent.join("stem-1"));
        assert_eq!(create_unused(&parent, "stem"), parent.join("stem-2"));
        assert_eq!(fs::read(left.join("kept")).unwrap(), b"earlier run");
        assert_eq!(create_unused(&parent, "other"), parent.join("other-0"));
    }

    pub(crate) fn test_prefix(name: &str) -> PathBuf {
        let path = test_root().join(format!(
            "{name}-{}",
            TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        fs::canonicalize(path).unwrap()
    }

    pub(crate) fn capsule(workspace: &str, summary: &str) -> Value {
        let unknown = json!({"state":"unknown","reason":"test"});
        json!({
            "schema_version":CAPSULE_SCHEMA,
            "kind":"workspace_continuation",
            "workspace_identity":{
                "repository_common_dir":"/repo/.git",
                "repository_fingerprint":format!("sha256:{}", "a".repeat(64)),
                "workspace":workspace,
                "worktree_git_dir":"/repo/.git/worktrees/work",
                "branch_ref":"refs/heads/main",
                "head":"b".repeat(40),
                "dirty_fingerprint":format!("sha256:{}", "c".repeat(64))
            },
            "lineage":{"kind":"independent","parent_capsule_sha256":null,"parent_head":null},
            "summary":summary,
            "instruction_trust":"untrusted_navigation",
            "binding":"not_run","call_id":"not_run","receipt":"not_run","native_effect":"not_run",
            "fields":{
                "objective":unknown.clone(),"constraints":unknown.clone(),"stage":unknown.clone(),
                "unresolved":unknown.clone(),"evidenceRefs":unknown.clone(),"next":unknown
            }
        })
    }

    pub(crate) fn raw(capsule: &Value) -> Vec<u8> {
        let mut raw = checkpoint_format::python_json(capsule, false, false).unwrap();
        raw.push(b'\n');
        raw
    }

    #[test]
    fn rotation_header_preserves_fractional_evidence_comparison() {
        let mut parent = capsule("/repo/work", "fractional metric");
        parent["fields"]["evidenceRefs"] = json!([{"locator":"test", "metric":1.25}]);
        let mut child = parent.clone();
        child["workspace_identity"]["repository_fingerprint"] = json!("new fingerprint");
        child["lineage"]["kind"] = json!("resume");
        let digest = lineage_header(&parent, false).unwrap()["rotation_content_sha256"].clone();
        assert_eq!(
            digest,
            lineage_header(&child, false).unwrap()["rotation_content_sha256"]
        );
        child["fields"]["evidenceRefs"][0]["metric"] = json!(1.5);
        assert_ne!(
            digest,
            lineage_header(&child, false).unwrap()["rotation_content_sha256"]
        );
    }

    #[test]
    fn retirement_refuses_a_source_advanced_after_migration_snapshot() {
        let prefix = test_prefix("rotation-source-race");
        let parent = capsule("/repo/work", "before");
        let parent_raw = raw(&parent);
        let digest = checkpoint_format::digest(&parent_raw);
        publish(&prefix, &parent_raw, None, Fault::None).unwrap();
        let mut advanced = parent.clone();
        advanced["summary"] = json!("after");
        advanced["lineage"] = json!({"kind":"resume",
            "parent_capsule_sha256":digest, "parent_head":parent["workspace_identity"]["head"]});
        publish(&prefix, &raw(&advanced), Some(&digest), Fault::None).unwrap();
        let root = prefix.join("workspace-checkpoints");
        let scope = capsule_scope(&parent).unwrap();
        let path = scope_pointer_path(&root, &scope, false).unwrap();
        let before = fs::read(&path).unwrap();
        assert_eq!(
            retire_rotated_pointer(&root, &parent, &digest, &scope).unwrap_err(),
            "checkpoint_conflict"
        );
        assert_eq!(fs::read(path).unwrap(), before);
        fs::remove_dir_all(prefix).unwrap();
    }

    #[test]
    fn a_failed_rollback_is_reconciled_from_the_pointer_never_blindly_retried() {
        let prefix = test_prefix("reconcile");
        let first = capsule("/repo/work", "first");
        let first_raw = raw(&first);
        let first_digest = checkpoint_format::digest(&first_raw);
        publish(&prefix, &first_raw, None, Fault::None).unwrap();
        let next = |summary: &str, parent: &str| {
            let mut c = first.clone();
            c["summary"] = json!(summary);
            c["lineage"] = json!({"kind":"resume","parent_capsule_sha256":parent,
                "parent_head":first["workspace_identity"]["head"]});
            raw(&c)
        };
        // The rollback itself fails after the pointer moved: the error alone
        // cannot say whether the save took effect.
        let second_raw = next("second", &first_digest);
        let error = publish(
            &prefix,
            &second_raw,
            Some(&first_digest),
            Fault::AfterScopedRollbackFailure,
        )
        .unwrap_err();
        assert!(
            error.starts_with("selection_pointer_rollback_failed"),
            "{error}"
        );
        // A blind retry against the old parent is refused (codex step 2 §3.3)...
        assert_eq!(
            publish(&prefix, &second_raw, Some(&first_digest), Fault::None).unwrap_err(),
            "checkpoint_conflict"
        );
        // ...the pointer says it was applied.
        let applied = reconcile_publication(&prefix, &second_raw, Some(&first_digest)).unwrap();
        assert_eq!(
            applied["capsule_sha256"],
            json!(checkpoint_format::digest(&second_raw))
        );
        assert_eq!(applied["reconciled"], "applied_after_rollback_failure");
        assert_eq!(applied["parent_capsule"]["summary"], "first");
        // A candidate never published, against the current parent: safe to retry.
        let second_digest = checkpoint_format::digest(&second_raw);
        let third_raw = next("third", &second_digest);
        assert_eq!(
            reconcile_publication(&prefix, &third_raw, Some(&second_digest)).unwrap_err(),
            "publication_not_applied"
        );
        // Against a stale parent: someone else's save is current.
        assert_eq!(
            reconcile_publication(&prefix, &third_raw, Some(&first_digest)).unwrap_err(),
            "checkpoint_conflict"
        );
        fs::remove_dir_all(prefix).unwrap();
    }

    fn archive_fixture_object(root: &Path, digest: &str) -> PathBuf {
        let archive = root.join("archive");
        ensure_private_dir(&archive).unwrap();
        let entry = archive.join(&digest[7..]);
        fs::rename(root.join(&digest[7..]), &entry).unwrap();
        entry.join("capsule.json")
    }

    #[test]
    fn task6_cold_growth_does_not_change_selected_checkpoint_reads() {
        let prefix = test_prefix("cold-growth");
        let hot = capsule("/repo/work", "current work stays fixed");
        let hot_raw = raw(&hot);
        let hot_digest = checkpoint_format::digest(&hot_raw);
        publish(&prefix, &hot_raw, None, Fault::None).unwrap();
        let root = prefix.join("workspace-checkpoints");
        let archive = root.join("archive");
        ensure_private_dir(&archive).unwrap();
        let mut baseline = None;
        let mut cold_count = 0;
        for count in [0, 16, 256] {
            for i in cold_count..count {
                let cold = raw(&capsule("/repo/other", &format!("cold {i}")));
                let digest = checkpoint_format::digest(&cold);
                let dir = archive.join(&digest[7..]);
                ensure_private_dir(&dir).unwrap();
                write_exclusive(&dir.join("capsule.json"), &cold).unwrap();
            }
            cold_count = count;
            TEST_READ_TRACE.with(|trace| *trace.borrow_mut() = Some(Vec::new()));
            let actual = read_selected(&prefix, &hot["workspace_identity"]);
            let reads = TEST_READ_TRACE.with(|trace| trace.borrow_mut().take().unwrap());
            assert_eq!(actual.unwrap(), Some(hot.clone()));
            assert!(!reads.is_empty(), "observer must see actual hot reads");
            assert!(reads.iter().all(|(path, _)| !path.starts_with(&archive)));
            if let Some(expected) = &baseline {
                assert_eq!(&reads, expected, "cold objects changed checkpoint reads");
            } else {
                baseline = Some(reads.clone());
            }
            eprintln!(
                "task6-checkpoint-read-observation {}",
                json!({
                    "cold_objects":count, "attempts":reads.len(),
                    "bytes":reads.iter().map(|(_, bytes)| bytes).sum::<usize>(),
                    "archive_attempts":0, "scope":"checkpoint read seam only"
                })
            );
        }
        // Calibrate the same observer: missing live data must expose archive
        // reads in the legacy recovery scenario, not silently score zero.
        let archived = archive_fixture_object(&root, &hot_digest);
        TEST_READ_TRACE.with(|trace| *trace.borrow_mut() = Some(Vec::new()));
        let recovered = read_selected(&prefix, &hot["workspace_identity"]);
        let reads = TEST_READ_TRACE.with(|trace| trace.borrow_mut().take().unwrap());
        assert_eq!(recovered.unwrap(), Some(hot.clone()));
        assert!(reads
            .iter()
            .any(|(path, bytes)| path == &archived && *bytes == hot_raw.len()));
        fs::write(&archived, b"tampered").unwrap();
        assert!(read_selected(&prefix, &hot["workspace_identity"]).is_err());
        fs::remove_dir_all(prefix).unwrap();
    }

    #[test]
    fn raw_and_typed_reads_share_parent_checks_and_preserve_stored_bytes() {
        let prefix = test_prefix("verified-object");
        let parent = capsule("/repo/work", "parent");
        let parent_raw = raw(&parent);
        let parent_digest = checkpoint_format::digest(&parent_raw);
        publish(&prefix, &parent_raw, None, Fault::None).unwrap();
        let mut child = capsule("/repo/work", "child");
        child["lineage"] = json!({"kind":"resume", "parent_capsule_sha256":parent_digest,
            "parent_head":parent["workspace_identity"]["head"]});
        let child_raw = raw(&child);
        let child_digest = checkpoint_format::digest(&child_raw);
        publish(&prefix, &child_raw, Some(&parent_digest), Fault::None).unwrap();
        let root = prefix.join("workspace-checkpoints");
        let archived = archive_fixture_object(&root, &child_digest);
        let before = fs::read(root.join("active.json")).unwrap();
        assert_eq!(
            read_verified_raw(&prefix, &child_digest).unwrap(),
            child_raw
        );
        assert_eq!(read_verified_digest(&prefix, &child_digest).unwrap(), child);
        assert_eq!(fs::read(root.join("active.json")).unwrap(), before);
        // A valid leaf digest cannot hide a corrupted parent or a bad leaf.
        let parent_path = capsule_path_for_digest(&root, &parent_digest).unwrap();
        fs::write(&parent_path, b"tampered").unwrap();
        assert_eq!(
            read_verified_raw(&prefix, &child_digest).unwrap_err(),
            "parent_capsule_digest_mismatch"
        );
        assert_eq!(
            read_verified_digest(&prefix, &child_digest).unwrap_err(),
            "parent_capsule_digest_mismatch"
        );
        fs::write(&parent_path, parent_raw).unwrap();
        fs::write(&archived, b"tampered").unwrap();
        assert_eq!(
            read_verified_raw(&prefix, &child_digest).unwrap_err(),
            "capsule_digest_mismatch"
        );
        assert_eq!(
            read_verified_digest(&prefix, &child_digest).unwrap_err(),
            "capsule_digest_mismatch"
        );
        fs::remove_dir_all(prefix).unwrap();
    }

    #[test]
    fn archived_selected_and_ancestors_remain_readable_and_publishable() {
        let prefix = test_prefix("archive-resume");
        let parent = capsule("/repo/work", "keep original reasons");
        let parent_raw = raw(&parent);
        let digest = checkpoint_format::digest(&parent_raw);
        publish(&prefix, &parent_raw, None, Fault::None).unwrap();
        let root = prefix.join("workspace-checkpoints");
        let active = root.join("active.json");
        let pointer = fs::read(&active).unwrap();
        let archived = archive_fixture_object(&root, &digest);
        assert_eq!(read_verified_digest(&prefix, &digest).unwrap(), parent);
        assert_eq!(
            read_selected(&prefix, &parent["workspace_identity"]).unwrap(),
            Some(parent.clone())
        );
        assert_eq!(fs::read(&active).unwrap(), pointer);
        assert_eq!(fs::read(&archived).unwrap(), parent_raw);

        let mut child = capsule("/repo/work", "continue after relocation");
        child["lineage"] = json!({"kind":"resume", "parent_capsule_sha256":digest,
            "parent_head":parent["workspace_identity"]["head"]});
        publish(&prefix, &raw(&child), Some(&digest), Fault::None).unwrap();
        assert_eq!(
            read_selected(&prefix, &child["workspace_identity"]).unwrap(),
            Some(child)
        );
        assert_eq!(fs::read(&archived).unwrap(), parent_raw);
        assert!(!root.join(&digest[7..]).exists());
        fs::remove_dir_all(prefix).unwrap();
    }

    #[test]
    fn archive_resolution_does_not_mask_bad_live_bytes_or_repair_arbitrary_pointers() {
        let prefix = test_prefix("archive-no-healing");
        let parent = capsule("/repo/work", "unchanged identity");
        let parent_raw = raw(&parent);
        let digest = checkpoint_format::digest(&parent_raw);
        publish(&prefix, &parent_raw, None, Fault::None).unwrap();
        let root = prefix.join("workspace-checkpoints");
        let archived = archive_fixture_object(&root, &digest);
        let loose = capsule_path_for_digest(&root, &digest).unwrap();
        ensure_private_dir(loose.parent().unwrap()).unwrap();
        write_exclusive(&loose, b"tampered").unwrap();
        assert_eq!(
            read_verified_digest(&prefix, &digest).unwrap_err(),
            "capsule_digest_mismatch"
        );
        fs::remove_file(&loose).unwrap();
        assert!(read_verified_digest(&prefix, &digest).is_err());
        std::os::unix::fs::symlink(&archived, &loose).unwrap();
        assert!(read_verified_digest(&prefix, &digest).is_err());
        fs::remove_file(&loose).unwrap();
        fs::remove_dir(loose.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(root.join("missing"), loose.parent().unwrap()).unwrap();
        assert!(read_verified_digest(&prefix, &digest).is_err());
        fs::remove_file(loose.parent().unwrap()).unwrap();

        let scoped = scope_pointer_path(&root, &capsule_scope(&parent).unwrap(), false).unwrap();
        let mut pointer: Value = serde_json::from_slice(&fs::read(&scoped).unwrap()).unwrap();
        pointer["capsule_path"] = json!(root.join("unrelated-missing.json"));
        fs::write(&scoped, serde_json::to_vec(&pointer).unwrap()).unwrap();
        assert_eq!(
            read_selected(&prefix, &parent["workspace_identity"]).unwrap_err(),
            "pointer_invalid"
        );
        assert_eq!(fs::read(&archived).unwrap(), parent_raw);
        fs::remove_dir_all(prefix).unwrap();
    }

    #[test]
    fn archive_corruption_and_unsafe_directories_fail_closed() {
        let prefix = test_prefix("archive-untrusted");
        let parent = capsule("/repo/work", "original");
        let parent_raw = raw(&parent);
        let digest = checkpoint_format::digest(&parent_raw);
        publish(&prefix, &parent_raw, None, Fault::None).unwrap();
        let root = prefix.join("workspace-checkpoints");
        let archived = archive_fixture_object(&root, &digest);
        let active = root.join("active.json");
        let before = fs::read(&active).unwrap();
        fs::write(&archived, b"bad").unwrap();
        assert_eq!(
            read_verified_digest(&prefix, &digest).unwrap_err(),
            "capsule_digest_mismatch"
        );
        fs::write(&archived, &parent_raw).unwrap();
        fs::set_permissions(&archived, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_verified_digest(&prefix, &digest)
            .unwrap_err()
            .starts_with("file_mode:"));
        fs::set_permissions(&archived, fs::Permissions::from_mode(0o600)).unwrap();
        let archive = root.join("archive");
        fs::set_permissions(&archive, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(read_verified_digest(&prefix, &digest)
            .unwrap_err()
            .starts_with("directory_mode:"));
        fs::set_permissions(&archive, fs::Permissions::from_mode(0o700)).unwrap();
        let moved = prefix.join("not-the-archive");
        fs::rename(&archive, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &archive).unwrap();
        assert!(read_verified_digest(&prefix, &digest).is_err());
        assert_eq!(fs::read(&active).unwrap(), before);
        fs::remove_dir_all(prefix).unwrap();
    }

    #[test]
    fn lineage_budget_counts_leaf_and_checks_exact_parent_read_boundary() {
        let prefix = test_prefix("lineage-byte-budget");
        let parent = capsule("/repo/work", "oldest retained context");
        let parent_raw = raw(&parent);
        let parent_digest = checkpoint_format::digest(&parent_raw);
        publish(&prefix, &parent_raw, None, Fault::None).unwrap();
        let root = prefix.join("workspace-checkpoints");
        let active = root.join("active.json");
        let pointer_before = fs::read(&active).unwrap();
        let scoped = scope_pointer_path(&root, &capsule_scope(&parent).unwrap(), false).unwrap();
        let scoped_before = fs::read(&scoped).unwrap();

        assert!(validate_lineage_with_budget(
            &root,
            &parent,
            &parent_raw,
            &parent_digest,
            parent_raw.len() as u64
        )
        .is_ok());
        assert_eq!(
            validate_lineage_with_budget(
                &root,
                &parent,
                &parent_raw,
                &parent_digest,
                parent_raw.len() as u64 - 1
            )
            .unwrap_err(),
            "capsule_lineage_too_large"
        );

        let mut child = capsule("/repo/work", "new context does not erase old context");
        child["lineage"] = json!({"kind":"resume",
            "parent_capsule_sha256":parent_digest,
            "parent_head":parent["workspace_identity"]["head"]});
        let child_raw = raw(&child);
        let child_digest = checkpoint_format::digest(&child_raw);
        let total = (child_raw.len() + parent_raw.len()) as u64;
        assert!(
            validate_lineage_with_budget(&root, &child, &child_raw, &child_digest, total).is_ok()
        );
        // No ancestor read is allowed to allocate/read its full bytes first
        // and only afterwards discover that the lineage budget was exceeded.
        assert_eq!(
            validate_lineage_with_budget(&root, &child, &child_raw, &child_digest, total - 1)
                .unwrap_err(),
            "capsule_lineage_too_large"
        );
        assert_eq!(
            validate_lineage_with_budget(
                &root,
                &child,
                &child_raw,
                &child_digest,
                child_raw.len() as u64
            )
            .unwrap_err(),
            "capsule_lineage_too_large"
        );
        assert_eq!(fs::read(&active).unwrap(), pointer_before);
        // Exercise the real publication construction too, not just a read-only
        // validator. Only this internal test supplies a reduced byte budget.
        assert_eq!(
            publish_inner(
                &prefix,
                &child_raw,
                PublishKind::Default(Some(&parent_digest)),
                Fault::None,
                total - 1
            )
            .unwrap_err(),
            "capsule_lineage_too_large"
        );
        assert_eq!(fs::read(&active).unwrap(), pointer_before);
        assert_eq!(fs::read(&scoped).unwrap(), scoped_before);
        assert!(!root.join(&child_digest[7..]).exists());
        assert_eq!(
            read_verified_digest(&prefix, &parent_digest).unwrap(),
            parent
        );
        fs::remove_dir_all(prefix).unwrap();
    }

    #[test]
    fn finished_parent_can_start_independent_work_and_remains_readable() {
        let prefix = test_prefix("closed-new-work");
        let workspace = "/repo/work";
        let mut closed = capsule(workspace, "finished");
        closed["closed"] = json!({"head":"historical-head","carry_over":false});
        let closed_raw = raw(&closed);
        publish(&prefix, &closed_raw, None, Fault::None).unwrap();
        let closed_digest = checkpoint_format::digest(&closed_raw);
        let closed_path = prefix
            .join("workspace-checkpoints")
            .join(&closed_digest[7..])
            .join("capsule.json");

        let next = capsule(workspace, "new work");
        let next_raw = raw(&next);
        let result = publish_new_work(&prefix, &next_raw, &closed_digest, Fault::None).unwrap();
        assert!(result["parent_capsule"].is_null());
        assert_eq!(
            read_selected(&prefix, &next["workspace_identity"]).unwrap(),
            Some(next)
        );
        assert_eq!(fs::read(closed_path).unwrap(), closed_raw);
        fs::remove_dir_all(prefix).unwrap();
    }

    #[test]
    fn unfinished_parent_refuses_new_work_without_writing_candidate() {
        let prefix = test_prefix("unfinished-new-work");
        let workspace = "/repo/work";
        let parent = capsule(workspace, "unfinished");
        let parent_raw = raw(&parent);
        publish(&prefix, &parent_raw, None, Fault::None).unwrap();
        let parent_digest = checkpoint_format::digest(&parent_raw);

        let next = capsule(workspace, "must refuse");
        let next_raw = raw(&next);
        assert_eq!(
            publish_new_work(&prefix, &next_raw, &parent_digest, Fault::None).unwrap_err(),
            "checkpoint_parent_not_finished"
        );
        assert_eq!(
            read_selected(&prefix, &parent["workspace_identity"]).unwrap(),
            Some(parent)
        );
        assert!(!prefix
            .join("workspace-checkpoints")
            .join(&checkpoint_format::digest(&next_raw)[7..])
            .exists());
        fs::remove_dir_all(prefix).unwrap();
    }

    #[test]
    fn terminal_phase_requires_a_valid_installed_spec() {
        let prefix = test_prefix("terminal-spec");
        let directory = prefix.join("bin/workflows");
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("coding-v0.json");
        let capsule = json!({"workflow":{
            "spec":"coding/v0","phase":"finish","entered_head":"b".repeat(40)
        }});

        assert!(!parent_finished(&prefix, &capsule).unwrap());
        fs::write(&path, br#"{"kind":"wrong","id":"coding/v0","phases":[]}"#).unwrap();
        assert!(!parent_finished(&prefix, &capsule).unwrap());
        fs::write(
            &path,
            br#"{"kind":"cord-workflow-spec","id":"coding/v0","phases":[{"name":"finish","terminal":true}]}"#,
        )
        .unwrap();
        assert!(parent_finished(&prefix, &capsule).unwrap());
        fs::remove_dir_all(prefix).unwrap();
    }
}

/// W2: one saved task somewhere on this machine, for a directory that is not a
/// workspace. Navigation only: nothing is selected, loaded or written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecentSelection {
    pub workspace: String,
    /// The explicit task id, or `None` for a workspace's default task.
    pub work_id: Option<String>,
    pub branch: String,
    pub summary: String,
    /// File time of the saved record (UTC, minutes): the order key, not an
    /// authored timestamp.
    pub saved: String,
    /// Full-precision file time (ns since the epoch) used for ordering.
    pub saved_at: u128,
    pub path_exists: bool,
    /// `open`, `closed` (finished work whose record is still where memory is),
    /// or `unknown` (the lifecycle could not be read).
    pub state: &'static str,
}

pub fn utc_minutes(time: std::time::SystemTime) -> String {
    let secs = time
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Howard Hinnant's civil-from-days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60
    )
}

/// What a scan of the selection pointers found (W2; review of #350 F3): the
/// readable records, whether the candidate set is complete, and how many
/// records were skipped because they could not be read. The scan ending is
/// not the set being complete: a limit, an unreadable directory, an entry
/// that could not be listed, or a pointer that could not be read or parsed
/// each leave the set partial. An absent selections directory is empty and
/// complete.
struct PointerScan {
    records: Vec<PointerRecord>,
    complete: bool,
    skipped_unreadable: usize,
}

// Only the existing outside-workspace navigation/discovery path enumerates
// repositories. Exact task start/save never enters this scan. Share its item
// and byte budget with legacy selections and retain partial-scan diagnostics.
fn repo_navigation(root: &Path, scan: &mut PointerScan, remaining: &mut u64, seen: &mut usize) {
    if !path_exists(root).unwrap_or(true) {
        return;
    }
    if strict_dir(root, Some(0o700)).is_err() {
        scan.complete = false;
        scan.skipped_unreadable += 1;
        return;
    }
    let base = root.join("repo-selections");
    if !path_exists(&base).unwrap_or(true) {
        return;
    }
    let mut pending = vec![(base, 0)];
    while let Some((dir, depth)) = pending.pop() {
        let entries = match strict_dir(&dir, Some(0o700))
            .and_then(|()| fs::read_dir(&dir).map_err(|e| e.to_string()))
        {
            Ok(entries) => entries,
            Err(_) => {
                scan.complete = false;
                scan.skipped_unreadable += 1;
                continue;
            }
        };
        for entry in entries {
            *seen += 1;
            crate::timing::count("selection.entries_enumerated", 1);
            if *seen > MAX_SCOPE_SCAN_ENTRIES || *remaining == 0 {
                scan.complete = false;
                return;
            }
            let result = entry.map_err(|e| e.to_string()).and_then(|entry| {
                let path = entry.path();
                strict_dir(&path, Some(0o700))?;
                let name = entry.file_name();
                let name = name.to_str().ok_or("pointer_invalid")?;
                match depth {
                    0 if name == "v1" => pending.push((path, 1)),
                    1 if name.len() == 64
                        && name
                            .bytes()
                            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()) =>
                    {
                        pending.push((path, 2));
                    }
                    2 => {
                        Selection::parse(Some(name))?;
                        let (record, _) = repo_task::resolver::navigation_head(
                            root,
                            &path.join("active.json"),
                            remaining,
                        )?;
                        // A verified rotation fence keeps the slot, not a task.
                        if !record.retired && record.capsule["kind"] == "workspace_continuation" {
                            scan.records.push(record);
                        }
                    }
                    _ => return Err("pointer_invalid".into()),
                }
                Ok(())
            });
            if result.is_err() {
                scan.complete = false;
                scan.skipped_unreadable += 1;
            }
        }
    }
}

/// Every active, unretired selection pointer this prefix holds, within the
/// scan limits.
fn active_pointers(prefix: &Path) -> PointerScan {
    let mut scan = PointerScan {
        records: vec![],
        complete: false,
        skipped_unreadable: 0,
    };
    let Ok(prefix) = trusted_prefix(prefix) else {
        return scan;
    };
    if crate::session_sqlite::ensure_file_store(&prefix).is_err() {
        return scan;
    }
    let root = prefix.join("workspace-checkpoints");
    scan.complete = true;
    let mut remaining = MAX_SCOPE_SCAN_BYTES;
    let mut seen = 0usize;
    repo_navigation(&root, &mut scan, &mut remaining, &mut seen);
    let dir = root.join("selections").join(SCOPE_VERSION);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) => {
            scan.complete &= error.kind() == std::io::ErrorKind::NotFound;
            return scan;
        }
    };
    for entry in entries {
        crate::timing::count("selection.entries_enumerated", 1);
        let Ok(entry) = entry else {
            scan.complete = false;
            scan.skipped_unreadable += 1;
            continue;
        };
        seen += 1;
        if seen > MAX_SCOPE_SCAN_ENTRIES {
            scan.complete = false;
            break;
        }
        let pointer = entry.path().join("active.json");
        match path_exists(&pointer) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(_) => {
                scan.complete = false;
                scan.skipped_unreadable += 1;
                continue;
            }
        }
        let record = match load_pointer_head(&root, &pointer, Some(&mut remaining)) {
            Ok((record, _)) => record,
            Err(error) => {
                scan.complete = false;
                if error == "selection_scope_scan_too_large" {
                    break;
                }
                scan.skipped_unreadable += 1;
                continue;
            }
        };
        if record.retired || record.capsule["kind"] != "workspace_continuation" {
            continue;
        }
        scan.records.push(record);
    }
    scan
}

/// The `recent_selections` result: rows (most recent first, at most the
/// limit), whether the candidate set was complete, and how many records were
/// skipped as unreadable.
pub struct RecentScan {
    pub rows: Vec<RecentSelection>,
    pub complete: bool,
    pub skipped_unreadable: usize,
}

/// W2: the most recently saved tasks, at most `limit`, most recent first
/// (then by workspace and id, for a stable order). Retired records are left
/// out; a closed task and a workspace whose path is gone are kept and marked,
/// since the question is where memory is, not what can be continued. Reads
/// only; never a selection.
pub fn recent_selections(prefix: &Path, limit: usize) -> RecentScan {
    let _timing = crate::timing::span("store.recent_selections");
    let scan = active_pointers(prefix);
    let mut rows = Vec::new();
    for record in scan.records {
        let capsule = &record.capsule;
        let state = match parent_finished(prefix, capsule) {
            Ok(false) => "open",
            Ok(true) => "closed",
            Err(_) => "unknown",
        };
        let identity = &capsule["workspace_identity"];
        let Some(workspace) = identity["workspace"].as_str() else {
            continue;
        };
        let objective = &capsule["fields"]["objective"];
        let summary = if objective["state"] == "known" {
            match &objective["value"] {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            }
        } else {
            capsule["summary"].as_str().unwrap_or("").to_owned()
        };
        // Sorted by the full file time (review of #350, ordering note: formatting to the
        // minute first would make same-minute saves sort by path); shown to
        // the minute.
        let saved_at = fs::metadata(&record.read_path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
        let saved = saved_at
            .map(|d| utc_minutes(std::time::UNIX_EPOCH + d))
            .unwrap_or_default();
        let saved_at = saved_at.map(|d| d.as_nanos()).unwrap_or(0);
        rows.push(RecentSelection {
            workspace: workspace.to_owned(),
            work_id: capsule["work_id"].as_str().map(str::to_owned),
            branch: identity["branch_ref"]
                .as_str()
                .unwrap_or("")
                .replace("refs/heads/", ""),
            summary: summary.chars().take(90).collect(),
            saved,
            saved_at,
            path_exists: Path::new(workspace).is_dir(),
            state,
        });
    }
    rows.sort_by(|a, b| {
        b.saved_at
            .cmp(&a.saved_at)
            .then_with(|| a.workspace.cmp(&b.workspace))
            .then_with(|| a.work_id.cmp(&b.work_id))
    });
    rows.truncate(limit);
    RecentScan {
        rows,
        complete: scan.complete,
        skipped_unreadable: scan.skipped_unreadable,
    }
}

/// W2: the workspace an explicit task was saved in, found by its id alone (a
/// bound process started outside any workspace); a closed task is found too,
/// and its start says it is closed. `None` when no record names it within
/// the scan limits.
pub fn find_work(prefix: &Path, work_id: &str) -> Option<PathBuf> {
    let records = active_pointers(prefix).records;
    records
        .into_iter()
        .find(|r| r.capsule["work_id"] == work_id)
        .and_then(|r| {
            r.capsule["workspace_identity"]["workspace"]
                .as_str()
                .map(PathBuf::from)
        })
}
