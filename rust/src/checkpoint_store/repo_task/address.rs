//! Registered capsule addressing and the single additional primary-edge rule.
//! A syntactically valid address grants no authority: read its immutable proof.
use super::{exact, repo_key, sha, text, RegistrationClaim};
use crate::{checkpoint_format, checkpoint_store as store};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const ADDRESS_RULE: &str = "repo-task-address/v1";
const INVALID: &str = "task_address_invalid";

pub(crate) fn validate(capsule: &Value) -> Result<(), String> {
    let Some(address) = capsule.get("task_address") else {
        return Ok(());
    };
    if !exact(
        address,
        &["rule", "repo_key", "work_id", "generation", "proof_sha256"],
    ) || address["rule"] != ADDRESS_RULE
        || address["repo_key"] != repo_key(&capsule["workspace_identity"])?
        || address["work_id"] != capsule["work_id"]
        || capsule["basis_provider"] == crate::dataset_basis::NAME
        || !matches!(
            capsule["lineage"]["kind"].as_str(),
            Some("independent" | "fork" | "resume" | "join")
        )
    {
        return Err(INVALID.into());
    }
    store::Selection::parse(Some(text(address, "work_id")?))?;
    sha(text(address, "proof_sha256")?)?;
    if !address["generation"].is_null() {
        let generation = text(address, "generation")?;
        sha(generation)?;
        if address["work_id"] != crate::work_selection::default_generation_id(generation) {
            return Err(INVALID.into());
        }
    }
    Ok(())
}

/// Fields conserved by registration. Execution location and evidence basis are
/// included: the migration node cannot pretend to have executed at a new site.
pub(in crate::checkpoint_store) fn content(capsule: &Value) -> Value {
    let mut value = capsule.clone();
    if let Some(o) = value.as_object_mut() {
        for k in ["lineage", "work_id", "task_address"] {
            o.remove(k);
        }
    }
    value
}

/// Only a verified registered rotation may ignore the address and fingerprint.
/// Ordinary resume still compares its exact address.
pub(in crate::checkpoint_store) fn rotation_content(capsule: &Value) -> Value {
    let mut value = store::rotation_content(capsule);
    if let Some(o) = value.as_object_mut() {
        o.remove("task_address");
    }
    value
}

impl RegistrationClaim {
    pub(crate) fn address(&self) -> Value {
        json!({"rule": ADDRESS_RULE, "repo_key":self.value["repo_key"],
            "work_id":self.value["work_id"], "generation":self.value["generation"],
            "proof_sha256":self.digest()})
    }

    pub(crate) fn check_node(&self, capsule: &Value) -> Result<(), String> {
        self.check_address(capsule)?;
        self.check_created_root(capsule)
    }

    // Edge walkers retain only headers. Full creation-root validation happens
    // on the parsed source in registration_proof before a header is retained.
    fn check_address(&self, capsule: &Value) -> Result<(), String> {
        validate(capsule)?;
        if capsule["task_address"] != self.address() {
            return Err("task_registration_address_mismatch".into());
        }
        Ok(())
    }

    fn check_created_root(&self, capsule: &Value) -> Result<(), String> {
        if matches!(
            capsule["lineage"]["kind"].as_str(),
            Some("independent" | "fork")
        ) {
            // Creation preserves its original lineage (including a fork's
            // public parent edge). Unlike registration of existing work, it
            // does not insert a resume node. Bind the complete created root
            // to the immutable source bytes retained by its proof.
            let mut original = capsule.clone();
            original
                .as_object_mut()
                .ok_or(INVALID)?
                .remove("task_address");
            let raw = serde_json::to_vec(&original).map_err(|e| e.to_string())?;
            if self.value["mode"] != "create_explicit"
                || checkpoint_format::digest(&raw) != self.value["source_head"]
            {
                return Err("task_registration_creation_mismatch".into());
            }
        }
        Ok(())
    }

    pub(super) fn check_created_source(&self, capsule: &Value) -> Result<(), String> {
        if self.value["mode"] == "create_explicit"
            && (!matches!(
                capsule["lineage"]["kind"].as_str(),
                Some("independent" | "fork")
            ) || capsule.get("task_address").is_some())
        {
            return Err("task_registration_creation_invalid".into());
        }
        Ok(())
    }

    pub(super) fn migration(&self, source: &Value) -> Result<Value, String> {
        let rotating = RegistrationClaim::rotates_registered(&self.value);
        if source.get("task_address").is_some() != rotating
            || source["workspace_identity"] != self.value["source_identity"]
            || store::Selection::from_value(source)?.id() != self.value["source_work_id"].as_str()
        {
            return Err("task_registration_source_mismatch".into());
        }
        self.check_created_source(source)?;
        let mut migrated = source.clone();
        migrated["work_id"] = self.value["work_id"].clone();
        migrated["task_address"] = self.address();
        if rotating {
            migrated["workspace_identity"] = self.value["target_identity"].clone();
        }
        if self.value["mode"] != "create_explicit" {
            migrated["lineage"] = json!({"kind":"resume",
                "parent_capsule_sha256":self.value["source_head"],
                "parent_head":source["workspace_identity"]["head"]});
        }
        if self.value["mode"] == "relocate_registered" {
            migrated["lineage"]["relocation_plan"] = self.value["relocation_plan"].clone();
        }
        // Use native JSON here; source evidence metrics may be fractional.
        checkpoint_format::parse_capsule(&serde_json::to_vec(&migrated).map_err(|e| e.to_string())?)
    }
}

