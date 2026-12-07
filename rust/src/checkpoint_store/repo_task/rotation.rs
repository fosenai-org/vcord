//! Registered identity rotation uses the store's existing lock and fences.
//! Immutable proof/source bytes explain recovery; there is no extra journal.
use super::{preservation, repo_key, resolver, source::publication, RegistrationClaim};
use crate::checkpoint_store::{self as store, checkpoint_format as format, Selection};
use publication::{inject, private_path, sync_pointer, uncertain, Fault};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const BYTES: u64 = store::TASK_HISTORY_BYTES;
const NODES: usize = store::TASK_REPORT_NODES;
const INVALID: &str = "task_registration_rotation_mismatch";

pub(in crate::checkpoint_store) fn source_path(
    claim: &RegistrationClaim,
) -> Result<PathBuf, String> {
    if !RegistrationClaim::rotates_registered(&claim.value) {
        return Err(INVALID.into());
    }
    Ok(PathBuf::from("repo-selections/v1")
        .join(repo_key(&claim.value["source_identity"])?)
        .join(claim.value["work_id"].as_str().ok_or(INVALID)?)
        .join("active.json"))
}

/// Validate the fence against this exact repository slot, never its sentinel id.
pub(in crate::checkpoint_store) fn fence(
    root: &Path,
    path: &Path,
    cap: &Value,
    raw: &[u8],
) -> Result<preservation::PreservedSource, String> {
    let mut remaining = store::MAX_LINEAGE_BYTES;
    fence_within(root, path, cap, raw, &mut remaining)
}

pub(in crate::checkpoint_store) fn fence_within(
    root: &Path,
    path: &Path,
    cap: &Value,
    raw: &[u8],
    remaining: &mut u64,
) -> Result<preservation::PreservedSource, String> {
    let sha = cap["registration"]["proof_sha256"]
        .as_str()
        .ok_or(INVALID)?;
    let source = preservation::read_within(root, sha, remaining)?;
    if root.join(source_path(&source.claim)?) != path {
        return Err(INVALID.into());
    }
    source.claim.check_fence(
        raw,
        source.claim.value["source_scope"].as_str().ok_or(INVALID)?,
    )?;
    let chain = store::query_read::read_task_chain_within(
        root.parent().ok_or(INVALID)?,
        source.claim.value["source_head"].as_str().ok_or(INVALID)?,
        NODES,
        *remaining,
    )?;
    *remaining = remaining
        .checked_sub(chain.read_bytes)
        .ok_or("capsule_lineage_too_large")?;
    let old_sha = source.capsule["task_address"]["proof_sha256"]
        .as_str()
        .ok_or(INVALID)?;
    let old = super::address::read_claim(root, old_sha, remaining)?;
    old.check_node(&source.capsule)?;
    conserved(&source.claim, &old)?;
    Ok(source)
}

pub(super) fn conserved(new: &RegistrationClaim, old: &RegistrationClaim) -> Result<(), String> {
    if [
        "work_id",
        "root",
        "generation",
        "history_decision",
        "unplaced_history",
    ]
    .iter()
    .any(|k| new.value[*k] != old.value[*k])
    {
        return Err(INVALID.into());
    }
    Ok(())
}

pub(in crate::checkpoint_store) fn relocation_claim(
    root: &Path,
    source: &Value,
    sha: &str,
    pointer: &[u8],
    target: &Value,
    plan: &str,
) -> Result<(Value, RegistrationClaim), String> {
    let old = resolver::node_claim(root, source)?;
    let mut facts = old.value.clone();
    facts["mode"] = json!("relocate_registered");
    facts["source_identity"] = source["workspace_identity"].clone();
    facts["target_identity"] = target.clone();
    facts["source_work_id"] = old.value["work_id"].clone();
    facts["repo_key"] = json!(repo_key(target)?);
    facts["source_scope"] = json!(store::capsule_scope(source)?);
    facts["source_head"] = json!(sha);
    facts["source_pointer_sha256"] = json!(format::digest(pointer));
    facts["relocation_plan"] = json!(plan);
    let bytes = serde_json::to_vec(&facts).map_err(|e| e.to_string())?;
    let claim = RegistrationClaim::parse(&bytes, &format::digest(&bytes))?;
    conserved(&claim, &old)?;
    Ok((claim.migration(source)?, claim))
}

