//! Physical registration references belong to the store's existing inventory.
//! Neither recovery objects nor pending fences are garbage-collection permits.
use super::*;
use crate::checkpoint_store::repo_task::RegistrationClaim;

fn names(scan: &mut Scan, path: &Path) -> Result<Vec<String>, String> {
    let names = scan.names(path)?;
    if stamp(path)?.is_some() {
        strict_dir(path, Some(0o700))?;
    }
    Ok(names)
}

fn version(root: &Path, scan: &mut Scan, directory: &str) -> Result<PathBuf, String> {
    let path = root.join(directory);
    if names(scan, &path)?.iter().any(|name| name != "v1") {
        return Err("unknown_registration_layout".into());
    }
    Ok(path.join("v1"))
}

fn pointer(root: &Path, raw: &[u8], paths: &BTreeMap<PathBuf, String>) -> Result<String, String> {
    let value = object(raw)?;
    if value.as_object().is_none_or(|o| o.len() != 3) || value["schema_version"] != POINTER_SCHEMA {
        return Err("pointer_invalid".into());
    }
    reference(root, &value, paths)
}

pub(super) fn selections(root: &Path, scan: &mut Scan) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    let directory = version(root, scan, "repo-selections")?;
    for repo in names(scan, &directory)? {
        if !hex(&repo) {
            return Err("unknown_registration_layout".into());
        }
        let repo_dir = directory.join(&repo);
        for work in names(scan, &repo_dir)? {
            Selection::parse(Some(&work))?;
            let dir = repo_dir.join(&work);
            let members: Vec<_> = names(scan, &dir)?
                .into_iter()
                .filter(|n| relocation::pending_name(n).is_none())
                .collect();
            if members.is_empty() {
                continue;
            }
            if members != ["active.json"] {
                return Err("unknown_registration_layout".into());
            }
            let path = dir.join("active.json");
            scan.raw(&path, true)?;
            let (record, raw) = load_pointer_head(root, &path, None)?;
            if scan.raw(&record.read_path, true)? != raw {
                return Err("inventory_changed".into());
            }
            if record.retired {
                let source = repo_task::rotation::fence(root, &path, &record.capsule, &raw)?;
                scan.raw(&root.join(source.claim.proof_path()), true)?;
                scan.raw(&root.join(source.claim.source_pointer_path()), true)?;
                out.push(entry(
                    root,
                    &record.read_path,
                    &record.digest,
                    record.capsule,
                    true,
                )?);
                continue;
            }
            let claim = repo_task::resolver::node_claim(root, &record.capsule)?;
            if root.join(claim.head_path()) != path {
                return Err("task_registration_address_mismatch".into());
            }
            scan.raw(&root.join(claim.proof_path()), true)?;
            validate_capsule_and_parents(root, &record.capsule, &raw, &record.digest)?;
            out.push(entry(
                root,
                &record.read_path,
                &record.digest,
                record.capsule,
                false,
            )?);
        }
    }
    Ok(out)
}

