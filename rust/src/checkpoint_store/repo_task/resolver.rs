//! Exact repository selection lookup. No prefix discovery or fallback after
//! finding a registered head. Source inspection uses its explicit old locator.
use super::{address, lookup_repo_key, RegistrationClaim};
use crate::checkpoint_store as store;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Exact source marker recognition. Ordinary retired/corrupt objects cannot
/// become a registration just because their physical scope does not match.
pub(in crate::checkpoint_store) fn fence(
    root: &Path,
    record: &store::PointerRecord,
    raw: &[u8],
    scope: &str,
) -> Result<Option<RegistrationClaim>, String> {
    if !record.retired || record.capsule.get("registration").is_none() {
        return Ok(None);
    }
    let digest = record.capsule["registration"]["proof_sha256"]
        .as_str()
        .ok_or("task_registration_invalid")?;
    let preserved = super::preservation::read(root, digest)?;
    preserved.claim.check_fence(raw, scope)?;
    Ok(Some(preserved.claim))
}

pub(in crate::checkpoint_store) fn moved_registration(
    root: &Path,
    identity: &Value,
    claim: &RegistrationClaim,
) -> Result<Option<String>, String> {
    let id = claim.facts()["work_id"]
        .as_str()
        .ok_or("task_registration_invalid")?;
    let Some(path) = head_path(root, identity, store::Selection::Work(id))? else {
        return Ok(None);
    };
    let (record, raw) = store::load_pointer_head(root, &path, None)?;
    if !record.retired || record.capsule.get("registration").is_none() {
        return Ok(None);
    }
    let old = super::rotation::fence(root, &path, &record.capsule, &raw)?;
    if old.claim.facts()["mode"] != "relocate_registered" {
        return Ok(None);
    }
    original_claim(root, &old.capsule, Some(claim.digest()))?;
    let destination = old.claim.facts()["target_identity"]["workspace"]
        .as_str()
        .ok_or("task_registration_invalid")?;
    Ok(Some(format!(
        "task_relocated_registered:{}",
        serde_json::json!([destination, id])
    )))
}

pub(crate) fn default_fence(
    prefix: &Path,
    identity: &Value,
) -> Result<Option<(String, String)>, String> {
    let root = store::trusted_prefix(prefix)?.join("workspace-checkpoints");
    if !store::path_exists(&root)? {
        return Ok(None);
    }
    let scope = if identity.as_object().is_some_and(|o| o.len() == 4) {
        store::checkpoint_format::stable_scope_digest(identity)?
    } else {
        store::checkpoint_format::scope_digest(identity)?
    };
    let path = store::scope_pointer_path(&root, &scope, false)?;
    if !store::path_exists(&path)? {
        return Ok(None);
    }
    let (record, raw) = store::load_pointer_head(&root, &path, None)?;
    let Some(claim) = fence(&root, &record, &raw, &scope)? else {
        return Ok(None);
    };
    let id = claim.value["work_id"]
        .as_str()
        .ok_or("task_registration_invalid")?;
    let head = match read(&root, identity, store::Selection::Work(id), true) {
        Err(e) if e.starts_with("task_relocated:") => {
            return Err(moved_registration(&root, identity, &claim)?.unwrap_or(e))
        }
        result => result?.ok_or("task_registration_pending:recover_registration")?,
    };
    original_claim(&root, &head.capsule, Some(claim.digest()))?;
    Ok(Some((record.digest, id.into())))
}

pub(in crate::checkpoint_store) fn head_path(
    root: &Path,
    identity: &Value,
    work: store::Selection<'_>,
) -> Result<Option<PathBuf>, String> {
    crate::timing::count("selection.repo_exact_lookups", 1);
    let Some(id) = work.id() else { return Ok(None) };
    store::Selection::parse(Some(id))?;
    let key = lookup_repo_key(identity)?;
    let relative = PathBuf::from("repo-selections/v1").join(key).join(id);
    let mut path = root.to_path_buf();
    if !store::path_exists(root)? {
        return Ok(None);
    }
    store::strict_dir(root, Some(0o700))?;
    for component in relative.components() {
        path.push(component);
        if !store::path_exists(&path)? {
            return Ok(None);
        }
        store::strict_dir(&path, Some(0o700))?;
    }
    path.push("active.json");
    if !store::path_exists(&path)? {
        return Ok(None);
    }
    Ok(Some(path))
}

pub(in crate::checkpoint_store) fn read(
    root: &Path,
    identity: &Value,
    work: store::Selection<'_>,
    parents: bool,
) -> Result<Option<store::PointerRecord>, String> {
    let Some(path) = head_path(root, identity, work)? else {
        return Ok(None);
    };
    let (record, raw) = store::load_pointer_head(root, &path, None)?;
    if record.retired {
        if record.capsule["registration"].get("proof_sha256").is_some() {
            let old = super::rotation::fence(root, &path, &record.capsule, &raw)?;
            if old.claim.facts()["mode"] == "relocate_registered" {
                return Err(store::relocated_reason(
                    &old.claim.facts()["target_identity"]["workspace"],
                )?);
            }
        }
        return Err("task_registration_destination_invalid".into());
    }
    let claim = node_claim(root, &record.capsule)?;
    if root.join(claim.head_path()) != path {
        return Err("task_registration_address_mismatch".into());
    }
    if parents {
        store::validate_capsule_and_parents(root, &record.capsule, &raw, &record.digest)?;
    }
    Ok(Some(record))
}

