//! The existing store's registration transaction. Disk pointers determine the
//! outcome; no parallel phase journal and no automatic rollback past the fence.
use super::*;
use crate::checkpoint_store::repo_task::preservation;
use std::fs::OpenOptions;
use std::os::unix::fs::OpenOptionsExt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fault {
    None,
    AfterObjects,
    AfterFenceRename,
    AfterFenceSync,
    AfterHeadRename,
    AfterHeadSync,
}

pub(in crate::checkpoint_store::repo_task) fn uncertain(reason: String) -> String {
    format!("task_registration_outcome_unconfirmed:{reason}")
}

pub(in crate::checkpoint_store::repo_task) fn inject(
    actual: Fault,
    at: Fault,
) -> Result<(), String> {
    if actual == at {
        Err(format!("task_registration_outcome_unconfirmed:{at:?}"))
    } else {
        Ok(())
    }
}

pub(in crate::checkpoint_store) fn private_path(
    root: &Path,
    relative: &Path,
    create: bool,
) -> Result<PathBuf, String> {
    use std::path::Component;
    store::strict_dir(root, Some(0o700))?;
    let mut path = root.to_path_buf();
    for part in relative.parent().ok_or(CHANGED)?.components() {
        let Component::Normal(name) = part else {
            return Err(CHANGED.into());
        };
        path.push(name);
        if create {
            store::ensure_private_dir(&path)?;
        } else if store::path_exists(&path)? {
            store::strict_dir(&path, Some(0o700))?;
        } else {
            return Ok(root.join(relative));
        }
    }
    Ok(root.join(relative))
}

// A pointer can already be visible after rename. Every error from here is an
// unconfirmed outcome; recovery reads it, never resets it to an older head.
pub(in crate::checkpoint_store) fn sync_pointer(
    root: &Path,
    path: &Path,
    expected: &[u8],
) -> Result<(), String> {
    sync_file(root, path, expected, store::MAX_POINTER_BYTES)
}

pub(in crate::checkpoint_store) fn sync_file(
    root: &Path,
    path: &Path,
    expected: &[u8],
    limit: u64,
) -> Result<(), String> {
    if store::read_private_file(path, limit)? != expected {
        return Err(CHANGED.into());
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|e| e.to_string())?;
    store::validate_open_regular(path, &file, 0o600)?;
    file.sync_all()
        .map_err(|e| format!("task_registration_sync_unconfirmed:{e}"))?;
    store::validate_open_regular(path, &file, 0o600)?;
    let mut at = path.parent().ok_or(CHANGED)?;
    loop {
        store::strict_dir(at, Some(0o700))?;
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_DIRECTORY)
            .open(at)
            .map_err(|e| e.to_string())?;
        use std::os::unix::fs::MetadataExt;
        let before = dir.metadata().map_err(|e| e.to_string())?;
        dir.sync_all()
            .map_err(|e| format!("task_registration_sync_unconfirmed:{e}"))?;
        let after = std::fs::symlink_metadata(at).map_err(|e| e.to_string())?;
        if before.dev() != after.dev() || before.ino() != after.ino() {
            return Err(CHANGED.into());
        }
        if at == root {
            break;
        }
        at = at.parent().ok_or(CHANGED)?;
        if !at.starts_with(root) {
            return Err(CHANGED.into());
        }
    }
    Ok(())
}

impl SourceInspection {
    pub(super) fn migration_candidate(&self) -> Result<(Value, Vec<u8>, String), String> {
        self.migration_candidate_within(MAX_PRIMARY_NODES, MAX_NODES, MAX_CHAIN_BYTES)
    }

    pub(super) fn migration_candidate_within(
        &self,
        primary: usize,
        dependencies: usize,
        bytes: u64,
    ) -> Result<(Value, Vec<u8>, String), String> {
        // Registration itself adds a node and a proof read. A source that just
        // fits the old limit must not be fenced into an unreadable new task.
        if self.history.nodes.len().saturating_add(1) > primary
            || self.dependency_nodes().saturating_add(1) > dependencies
        {
            return Err("task_registration_consumer_node_limit".into());
        }
        let migration = self.claim.migration(&self.history.nodes[0].1)?;
        let raw = serde_json::to_vec(&migration).map_err(|e| e.to_string())?;
        let needed = self
            .history
            .read_bytes
            .checked_add(raw.len() as u64)
            .and_then(|n| n.checked_add(self.claim.proof_bytes().len() as u64))
            .ok_or("task_registration_consumer_byte_limit")?;
        if needed > bytes {
            return Err("task_registration_consumer_byte_limit".into());
        }
        let digest = checkpoint_format::digest(&raw);
        Ok((migration, raw, digest))
    }