pub(in crate::checkpoint_store) fn preserve_relocation(
    root: &Path,
    claim: &RegistrationClaim,
    original: &[u8],
) -> Result<(), String> {
    preservation::preserve(root, claim, original, preservation::Fault::None)?;
    preservation::preserve_claim(root, claim, preservation::Fault::None)?;
    Ok(())
}

fn migration(
    claim: &RegistrationClaim,
    source: &Value,
) -> Result<(Value, Vec<u8>, String), String> {
    let cap = claim.migration(source)?;
    let raw = serde_json::to_vec(&cap).map_err(|e| e.to_string())?;
    let sha = format::digest(&raw);
    Ok((cap, raw, sha))
}

fn includes(prefix: &Path, head: &str, expected: &str, cap: &Value) -> Result<bool, String> {
    let mut remaining = BYTES;
    includes_within(prefix, head, expected, cap, &mut remaining)
}

fn includes_within(
    prefix: &Path,
    head: &str,
    expected: &str,
    cap: &Value,
    remaining: &mut u64,
) -> Result<bool, String> {
    let chain = store::query_read::read_task_chain_within(prefix, head, NODES, *remaining)?;
    *remaining = remaining
        .checked_sub(chain.read_bytes)
        .ok_or("capsule_lineage_too_large")?;
    Ok(chain
        .nodes
        .iter()
        .any(|(sha, c)| sha == expected && c == cap))
}

/// A retired source is no longer pending when its verified migration is on
/// the actual successor chain. This includes a successor rotated again.
fn completed(
    root: &Path,
    source: &preservation::PreservedSource,
    remaining: &mut u64,
) -> Result<bool, String> {
    let target = private_path(root, &source.claim.head_path(), false)?;
    if !store::path_exists(&target)? {
        return Ok(false);
    }
    let (head, raw) = store::load_pointer_head(root, &target, Some(remaining))?;
    let (cap, _, sha) = migration(&source.claim, &source.capsule)?;
    let prefix = root.parent().ok_or(INVALID)?;
    if head.retired {
        let next = fence_within(root, &target, &head.capsule, &raw, remaining)?;
        // A later source proves the prior migration was already published.
        // It may itself still be pending; discovery will return that source.
        includes_within(
            prefix,
            next.claim.value["source_head"].as_str().ok_or(INVALID)?,
            &sha,
            &cap,
            remaining,
        )
    } else {
        let proof = head.capsule["task_address"]["proof_sha256"]
            .as_str()
            .ok_or(INVALID)?;
        let actual = super::address::read_claim(root, proof, remaining)?;
        actual.check_node(&head.capsule)?;
        if root.join(actual.head_path()) != target {
            return Err(INVALID.into());
        }
        includes_within(prefix, &head.digest, &sha, &cap, remaining)
    }
}

