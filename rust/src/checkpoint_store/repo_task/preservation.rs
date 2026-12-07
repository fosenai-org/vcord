//! Registration's immutable source backup, not a second selection or commit.
//! Ordinary checkpoint writes keep their existing durability contract.
use super::RegistrationClaim;
use crate::checkpoint_store as store;
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Fault {
    None,
    AfterWrite,
    AfterFileSync,
    AfterDirectorySync,
}

/// Caller holds the existing selection lock and checked the original source.
/// No source pointer or repository head is changed here. Existing exact bytes
/// are revalidated and synced again; an earlier uncertain sync is not success.
pub(super) fn preserve(
    root: &Path,
    claim: &RegistrationClaim,
    raw: &[u8],
    fault: Fault,
) -> Result<PathBuf, String> {
    if crate::checkpoint_format::digest(raw) != claim.value["source_pointer_sha256"] {
        return Err("task_registration_source_changed".into());
    }
    persist(root, &claim.source_pointer_path(), raw, fault)
}

pub(super) fn preserve_claim(
    root: &Path,
    claim: &RegistrationClaim,
    fault: Fault,
) -> Result<PathBuf, String> {
    // Parsing alone is not source authority. This is called only after the
    // complete inspection and while holding the existing selection lock.
    if crate::checkpoint_format::digest(claim.proof_bytes()) != claim.digest() {
        return Err("task_registration_digest_mismatch".into());
    }
    persist(root, &claim.proof_path(), claim.proof_bytes(), fault)
}

/// A transport may preserve historical proof bytes, never a local proof.
pub(in crate::checkpoint_store) fn preserve_imported_claim(
    root: &Path,
    claim: &RegistrationClaim,
) -> Result<PathBuf, String> {
    let relative = PathBuf::from("imported-registration-proofs/v1")
        .join(&claim.digest()[7..])
        .join("proof.json");
    persist(root, &relative, claim.proof_bytes(), Fault::None)
}

fn persist(root: &Path, relative: &Path, raw: &[u8], fault: Fault) -> Result<PathBuf, String> {
    persist_with_limit(root, relative, raw, fault, store::MAX_POINTER_BYTES)
}

pub(crate) fn persist_object(root: &Path, raw: &[u8]) -> Result<String, String> {
    if raw.len() as u64 > store::MAX_CAPSULE_BYTES {
        return Err("capsule_too_large".into());
    }
    let digest = crate::checkpoint_format::digest(raw);
    persist_with_limit(
        root,
        &PathBuf::from(&digest[7..]).join("capsule.json"),
        raw,
        Fault::None,
        store::MAX_CAPSULE_BYTES,
    )?;
    Ok(digest)
}