pub(in crate::checkpoint_store) fn node_claim(
    root: &Path,
    capsule: &Value,
) -> Result<RegistrationClaim, String> {
    address::validate(capsule)?;
    let digest = capsule["task_address"]["proof_sha256"]
        .as_str()
        .ok_or("task_address_invalid")?;
    let mut remaining = super::MAX_BYTES as u64;
    let claim = address::read_claim(root, digest, &mut remaining)?;
    claim.check_node(capsule)?;
    Ok(claim)
}

/// Immutable origin of the task's request namespace. A move changes command
/// cwd, never an already accepted verification request's identity.
pub(crate) fn request_origin(prefix: &Path, capsule: &Value) -> Result<Option<String>, String> {
    if capsule.get("task_address").is_none() {
        return Ok(None);
    }
    let root = store::trusted_prefix(prefix)?.join("workspace-checkpoints");
    let claim = original_claim(&root, capsule, None)?;
    claim.value["source_identity"]["workspace"]
        .as_str()
        .map(|s| Some(s.to_owned()))
        .ok_or_else(|| "task_registration_source_mismatch".into())
}

/// Follow only immutable registration transitions, not every progress node.
/// Each original source is digest checked; a claimed new root never wins.
pub(in crate::checkpoint_store) fn original_claim(
    root: &Path,
    capsule: &Value,
    expected: Option<&str>,
) -> Result<RegistrationClaim, String> {
    let mut claim = node_claim(root, capsule)?;
    let mut remaining = store::MAX_LINEAGE_BYTES;
    let mut seen = std::collections::HashSet::new();
    for _ in 0..4000 {
        if !seen.insert(claim.digest().to_owned()) {
            return Err("capsule_lineage_cycle".into());
        }
        if expected == Some(claim.digest()) {
            return Ok(claim);
        }
        if !RegistrationClaim::rotates_registered(&claim.value) {
            return if expected.is_none() {
                Ok(claim)
            } else {
                Err("task_registration_address_mismatch".into())
            };
        }
        let source = super::preservation::read_within(root, claim.digest(), &mut remaining)?;
        let old = node_claim(root, &source.capsule)?;
        if ["work_id", "root", "generation"]
            .iter()
            .any(|k| old.value[*k] != claim.value[*k])
        {
            return Err("task_registration_rotation_mismatch".into());
        }
        claim = old;
    }
    Err("capsule_lineage_too_large".into())
}

/// Explicit peers enumerate only this repository. Ordinary resolution above
/// remains an exact lookup; unrelated repositories cannot poison this set.
pub(in crate::checkpoint_store) fn navigation_head(
    root: &Path,
    path: &Path,
    remaining: &mut u64,
) -> Result<(store::PointerRecord, Vec<u8>), String> {
    let (record, raw) = store::load_pointer_head(root, path, Some(remaining))?;
    if record.retired {
        super::rotation::fence_within(root, path, &record.capsule, &raw, remaining)?;
        return Ok((record, raw));
    }
    address::validate(&record.capsule)?;
    let digest = record.capsule["task_address"]["proof_sha256"]
        .as_str()
        .ok_or("task_address_invalid")?;
    let claim = address::read_claim(root, digest, remaining)?;
    claim.check_node(&record.capsule)?;
    if root.join(claim.head_path()) != path {
        return Err("task_registration_address_mismatch".into());
    }
    Ok((record, raw))
}

pub(in crate::checkpoint_store) fn peers(
    root: &Path,
    identity: &Value,
    work: store::Selection<'_>,
    remaining: &mut u64,
    parents: bool,
) -> Result<Vec<Value>, String> {
    let mut directory = root.to_path_buf();
    for part in ["repo-selections", "v1", &lookup_repo_key(identity)?] {
        directory.push(part);
        if !store::path_exists(&directory)? {
            return Ok(Vec::new());
        }
        store::strict_dir(&directory, Some(0o700))?;
    }
    let mut names = std::fs::read_dir(&directory)
        .map_err(|e| e.to_string())?
        .take(store::MAX_SCOPE_SCAN_ENTRIES + 1)
        .map(|e| {
            e.map_err(|e| e.to_string()).and_then(|e| {
                e.file_name()
                    .into_string()
                    .map_err(|_| "work_id_invalid".into())
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    if names.len() > store::MAX_SCOPE_SCAN_ENTRIES {
        return Err("selection_scope_scan_too_large".into());
    }
    names.sort();
    let mut peers = Vec::new();
    for name in names {
        crate::timing::count("selection.repo_peer_entries", 1);
        let selected = store::Selection::parse(Some(&name))?;
        if selected == work {
            continue;
        }
        let Some(path) = head_path(root, identity, selected)? else {
            continue;
        };
        let (record, raw) = navigation_head(root, &path, remaining)?;
        if record.retired {
            continue;
        }
        if parents {
            store::validate_capsule_and_parents(root, &record.capsule, &raw, &record.digest)?;
        }
        peers.push(serde_json::json!({"capsule":record.capsule,"digest":record.digest}));
    }
    Ok(peers)
}