/// Management-only bounded discovery. Hot selection remains an exact lookup.
pub(in crate::checkpoint_store) fn records(root: &Path) -> Result<Vec<(String, Value)>, String> {
    let top = root.join("repo-selections/v1");
    if !store::path_exists(&top)? {
        return Ok(Vec::new());
    }
    store::strict_dir(&root.join("repo-selections"), Some(0o700))?;
    store::strict_dir(&top, Some(0o700))?;
    let mut count = 0usize;
    let mut bytes = store::MAX_SCOPE_SCAN_BYTES;
    let mut out = Vec::new();
    for repo in std::fs::read_dir(&top).map_err(|e| e.to_string())? {
        let repo = repo.map_err(|e| e.to_string())?;
        count += 1;
        if count > store::MAX_SCOPE_SCAN_ENTRIES {
            return Err("selection_scope_scan_too_large".into());
        }
        let name = repo.file_name().into_string().map_err(|_| INVALID)?;
        store::require_digest(&format!("sha256:{name}"))?;
        store::strict_dir(&repo.path(), Some(0o700))?;
        for task in std::fs::read_dir(repo.path()).map_err(|e| e.to_string())? {
            let task = task.map_err(|e| e.to_string())?;
            count += 1;
            if count > store::MAX_SCOPE_SCAN_ENTRIES {
                return Err("selection_scope_scan_too_large".into());
            }
            let name = task.file_name().into_string().map_err(|_| INVALID)?;
            Selection::parse(Some(&name))?;
            store::strict_dir(&task.path(), Some(0o700))?;
            let path = task.path().join("active.json");
            if !store::path_exists(&path)? {
                continue;
            }
            let (head, raw) = store::load_pointer_head(root, &path, Some(&mut bytes))?;
            if head.retired {
                let source = fence_within(root, &path, &head.capsule, &raw, &mut bytes)?;
                if !completed(root, &source, &mut bytes)? {
                    out.push((
                        source.claim.value["source_head"]
                            .as_str()
                            .ok_or(INVALID)?
                            .into(),
                        source.capsule,
                    ));
                }
            } else {
                let proof = head.capsule["task_address"]["proof_sha256"]
                    .as_str()
                    .ok_or(INVALID)?;
                let claim = super::address::read_claim(root, proof, &mut bytes)?;
                claim.check_node(&head.capsule)?;
                if root.join(claim.head_path()) != path {
                    return Err(INVALID.into());
                }
                out.push((head.digest, head.capsule));
            }
        }
    }
    Ok(out)
}