fn persist_with_limit(
    root: &Path,
    relative: &Path,
    raw: &[u8],
    fault: Fault,
    limit: u64,
) -> Result<PathBuf, String> {
    store::strict_dir(root, Some(0o700))?;
    let mut path = root.to_path_buf();
    let mut directories = vec![path.clone()];
    for component in relative
        .parent()
        .ok_or("task_registration_invalid")?
        .components()
    {
        let Component::Normal(part) = component else {
            return Err("task_registration_invalid".into());
        };
        path.push(part);
        store::ensure_private_dir(&path)?;
        directories.push(path.clone());
    }
    let path = root.join(relative);
    if store::path_exists(&path)? {
        if store::read_private_file(&path, limit)? != raw {
            return Err("task_registration_preservation_conflict".into());
        }
    } else {
        store::write_exclusive(&path, raw)?;
    }
    inject(fault, Fault::AfterWrite)?;
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&path)
        .map_err(|e| format!("task_registration_preservation_unavailable:{e}"))?;
    store::validate_open_regular(&path, &file, 0o600)?;
    let mut observed = Vec::new();
    (&mut file)
        .take(limit + 1)
        .read_to_end(&mut observed)
        .map_err(|e| e.to_string())?;
    if observed != raw {
        return Err("task_registration_preservation_conflict".into());
    }
    file.sync_all()
        .map_err(|e| format!("task_registration_preservation_sync_unconfirmed:{e}"))?;
    store::validate_open_regular(&path, &file, 0o600)?;
    inject(fault, Fault::AfterFileSync)?;
    // Persist directory entries bottom-up, including any newly made ancestor.
    // Recheck the opened identity so replacing a directory is not confirmation.
    for directory in directories.iter().rev() {
        store::strict_dir(directory, Some(0o700))?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_DIRECTORY)
            .open(directory)
            .map_err(|e| e.to_string())?;
        let before = file.metadata().map_err(|e| e.to_string())?;
        file.sync_all()
            .map_err(|e| format!("task_registration_preservation_sync_unconfirmed:{e}"))?;
        store::strict_dir(directory, Some(0o700))?;
        let after = std::fs::symlink_metadata(directory).map_err(|e| e.to_string())?;
        if before.dev() != after.dev() || before.ino() != after.ino() {
            return Err("task_registration_preservation_changed".into());
        }
    }
    inject(fault, Fault::AfterDirectorySync)?;
    Ok(path)
}
fn inject(actual: Fault, point: Fault) -> Result<(), String> {
    if actual == point {
        Err("fault_registration_preservation".into())
    } else {
        Ok(())
    }
}

/// Reopen immutable recovery inputs. This proves the descriptor, original
/// pointer and source head agree; it does NOT prove ancestry, source journals,
/// a fence or a committed repository head, and never writes or chooses a task.
#[derive(Debug)]
pub(in crate::checkpoint_store) struct PreservedSource {
    pub claim: RegistrationClaim,
    pub pointer: Vec<u8>,
    pub capsule: serde_json::Value,
}

pub(super) fn exact_file(root: &Path, relative: &Path) -> Result<PathBuf, String> {
    store::strict_dir(root, Some(0o700))?;
    let mut path = root.to_path_buf();
    let components: Vec<_> = relative.components().collect();
    for (i, component) in components.iter().enumerate() {
        let Component::Normal(part) = component else {
            return Err("task_registration_invalid".into());
        };
        path.push(part);
        if i + 1 < components.len() {
            store::strict_dir(&path, Some(0o700))?;
        }
    }
    Ok(path)
}

pub(super) fn read(root: &Path, digest: &str) -> Result<PreservedSource, String> {
    let mut remaining = store::MAX_LINEAGE_BYTES;
    read_within(root, digest, &mut remaining)
}

pub(super) fn read_within(
    root: &Path,
    digest: &str,
    remaining: &mut u64,
) -> Result<PreservedSource, String> {
    let before = *remaining;
    if before == 0 {
        return Err("capsule_lineage_too_large".into());
    }

    store::require_digest(digest)?;
    let relative = PathBuf::from("registration-proofs/v1")
        .join(&digest[7..])
        .join("proof.json");
    let proof = store::read_private_file(
        &exact_file(root, &relative)?,
        (super::MAX_BYTES as u64).min(*remaining),
    )?;
    *remaining = remaining
        .checked_sub(proof.len() as u64)
        .ok_or("capsule_lineage_too_large")?;
    let claim = RegistrationClaim::parse(&proof, digest)?;
    let pointer_path = exact_file(root, &claim.source_pointer_path())?;
    let (record, _) = store::load_pointer_head(root, &pointer_path, Some(remaining))?;
    if record.retired
        || crate::checkpoint_format::digest(&record.raw) != claim.value["source_pointer_sha256"]
        || record.digest != claim.value["source_head"]
        || record.capsule["workspace_identity"] != claim.value["source_identity"]
        || store::Selection::from_value(&record.capsule)?.id()
            != claim.value["source_work_id"].as_str()
    {
        return Err("task_registration_preserved_source_mismatch".into());
    }
    Ok(PreservedSource {
        claim,
        pointer: record.raw,
        capsule: record.capsule,
    })
}
