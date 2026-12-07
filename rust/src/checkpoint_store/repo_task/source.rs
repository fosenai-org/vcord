//! Read-only inspection of the old selection before repository registration.
//!
//! This qualifies sources and legacy family eligibility, not publication.
//! Durable publication, protected worker references and recovery remain pending.
//! In particular the short lock below does not re-audit every immutable byte.
use super::{repo_key, RegistrationClaim, RULE};
use crate::checkpoint_store::{self as store, checkpoint_format, ReadSelectionLock, Selection};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub(in crate::checkpoint_store) mod publication;

/// New Git tasks use the same proof, fence and unique-head commit as migration.
/// No legacy active task is made visible on the way to the repository head.
pub(crate) fn create(prefix: &Path, raw: &[u8]) -> Result<(Value, Vec<u8>), String> {
    publication::create(prefix, raw, publication::Fault::None)
}

const MAX_NODES: usize = store::TASK_HISTORY_NODES;
const MAX_PRIMARY_NODES: usize = store::TASK_REPORT_NODES;
const MAX_CHAIN_BYTES: u64 = store::TASK_HISTORY_BYTES;
const CHANGED: &str = "task_registration_source_changed";

/// Explicit management entry. A preview digest binds sources, not a permission
/// bit; apply repeats their complete qualification before publishing anything.
pub fn register(
    prefix: &Path,
    workspace: &Path,
    work_id: &str,
    expected: &str,
    dry_run: bool,
    apply_plan: Option<&str>,
) -> Result<Value, String> {
    if dry_run == apply_plan.is_some() {
        return Err("task_registration_mode_required".into());
    }
    Selection::parse(Some(work_id))?;
    store::require_digest(expected)?;
    let prefix = store::trusted_prefix(prefix)?;
    crate::session_sqlite::ensure_file_store(&prefix)?;
    let identity = crate::git_basis::identity(workspace)?;
    let root = prefix.join("workspace-checkpoints");
    if let Some(plan) = apply_plan {
        store::require_digest(plan)?;
        let relative = PathBuf::from("registration-proofs/v1")
            .join(&plan[7..])
            .join("proof.json");
        if store::path_exists(&root.join(&relative))? {
            let proof = super::address::read_claim(&root, plan, &mut (super::MAX_BYTES as u64))?;
            if proof.value["work_id"] != work_id
                || proof.value["source_head"] != expected
                || proof.value["source_identity"]["workspace"] != identity["workspace"]
                || proof.value["repo_key"] != repo_key(&identity)?
            {
                return Err("task_registration_plan_mismatch".into());
            }
            let path = store::scope_pointer_path(
                &root,
                proof.value["source_scope"].as_str().ok_or(CHANGED)?,
                false,
            )?;
            if store::path_exists(&path)? {
                let (selected, raw) = store::load_pointer_head(&root, &path, None)?;
                if selected.retired {
                    proof
                        .check_fence(&raw, proof.value["source_scope"].as_str().ok_or(CHANGED)?)?;
                    return SourceInspection::recover(&prefix, plan);
                }
            }
        }
    }
    // Two exact legacy slots, never a prefix-wide task search. An existing
    // explicit slot takes precedence; damage/conflict cannot fall back.
    let explicit_scope =
        Selection::Work(work_id).scope(&checkpoint_format::scope_digest(&identity)?)?;
    let explicit_path = store::scope_pointer_path(&root, &explicit_scope, false)?;
    let source_id = store::path_exists(&explicit_path)?.then_some(work_id);
    let inspection = SourceInspection::read(&prefix, workspace, source_id, work_id, expected)?;
    if dry_run {
        let mut receipt = json!({"result":"ready", "command":"memory_register_task", "read_only":true,
            "plan_sha256":inspection.claim.digest(), "registration":inspection.claim.value,
            "history_nodes":inspection.history_nodes(), "dependency_nodes":inspection.dependency_nodes(),
            "source_bytes":inspection.history_bytes()+inspection.reference_bytes()+inspection.source_bytes()+inspection.family_bytes(),
            "rotated_references":inspection.rotated_references(), "confirmation_references":inspection.confirmation_references(),
            "worker_references":inspection.worker_references(),
            "ended_history_without_user_authority":inspection.sources.ended_unproven});
        if let Some(kept) = &inspection.sources.unplaced_history {
            receipt["unplaced_history"] = json!({"members":kept["members"], "why":unplaced_why()});
        }
        return Ok(receipt);
    }
    inspection.bind_requested_plan(apply_plan.ok_or("task_registration_mode_required")?)?;
    inspection.publish(publication::Fault::None)
}

/// Original pointer bytes and a complete, bounded primary task history.
/// Fields are private so a caller cannot replace verified material with claims.
#[derive(Debug)]
pub struct SourceInspection {
    recovery: bool,
    prefix: PathBuf,
    workspace: PathBuf,
    observed_identity: Value,
    source_id: Option<String>,
    pointer_path: PathBuf,
    pointer_raw: Vec<u8>,
    claim: RegistrationClaim,
    history: store::query_read::TaskChain,
    provenance: Vec<(String, Value)>,
    audit_scope: store::generation::RegistrationScope,
    rotations: RotationReferences,
    sources: crate::session::registration::Sources,
    family_coverage: Option<Value>,
    family_finished: Vec<Value>,
    family_bytes: u64,
}

fn unplaced_why() -> &'static str {
    if std::env::var("CORD_PLG_LANG").as_deref() == Ok("zh") {
        "这些已结束的关系作为没有用户授权的历史保留：设定它们的用户原话有多条相同记录，分不出是哪一条。"
    } else {
        "These ended relations are kept as history without the user's authority: the user's words that set them cannot be told apart among several identical records."
    }
}

fn read_sources(
    prefix: &Path,
    workspace: &Path,
    source_id: Option<&str>,
    task: &crate::task_structure::TaskIdentity,
    history: &store::query_read::TaskChain,
    limit: u64,
) -> Result<crate::session::registration::Sources, String> {
    let sources = crate::session::registration::Sources::read(
        prefix,
        workspace.to_str().ok_or("workspace_invalid")?,
        source_id,
        task,
        &history.nodes,
        limit,
    )?;
    #[cfg(test)]
    let sources = tests::decision::provide(sources);
    Ok(sources)
}

/// Only exact locators derived from verified primary members. These are
/// preservation references, never another active selection or task membership.
#[derive(Debug)]
struct RotationReferences {
    originals: BTreeMap<PathBuf, Option<Vec<u8>>>,
    read_bytes: u64,
}

impl RotationReferences {
    fn read(
        root: &Path,
        history: &store::query_read::TaskChain,
        limit: u64,
    ) -> Result<Self, String> {
        let mut candidates: BTreeMap<PathBuf, Vec<(&str, &Value)>> = BTreeMap::new();
        for (digest, cap) in &history.nodes {
            let active = store::scope_pointer_path(root, &store::capsule_scope(cap)?, false)?;
            let path = active.with_file_name(format!("rotated-{}.json", &digest[7..19]));
            candidates.entry(path).or_default().push((digest, cap));
        }
        let mut remaining = limit;
        let mut originals = BTreeMap::new();
        for (path, members) in candidates {
            let raw = if store::path_exists(&path)? {
                // Reuse the strict pointer reader, including archive fallback.
                // Its extra pointer AND capsule bytes share the cold budget.
                let (record, _) = store::load_pointer_head(root, &path, Some(&mut remaining))?;
                if record.retired
                    || !members
                        .iter()
                        .any(|(digest, cap)| record.digest == *digest && record.capsule == **cap)
                {
                    return Err("task_registration_rotated_reference_mismatch".into());
                }
                Some(record.raw)
            } else {
                None
            };
            originals.insert(path, raw);
        }
        Ok(Self {
            originals,
            read_bytes: limit - remaining,
        })
    }

    fn recheck(&self, root: &Path) -> Result<(), String> {
        // No ancestry decoding or global selection scan under the lock. Check
        // absence as well: a newly retired source invalidates preparation.
        for (path, expected) in &self.originals {
            let scope = path
                .parent()
                .and_then(Path::file_name)
                .and_then(|s| s.to_str())
                .ok_or(CHANGED)?;
            store::scope_pointer_path(root, scope, false)?;
            let current = if store::path_exists(path)? {
                Some(store::read_private_file(path, store::MAX_POINTER_BYTES)?)
            } else {
                None
            };
            if &current != expected {
                return Err(CHANGED.into());
            }
        }
        Ok(())
    }

    fn count(&self) -> usize {
        self.originals.values().filter(|raw| raw.is_some()).count()
    }
}

/// Holds the existing selection lock after exact-source rechecking. It does
/// not certify the other registration dependencies or authorize publication.
pub struct CheckedSourceLock {
    _lock: ReadSelectionLock,
}