pub(in crate::checkpoint_store) fn publish(
    prefix: &Path,
    workspace: &Path,
    source_sha: &str,
    target_fingerprint: &Value,
    fault: Fault,
) -> Result<Value, String> {
    let root = store::trusted_prefix(prefix)?.join("workspace-checkpoints");
    let chain = store::query_read::read_task_chain_within(prefix, source_sha, NODES, BYTES)?;
    let source = &chain.nodes.first().ok_or(INVALID)?.1;
    let old = resolver::node_claim(&root, source)?;
    let source_path = private_path(&root, &old.head_path(), false)?;
    let (record, source_raw) = store::load_pointer_head(&root, &source_path, None)?;
    let mut target_identity = source["workspace_identity"].clone();
    target_identity["repository_fingerprint"] = target_fingerprint.clone();
    let recovering = record.retired;
    let (claim, original_pointer) = if recovering {
        let preserved = fence(&root, &source_path, &record.capsule, &source_raw)?;
        if preserved.claim.value["source_head"] != source_sha
            || preserved.claim.value["target_identity"] != target_identity
        {
            return Err(INVALID.into());
        }
        (preserved.claim, preserved.pointer)
    } else {
        if record.digest != source_sha {
            return Err("checkpoint_conflict".into());
        }
        let identity = &source["workspace_identity"];
        let mut facts = json!({"rule":super::RULE,"mode":"rotate_registered",
            "source_identity":identity,"target_identity":target_identity,
            "repo_key":repo_key(&target_identity)?,"work_id":old.value["work_id"],
            "source_work_id":old.value["work_id"],"generation":old.value["generation"],
            "root":old.value["root"],"source_head":source_sha,
            "source_scope":store::capsule_scope(source)?,
            "source_pointer_sha256":format::digest(&record.raw)});
        for field in ["history_decision", "unplaced_history"] {
            if let Some(binding) = old.value.get(field) {
                facts[field] = binding.clone();
            }
        }
        let bytes = serde_json::to_vec(&facts).map_err(|e| e.to_string())?;
        (
            RegistrationClaim::parse(&bytes, &format::digest(&bytes))?,
            record.raw.clone(),
        )
    };
    conserved(&claim, &old)?;
    let (cap, raw, sha) = migration(&claim, source)?;
    if chain.nodes.len() >= NODES
        || chain
            .read_bytes
            .saturating_add(raw.len() as u64)
            .saturating_add(claim.proof_bytes().len() as u64)
            > BYTES
    {
        return Err("task_registration_consumer_byte_limit".into());
    }
    let target = private_path(&root, &claim.head_path(), false)?;
    let observed = if store::path_exists(&target)? {
        Some(store::load_pointer_head(&root, &target, None)?)
    } else {
        None
    };
    if let Some((head, bytes)) = &observed {
        if head.retired {
            let previous = fence(&root, &target, &head.capsule, bytes)?;
            conserved(&claim, &previous.claim)?;
            let (prior_cap, _, prior_sha) = migration(&previous.claim, &previous.capsule)?;
            if !chain
                .nodes
                .iter()
                .any(|(d, c)| d == &prior_sha && c == &prior_cap)
                || !chain.nodes.iter().any(|(d, c)| {
                    Some(d.as_str()) == previous.claim.value["source_head"].as_str()
                        && c == &previous.capsule
                })
            {
                return Err("task_registration_destination_conflict".into());
            }
        } else {
            resolver::node_claim(&root, &head.capsule)?;
            if !recovering || !includes(prefix, &head.digest, &sha, &cap)? {
                return Err("task_registration_destination_conflict".into());
            }
        }
    }
    let _lock = store::acquire_selection_lock(&root)?;
    if store::read_private_file(&source_path, store::MAX_POINTER_BYTES)? != record.raw {
        return Err("checkpoint_conflict".into());
    }
    let now = if store::path_exists(&target)? {
        Some(store::read_private_file(&target, store::MAX_POINTER_BYTES)?)
    } else {
        None
    };
    if now.as_ref() != observed.as_ref().map(|(head, _)| &head.raw) {
        return Err("checkpoint_conflict".into());
    }
    let (current, _) = crate::git_basis::fingerprint_candidates(workspace)?;
    if current["repository_common_dir"] != target_identity["repository_common_dir"]
        || current["repository_fingerprint"] != *target_fingerprint
        || !crate::git_basis::proves_same_repository(
            workspace,
            source["workspace_identity"]["head"]
                .as_str()
                .ok_or(INVALID)?,
        )?
    {
        return Err("workspace_identity_drift".into());
    }
    if let Some((head, _)) = &observed {
        if !head.retired {
            sync_pointer(&root, &target, &head.raw).map_err(uncertain)?;
            return Ok(json!({"result":"pass","capsule_sha256":head.digest,"reused":true}));
        }
    }
    preservation::preserve(&root, &claim, &original_pointer, preservation::Fault::None)?;
    preservation::preserve_claim(&root, &claim, preservation::Fault::None)?;
    preservation::persist_object(&root, &raw)?;
    let fence = claim.fence_bytes()?;
    let fence_sha = preservation::persist_object(&root, &fence)?;
    inject(fault, Fault::AfterObjects)?;
    let pointer = store::pointer_bytes(&root, &fence_sha)?;
    if !recovering {
        let mut changed = false;
        store::atomic_replace(&source_path, &pointer, &mut changed).map_err(|e| {
            if changed {
                uncertain(e)
            } else {
                e
            }
        })?;
        inject(fault, Fault::AfterFenceRename)?;
    }
    (|| -> Result<(), String> {
        sync_pointer(&root, &source_path, &pointer)?;
        inject(fault, Fault::AfterFenceSync)?;
        let target = private_path(&root, &claim.head_path(), true)?;
        store::atomic_replace(&target, &store::pointer_bytes(&root, &sha)?, &mut false)?;
        inject(fault, Fault::AfterHeadRename)?;
        sync_pointer(&root, &target, &store::pointer_bytes(&root, &sha)?)?;
        inject(fault, Fault::AfterHeadSync)
    })()
    .map_err(uncertain)?;
    Ok(json!({"result":"pass","capsule_sha256":sha,"reused":false}))
}
