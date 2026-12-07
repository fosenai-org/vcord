//! Immutable transfer storage. Import never registers a task or changes selection.
use super::*;
use std::collections::BTreeMap;

/// Return the exact stored bytes, retaining the ordinary digest/lineage checks.
pub fn read_verified_raw(prefix: &Path, digest: &str) -> Result<Vec<u8>, String> {
    read_verified_object(prefix, digest).map(|(raw, _)| raw)
}

// Both consumers use the same complete validation. Returning the decoded
// object avoids parsing the identical verified bytes again in typed readers.
pub(super) fn read_verified_object(
    prefix: &Path,
    digest: &str,
) -> Result<(Vec<u8>, Value), String> {
    require_digest(digest)?;
    let root = trusted_prefix(prefix)?.join("workspace-checkpoints");
    strict_dir(&root, Some(0o700))?;
    let path = resolve_capsule_read_path(&root, &capsule_path_for_digest(&root, digest)?, digest)?;
    let raw = read_private_file(&path, MAX_CAPSULE_BYTES)?;
    if checkpoint_format::digest(&raw) != digest {
        return Err("capsule_digest_mismatch".into());
    }
    let capsule = checkpoint_format::parse_native_stored(&raw)?.ok_or(CHECKPOINT_FORMAT_RETIRED)?;
    require_supported_capsule(&capsule)?;
    validate_capsule_and_parents(&root, &capsule, &raw, digest)?;
    Ok((raw, capsule))
}

/// Validate the whole exact closure before writing immutable objects. A storage
/// failure can retain a partial set for retry, but cannot select any object.
pub fn import_capsules(
    prefix: &Path,
    objects: &BTreeMap<String, Vec<u8>>,
    root_digest: &str,
) -> Result<(), String> {
    import_capsules_with_proofs(prefix, objects, root_digest, &BTreeMap::new())
}

/// Imported proofs are immutable historical evidence, never local registration.
pub fn import_capsules_with_proofs(
    prefix: &Path,
    objects: &BTreeMap<String, Vec<u8>>,
    root_digest: &str,
    proofs: &BTreeMap<String, Vec<u8>>,
) -> Result<(), String> {
    crate::checkpoint_prepare::admission(prefix)?;
    if objects.is_empty() || objects.len().saturating_add(proofs.len()) > 4096 {
        return Err("transfer_closure_size".into());
    }
    let root = trusted_prefix(prefix)?.join("workspace-checkpoints");
    let mut remaining = MAX_LINEAGE_BYTES;
    for raw in proofs.values() {
        remaining = remaining
            .checked_sub(raw.len() as u64)
            .ok_or("capsule_lineage_too_large")?;
    }
    for (digest, raw) in objects {
        require_digest(digest)?;
        remaining = remaining
            .checked_sub(raw.len() as u64)
            .ok_or("capsule_lineage_too_large")?;
        if raw.len() as u64 > MAX_CAPSULE_BYTES || checkpoint_format::digest(raw) != *digest {
            return Err("capsule_digest_mismatch".into());
        }
        let capsule = checkpoint_format::parse_capsule(raw)?;
        require_supported_capsule(&capsule)?;
        if capsule.get("project_ref").is_some() {
            return Err("transfer_project_closure_unsupported".into());
        }
    }
    validate_import_proofs(objects, proofs)?;
    let raw = objects
        .get(root_digest)
        .ok_or("transfer_closure_incomplete")?;
    let capsule = checkpoint_format::parse_capsule(raw)?;
    validate_lineage_matching(
        &root,
        &capsule,
        raw,
        root_digest,
        MAX_LINEAGE_BYTES,
        Some(objects),
        None,
        Some(proofs),
    )?;
    ensure_private_dir(&root)?;
    let _lock = acquire_selection_lock(&root)?;
    for (digest, raw) in proofs {
        let claim = repo_task::RegistrationClaim::parse(raw, digest)?;
        repo_task::preservation::preserve_imported_claim(&root, &claim)?;
    }
    for (digest, raw) in objects {
        let path = capsule_path_for_digest(&root, digest)?;
        let archived = root.join("archive").join(&digest[7..]).join("capsule.json");
        if path_exists(&path)? || path_exists(&archived)? {
            let existing = resolve_capsule_read_path(&root, &path, digest)?;
            if read_private_file(&existing, MAX_CAPSULE_BYTES)? != *raw {
                return Err("capsule_conflict".into());
            }
        } else {
            let entry = path.parent().ok_or("pointer_invalid")?;
            ensure_private_dir(entry)?;
            write_exclusive(&path, raw)?;
            check_dir(entry)?;
        }
    }
    check_dir(&root)
}

/// The proof set is exact, even if this prefix already contains a local copy.
pub(crate) fn validate_import_proofs(
    objects: &BTreeMap<String, Vec<u8>>,
    proofs: &BTreeMap<String, Vec<u8>>,
) -> Result<(), String> {
    let mut referenced = std::collections::BTreeSet::new();
    for raw in objects.values() {
        let cap = checkpoint_format::parse_capsule(raw)?;
        if matches!(
            cap["lineage"]["kind"].as_str(),
            Some("fork" | "join" | "adopt")
        ) {
            return Err("transfer_related_task_unsupported".into());
        }
        if cap.get("project_ref").is_some() {
            return Err("transfer_project_closure_unsupported".into());
        }
        if let Some(address) = cap.get("task_address") {
            let sha = address["proof_sha256"]
                .as_str()
                .ok_or("task_address_invalid")?;
            let claim = repo_task::RegistrationClaim::parse(
                proofs.get(sha).ok_or("transfer_proof_missing")?,
                sha,
            )?;
            claim.check_node(&cap)?;
            referenced.insert(sha.to_owned());
        }
    }
    if referenced.len() != proofs.len()
        || proofs.keys().any(|sha| !referenced.contains(sha.as_str()))
    {
        return Err("transfer_proof_outside_selection".into());
    }
    Ok(())
}

/// Exact historical proof closure for the already verified capsule closure.
pub(crate) fn registration_proofs_for_transfer(
    prefix: &Path,
    objects: &BTreeMap<String, String>,
    max_bytes: u64,
) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let root = trusted_prefix(prefix)?.join("workspace-checkpoints");
    let mut remaining = max_bytes;
    for raw in objects.values() {
        remaining = remaining
            .checked_sub(raw.len() as u64)
            .ok_or("transfer_too_large")?;
    }
    let mut proofs = BTreeMap::new();
    for raw in objects.values() {
        let cap = checkpoint_format::parse_capsule(raw.as_bytes())?;
        if let Some(sha) = cap["task_address"]["proof_sha256"].as_str() {
            if !proofs.contains_key(sha) {
                let proof = repo_task::address::read_history_claim(&root, sha, &mut remaining)?;
                proofs.insert(sha.to_owned(), proof.proof_bytes().to_vec());
            }
        }
    }
    Ok(proofs)
}