impl SourceInspection {
    pub fn read(
        prefix: &Path,
        workspace: &Path,
        source_id: Option<&str>,
        canonical_id: &str,
        expected_head: &str,
    ) -> Result<Self, String> {
        Self::read_within(
            prefix,
            workspace,
            source_id,
            canonical_id,
            expected_head,
            MAX_NODES,
            MAX_CHAIN_BYTES,
            None,
        )
    }

    pub(crate) fn recover(prefix: &Path, proof_digest: &str) -> Result<Value, String> {
        let prefix = store::trusted_prefix(prefix)?;
        let root = prefix.join("workspace-checkpoints");
        let preserved = super::preservation::read(&root, proof_digest)?;
        let value = &preserved.claim.value;
        let inspection = Self::read_within(
            &prefix,
            Path::new(
                value["source_identity"]["workspace"]
                    .as_str()
                    .ok_or(CHANGED)?,
            ),
            value["source_work_id"].as_str(),
            value["work_id"].as_str().ok_or(CHANGED)?,
            value["source_head"].as_str().ok_or(CHANGED)?,
            MAX_NODES,
            MAX_CHAIN_BYTES,
            Some(&preserved.claim),
        )?;
        inspection.publish(publication::Fault::None)
    }

    fn read_within(
        prefix: &Path,
        workspace: &Path,
        source_id: Option<&str>,
        canonical_id: &str,
        expected_head: &str,
        max_nodes: usize,
        max_bytes: u64,
        recovering: Option<&RegistrationClaim>,
    ) -> Result<Self, String> {
        if recovering.is_some_and(|claim| claim.value.get("history_decision").is_some()) {
            return Err("task_registration_recovery_requires_previous_version".into());
        }
        let selected = Selection::parse(source_id)?;
        Selection::parse(Some(canonical_id))?;
        store::require_digest(expected_head)?;
        crate::git_basis::reject_non_git_basis(workspace)?;
        let observed_identity = crate::git_basis::identity(workspace)?;
        let workspace = PathBuf::from(observed_identity["workspace"].as_str().ok_or(CHANGED)?);
        let prefix = store::trusted_prefix(prefix)?;
        let (snapshot, pointer_path, pointer_raw) = {
            let lock = store::read_selection_lock(&prefix, None)?;
            if let Some(claim) = recovering {
                recovery_source(&prefix, claim, &lock)?
            } else {
                source_pointer(&prefix, &observed_identity, selected, &lock)?
            }
        };
        if snapshot["digest"] != expected_head {
            return Err("checkpoint_conflict".into());
        }
        let source_identity = &snapshot["capsule"]["workspace_identity"];
        let created = recovering.is_some_and(|claim| claim.value["mode"] == "create_explicit");
        if let Some(claim) = recovering {
            claim.check_created_source(&snapshot["capsule"])?;
        }
        if let Some(reason) =
            crate::git_basis::continuation_lost(source_identity, &observed_identity)?
        {
            return Err(reason);
        }
        // Reuse the single strict reader, including its provenance-edge checks,
        // archive fallback, digest/format/permission checks and byte accounting.
        // The selection lock is NOT held over this potentially long cold read.
        let closure = store::query_read::read_task_closure_within(
            &prefix,
            expected_head,
            max_nodes.min(MAX_PRIMARY_NODES),
            MAX_NODES,
            max_bytes,
        )?;
        let history = closure.primary;
        if history.nodes.first().map(|(_, cap)| cap) != Some(&snapshot["capsule"]) {
            return Err(CHANGED.into());
        }
        for (_, cap) in &history.nodes {
            if Selection::from_value(cap)? != selected {
                return Err("task_registration_selection_mismatch".into());
            }
        }
        let root = &history
            .nodes
            .last()
            .ok_or("task_registration_history_empty")?
            .0;
        let mut value = json!({
            "rule":RULE, "repo_key":repo_key(source_identity)?,
            "work_id":canonical_id, "generation":if source_id.is_none() { json!(root) } else { Value::Null },
            "mode":if created { "create_explicit" } else if source_id.is_none() { "promote_default" } else { "register_explicit" },
            "source_identity":source_identity, "source_work_id":source_id,
            "source_scope":selected.scope(&checkpoint_format::scope_digest(source_identity)?)?,
            "source_head":expected_head, "root":root,
            "source_pointer_sha256":checkpoint_format::digest(&pointer_raw),
        });
        let rotations = RotationReferences::read(
            &prefix.join("workspace-checkpoints"),
            &history,
            max_bytes
                .checked_sub(history.read_bytes)
                .ok_or("task_registration_too_large")?,
        )?;
        let sources = read_sources(
            &prefix,
            &workspace,
            source_id,
            &crate::task_structure::TaskIdentity {
                work_id: canonical_id.into(),
                generation: source_id.is_none().then(|| root.clone()),
            },
            &history,
            max_bytes
                .checked_sub(history.read_bytes + rotations.read_bytes)
                .ok_or("task_registration_too_large")?,
        )?;
        if let Some(kept) = &sources.unplaced_history {
            value["unplaced_history"] = kept.clone();
        }
        #[cfg(test)]
        tests::decision::legacy(&mut value);
        let raw = checkpoint_format::python_json(&value, false, false)?;
        let digest = checkpoint_format::digest(&raw);
        if recovering.is_some_and(|original| original.digest() != digest) {
            return Err(CHANGED.into());
        }
        let claim = RegistrationClaim::parse(&raw, &digest)?;
        let mut family_finished = Vec::new();
        let mut family_bytes = 0;
        let family_coverage = if source_id.is_some() && !created {
            let coverage = store::registration_selection_coverage(&prefix)?;
            let mut remaining = max_bytes
                .checked_sub(history.read_bytes + rotations.read_bytes + sources.read_bytes)
                .ok_or("task_registration_too_large")?;
            let initial = remaining;
            family_finished = crate::task_fork_join::registration_family(
                &prefix,
                &history.nodes,
                &closure.dependencies,
                &mut remaining,
            )?;
            family_bytes = initial - remaining;
            Some(coverage)
        } else {
            None
        };
        let inspection = Self {
            recovery: recovering.is_some(),
            prefix,
            workspace,
            observed_identity,
            source_id: source_id.map(str::to_owned),
            pointer_path,
            pointer_raw,
            claim,
            audit_scope: store::generation::RegistrationScope::from_history(&history)?,
            history,
            provenance: closure.dependencies,
            rotations,
            sources,
            family_coverage,
            family_finished,
            family_bytes,
        };
        inspection.finish_read()
    }

    fn finish_read(self) -> Result<Self, String> {
        self.lock_checked()?;
        Ok(self)
    }

    fn bind_requested_plan(&self, requested: &str) -> Result<(), String> {
        if self.claim.digest() == requested {
            Ok(())
        } else {
            Err("task_registration_plan_mismatch".into())
        }
    }

    /// Explicit preparation write: immutable original bytes only, no fence or
    /// repository head. The later publisher must recheck and commit separately.
    pub(super) fn preserve_source_pointer(
        &self,
        fault: super::preservation::Fault,
    ) -> Result<PathBuf, String> {
        let _lock = self.lock_checked()?;
        let path = super::preservation::preserve(
            &self.prefix.join("workspace-checkpoints"),
            &self.claim,
            &self.pointer_raw,
            fault,
        )?;
        self.recheck_locked(&_lock._lock)?;
        Ok(path)
    }

    /// Persist and reopen the first recovery inputs. Still no fence or commit.
    pub(super) fn preserve_registration_sources(
        &self,
        fault: super::preservation::Fault,
    ) -> Result<super::preservation::PreservedSource, String> {
        let lock = self.lock_checked()?;
        let root = self.prefix.join("workspace-checkpoints");
        super::preservation::preserve(
            &root,
            &self.claim,
            &self.pointer_raw,
            super::preservation::Fault::None,
        )?;
        super::preservation::preserve_claim(&root, &self.claim, fault)?;
        let reopened = super::preservation::read(&root, self.claim.digest())?;
        if reopened.pointer != self.pointer_raw || reopened.capsule != self.history.nodes[0].1 {
            return Err(CHANGED.into());
        }
        self.recheck_locked(&lock._lock)?;
        Ok(reopened)
    }