    pub(crate) fn publish(&self, fault: Fault) -> Result<Value, String> {
        let root = self.prefix.join("workspace-checkpoints");
        let (migration, raw, digest) = self.migration_candidate()?;
        let target = private_path(&root, &self.claim.head_path(), false)?;
        // Complete descendant proof outside the selection lock. The short
        // transaction below compares the exact pointer again before accepting.
        let observed = if store::path_exists(&target)? {
            if !self.recovery {
                return Err("task_registration_destination_exists".into());
            }
            let (head, _) = store::load_pointer_head(&root, &target, None)?;
            if head.retired {
                return Err("task_registration_destination_invalid".into());
            }
            let chain = store::query_read::read_task_chain_within(
                &self.prefix,
                &head.digest,
                MAX_PRIMARY_NODES,
                MAX_CHAIN_BYTES,
            )?;
            if !chain
                .nodes
                .iter()
                .any(|(d, c)| d == &digest && c == &migration)
                || head.capsule["task_address"] != self.claim.address()
            {
                return Err("task_registration_destination_conflict".into());
            }
            Some(head)
        } else {
            None
        };
        let lock = self.lock_checked()?;
        if self.claim.value["mode"] == "create_explicit" && observed.is_none() {
            crate::task_fork_join::check_publication(&self.prefix, &self.history.nodes[0].1)?;
        }
        let now = if store::path_exists(&target)? {
            Some(store::read_private_file(&target, store::MAX_POINTER_BYTES)?)
        } else {
            None
        };
        if now.as_ref() != observed.as_ref().map(|x| &x.raw) {
            return Err("checkpoint_conflict".into());
        }
        self.recheck_unplaced_locked(&lock)?;
        if let Some(head) = observed {
            sync_pointer(&root, &target, &head.raw).map_err(uncertain)?;
            return Ok(
                json!({"result":"pass","status":"registered","work_id":self.claim.value["work_id"],
                "generation":self.claim.value["generation"],"proof_sha256":self.claim.digest(),
                "capsule_sha256":head.digest,"reused":true}),
            );
        }
        preservation::preserve(
            &root,
            &self.claim,
            &self.pointer_raw,
            preservation::Fault::None,
        )?;
        preservation::preserve_claim(&root, &self.claim, preservation::Fault::None)?;
        let reopened = preservation::read(&root, self.claim.digest())?;
        if reopened.pointer != self.pointer_raw || reopened.capsule != self.history.nodes[0].1 {
            return Err(CHANGED.into());
        }
        preservation::persist_object(&root, &raw)?;
        let fence = self.claim.fence_bytes()?;
        let fence_digest = preservation::persist_object(&root, &fence)?;
        inject(fault, Fault::AfterObjects)?;
        self.recheck_locked(&lock._lock)?;
        let source = store::scope_pointer_path(
            &root,
            self.claim.value["source_scope"].as_str().ok_or(CHANGED)?,
            true,
        )?;
        let fence_pointer = store::pointer_bytes(&root, &fence_digest)?;
        if !self.recovery {
            let mut replaced = false;
            store::atomic_replace(&source, &fence_pointer, &mut replaced).map_err(|error| {
                if replaced {
                    uncertain(error)
                } else {
                    error
                }
            })?;
            inject(fault, Fault::AfterFenceRename)?;
        }
        (|| -> Result<(), String> {
            sync_pointer(&root, &source, &fence_pointer)?;
            inject(fault, Fault::AfterFenceSync)?;
            // Source is fenced durably before the only repository head can appear.
            let target = private_path(&root, &self.claim.head_path(), true)?;
            if store::path_exists(&target)? {
                return Err("checkpoint_conflict".into());
            }
            let pointer = store::pointer_bytes(&root, &digest)?;
            store::atomic_replace(&target, &pointer, &mut false)?;
            inject(fault, Fault::AfterHeadRename)?;
            sync_pointer(&root, &target, &pointer)?;
            inject(fault, Fault::AfterHeadSync)?;
            Ok(())
        })()
        .map_err(uncertain)?;
        Ok(
            json!({"result":"pass","status":"registered","work_id":self.claim.value["work_id"],
            "generation":self.claim.value["generation"],"proof_sha256":self.claim.digest(),
            "capsule_sha256":digest,"reused":false}),
        )
    }
}