pub(super) fn observe(
    root: &Path,
    scan: &mut Scan,
    nodes: &BTreeMap<String, Value>,
    paths: &BTreeMap<PathBuf, String>,
    roots: &mut BTreeSet<String>,
    held: &mut BTreeSet<String>,
) -> Result<BTreeMap<String, RegistrationClaim>, String> {
    let relocations = version(root, scan, "relocations")?;
    for digest in names(scan, &relocations)? {
        if !hex(&digest) {
            return Err("unknown_relocation_layout".into());
        }
        let dir = relocations.join(&digest);
        let files = names(scan, &dir)?;
        if files.is_empty() {
            continue;
        }
        let raw = scan.raw(&dir.join("plan.json"), true)?;
        if checkpoint_format::digest(&raw) != format!("sha256:{digest}") {
            return Err("relocation_plan_mismatch".into());
        }
        let plan = checkpoint_format::parse_exact(&raw)?;
        let members = plan["members"]
            .as_array()
            .ok_or("relocation_plan_invalid")?;
        for file in files.iter().filter(|name| *name != "plan.json") {
            let raw = scan.raw(&dir.join(file), true)?;
            if let Some(source) = file
                .strip_prefix("published-")
                .and_then(|n| n.strip_suffix(".json"))
            {
                let member = members
                    .iter()
                    .find(|m| m["source_head"] == format!("sha256:{source}"))
                    .ok_or("relocation_receipt_invalid")?;
                let child = relocation::receipt::verified(
                    root,
                    &plan,
                    &format!("sha256:{digest}"),
                    member,
                )?
                .ok_or("relocation_receipt_invalid")?;
                if !nodes.contains_key(&child) {
                    return Err("missing_relocation_copy".into());
                }
                held.insert(child);
                continue;
            }
            let sha = pointer(root, &raw, paths)?;
            if *file != format!("source-{}.json", &sha[7..])
                || !members.iter().any(|m| {
                    m["source_head"] == sha
                        && m["source_pointer_sha256"] == checkpoint_format::digest(&raw)
                })
            {
                return Err("relocation_source_mismatch".into());
            }
            held.insert(sha);
        }
    }
    let mut backups = BTreeMap::new();
    let sources = version(root, scan, "registration-sources")?;
    for digest in names(scan, &sources)? {
        let dir = sources.join(&digest);
        if !hex(&digest) || names(scan, &dir)? != ["pointer.json"] {
            return Err("unknown_registration_layout".into());
        }
        let raw = scan.raw(&dir.join("pointer.json"), true)?;
        let sha = format!("sha256:{digest}");
        if checkpoint_format::digest(&raw) != sha {
            return Err("task_registration_source_changed".into());
        }
        let source = pointer(root, &raw, paths)?;
        // A crash before proof publication leaves a valid backup, not rubbish.
        held.insert(source.clone());
        backups.insert(sha, source);
    }
    let mut proofs = BTreeMap::new();
    let directory = version(root, scan, "registration-proofs")?;
    for digest in names(scan, &directory)? {
        let dir = directory.join(&digest);
        if !hex(&digest) || names(scan, &dir)? != ["proof.json"] {
            return Err("unknown_registration_layout".into());
        }
        let sha = format!("sha256:{digest}");
        let proof = RegistrationClaim::parse(&scan.raw(&dir.join("proof.json"), true)?, &sha)?;
        let facts = proof.facts();
        let source = facts["source_head"]
            .as_str()
            .ok_or("task_registration_invalid")?;
        if backups
            .get(
                facts["source_pointer_sha256"]
                    .as_str()
                    .ok_or("task_registration_invalid")?,
            )
            .map(String::as_str)
            != Some(source)
        {
            return Err("task_registration_source_changed".into());
        }
        let cap = &nodes.get(source).ok_or("unresolved_capsule_reference")?["capsule"];
        if cap["workspace_identity"] != facts["source_identity"]
            || Selection::from_value(cap)?.id() != facts["source_work_id"].as_str()
            || cap.get("task_address").is_some() != RegistrationClaim::rotates_registered(facts)
            || cap["schema_version"] != CAPSULE_SCHEMA
        {
            return Err("task_registration_source_mismatch".into());
        }
        proofs.insert(sha, proof);
    }
    let directory = version(root, scan, "repo-selections")?;
    for repo in names(scan, &directory)? {
        if !hex(&repo) {
            return Err("unknown_registration_layout".into());
        }
        let repo_dir = directory.join(&repo);
        for work in names(scan, &repo_dir)? {
            Selection::parse(Some(&work))?;
            let dir = repo_dir.join(&work);
            let mut members = Vec::new();
            for file in names(scan, &dir)? {
                if relocation::pending_name(&file).is_some() {
                    held.insert(pointer(root, &scan.raw(&dir.join(file), true)?, paths)?);
                } else {
                    members.push(file)
                }
            }
            // Empty parents may remain after an interrupted atomic publication.
            if members.is_empty() {
                continue;
            }
            if members != ["active.json"] {
                return Err("unknown_registration_layout".into());
            }
            let path = dir.join("active.json");
            let digest = pointer(root, &scan.raw(&path, true)?, paths)?;
            let cap = &nodes.get(&digest).ok_or("unresolved_capsule_reference")?["capsule"];
            if checkpoint_format::is_retired_shape(cap) {
                let proof_sha = cap["registration"]["proof_sha256"]
                    .as_str()
                    .ok_or("task_registration_invalid")?;
                let proof = proofs
                    .get(proof_sha)
                    .ok_or("task_registration_proof_missing")?;
                if root.join(repo_task::rotation::source_path(proof)?) != path {
                    return Err("task_registration_address_mismatch".into());
                }
                let raw_path = paths
                    .iter()
                    .find(|(_, d)| **d == digest)
                    .map(|(p, _)| p)
                    .ok_or("unresolved_capsule_reference")?;
                let raw = scan.raw(raw_path, true)?;
                proof.check_fence(
                    &raw,
                    proof.facts()["source_scope"]
                        .as_str()
                        .ok_or("task_registration_invalid")?,
                )?;
                roots.insert(digest);
                continue;
            }
            let proof = proofs
                .get(
                    cap["task_address"]["proof_sha256"]
                        .as_str()
                        .ok_or("task_address_invalid")?,
                )
                .ok_or("task_registration_proof_missing")?;
            proof.check_node(cap)?;
            if root.join(proof.head_path()) != path {
                return Err("task_registration_address_mismatch".into());
            }
            roots.insert(digest);
        }
    }
    // Rotation witnesses remain physical sources after registration. The old
    // active-pointer API deliberately does not enumerate them as active tasks.
    let scopes = root.join("selections").join(SCOPE_VERSION);
    for scope in scan.names(&scopes)? {
        if !hex(&scope) {
            return Err("unknown_selection_layout".into());
        }
        let dir = scopes.join(&scope);
        for file in scan.names(&dir)? {
            if file == "active.json" {
                continue;
            }
            if relocation::pending_name(&file).is_some() {
                held.insert(pointer(root, &scan.raw(&dir.join(file), true)?, paths)?);
                continue;
            }
            let suffix = file
                .strip_prefix("rotated-")
                .and_then(|s| s.strip_suffix(".json"))
                .ok_or("unknown_selection_layout")?;
            if suffix.len() != 12
                || !suffix
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err("unknown_selection_layout".into());
            }
            let digest = pointer(root, &scan.raw(&dir.join(&file), true)?, paths)?;
            if !digest[7..].starts_with(suffix) {
                return Err("rotated_pointer_digest_mismatch".into());
            }
            held.insert(digest);
        }
    }
    // Imported proofs enter only the historical node-validation map, after
    // every repository selection has required a local registration proof.
    let directory = version(root, scan, "imported-registration-proofs")?;
    for digest in names(scan, &directory)? {
        let dir = directory.join(&digest);
        if !hex(&digest) || names(scan, &dir)? != ["proof.json"] {
            return Err("unknown_registration_layout".into());
        }
        let sha = format!("sha256:{digest}");
        let raw = scan.raw(&dir.join("proof.json"), true)?;
        let claim = RegistrationClaim::parse(&raw, &sha)?;
        if let Some(local) = proofs.get(&sha) {
            if local.proof_bytes() != raw {
                return Err("task_registration_digest_mismatch".into());
            }
        } else {
            proofs.insert(sha, claim);
        }
    }
    Ok(proofs)
}