    pub fn claim(&self) -> &RegistrationClaim {
        &self.claim
    }
    pub fn pointer_bytes(&self) -> &[u8] {
        &self.pointer_raw
    }
    pub fn history_nodes(&self) -> usize {
        self.history.nodes.len()
    }
    pub fn history_bytes(&self) -> u64 {
        self.history.read_bytes
    }
    /// Includes foreign provenance, which must not become task membership.
    pub fn dependency_nodes(&self) -> usize {
        self.history.nodes.len() + self.provenance.len()
    }
    pub fn rotated_references(&self) -> usize {
        self.rotations.count()
    }
    /// Extra actual reads of preserved rotation pointers and their capsules.
    pub fn reference_bytes(&self) -> u64 {
        self.rotations.read_bytes
    }
    pub fn family_bytes(&self) -> u64 {
        self.family_bytes
    }
    pub fn source_bytes(&self) -> u64 {
        self.sources.read_bytes
    }
    pub fn source_references(&self) -> usize {
        self.sources.prompts
    }
    pub fn confirmation_references(&self) -> usize {
        self.sources.confirmations
    }
    pub fn worker_references(&self) -> usize {
        self.sources.workers.len()
    }

    pub fn lock_checked(&self) -> Result<CheckedSourceLock, String> {
        let lock = store::read_selection_lock(&self.prefix, None)?;
        self.recheck_locked(&lock)?;
        Ok(CheckedSourceLock { _lock: lock })
    }

    /// The relations kept without placing their words are exactly the ones
    /// the plan binds, read again under the lock: the same head can gain or
    /// lose a record of their words.
    fn recheck_unplaced_locked(&self, _lock: &CheckedSourceLock) -> Result<(), String> {
        let task = crate::task_structure::TaskIdentity {
            work_id: super::text(&self.claim.value, "work_id")?.to_owned(),
            generation: self.claim.value["generation"].as_str().map(str::to_owned),
        };
        let fresh = read_sources(
            &self.prefix,
            &self.workspace,
            self.source_id.as_deref(),
            &task,
            &self.history,
            self.sources.read_bytes,
        )?;
        if fresh.unplaced_history.as_ref() != self.claim.value.get("unplaced_history") {
            return Err(CHANGED.into());
        }
        self.sources.recheck()
    }

    fn recheck_locked(&self, lock: &ReadSelectionLock) -> Result<(), String> {
        self.audit_scope.check(&self.prefix)?;
        crate::git_basis::reject_non_git_basis(&self.workspace)?;
        if crate::git_basis::identity(&self.workspace)? != self.observed_identity {
            return Err("workspace_changed_during_preparation".into());
        }
        let selected = Selection::parse(self.source_id.as_deref())?;
        let (snapshot, path, bytes) = if self.recovery {
            recovery_source(&self.prefix, &self.claim, lock)?
        } else {
            source_pointer(&self.prefix, &self.observed_identity, selected, lock)?
        };
        if path != self.pointer_path
            || bytes != self.pointer_raw
            || snapshot["digest"] != self.claim.value["source_head"]
            || snapshot["capsule"] != self.history.nodes[0].1
        {
            return Err(CHANGED.into());
        }
        self.rotations
            .recheck(&self.prefix.join("workspace-checkpoints"))?;
        self.sources.recheck()?;
        for cap in &self.family_finished {
            if !store::parent_finished(&self.prefix, cap)? {
                return Err("task_registration_family_changed".into());
            }
        }
        if self.family_coverage.as_ref().is_some_and(|old| {
            store::registration_selection_coverage(&self.prefix)
                .as_ref()
                .ok()
                != Some(old)
        }) {
            return Err("task_registration_family_changed".into());
        }
        // Do not interpret an existing/corrupt destination as an absent task.
        // Recovery of an already-started transaction is a different store path.
        if self.recovery {
            Ok(())
        } else {
            destination_absent(
                &self.prefix.join("workspace-checkpoints"),
                &self.claim.head_path(),
            )
        }
    }
}

fn recovery_source(
    prefix: &Path,
    claim: &RegistrationClaim,
    _lock: &ReadSelectionLock,
) -> Result<(Value, PathBuf, Vec<u8>), String> {
    let root = prefix.join("workspace-checkpoints");
    let path = store::scope_pointer_path(
        &root,
        claim.value["source_scope"].as_str().ok_or(CHANGED)?,
        false,
    )?;
    let (fence, bytes) = store::load_pointer_head(&root, &path, None)?;
    if !fence.retired {
        return Err("task_registration_fence_missing".into());
    }
    claim.check_fence(&bytes, claim.value["source_scope"].as_str().ok_or(CHANGED)?)?;
    let preserved = super::preservation::read(&root, claim.digest())?;
    Ok((
        json!({"digest":claim.value["source_head"], "capsule":preserved.capsule}),
        path,
        preserved.pointer,
    ))
}

/// Selection semantics stay in the existing store reader. This only captures
/// the exact pointer it resolved, while still under that same lock.
fn source_pointer(
    prefix: &Path,
    identity: &Value,
    selected: Selection<'_>,
    lock: &ReadSelectionLock,
) -> Result<(Value, PathBuf, Vec<u8>), String> {
    let snapshot = store::read_registration_source_head_locked(prefix, identity, selected, lock)?
        .ok_or("task_registration_source_missing")?;
    let root = prefix.join("workspace-checkpoints");
    let scope = selected.scope(&checkpoint_format::scope_digest(identity)?)?;
    let scoped = store::scope_pointer_path(&root, &scope, false)?;
    let path = if store::path_exists(&scoped)? {
        scoped
    } else {
        root.join("active.json")
    };
    let (record, _) = store::load_pointer_head(&root, &path, None)?;
    if record.retired
        || record.digest != snapshot["digest"]
        || record.capsule != snapshot["capsule"]
    {
        return Err(CHANGED.into());
    }
    Ok((snapshot, path, record.raw))
}