/// The caller supplies a newly composed independent/fork root. All authority
/// checks and the only commit remain under the existing selection lock.
pub(super) fn create(prefix: &Path, raw: &[u8], fault: Fault) -> Result<(Value, Vec<u8>), String> {
    let prefix = store::trusted_prefix(prefix)?;
    crate::session_sqlite::ensure_file_store(&prefix)?;
    let cap = checkpoint_format::parse_capsule(raw)?;
    // This is a newly composed root, not an existing immutable task. Choose
    // one native encoding before publishing any source bytes, so the created
    // address can bind its exact original root without adding a lineage edge.
    let source_bytes = serde_json::to_vec(&cap).map_err(|e| e.to_string())?;
    let raw = source_bytes.as_slice();
    let identity = &cap["workspace_identity"];
    let work = Selection::from_value(&cap)?;
    let id = work.id().ok_or("work_id_required")?;
    if cap.get("task_address").is_some()
        || !matches!(
            cap["lineage"]["kind"].as_str(),
            Some("independent" | "fork")
        )
    {
        return Err("task_registration_creation_invalid".into());
    }
    let root = prefix.join("workspace-checkpoints");
    store::ensure_private_dir(&root)?;
    let source_digest = checkpoint_format::digest(raw);
    let pointer = store::pointer_bytes(&root, &source_digest)?;
    let scope = work.scope(&checkpoint_format::scope_digest(identity)?)?;
    let value = json!({"rule":RULE,"repo_key":repo_key(identity)?,"work_id":id,
        "generation":null,"mode":"create_explicit","source_identity":identity,"source_work_id":id,
        "source_scope":scope,"source_head":source_digest,"root":source_digest,
        "source_pointer_sha256":checkpoint_format::digest(&pointer)});
    let proof = checkpoint_format::python_json(&value, false, false)?;
    let claim = RegistrationClaim::parse(&proof, &checkpoint_format::digest(&proof))?;
    let migrated = claim.migration(&cap)?;
    let migrated_raw = serde_json::to_vec(&migrated).map_err(|e| e.to_string())?;
    let digest = checkpoint_format::digest(&migrated_raw);
    let _lock = store::acquire_selection_lock(&root)?;
    let source = store::scope_pointer_path(&root, &scope, false)?;
    let target = private_path(&root, &claim.head_path(), false)?;
    if store::path_exists(&source)? || store::path_exists(&target)? {
        return Err("work_id_exists".into());
    }
    store::validate_capsule_and_parents(&root, &cap, raw, &source_digest)?;
    crate::task_fork_join::check_publication(&prefix, &cap)?;
    let workspace = Path::new(identity["workspace"].as_str().ok_or(CHANGED)?);
    if crate::git_basis::identity(workspace)? != *identity {
        return Err("workspace_changed_during_preparation".into());
    }
    preservation::persist_object(&root, raw)?;
    preservation::preserve(&root, &claim, &pointer, preservation::Fault::None)?;
    preservation::preserve_claim(&root, &claim, preservation::Fault::None)?;
    preservation::persist_object(&root, &migrated_raw)?;
    let fence_digest = preservation::persist_object(&root, &claim.fence_bytes()?)?;
    inject(fault, Fault::AfterObjects)?;
    let source = store::scope_pointer_path(&root, &scope, true)?;
    let fence_pointer = store::pointer_bytes(&root, &fence_digest)?;
    (|| -> Result<(), String> {
        store::atomic_replace(&source, &fence_pointer, &mut false)?;
        inject(fault, Fault::AfterFenceRename)?;
        sync_pointer(&root, &source, &fence_pointer)?;
        inject(fault, Fault::AfterFenceSync)?;
        let target = private_path(&root, &claim.head_path(), true)?;
        let pointer = store::pointer_bytes(&root, &digest)?;
        store::atomic_replace(&target, &pointer, &mut false)?;
        inject(fault, Fault::AfterHeadRename)?;
        sync_pointer(&root, &target, &pointer)?;
        inject(fault, Fault::AfterHeadSync)?;
        Ok(())
    })().map_err(|e| format!("task_creation_outcome_unconfirmed:work_id={id};source_head={source_digest};proof_sha256={};{e}",claim.digest()))?;
    Ok((
        json!({"result":"pass","work_id":id,"workspace":workspace,
        "capsule_sha256":digest,"capsule_path":store::capsule_path_for_digest(&root,&digest)?,
        "proof_sha256":claim.digest(),"registered":true}),
        migrated_raw,
    ))
}