/// Bounded exact proof lookup, never a search or reconstruction from a cache.
pub(in crate::checkpoint_store) fn read_claim(
    root: &Path,
    digest: &str,
    remaining: &mut u64,
) -> Result<RegistrationClaim, String> {
    read_claim_in(root, digest, remaining, "registration-proofs")
}

/// History may use transported proof bytes; selection and publication must
/// continue to use read_claim. A damaged local path never falls back.
pub(in crate::checkpoint_store) fn read_history_claim(
    root: &Path,
    digest: &str,
    remaining: &mut u64,
) -> Result<RegistrationClaim, String> {
    store::require_digest(digest)?;
    let relative = PathBuf::from("registration-proofs/v1")
        .join(&digest[7..])
        .join("proof.json");
    let mut path = root.to_path_buf();
    store::strict_dir(root, Some(0o700))?;
    for component in relative.parent().ok_or(INVALID)?.components() {
        path.push(component);
        if !store::path_exists(&path)? {
            return read_claim_in(root, digest, remaining, "imported-registration-proofs");
        }
        store::strict_dir(&path, Some(0o700))?;
    }
    if store::path_exists(&root.join(relative))? {
        read_claim(root, digest, remaining)
    } else {
        read_claim_in(root, digest, remaining, "imported-registration-proofs")
    }
}

fn read_claim_in(
    root: &Path,
    digest: &str,
    remaining: &mut u64,
    directory: &str,
) -> Result<RegistrationClaim, String> {
    store::require_digest(digest)?;
    if *remaining == 0 {
        return Err("capsule_lineage_too_large".into());
    }
    let relative = PathBuf::from(directory)
        .join("v1")
        .join(&digest[7..])
        .join("proof.json");
    let path = super::preservation::exact_file(root, &relative)?;
    let limit = (*remaining).min(super::MAX_BYTES as u64);
    let raw = store::read_private_file(&path, limit).map_err(|e| {
        if limit < super::MAX_BYTES as u64 && e.starts_with("file_too_large:") {
            "capsule_lineage_too_large".into()
        } else {
            e
        }
    })?;
    *remaining -= raw.len() as u64;
    RegistrationClaim::parse(&raw, digest)
}

/// Returns true only for the registered primary resume rule. Other edges keep
/// the pre-existing validator; mixing registration domains never falls through.
pub(in crate::checkpoint_store) fn edge(
    current: &Value,
    parent: &Value,
    index: usize,
    proof: Option<&RegistrationClaim>,
    parent_proof: Option<&RegistrationClaim>,
    same_rotation: impl FnOnce() -> Result<bool, String>,
    same_content: impl FnOnce() -> Result<bool, String>,
) -> Result<bool, String> {
    match (current.get("task_address"), parent.get("task_address")) {
        (None, None) => Ok(false),
        // A newly created child's provenance retains the old strict fork
        // validator. It never becomes membership in the parent's task.
        (None, Some(_))
            if index == 0
                && matches!(current["lineage"]["kind"].as_str(), Some("fork" | "adopt")) =>
        {
            Ok(false)
        }
        (None, Some(_)) => Err("task_registration_address_lost".into()),
        (Some(address), prior) => {
            let claim = proof.ok_or("task_registration_proof_missing")?;
            claim.check_address(current)?;
            if index == 0 && current["lineage"]["kind"] == "fork" {
                // The checked creation root adds addressing, not permission
                // to relax the original fork provenance/resource validator.
                return Ok(false);
            }
            if index > 0 && current["lineage"]["kind"] == "join" {
                // Join child edges still require the original exact resource
                // scope, child id and digest checks, including cross-place refusal.
                return Ok(false);
            }
            if index != 0 || !matches!(current["lineage"]["kind"].as_str(), Some("resume" | "join"))
            {
                return Err("task_registration_edge_unsupported".into());
            }
            match prior {
                Some(previous) if previous == address => {
                    claim.check_address(parent)?;
                }
                Some(_) => {
                    let old = parent_proof.ok_or("task_registration_proof_missing")?;
                    old.check_address(parent)?;
                    super::rotation::conserved(claim, old)?;
                    if !RegistrationClaim::rotates_registered(&claim.value)
                        || current["lineage"]["kind"] != "resume"
                        || current["lineage"]["parent_capsule_sha256"] != claim.value["source_head"]
                        || parent["workspace_identity"] != claim.value["source_identity"]
                        || current["workspace_identity"] != claim.value["target_identity"]
                        || current["lineage"].get("relocation_plan")
                            != claim.value.get("relocation_plan")
                        || !same_rotation()?
                    {
                        return Err("task_registration_rotation_mismatch".into());
                    }
                }
                None => {
                    if RegistrationClaim::rotates_registered(&claim.value)
                        || current["lineage"]["kind"] != "resume"
                        || current["lineage"]["parent_capsule_sha256"] != claim.value["source_head"]
                        || parent["workspace_identity"] != claim.value["source_identity"]
                        || store::Selection::from_value(parent)?.id()
                            != claim.value["source_work_id"].as_str()
                        || !same_content()?
                    {
                        return Err("task_registration_migration_mismatch".into());
                    }
                }
            }
            if current["lineage"]["parent_head"] != parent["workspace_identity"]["head"] {
                return Err("parent_head_mismatch".into());
            }
            Ok(true)
        }
    }
}