fn destination_absent(root: &Path, relative: &Path) -> Result<(), String> {
    // `relative` is derived only by RegistrationClaim, not supplied by a caller.
    let mut path = root.to_path_buf();
    let components: Vec<_> = relative.components().collect();
    for (i, component) in components.iter().enumerate() {
        path.push(component);
        if !store::path_exists(&path)? {
            return Ok(());
        }
        if i + 1 == components.len() {
            return Err("task_registration_destination_exists".into());
        }
        store::strict_dir(&path, Some(0o700))?;
    }
    Err("task_registration_destination_exists".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    pub(super) mod decision;
    mod legacy;
    mod lookup;
    mod rotation;
    mod transfer;
    use crate::checkpoint_store::tests::{capsule, raw, test_prefix};
    use std::{
        collections::BTreeMap,
        fs,
        os::unix::fs::{symlink, PermissionsExt},
        process::Command,
    };

    struct Fixture {
        dir: PathBuf,
        prefix: PathBuf,
        workspace: PathBuf,
        caps: Vec<Value>,
        digests: Vec<String>,
        source_id: Option<String>,
    }

    impl Fixture {
        fn new(explicit: bool) -> Self {
            let dir = test_prefix("repo-source");
            let prefix = dir.join("prefix");
            let workspace = dir.join("work");
            for p in [&prefix, &workspace] {
                fs::create_dir(p).unwrap();
                fs::set_permissions(p, fs::Permissions::from_mode(0o700)).unwrap();
            }
            let git = |args: &[&str]| {
                let out = Command::new("git")
                    .current_dir(&workspace)
                    .args([
                        "-c",
                        "core.hooksPath=/dev/null",
                        "-c",
                        "commit.gpgsign=false",
                        "-c",
                        "user.name=fixture",
                        "-c",
                        "user.email=fixture@example.invalid",
                    ])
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
            fs::write(workspace.join("file"), "first\n").unwrap();
            git(&["add", "file"]);
            git(&["commit", "-qm", "fixture"]);
            let mut cap = capsule(workspace.to_str().unwrap(), "root");
            cap["workspace_identity"] = crate::git_basis::identity(&workspace).unwrap();
            let source_id = explicit.then(|| format!("work-{}", "a".repeat(32)));
            if let Some(id) = &source_id {
                cap["work_id"] = json!(id);
            }
            let bytes = raw(&cap);
            if explicit {
                store::publish_created_task(&prefix, &bytes).unwrap();
            } else {
                store::publish(&prefix, &bytes, None, store::Fault::None).unwrap();
            }
            Self {
                dir,
                prefix,
                workspace,
                caps: vec![cap],
                digests: vec![checkpoint_format::digest(&bytes)],
                source_id,
            }
        }
        fn advance(&mut self) {
            let mut cap = self.caps.last().unwrap().clone();
            cap["summary"] = json!(format!("revision {}", self.caps.len()));
            cap["lineage"] = json!({"kind":"resume", "parent_capsule_sha256":self.head(),
                "parent_head":cap["workspace_identity"]["head"]});
            let bytes = raw(&cap);
            store::publish(&self.prefix, &bytes, Some(self.head()), store::Fault::None).unwrap();
            self.caps.push(cap);
            self.digests.push(checkpoint_format::digest(&bytes));
        }
        fn head(&self) -> &str {
            self.digests.last().unwrap()
        }
        fn canonical(&self) -> String {
            self.source_id
                .clone()
                .unwrap_or_else(|| crate::work_selection::default_generation_id(&self.digests[0]))
        }
        fn read(&self) -> Result<SourceInspection, String> {
            SourceInspection::read(
                &self.prefix,
                &self.workspace,
                self.source_id.as_deref(),
                &self.canonical(),
                self.head(),
            )
        }
        fn root(&self) -> PathBuf {
            self.prefix.join("workspace-checkpoints")
        }
        fn pointer(&self) -> PathBuf {
            store::scope_pointer_path(
                &self.root(),
                &store::capsule_scope(&self.caps[0]).unwrap(),
                false,
            )
            .unwrap()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.dir).unwrap();
        }
    }

    fn put_object(f: &Fixture, cap: &Value) -> String {
        super::super::preservation::persist_object(&f.root(), &serde_json::to_vec(cap).unwrap())
            .unwrap()
    }

    fn gc(f: &Fixture) -> Result<Value, String> {
        store::management::query(
            &f.prefix,
            json!({"operation":"inventory"}).as_object().unwrap(),
        )
    }

    #[test]
    fn registration_inventory_retains_pending_and_committed_source_closure() {
        for fault in [
            publication::Fault::AfterObjects,
            publication::Fault::AfterFenceSync,
            publication::Fault::None,
        ] {
            let mut f = Fixture::new(false);
            f.advance();
            let inspection = f.read().unwrap();
            let _ = inspection.publish(fault);
            let before = inventory(&f.root());
            let graph = gc(&f).unwrap();
            assert_eq!(
                inventory(&f.root()),
                before,
                "inventory must not repair publication"
            );
            assert!(graph["held"].as_array().unwrap().contains(&json!(f.head())));
            assert!(graph["edges"][f.head()]
                .as_array()
                .unwrap()
                .contains(&json!(f.digests[0])));
            if fault == publication::Fault::None {
                let (head, _) = store::load_pointer_head(
                    &f.root(),
                    &f.root().join(inspection.claim.head_path()),
                    None,
                )
                .unwrap();
                assert!(graph["roots"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(head.digest)));
                assert!(graph["edges"][&head.digest]
                    .as_array()
                    .unwrap()
                    .contains(&json!(f.head())));
            }
            // Old selection objects may move to the existing archive without
            // invalidating the immutable original pointer's authority locator.
            let archive = f.root().join("archive");
            store::ensure_private_dir(&archive).unwrap();
            fs::rename(f.root().join(&f.head()[7..]), archive.join(&f.head()[7..])).unwrap();
            assert!(gc(&f).is_ok());
        }
    }

    #[test]
    fn registration_inventory_does_not_skip_bad_proofs_backups_or_lookalike_layouts() {
        for bad in ["backup", "proof", "fence", "layout", "symlink", "head"] {
            let f = Fixture::new(true);
            let inspection = f.read().unwrap();
            inspection.publish(publication::Fault::None).unwrap();
            assert!(gc(&f).is_ok());
            match bad {
                "backup" => {
                    fs::write(f.root().join(inspection.claim.source_pointer_path()), b"{}").unwrap()
                }
                "proof" => fs::write(f.root().join(inspection.claim.proof_path()), b"{}").unwrap(),
                "fence" => {
                    let mut fence: Value =
                        serde_json::from_slice(&inspection.claim.fence_bytes().unwrap()).unwrap();
                    fence["registration"]["source_head"] =
                        json!(format!("sha256:{}", "1".repeat(64)));
                    put_object(&f, &fence);
                }
                "layout" => {
                    store::ensure_private_dir(&f.root().join("registration-proofs2")).unwrap();
                }
                "symlink" => {
                    let path = f.root().join(inspection.claim.source_pointer_path());
                    let replacement = f.dir.join("moved-pointer");
                    fs::rename(&path, &replacement).unwrap();
                    symlink(replacement, path).unwrap();
                }
                "head" => fs::write(
                    f.root().join(inspection.claim.head_path()),
                    store::pointer_bytes(&f.root(), f.head()).unwrap(),
                )
                .unwrap(),
                _ => unreachable!(),
            }
            let before = inventory(&f.root());
            assert!(gc(&f).is_err(), "must not infer reclamation with {bad}");
            assert_eq!(inventory(&f.root()), before);
        }
    }

    #[test]
    fn registration_reserves_the_migration_node_and_proof_before_any_write() {
        let mut f = Fixture::new(false);
        f.advance();
        let i = f.read().unwrap();
        let (_, raw, _) = i.migration_candidate().unwrap();
        let bytes = i.history_bytes() + raw.len() as u64 + i.claim.proof_bytes().len() as u64;
        let before = inventory(&f.root());
        assert!(i.migration_candidate_within(3, 3, bytes).is_ok());
        for (primary, deps) in [(2, 3), (3, 2)] {
            assert_eq!(
                i.migration_candidate_within(primary, deps, bytes)
                    .unwrap_err(),
                "task_registration_consumer_node_limit"
            );
        }
        assert_eq!(
            i.migration_candidate_within(3, 3, bytes - 1).unwrap_err(),
            "task_registration_consumer_byte_limit"
        );
        assert_eq!(inventory(&f.root()), before);
    }

    #[test]
    fn explicit_management_preview_apply_and_recovery_recheck_the_same_sources() {
        for explicit in [false, true] {
            let f = Fixture::new(explicit);
            let before = inventory(&f.root());
            let preview = register(
                &f.prefix,
                &f.workspace,
                &f.canonical(),
                f.head(),
                true,
                None,
            )
            .unwrap();
            assert_eq!(inventory(&f.root()), before);
            let plan = preview["plan_sha256"].as_str().unwrap();
            assert!(register(
                &f.prefix,
                &f.workspace,
                &f.canonical(),
                f.head(),
                false,
                Some(&format!("sha256:{}", "0".repeat(64)))
            )
            .is_err());
            assert_eq!(inventory(&f.root()), before);
            let applied = register(
                &f.prefix,
                &f.workspace,
                &f.canonical(),
                f.head(),
                false,
                Some(plan),
            )
            .unwrap();
            assert_eq!(applied["work_id"], f.canonical());
            let after = inventory(&f.root());
            let repeated = register(
                &f.prefix,
                &f.workspace,
                &f.canonical(),
                f.head(),
                false,
                Some(plan),
            )
            .unwrap();
            assert_eq!(repeated["capsule_sha256"], applied["capsule_sha256"]);
            assert_eq!(repeated["reused"], true);
            assert_eq!(inventory(&f.root()), after);
            assert!(register(
                &f.prefix,
                &f.workspace,
                &format!("work-{}", "b".repeat(32)),
                f.head(),
                false,
                Some(plan)
            )
            .is_err());
            assert_eq!(inventory(&f.root()), after);
        }
    }

    #[test]
    fn management_retry_completes_a_pending_fence_but_not_an_advanced_source() {
        for fault in [
            publication::Fault::AfterObjects,
            publication::Fault::AfterFenceSync,
        ] {
            let f = Fixture::new(false);
            let i = f.read().unwrap();
            assert!(i.publish(fault).is_err());
            assert!(register(
                &f.prefix,
                &f.workspace,
                &f.canonical(),
                f.head(),
                false,
                Some(i.claim.digest())
            )
            .is_ok());
        }
        let mut f = Fixture::new(false);
        let i = f.read().unwrap();
        assert!(i.publish(publication::Fault::AfterObjects).is_err());
        f.advance();
        let before = inventory(&f.root());
        assert!(register(
            &f.prefix,
            &f.workspace,
            &f.canonical(),
            &f.digests[0],
            false,
            Some(i.claim.digest())
        )
        .is_err());
        assert_eq!(inventory(&f.root()), before);
    }

    #[test]
    fn registration_proof_cannot_authorize_an_independent_root() {
        let f = Fixture::new(false);
        let i = f.read().unwrap();
        let mut cap = i.claim.migration(f.caps.last().unwrap()).unwrap();
        cap["lineage"] =
            json!({"kind":"independent", "parent_capsule_sha256":null, "parent_head":null});
        // The format also supports legitimately created repository roots.
        // This registration proof must still refuse such a forged root.
        checkpoint_format::parse_capsule(&serde_json::to_vec(&cap).unwrap()).unwrap();
        assert_eq!(
            i.claim.check_node(&cap).unwrap_err(),
            "task_registration_creation_mismatch"
        );
    }

    #[test]
    fn registration_publication_preserves_payload_identity_and_legacy_bytes() {
        for explicit in [false, true] {
            let mut f = Fixture::new(explicit);
            f.advance();
            let inspection = f.read().unwrap();
            let old_legacy = fs::read(f.root().join("active.json")).ok();
            let result = inspection.publish(publication::Fault::None).unwrap();
            let digest = result["capsule_sha256"].as_str().unwrap();
            let migrated = store::read_verified_digest(&f.prefix, digest).unwrap();
            assert_eq!(
                super::super::address::content(&migrated),
                super::super::address::content(f.caps.last().unwrap())
            );
            assert_eq!(migrated["work_id"], f.canonical());
            assert_eq!(
                migrated["task_address"]["generation"],
                inspection.claim.value["generation"]
            );
            assert_eq!(old_legacy, fs::read(f.root().join("active.json")).ok());
            assert!(f.read().is_err());
            let before = inventory(&f.root());
            let again = SourceInspection::recover(&f.prefix, inspection.claim.digest()).unwrap();
            assert_eq!(again["capsule_sha256"], digest);
            assert_eq!(before, inventory(&f.root()));
        }
    }

    #[test]
    fn publication_interruptions_never_restore_source_or_duplicate_head() {
        for fault in [
            publication::Fault::AfterObjects,
            publication::Fault::AfterFenceRename,
            publication::Fault::AfterFenceSync,
            publication::Fault::AfterHeadRename,
            publication::Fault::AfterHeadSync,
        ] {
            let f = Fixture::new(false);
            let inspection = f.read().unwrap();
            assert!(inspection
                .publish(fault)
                .unwrap_err()
                .contains("outcome_unconfirmed"));
            let target = f.root().join(inspection.claim.head_path());
            if fault == publication::Fault::AfterObjects {
                assert!(!target.exists());
                assert!(f.read().is_ok());
                f.read().unwrap().publish(publication::Fault::None).unwrap();
            } else {
                assert!(f.read().is_err());
                assert_eq!(
                    target.exists(),
                    matches!(
                        fault,
                        publication::Fault::AfterHeadRename | publication::Fault::AfterHeadSync
                    )
                );
                SourceInspection::recover(&f.prefix, inspection.claim.digest()).unwrap();
            }
            let head = store::load_pointer(&f.root(), &target).unwrap();
            assert!(!head.retired);
            let old = store::load_pointer_head(&f.root(), &f.pointer(), None)
                .unwrap()
                .0;
            assert!(old.retired);
        }
    }

    #[test]
    fn recovery_requires_originals_and_never_rewinds_a_legitimate_descendant() {
        let f = Fixture::new(false);
        let inspection = f.read().unwrap();
        let result = inspection.publish(publication::Fault::None).unwrap();
        let migration = result["capsule_sha256"].as_str().unwrap();
        let mut advanced = store::read_verified_digest(&f.prefix, migration).unwrap();
        advanced["summary"] = json!("advanced at another attachment");
        advanced["workspace_identity"]["workspace"] = json!("/fixture/other");
        advanced["workspace_identity"]["worktree_git_dir"] =
            json!("/fixture/repo/.git/worktrees/other");
        advanced["lineage"] = json!({"kind":"resume","parent_capsule_sha256":migration,"parent_head":advanced["workspace_identity"]["head"]});
        let digest = put_object(&f, &advanced);
        let target = f.root().join(inspection.claim.head_path());
        let pointer = store::pointer_bytes(&f.root(), &digest).unwrap();
        store::atomic_replace(&target, &pointer, &mut false).unwrap();
        let recovered = SourceInspection::recover(&f.prefix, inspection.claim.digest()).unwrap();
        assert_eq!(recovered["capsule_sha256"], digest);
        assert_eq!(fs::read(&target).unwrap(), pointer);
        fs::remove_file(f.root().join(inspection.claim.source_pointer_path())).unwrap();
        assert!(SourceInspection::recover(&f.prefix, inspection.claim.digest()).is_err());
        assert_eq!(fs::read(target).unwrap(), pointer);
    }

    #[test]
    fn registration_edges_require_proof_payload_and_exact_source() {
        let f = Fixture::new(false);
        let inspection = f.read().unwrap();
        let migration = inspection.claim.migration(f.caps.last().unwrap()).unwrap();
        let digest = put_object(&f, &migration);
        assert!(store::read_verified_digest(&f.prefix, &digest).is_err());
        inspection
            .preserve_registration_sources(super::super::preservation::Fault::None)
            .unwrap();
        assert!(store::read_verified_digest(&f.prefix, &digest).is_ok());
        let mut changed = migration.clone();
        changed["summary"] = json!("hidden content change");
        let bad = put_object(&f, &changed);
        assert_eq!(
            store::read_verified_digest(&f.prefix, &bad).unwrap_err(),
            "task_registration_migration_mismatch"
        );
        let mut changed = migration.clone();
        changed["lineage"]["parent_head"] = json!("0".repeat(40));
        let bad = put_object(&f, &changed);
        assert_eq!(
            store::read_verified_digest(&f.prefix, &bad).unwrap_err(),
            "parent_head_mismatch"
        );
        let mut child = migration.clone();
        child.as_object_mut().unwrap().remove("task_address");
        child["lineage"] = json!({"kind":"resume","parent_capsule_sha256":digest,"parent_head":migration["workspace_identity"]["head"]});
        let bad = put_object(&f, &child);
        assert_eq!(
            store::read_verified_digest(&f.prefix, &bad).unwrap_err(),
            "task_registration_address_lost"
        );
        fs::write(f.root().join(inspection.claim.proof_path()), b"{}").unwrap();
        assert!(store::read_verified_digest(&f.prefix, &digest).is_err());
    }

    #[test]
    fn registered_query_uses_same_edges_and_charges_proof_bytes() {
        let f = Fixture::new(false);
        let inspection = f.read().unwrap();
        let result = inspection.publish(publication::Fault::None).unwrap();
        let digest = result["capsule_sha256"].as_str().unwrap();
        let chain =
            store::query_read::read_task_chain_within(&f.prefix, digest, 4, MAX_CHAIN_BYTES)
                .unwrap();
        assert_eq!(chain.nodes.len(), 2);
        let cap_bytes = fs::metadata(f.root().join(&digest[7..]).join("capsule.json"))
            .unwrap()
            .len()
            + fs::metadata(f.root().join(&f.head()[7..]).join("capsule.json"))
                .unwrap()
                .len();
        assert_eq!(
            chain.read_bytes,
            cap_bytes + inspection.claim.proof_bytes().len() as u64
        );
        assert!(store::query_read::read_task_chain_within(
            &f.prefix,
            digest,
            4,
            chain.read_bytes - 1
        )
        .is_err());
        let mut changed = chain.nodes[0].1.clone();
        changed["fields"]["next"] = json!({"state":"known","value":"changed"});
        let bad = put_object(&f, &changed);
        assert!(store::query_read::read_task_chain(&f.prefix, &bad, 4)
            .unwrap_err()
            .contains("migration_mismatch"));
    }

    fn inventory(root: &Path) -> BTreeMap<PathBuf, (u32, Option<Vec<u8>>)> {
        fn visit(path: &Path, result: &mut BTreeMap<PathBuf, (u32, Option<Vec<u8>>)>) {
            let m = fs::symlink_metadata(path).unwrap();
            result.insert(
                path.to_path_buf(),
                (
                    m.permissions().mode(),
                    if m.is_file() {
                        Some(fs::read(path).unwrap())
                    } else {
                        None
                    },
                ),
            );
            if m.is_dir() {
                for e in fs::read_dir(path).unwrap() {
                    visit(&e.unwrap().path(), result);
                }
            }
        }
        let mut result = BTreeMap::new();
        visit(root, &mut result);
        result
    }

    #[test]
    fn originals_preserve_default_generation_and_explicit_identity_without_writes() {
        for explicit in [false, true] {
            let mut f = Fixture::new(explicit);
            f.advance();
            let before = inventory(&f.prefix);
            let source = f.read().unwrap();
            assert_eq!(source.history_nodes(), 2);
            assert_eq!(source.claim.value["work_id"], f.canonical());
            assert_eq!(source.claim.value["root"], f.digests[0]);
            assert_eq!(
                source.claim.value["generation"],
                if explicit {
                    Value::Null
                } else {
                    json!(f.digests[0])
                }
            );
            assert_eq!(source.pointer_bytes(), fs::read(f.pointer()).unwrap());
            assert_eq!(
                source.history_bytes(),
                f.caps.iter().map(|c| raw(c).len() as u64).sum::<u64>()
            );
            source
                .claim
                .check_fence(
                    &source.claim.fence_bytes().unwrap(),
                    source.claim.value["source_scope"].as_str().unwrap(),
                )
                .unwrap();
            drop(source.lock_checked().unwrap());
            assert_eq!(inventory(&f.prefix), before);
        }
    }

    #[test]
    fn wrong_expected_head_and_canonical_generation_refuse() {
        let mut f = Fixture::new(false);
        f.advance();
        assert_eq!(
            SourceInspection::read(&f.prefix, &f.workspace, None, &f.canonical(), &f.digests[0])
                .unwrap_err(),
            "checkpoint_conflict"
        );
        assert_eq!(
            SourceInspection::read(
                &f.prefix,
                &f.workspace,
                None,
                &format!("work-{}", "f".repeat(32)),
                f.head()
            )
            .unwrap_err(),
            "task_registration_generation_mismatch"
        );
    }

    #[test]
    fn advanced_head_and_changed_pointer_bytes_invalidate_preparation() {
        let mut f = Fixture::new(false);
        let source = f.read().unwrap();
        f.advance();
        assert_eq!(source.lock_checked().err().unwrap(), CHANGED);
        let source = f.read().unwrap();
        let mut bytes = fs::read(f.pointer()).unwrap();
        bytes.push(b'\n');
        fs::write(f.pointer(), bytes).unwrap();
        assert_eq!(source.lock_checked().err().unwrap(), CHANGED);
    }

    #[test]
    fn basis_changes_invalidate_preparation_even_without_a_save() {
        let f = Fixture::new(false);
        let source = f.read().unwrap();
        fs::write(f.workspace.join("file"), "changed\n").unwrap();
        assert_eq!(
            source.lock_checked().err().unwrap(),
            "workspace_changed_during_preparation"
        );
    }

    #[test]
    fn legacy_default_is_read_but_new_scoped_shadow_invalidates_it() {
        let f = Fixture::new(false);
        let bytes = fs::read(f.pointer()).unwrap();
        fs::remove_file(f.pointer()).unwrap();
        let source = f.read().unwrap();
        assert_eq!(source.pointer_path, f.root().join("active.json"));
        fs::write(f.pointer(), bytes).unwrap();
        fs::set_permissions(f.pointer(), fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(source.lock_checked().err().unwrap(), CHANGED);
    }

    #[test]
    fn complete_history_budget_is_not_a_truncation_policy() {
        let mut f = Fixture::new(false);
        f.advance();
        f.advance();
        let bytes = f.caps.iter().map(|c| raw(c).len() as u64).sum::<u64>();
        let read = |nodes, limit| {
            SourceInspection::read_within(
                &f.prefix,
                &f.workspace,
                None,
                &f.canonical(),
                f.head(),
                nodes,
                limit,
                None,
            )
        };
        assert_eq!(read(3, bytes).unwrap().history_nodes(), 3);
        assert_eq!(
            read(2, bytes).unwrap_err(),
            "task_history_incomplete:node_limit"
        );
        assert_eq!(
            read(3, bytes - 1).unwrap_err(),
            "task_history_incomplete:byte_limit"
        );
    }

    #[test]
    fn source_backup_is_exact_durable_and_never_a_new_selection() {
        use super::super::preservation::Fault;
        for explicit in [false, true] {
            let f = Fixture::new(explicit);
            let source = f.read().unwrap();
            let original = fs::read(f.pointer()).unwrap();
            let legacy = fs::read(f.root().join("active.json")).ok();
            let path = source.preserve_source_pointer(Fault::None).unwrap();
            assert_eq!(fs::read(&path).unwrap(), original);
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(fs::read(f.pointer()).unwrap(), original);
            assert_eq!(fs::read(f.root().join("active.json")).ok(), legacy);
            assert!(!f.root().join(source.claim.head_path()).exists());
            let before = inventory(&f.prefix);
            assert_eq!(source.preserve_source_pointer(Fault::None).unwrap(), path);
            assert_eq!(inventory(&f.prefix), before);
        }
    }
    #[test]
    fn interrupted_source_backup_revalidates_and_resyncs_without_rollback_or_reselection() {
        use super::super::preservation::Fault;
        for fault in [
            Fault::AfterWrite,
            Fault::AfterFileSync,
            Fault::AfterDirectorySync,
        ] {
            let f = Fixture::new(false);
            let source = f.read().unwrap();
            let original = fs::read(f.pointer()).unwrap();
            assert_eq!(
                source.preserve_source_pointer(fault).unwrap_err(),
                "fault_registration_preservation"
            );
            assert_eq!(fs::read(f.pointer()).unwrap(), original);
            let path = f.root().join(source.claim.source_pointer_path());
            assert_eq!(fs::read(&path).unwrap(), original);
            assert!(!f.root().join(source.claim.head_path()).exists());
            assert_eq!(source.preserve_source_pointer(Fault::None).unwrap(), path);
            assert_eq!(fs::read(f.pointer()).unwrap(), original);
        }
    }
    #[test]
    fn source_backup_conflict_symlink_and_advanced_source_are_not_overwritten() {
        use super::super::preservation::Fault;
        let mut f = Fixture::new(false);
        let source = f.read().unwrap();
        let path = source.preserve_source_pointer(Fault::None).unwrap();
        fs::write(&path, b"changed").unwrap();
        assert_eq!(
            source.preserve_source_pointer(Fault::None).unwrap_err(),
            "task_registration_preservation_conflict"
        );
        assert_eq!(fs::read(&path).unwrap(), b"changed");
        fs::remove_file(&path).unwrap();
        symlink(f.pointer(), &path).unwrap();
        assert!(source.preserve_source_pointer(Fault::None).is_err());
        assert_eq!(fs::read(f.pointer()).unwrap(), source.pointer_raw);
        fs::remove_file(&path).unwrap();
        f.advance();
        assert_eq!(
            source.preserve_source_pointer(Fault::None).unwrap_err(),
            CHANGED
        );
        assert!(!path.exists());
    }

    #[test]
    fn registration_recovery_inputs_reopen_exact_bytes_without_selecting() {
        use super::super::preservation::{self, Fault};
        for explicit in [false, true] {
            let f = Fixture::new(explicit);
            let source = f.read().unwrap();
            let original = fs::read(f.pointer()).unwrap();
            let saved = source.preserve_registration_sources(Fault::None).unwrap();
            assert_eq!(saved.claim.digest(), source.claim.digest());
            assert_eq!(saved.claim.proof_bytes(), source.claim.proof_bytes());
            drop(source);
            let before = inventory(&f.prefix);
            let reopened = preservation::read(&f.root(), saved.claim.digest()).unwrap();
            assert_eq!(reopened.pointer, original);
            assert_eq!(reopened.capsule, f.caps[0]);
            assert_eq!(inventory(&f.prefix), before);
            assert_eq!(fs::read(f.pointer()).unwrap(), original);
            assert!(!f.root().join(saved.claim.head_path()).exists());
        }
    }
    #[test]
    fn recovery_proof_faults_leave_source_writable_and_retry_is_idempotent() {
        use super::super::preservation::{self, Fault};
        for fault in [
            Fault::AfterWrite,
            Fault::AfterFileSync,
            Fault::AfterDirectorySync,
        ] {
            let f = Fixture::new(false);
            let source = f.read().unwrap();
            let original = fs::read(f.pointer()).unwrap();
            assert_eq!(
                source.preserve_registration_sources(fault).unwrap_err(),
                "fault_registration_preservation"
            );
            assert_eq!(fs::read(f.pointer()).unwrap(), original);
            assert!(!f.root().join(source.claim.head_path()).exists());
            let read = preservation::read(&f.root(), source.claim.digest()).unwrap();
            assert_eq!(read.pointer, original);
            let before = inventory(&f.prefix);
            source.preserve_registration_sources(Fault::None).unwrap();
            assert_eq!(inventory(&f.prefix), before);
        }
    }
    #[test]
    fn recovery_inputs_refuse_missing_corrupt_or_redirected_material() {
        use super::super::preservation::{self, Fault};
        let f = Fixture::new(false);
        let source = f.read().unwrap();
        assert!(preservation::read(&f.root(), source.claim.digest()).is_err());
        source.preserve_registration_sources(Fault::None).unwrap();
        let proof = f.root().join(source.claim.proof_path());
        let pointer = f.root().join(source.claim.source_pointer_path());
        let original = fs::read(&proof).unwrap();
        fs::write(&proof, b"{}").unwrap();
        assert!(preservation::read(&f.root(), source.claim.digest()).is_err());
        assert!(source.preserve_registration_sources(Fault::None).is_err());
        assert_eq!(fs::read(&proof).unwrap(), b"{}");
        fs::write(&proof, &original).unwrap();
        fs::remove_file(&pointer).unwrap();
        assert!(preservation::read(&f.root(), source.claim.digest()).is_err());
        symlink(f.pointer(), &pointer).unwrap();
        assert!(preservation::read(&f.root(), source.claim.digest()).is_err());
        fs::remove_file(&pointer).unwrap();
        source.preserve_registration_sources(Fault::None).unwrap();
        let capsule = f.root().join(&f.head()[7..]).join("capsule.json");
        fs::write(&capsule, b"{}").unwrap();
        assert!(preservation::read(&f.root(), source.claim.digest()).is_err());
    }

    #[test]
    fn preparation_refuses_new_session_and_peer_before_publication() {
        let f = Fixture::new(true);
        let source = f.read().unwrap();
        crate::session::open(
            &f.prefix,
            "later",
            f.workspace.to_str().unwrap(),
            "test",
            None,
            "now",
        )
        .unwrap();
        assert_eq!(
            source.lock_checked().err().unwrap(),
            "task_registration_sessions_changed"
        );
        let source = f.read().unwrap();
        let mut peer = f.caps[0].clone();
        peer["work_id"] = json!(format!("work-{}", "c".repeat(32)));
        store::publish_created_task(&f.prefix, &raw(&peer)).unwrap();
        assert_eq!(
            source.lock_checked().err().unwrap(),
            "task_registration_family_changed"
        );
        // The independent peer alone is not a family and may coexist.
        f.read().unwrap();
    }
    #[test]
    fn a_closed_and_returned_family_is_eligible_but_missing_return_is_not() {
        let mut f = Fixture::new(true);
        let child_id = format!("work-{}", "b".repeat(32));
        let mut child = f.caps[0].clone();
        child["work_id"] = json!(child_id);
        child["lineage"] = json!({"kind":"fork","parent_capsule_sha256":f.head(),"parent_head":child["workspace_identity"]["head"]});
        child["closed"] = json!({"head":child["workspace_identity"]["head"],"carry_over":false});
        let child_bytes = raw(&child);
        let child_sha = checkpoint_format::digest(&child_bytes);
        store::publish_created_task(&f.prefix, &child_bytes).unwrap();
        let mut parent = f.caps[0].clone();
        parent["lineage"] = json!({"kind":"resume","parent_capsule_sha256":f.head(),"parent_head":parent["workspace_identity"]["head"]});
        let bytes = raw(&parent);
        store::publish(&f.prefix, &bytes, Some(f.head()), store::Fault::None).unwrap();
        f.digests.push(checkpoint_format::digest(&bytes));
        f.caps.push(parent.clone());
        assert!(f
            .read()
            .unwrap_err()
            .starts_with("task_registration_family_open:"));
        parent["closed"] = json!({"head":parent["workspace_identity"]["head"],"carry_over":false});
        parent["lineage"] = json!({"kind":"join","parent_capsule_sha256":f.head(),"parent_head":parent["workspace_identity"]["head"],"children":[{"work_id":child_id,"capsule_sha256":child_sha}]});
        let bytes = raw(&parent);
        store::publish(&f.prefix, &bytes, Some(f.head()), store::Fault::None).unwrap();
        f.digests.push(checkpoint_format::digest(&bytes));
        f.caps.push(parent);
        let prepared = f.read().unwrap();
        assert!(prepared.family_bytes() > 0);
        assert_eq!(prepared.family_finished.len(), 2);
        SourceInspection::read(
            &f.prefix,
            &f.workspace,
            Some(&child_id),
            &child_id,
            &child_sha,
        )
        .unwrap();
    }
    #[test]
    fn broken_old_ancestor_refuses_instead_of_certifying_a_prefix() {
        let mut f = Fixture::new(false);
        f.advance();
        f.advance();
        let path = store::capsule_path_for_digest(&f.root(), &f.digests[0]).unwrap();
        fs::write(path, b"{}").unwrap();
        assert!(f.read().unwrap_err().contains("digest_mismatch"));
    }

    #[test]
    fn source_inspection_refuses_unclosed_family_and_still_checks_provenance() {
        let mut f = Fixture::new(true);
        f.advance();
        let id = format!("work-{}", "b".repeat(32));
        let mut child = f.caps.last().unwrap().clone();
        child["work_id"] = json!(id);
        child["lineage"] = json!({"kind":"fork", "parent_capsule_sha256":f.head(),
            "parent_head":child["workspace_identity"]["head"]});
        let bytes = raw(&child);
        store::publish_created_task(&f.prefix, &bytes).unwrap();
        let head = checkpoint_format::digest(&bytes);
        let before = inventory(&f.prefix);
        assert!(
            SourceInspection::read(&f.prefix, &f.workspace, Some(&id), &id, &head)
                .unwrap_err()
                .starts_with("task_registration_family_open:")
        );
        assert!(f
            .read()
            .unwrap_err()
            .starts_with("task_registration_family_open:"));
        assert_eq!(inventory(&f.prefix), before);
        // Enforcing the frozen family gate must not hide corrupted provenance.
        fs::write(
            store::capsule_path_for_digest(&f.root(), &f.digests[0]).unwrap(),
            b"{}",
        )
        .unwrap();
        assert!(SourceInspection::read(&f.prefix, &f.workspace, Some(&id), &id, &head).is_err());
    }

    fn audit_marker(f: &Fixture, value: &Value) {
        let path = f.root().join(store::generation::FAILED);
        fs::write(&path, serde_json::to_vec(value).unwrap()).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    #[test]
    fn sticky_audit_failure_cannot_be_bypassed_by_reading_intact_originals() {
        let mut f = Fixture::new(false);
        f.advance();
        let source = f.read().unwrap();
        let scope = json!({"head":f.digests[0], "generation":f.digests[0]});
        audit_marker(
            &f,
            &json!({"rule":"task-generation-audit/v2",
            "state":{"failures":[scope], "pending":null}}),
        );
        let before = inventory(&f.prefix);
        assert!(source
            .lock_checked()
            .err()
            .unwrap()
            .starts_with("task_generation_audit_required:"));
        assert!(f
            .read()
            .unwrap_err()
            .starts_with("task_generation_audit_required:"));
        assert_eq!(inventory(&f.prefix), before); // neither clears nor recreates audit state
    }

    #[test]
    fn audit_marker_membership_uses_complete_primary_history_not_only_current_head() {
        for explicit in [false, true] {
            let mut f = Fixture::new(explicit);
            f.advance();
            f.advance();
            // Legacy latch has no generation; the original head is now an ancestor.
            audit_marker(
                &f,
                &json!({"rule":"task-generation/v1", "head":f.digests[1]}),
            );
            assert!(f
                .read()
                .unwrap_err()
                .starts_with("task_generation_audit_required:"));
        }
    }

    #[test]
    fn unrelated_audit_failure_does_not_expand_to_every_task() {
        let f = Fixture::new(false);
        audit_marker(
            &f,
            &json!({"rule":"task-generation-audit/v2", "state":{
            "failures":[{"head":format!("sha256:{}", "a".repeat(64)),
                         "generation":format!("sha256:{}", "b".repeat(64))}], "pending":null}}),
        );
        let before = inventory(&f.prefix);
        let source = f.read().unwrap();
        drop(source.lock_checked().unwrap());
        assert_eq!(inventory(&f.prefix), before);
    }

    #[test]
    fn pending_or_malformed_audit_state_refuses_registration_without_writes() {
        let f = Fixture::new(false);
        for marker in [
            json!({"rule":"task-generation-audit/v2", "state":{
            "failures":[], "pending":{"head":f.head(),"generation":f.digests[0]}}}),
            json!({}),
        ] {
            audit_marker(&f, &marker);
            let before = inventory(&f.prefix);
            assert!(f.read().is_err());
            assert_eq!(inventory(&f.prefix), before);
        }
    }

    #[test]
    fn locked_capture_defers_parents_but_inspection_still_requires_them() {
        for explicit in [false, true] {
            let mut f = Fixture::new(explicit);
            f.advance();
            let parent = store::capsule_path_for_digest(&f.root(), &f.digests[0]).unwrap();
            fs::write(parent, b"{}").unwrap();
            let identity = crate::git_basis::identity(&f.workspace).unwrap();
            let selected = Selection::parse(f.source_id.as_deref()).unwrap();
            let lock = store::read_selection_lock(&f.prefix, None).unwrap();
            // The existing normal reader must not inherit the deferral.
            assert!(store::read_selected_snapshot_locked_for_work(
                &f.prefix, &identity, selected, &lock
            )
            .is_err());
            assert_eq!(
                store::read_registration_source_head_locked(&f.prefix, &identity, selected, &lock)
                    .unwrap()
                    .unwrap()["digest"],
                f.head()
            );
            drop(lock);
            assert!(f.read().unwrap_err().contains("digest_mismatch"));
        }
    }

    #[test]
    fn archived_ancestor_uses_the_existing_strict_reader() {
        let mut f = Fixture::new(false);
        f.advance();
        let path = store::capsule_path_for_digest(&f.root(), &f.digests[0]).unwrap();
        let archive = f.root().join("archive");
        fs::create_dir(&archive).unwrap();
        fs::set_permissions(&archive, fs::Permissions::from_mode(0o700)).unwrap();
        fs::rename(path.parent().unwrap(), archive.join(&f.digests[0][7..])).unwrap();
        assert_eq!(f.read().unwrap().history_nodes(), 2);
    }

    fn rotation(f: &Fixture, index: usize) -> PathBuf {
        let path = store::scope_pointer_path(
            &f.root(),
            &store::capsule_scope(&f.caps[index]).unwrap(),
            false,
        )
        .unwrap()
        .with_file_name(format!("rotated-{}.json", &f.digests[index][7..19]));
        fs::write(
            &path,
            store::pointer_bytes(&f.root(), &f.digests[index]).unwrap(),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        path
    }

    #[test]
    fn rotated_originals_are_preserved_without_becoming_active_heads() {
        for explicit in [false, true] {
            let mut f = Fixture::new(explicit);
            f.advance();
            let path = rotation(&f, 0);
            let before = inventory(&f.prefix);
            let source = f.read().unwrap();
            assert_eq!(source.rotated_references(), 1);
            assert_eq!(
                source.rotations.originals[&path],
                Some(fs::read(&path).unwrap())
            );
            assert_eq!(source.claim.value["source_head"], f.head());
            assert_eq!(
                source.reference_bytes(),
                fs::metadata(&path).unwrap().len() + raw(&f.caps[0]).len() as u64
            );
            drop(source.lock_checked().unwrap());
            assert_eq!(inventory(&f.prefix), before);
            // A rotation pointer may still name the original loose locator;
            // the existing reader must find its archived object safely.
            let cap = store::capsule_path_for_digest(&f.root(), &f.digests[0]).unwrap();
            let archive = f.root().join("archive");
            fs::create_dir(&archive).unwrap();
            fs::set_permissions(&archive, fs::Permissions::from_mode(0o700)).unwrap();
            fs::rename(cap.parent().unwrap(), archive.join(&f.digests[0][7..])).unwrap();
            assert_eq!(f.read().unwrap().rotated_references(), 1);
        }
    }

    #[test]
    fn store_retirement_in_an_older_scope_is_included() {
        let f = Fixture::new(true);
        let id = format!("work-{}", "b".repeat(32));
        let mut old = f.caps[0].clone();
        old["work_id"] = json!(id);
        old["workspace_identity"]["repository_fingerprint"] =
            json!(format!("sha256:{}", "f".repeat(64)));
        let original = raw(&old);
        let digest = checkpoint_format::digest(&original);
        store::publish_created_task(&f.prefix, &original).unwrap();
        let mut current = old.clone();
        current["workspace_identity"] = f.caps[0]["workspace_identity"].clone();
        current["lineage"] = json!({"kind":"resume", "parent_capsule_sha256":digest,
            "parent_head":old["workspace_identity"]["head"]});
        let bytes = raw(&current);
        store::publish_rotation(&f.prefix, &bytes, &digest).unwrap();
        store::retire_rotated_pointer(
            &f.root(),
            &old,
            &digest,
            &store::capsule_scope(&current).unwrap(),
        )
        .unwrap();
        let source = SourceInspection::read(
            &f.prefix,
            &f.workspace,
            Some(&id),
            &id,
            &checkpoint_format::digest(&bytes),
        )
        .unwrap();
        assert_eq!(source.rotated_references(), 1);
        assert_eq!(source.history_nodes(), 2);
        let expected =
            store::scope_pointer_path(&f.root(), &store::capsule_scope(&old).unwrap(), false)
                .unwrap()
                .with_file_name(format!("rotated-{}.json", &digest[7..19]));
        assert_eq!(
            source.rotations.originals[&expected],
            Some(fs::read(expected).unwrap())
        );
    }

    #[test]
    fn rotations_added_removed_or_rewritten_invalidate_preparation() {
        let mut f = Fixture::new(false);
        f.advance();
        let absent = f.read().unwrap();
        let path = rotation(&f, 0);
        assert_eq!(absent.lock_checked().err().unwrap(), CHANGED);
        let present = f.read().unwrap();
        let original = fs::read(&path).unwrap();
        let mut equivalent = original.clone();
        equivalent.push(b'\n');
        fs::write(&path, equivalent).unwrap();
        assert_eq!(present.lock_checked().err().unwrap(), CHANGED);
        fs::write(&path, original).unwrap();
        drop(present.lock_checked().unwrap());
        fs::remove_file(&path).unwrap();
        assert_eq!(present.lock_checked().err().unwrap(), CHANGED);
    }

    #[test]
    fn rotated_short_name_does_not_prove_full_digest_or_scope() {
        let mut f = Fixture::new(false);
        f.advance();
        let path = rotation(&f, 0);
        // A valid pointer to a different member is still not this reference.
        fs::write(&path, fs::read(f.pointer()).unwrap()).unwrap();
        assert_eq!(
            f.read().unwrap_err(),
            "task_registration_rotated_reference_mismatch"
        );
        fs::write(&path, b"{broken").unwrap();
        assert!(f.read().is_err());
        fs::remove_file(&path).unwrap();
        symlink(f.pointer(), &path).unwrap();
        assert!(f.read().is_err());
        fs::remove_file(&path).unwrap();
        // Similar names or unrelated malformed pointers do not enter closure.
        fs::write(path.with_extension("json.bak"), b"{broken").unwrap();
        assert_eq!(f.read().unwrap().rotated_references(), 0);
    }

    #[test]
    fn rotated_pointer_reads_share_the_complete_source_byte_budget() {
        let mut f = Fixture::new(false);
        f.advance();
        let path = rotation(&f, 0);
        let source = f.read().unwrap();
        let total = source.history_bytes() + source.reference_bytes();
        let read = |limit| {
            SourceInspection::read_within(
                &f.prefix,
                &f.workspace,
                None,
                &f.canonical(),
                f.head(),
                2,
                limit,
                None,
            )
        };
        assert_eq!(read(total).unwrap().rotated_references(), 1);
        assert!(read(total - 1).is_err());
        // No uncharged read when history has exhausted the whole allowance.
        assert!(read(source.history_bytes()).is_err());
        assert_eq!(
            source.rotations.originals[&path],
            Some(fs::read(path).unwrap())
        );
    }

    #[test]
    fn foreign_provenance_rotation_is_not_a_source_task_reference() {
        let mut f = Fixture::new(true);
        f.advance();
        rotation(&f, 0);
        let id = format!("work-{}", "b".repeat(32));
        let mut child = f.caps.last().unwrap().clone();
        child["work_id"] = json!(id);
        child["lineage"] = json!({"kind":"fork", "parent_capsule_sha256":f.head(),
            "parent_head":child["workspace_identity"]["head"]});
        let bytes = raw(&child);
        store::publish_created_task(&f.prefix, &bytes).unwrap();
        let digest = checkpoint_format::digest(&bytes);
        let closure = store::query_read::read_task_closure_within(
            &f.prefix,
            &digest,
            MAX_PRIMARY_NODES,
            MAX_NODES,
            MAX_CHAIN_BYTES,
        )
        .unwrap();
        assert_eq!(closure.primary.nodes.len() + closure.dependencies.len(), 3);
        let rotations =
            RotationReferences::read(&f.root(), &closure.primary, MAX_CHAIN_BYTES).unwrap();
        assert_eq!(rotations.count(), 0);
        assert!(
            SourceInspection::read(&f.prefix, &f.workspace, Some(&id), &id, &digest)
                .unwrap_err()
                .starts_with("task_registration_family_open:")
        );
    }

    #[test]
    fn symlink_source_and_destination_are_not_absence() {
        let f = Fixture::new(false);
        let source = f.read().unwrap();
        let pointer = f.pointer();
        fs::remove_file(&pointer).unwrap();
        symlink(f.root().join("active.json"), &pointer).unwrap();
        assert!(f.read().is_err());
        fs::remove_file(&pointer).unwrap();
        fs::write(&pointer, source.pointer_bytes()).unwrap();
        fs::set_permissions(&pointer, fs::Permissions::from_mode(0o600)).unwrap();
        symlink(&f.dir, f.root().join("repo-selections")).unwrap();
        assert!(source.lock_checked().is_err());
    }

    #[test]
    fn a_corrupt_existing_destination_is_not_overwritten() {
        let f = Fixture::new(false);
        let source = f.read().unwrap();
        let head = f.root().join(source.claim.head_path());
        let mut path = f.root();
        for part in source.claim.head_path().parent().unwrap().components() {
            path.push(part);
            fs::create_dir(&path).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::write(&head, b"{broken").unwrap();
        assert_eq!(
            source.lock_checked().err().unwrap(),
            "task_registration_destination_exists"
        );
        assert_eq!(fs::read(head).unwrap(), b"{broken");
    }
}
