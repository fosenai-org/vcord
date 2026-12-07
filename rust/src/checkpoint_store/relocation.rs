pub(super) mod receipt;
use super::*;
use repo_task::source::publication::{private_path, sync_pointer};

pub(super) const LOCATION: [&str; 4] = [
    "workspace",
    "worktree_git_dir",
    "repository_common_dir",
    "repository_fingerprint",
];

pub(super) fn moved_identity(old: &Value, new: &Value) -> bool {
    old["workspace"] != new["workspace"]
        && ["head", "dirty_fingerprint", "branch_ref"]
            .iter()
            .all(|k| old[*k] == new[*k])
}

fn plan_file(root: &Path, digest: &str, create: bool) -> Result<PathBuf, String> {
    require_digest(digest)?;
    private_path(
        root,
        &PathBuf::from("relocations/v1")
            .join(&digest[7..])
            .join("plan.json"),
        create,
    )
}

fn plan_bytes(plan: &Value) -> Result<Vec<u8>, String> {
    checkpoint_format::python_json(plan, false, false)
}

fn read_plan(root: &Path, digest: &str, budget: u64) -> Result<(Value, u64), String> {
    let raw = read_private_file(
        &plan_file(root, digest, false)?,
        budget.min(MAX_CAPSULE_BYTES),
    )?;
    if checkpoint_format::digest(&raw) != digest {
        return Err("relocation_plan_mismatch".into());
    }
    let plan = checkpoint_format::parse_exact(&raw)?;
    if plan["rule"] != "workspace-relocation/v1"
        || plan["members"].as_array().is_none_or(Vec::is_empty)
    {
        return Err("relocation_plan_invalid".into());
    }
    Ok((plan, raw.len() as u64))
}

pub(super) fn check_member_proof(
    root: &Path,
    cap: &Value,
    digest: &str,
    budget: &mut u64,
) -> Result<(), String> {
    let (plan, bytes) = read_plan(root, digest, *budget)?;
    *budget -= bytes;
    let member = plan["members"].as_array().unwrap().iter().any(|m| {
        m["source_head"] == cap["lineage"]["parent_capsule_sha256"]
            && m["work_id"] == cap["work_id"]
            && m["registered"] == cap.get("task_address").is_some()
    });
    if !member
        || !LOCATION
            .iter()
            .all(|k| plan["destination"][*k] == cap["workspace_identity"][*k])
    {
        return Err("relocation_member_mismatch".into());
    }
    Ok(())
}

pub(super) fn shadows_legacy(
    root: &Path,
    marker: &PointerRecord,
    legacy: &PointerRecord,
) -> Result<bool, String> {
    let Some(id) = marker.capsule["relocation_plan"].as_str() else {
        return Ok(false);
    };
    if !marker.retired || marker.capsule["retained_checkpoint"]["capsule_sha256"] != legacy.digest {
        return Ok(false);
    }
    let (plan, _) = read_plan(root, id, MAX_CAPSULE_BYTES)?;
    Ok(plan["members"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["source_head"] == legacy.digest && m["work_id"].is_null())
        && LOCATION
            .iter()
            .all(|k| plan["source"][*k] == legacy.capsule["workspace_identity"][*k]))
}

pub(super) fn slot(
    root: &Path,
    identity: &Value,
    work: Selection,
    registered: bool,
    create: bool,
) -> Result<PathBuf, String> {
    if registered {
        let path = PathBuf::from("repo-selections/v1")
            .join(repo_task::lookup_repo_key(identity)?)
            .join(work.id().ok_or("work_id_required")?)
            .join("active.json");
        return private_path(root, &path, create);
    }
    let world = if identity.get("head").is_some() {
        checkpoint_format::scope_digest(identity)?
    } else {
        checkpoint_format::stable_scope_digest(identity)?
    };
    scope_pointer_path(root, &work.scope(&world)?, create)
}

fn pointer_digest(path: &Path) -> Result<Option<String>, String> {
    if !path_exists(path)? {
        return Ok(None);
    }
    Ok(Some(checkpoint_format::digest(&read_private_file(
        path,
        MAX_POINTER_BYTES,
    )?)))
}

pub fn preview_relocation(prefix: &Path, workspace: &Path, source: &Path) -> Result<Value, String> {
    let _local = crate::git_basis::LocalHistoryRead::enter();
    if !source.is_absolute() || crate::dataset_basis::detect(workspace) {
        return Err("relocation_workspace_invalid".into());
    }
    let root = trusted_prefix(prefix)?.join("workspace-checkpoints");
    let target = crate::git_basis::fingerprint_candidates(workspace)?.0;
    let unavailable =
        |reason: &str| json!({"command":"migrate_identity","result":"failed","reason":reason});
    if !path_exists(&root)? {
        return Ok(unavailable("relocation_source_not_found"));
    }
    let _lock = acquire_selection_lock(&root)?;
    let scan = management::relocation_sources(&root, &target, Some(source))?;
    if let Some(refusal) = scan.refusal(Some(source)) {
        return Ok(refusal);
    }
    let groups = scan.groups;
    let mut reply = preview_groups(&root, &target, source, &groups)?;
    let incomplete = management::incomplete_relocations(&root, &target)?;
    if !incomplete.is_empty() {
        reply["incomplete_relocations"] = json!(incomplete);
    }
    Ok(reply)
}

pub(super) fn preview_groups(
    root: &Path,
    target: &Value,
    source: &Path,
    groups: &[Value],
) -> Result<Value, String> {
    let unavailable =
        |reason: &str| json!({"command":"migrate_identity","result":"failed","reason":reason});
    let mut matches = groups
        .iter()
        .filter(|group| group["workspace"].as_str().map(Path::new) == Some(source));
    let Some(group) = matches.next() else {
        return Ok(unavailable("relocation_source_not_found"));
    };
    if matches.next().is_some() {
        return Ok(unavailable("workspace_identity_ambiguous"));
    }
    let head = crate::git_basis::relocation_head(Path::new(
        target["workspace"].as_str().ok_or("workspace_required")?,
    ))?;
    let mut members = Vec::new();
    let mut occupied = false;
    for item in group["members"]
        .as_array()
        .ok_or("relocation_source_invalid")?
    {
        let sha = item["capsule_sha256"]
            .as_str()
            .ok_or("relocation_source_invalid")?;
        let capsule = read_verified_digest(root.parent().ok_or("prefix_invalid")?, sha)?;
        let identity = capsule_identity(&capsule)?;
        let work = Selection::from_value(&capsule)?;
        let registered = capsule.get("task_address").is_some();
        let src = slot(root, identity, work, registered, false)?;
        let dst = slot(root, target, work, registered, false)?;
        let shadow = if work.id().is_some() {
            pointer_digest(&slot(root, target, work, !registered, false)?)?
        } else {
            None
        };
        occupied |= shadow.is_some();
        let record =
            load_optional_pointer(&root, &src)?.ok_or("relocation_source_pointer_missing")?;
        if record.retired || record.digest != sha {
            return Err("checkpoint_conflict".into());
        }
        let mut dst_pointer = pointer_digest(&dst)?;
        if dst_pointer.is_none() && work == Selection::Default {
            let global = root.join("active.json");
            if let Some(r) = load_optional_pointer(root, &global)? {
                let scope = checkpoint_format::stable_scope_digest(target)?;
                if legacy_owned(&r, &scope, target)? {
                    dst_pointer = Some(checkpoint_format::digest(&r.raw));
                }
            }
        }
        occupied |= dst != src && dst_pointer.is_some();
        members.push(json!({"work_id":work.id(),"registered":item["registered"],
            "source_head":sha,"source_pointer_sha256":checkpoint_format::digest(&record.raw),
            "destination_pointer_sha256":dst_pointer,"alternate_pointer_sha256":shadow,"shared_slot":src==dst}));
    }
    members.sort_by(|a, b| a["work_id"].as_str().cmp(&b["work_id"].as_str()));
    let plan = json!({"rule":"workspace-relocation/v1","source":{
        "workspace":group["workspace"],"repository_common_dir":group["repository_common_dir"],
        "worktree_git_dir":group["worktree_git_dir"],"repository_fingerprint":group["repository_fingerprint"]},
        "source_live":group["source_live"],"destination":target,"destination_head":head,"members":members});
    let raw = plan_bytes(&plan)?;
    if raw.len() as u64 > MAX_CAPSULE_BYTES {
        return Err("relocation_plan_too_large".into());
    }
    let digest = checkpoint_format::digest(&raw);
    let mut reply = json!({"command":"migrate_identity","result":"preview","plan":plan,
        "plan_sha256":digest,"items":group["members"]});
    if occupied {
        reply["result"] = json!("failed");
        reply["reason"] = json!("relocation_destination_occupied");
    }
    Ok(reply)
}

fn save_bytes(root: &Path, path: &Path, bytes: &[u8]) -> Result<(), String> {
    if path_exists(path)? {
        if read_private_file(path, MAX_CAPSULE_BYTES)? != bytes {
            return Err("relocation_file_conflict".into());
        }
    } else {
        atomic_replace(path, bytes, &mut false)?;
    }
    repo_task::source::publication::sync_file(root, path, bytes, MAX_CAPSULE_BYTES)
}

pub(super) fn pending_name(name: &str) -> Option<(&str, &str)> {
    let (plan, head) = name
        .strip_prefix("relocation-")?
        .strip_suffix(".pending")?
        .split_once('-')?;
    let valid = |s: &str| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    (valid(plan) && valid(head)).then_some((plan, head))
}

pub(super) fn pending_path(destination: &Path, plan: &str, head: &str) -> Result<PathBuf, String> {
    require_digest(plan)?;
    require_digest(head)?;
    Ok(destination.with_file_name(format!("relocation-{}-{}.pending", &plan[7..], &head[7..])))
}

#[derive(Clone, Copy, PartialEq)]
enum Cut {
    None,
    AfterStage,
    AfterSeal,
    AfterPublish,
}
fn cut(requested: Cut, at: Cut) -> Result<(), String> {
    if requested == at {
        Err("relocation_interrupted".into())
    } else {
        Ok(())
    }
}

struct MemberPointers<'a> {
    root: &'a Path,
    src: PathBuf,
    dst: PathBuf,
    pending: PathBuf,
    original: Vec<u8>,
    fence: Vec<u8>,
    next: Vec<u8>,
}

impl MemberPointers<'_> {
    fn run(
        &self,
        published: bool,
        other_address_occupied: bool,
        interrupt: Cut,
    ) -> Result<&'static str, String> {
        let read = |p: &Path| -> Result<Option<Vec<u8>>, String> {
            if path_exists(p)? {
                Ok(Some(read_private_file(p, MAX_POINTER_BYTES)?))
            } else {
                Ok(None)
            }
        };
        let src = read(&self.src)?;
        let dst = read(&self.dst)?;
        let sealed = src.as_ref() == Some(&self.fence);
        if published {
            if !sealed {
                return Ok("source_changed");
            }
            sync_pointer(self.root, &self.src, &self.fence)?;
            sync_pointer(
                self.root,
                &self.dst,
                dst.as_deref().ok_or("relocation_destination_changed")?,
            )?;
            return Ok("already_published");
        }
        if !sealed && src.as_ref() != Some(&self.original) {
            return Ok("source_changed");
        }
        let staged = read(&self.pending)?;
        if staged.as_ref().is_some_and(|p| p != &self.next) {
            return Ok("prepared_pointer_mismatch");
        }
        if dst.is_some() || other_address_occupied {
            if !sealed {
                return Ok("destination_occupied");
            }
            if staged.is_none() {
                return Ok("publication_unverifiable");
            }
            restore_pointer(&self.src, Some(&self.original), &self.fence)?;
            sync_pointer(self.root, &self.src, &self.original)?;
            remove_file_checked(&self.pending)?;
            return Ok("source_restored");
        }
        if sealed && staged.is_none() {
            return Ok("publication_unverifiable");
        }
        if !sealed {
            save_bytes(self.root, &self.pending, &self.next)?;
            cut(interrupt, Cut::AfterStage)?;
            atomic_replace(&self.src, &self.fence, &mut false)?;
        }
        sync_pointer(self.root, &self.src, &self.fence)?;
        cut(interrupt, Cut::AfterSeal)?;
        fs::rename(&self.pending, &self.dst)
            .map_err(|e| format!("relocation_publish_failed:{e}"))?;
        sync_pointer(self.root, &self.dst, &self.next)?;
        cut(interrupt, Cut::AfterPublish)?;
        Ok("published")
    }
}

fn plain_member_objects(
    cap: &Value,
    sha: &str,
    original: &[u8],
    target: &Value,
    id: &str,
) -> Result<(Value, Vec<u8>), String> {
    let identity = capsule_identity(cap)?;
    let mut child = cap.clone();
    child["workspace_identity"] = target.clone();
    child["lineage"] = json!({"kind":"resume","parent_head":identity["head"],"parent_capsule_sha256":sha,"relocation_plan":id});
    // A different selection scope also fences older writers that may replace an ordinary retired default.
    let sentinel = checkpoint_format::digest(format!("relocation-fence/v1/{id}/{sha}").as_bytes());
    let fence = json!({"schema_version":RETIRED_FRESH_SELECTION,"workspace_identity":identity,
            "work_id":format!("work-{}",&sentinel[7..39]),"source_scope":capsule_scope(cap)?,
            "retained_checkpoint":checkpoint_format::parse_exact(original)?,"relocation_plan":id,
            "destination":target["workspace"]});
    if capsule_scope(&fence)? == capsule_scope(cap)? {
        return Err("relocation_fence_collision".into());
    }
    Ok((
        child,
        serde_json::to_vec(&fence).map_err(|e| e.to_string())?,
    ))
}

pub(crate) fn default_relocation_fence(
    prefix: &Path,
    identity: &Value,
) -> Result<Option<String>, String> {
    let root = trusted_prefix(prefix)?.join("workspace-checkpoints");
    if !path_exists(&root)? {
        return Ok(None);
    }
    let src = slot(&root, identity, Selection::Default, false, false)?;
    Ok(load_optional_pointer(&root, &src)?
        .filter(|r| r.retired && r.capsule.get("relocation_plan").is_some())
        .map(|r| r.digest))
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum RecoveryAdvice {
    RetryPlan,
    PreparedPointerMismatch,
    ManualReview,
}

impl RecoveryAdvice {
    pub(super) fn guidance(self, plan: &Value, id: &str) -> Value {
        let destination = &plan["destination"]["workspace"];
        let (action, next) = match self {
            Self::RetryPlan => ("retry_plan", format!("Return to the destination workspace {destination} and rerun the same relocation plan {id} with its original source selection.")),
            Self::PreparedPointerMismatch => ("prepared_pointer_mismatch", format!("The prepared pointer for plan {id} does not match at {destination}. Inspect the pointer before continuing.")),
            Self::ManualReview => ("manual_review", format!("Manual review required at {destination}. Publication cannot be verified. Inspect the source fence and the destination task.")),
        };
        json!({"recovery_action":action, "next":next, "destination":destination, "plan_sha256":id})
    }
}

pub(super) fn verify_published_default(
    root: &Path,
    identity: &Value,
    record: &PointerRecord,
    src: &Path,
) -> Result<(), String> {
    let invalid = "relocation_publication_unverifiable";
    let id = record.capsule["relocation_plan"].as_str().ok_or(invalid)?;
    let (plan, _) = read_plan(root, id, MAX_CAPSULE_BYTES)?;
    if !record.retired || !LOCATION.iter().all(|k| identity[*k] == plan["source"][*k]) {
        return Err(invalid.into());
    }
    let member = plan["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["work_id"].is_null() && m["registered"] == false && m["shared_slot"] == false)
        .ok_or(invalid)?;
    let sha = member["source_head"].as_str().ok_or(invalid)?;
    let prefix = root.parent().ok_or("prefix_invalid")?;
    let original_cap = read_verified_digest(prefix, sha)?;
    let backup = plan_file(root, id, false)?.with_file_name(format!("source-{}.json", &sha[7..]));
    let original = read_private_file(&backup, MAX_POINTER_BYTES)?;
    if checkpoint_format::digest(&original) != member["source_pointer_sha256"] {
        return Err(invalid.into());
    }
    let mut target = capsule_identity(&original_cap)?.clone();
    for key in LOCATION {
        target[key] = plan["destination"][key].clone();
    }
    let (child, fence) = plain_member_objects(&original_cap, sha, &original, &target, id)?;
    let dst = slot(root, &target, Selection::Default, false, false)?;
    if checkpoint_format::digest(&fence) != record.digest {
        return Err(invalid.into());
    }
    let child_sha =
        checkpoint_format::digest(&serde_json::to_vec(&child).map_err(|e| e.to_string())?);
    let refusal = |advice: RecoveryAdvice| format!("{invalid}:{}", advice.guidance(&plan, id));
    let staged = pending_path(&dst, id, sha)?;
    let unconfirmed = || refusal(RecoveryAdvice::ManualReview);
    let recorded = receipt::verified(root, &plan, id, member)
        .map_err(|_| unconfirmed())?
        .is_some();
    if !recorded {
        if path_exists(&staged)? {
            let advice = if read_private_file(&staged, MAX_POINTER_BYTES)?
                == pointer_bytes(root, &child_sha)?
            {
                RecoveryAdvice::RetryPlan
            } else {
                RecoveryAdvice::ManualReview
            };
            return Err(refusal(advice));
        }
        let head = load_optional_pointer(root, &dst)?.ok_or_else(unconfirmed)?;
        if head.retired || record_scope(&head)?.as_deref() != Some(&capsule_scope(&child)?) {
            return Err(unconfirmed());
        }
        let found = query_read::read_task_members(
            prefix,
            &head.digest,
            HashSet::from([child_sha.clone()]),
        )?;
        if !found.contains_key(&child_sha) {
            return Err(unconfirmed());
        }
    }
    save_bytes(
        root,
        &src.with_file_name(format!("rotated-{}.json", &record.digest[7..19])),
        &record.raw,
    )
}

struct MemberObjects {
    child: Value,
    fence: Vec<u8>,
    registration: Option<repo_task::RegistrationClaim>,
}

fn member_objects(
    root: &Path,
    cap: &Value,
    sha: &str,
    original: &[u8],
    target: &Value,
    id: &str,
) -> Result<MemberObjects, String> {
    if cap.get("task_address").is_some() {
        let (child, claim) =
            repo_task::rotation::relocation_claim(root, cap, sha, original, target, id)?;
        return Ok(MemberObjects {
            child,
            fence: claim.fence_bytes()?,
            registration: Some(claim),
        });
    }
    let (child, fence) = plain_member_objects(cap, sha, original, target, id)?;
    Ok(MemberObjects {
        child,
        fence,
        registration: None,
    })
}

#[derive(Debug, PartialEq)]
enum DestinationPublication {
    Published,
    Unpublished,
    ConflictingLineage,
}

fn destination_publication(
    prefix: &Path,
    head: Option<PointerRecord>,
    source: &str,
    child: &str,
    max_nodes: usize,
    max_bytes: u64,
) -> Result<DestinationPublication, String> {
    let Some(head) = head.filter(|r| !r.retired) else {
        return Ok(DestinationPublication::Unpublished);
    };
    let chain = query_read::read_task_chain_within(prefix, &head.digest, max_nodes, max_bytes)?;
    let published = chain.nodes.iter().any(|(d, _)| d == child);
    Ok(if published {
        DestinationPublication::Published
    } else if chain.nodes.iter().any(|(d, _)| d == source) {
        DestinationPublication::ConflictingLineage
    } else {
        DestinationPublication::Unpublished
    })
}

fn move_member(
    root: &Path,
    plan: &Value,
    id: &str,
    m: &Value,
    file: &Path,
    interrupt: Cut,
) -> Result<&'static str, String> {
    let prefix = root.parent().ok_or("prefix_invalid")?;
    let sha = m["source_head"].as_str().ok_or("relocation_plan_invalid")?;
    let cap = read_verified_digest(prefix, sha)?;
    let work = Selection::from_value(&cap)?;
    let identity = capsule_identity(&cap)?;
    let registered = cap.get("task_address").is_some();
    if !LOCATION.iter().all(|k| plan["source"][*k] == identity[*k])
        || work.id() != m["work_id"].as_str()
        || m["registered"] != registered
    {
        return Err("relocation_source_mismatch".into());
    }
    let mut target = identity.clone();
    for key in LOCATION {
        target[key] = plan["destination"][key].clone();
    }
    let src = slot(root, identity, work, registered, false)?;
    let dst = slot(root, &target, work, registered, false)?;
    let old = load_optional_pointer(root, &src)?;
    if src == dst {
        return Ok(if old.is_some_and(|r| !r.retired && r.digest == sha) {
            "shared_slot"
        } else {
            "source_changed"
        });
    }
    let mut other_address_occupied =
        work.id().is_some() && path_exists(&slot(root, &target, work, !registered, false)?)?;
    let backup = file.with_file_name(format!("source-{}.json", &sha[7..]));
    let original = if path_exists(&backup)? {
        read_private_file(&backup, MAX_POINTER_BYTES)?
    } else {
        let Some(record) = old.as_ref().filter(|r| !r.retired && r.digest == sha) else {
            return Ok("source_changed");
        };
        record.raw.clone()
    };
    if m["source_pointer_sha256"] != checkpoint_format::digest(&original) {
        return Ok("source_changed");
    }
    if old.is_none() {
        return Ok("source_changed");
    }
    let MemberObjects {
        child,
        fence: fence_bytes,
        registration,
    } = member_objects(root, &cap, sha, &original, &target, id)?;
    if let Some(claim) = registration {
        repo_task::rotation::preserve_relocation(root, &claim, &original)?;
    }
    let raw = serde_json::to_vec(&child).map_err(|e| e.to_string())?;
    checkpoint_format::parse_capsule(&raw)?;
    let child_sha = repo_task::preservation::persist_object(root, &raw)?;
    validate_capsule_and_parents(root, &child, &raw, &child_sha)?;
    let fence_sha = repo_task::preservation::persist_object(root, &fence_bytes)?;
    if !path_exists(&dst)? && work == Selection::Default {
        if let Some(legacy) = load_optional_pointer(root, &root.join("active.json"))? {
            if legacy_owned(&legacy, &checkpoint_format::scope_digest(&target)?, &target)? {
                other_address_occupied = true;
            }
        }
    }
    let published = match destination_publication(
        prefix,
        load_optional_pointer(root, &dst)?,
        sha,
        &child_sha,
        TASK_REPORT_NODES,
        TASK_HISTORY_BYTES,
    )? {
        DestinationPublication::Published => true,
        DestinationPublication::Unpublished => false,
        DestinationPublication::ConflictingLineage => return Ok("destination_lineage_conflict"),
    };
    let pointers = MemberPointers {
        root,
        src: src.clone(),
        pending: pending_path(&dst, id, sha)?,
        dst: dst.clone(),
        original: original.clone(),
        fence: pointer_bytes(root, &fence_sha)?,
        next: pointer_bytes(root, &child_sha)?,
    };
    if published && path_exists(&pointers.pending)? {
        return Err("relocation_receipt_pending_conflict".into());
    }
    let witness = receipt::Receipt::new(file, id, m, &pointers, &child_sha)?;
    if old
        .as_ref()
        .is_some_and(|old| !old.retired && old.digest != sha)
    {
        let archive = src.with_file_name(format!("rotated-{}.json", &fence_sha[7..19]));
        if published
            && path_exists(&archive)?
            && read_private_file(&archive, MAX_POINTER_BYTES)? == pointer_bytes(root, &fence_sha)?
        {
            sync_pointer(root, &dst, &read_private_file(&dst, MAX_POINTER_BYTES)?)?;
            witness.publish(root)?;
            return Ok("already_published");
        }
        let staged = pending_path(&dst, id, sha)?;
        if path_exists(&staged)?
            && read_private_file(&staged, MAX_POINTER_BYTES)? == pointer_bytes(root, &child_sha)?
        {
            remove_file_checked(&staged)?;
            check_dir(staged.parent().ok_or("pointer_invalid")?)?;
        }
        return Ok("source_changed");
    }
    save_bytes(root, &backup, &original)?;
    slot(root, &target, work, registered, true)?;
    let result = pointers.run(published, other_address_occupied, interrupt)?;
    if matches!(result, "published" | "already_published") {
        witness.publish(root)?;
    }
    Ok(result)
}

pub fn apply_relocation(
    prefix: &Path,
    workspace: &Path,
    source: Option<&Path>,
    id: &str,
) -> Result<Value, String> {
    apply(prefix, workspace, source, id, Cut::None)
}

fn apply(
    prefix: &Path,
    workspace: &Path,
    source: Option<&Path>,
    id: &str,
    interrupt: Cut,
) -> Result<Value, String> {
    require_digest(id)?;
    let _local = crate::git_basis::LocalHistoryRead::enter();
    if crate::dataset_basis::detect(workspace) {
        return Err("relocation_workspace_invalid".into());
    }
    let root = trusted_prefix(prefix)?.join("workspace-checkpoints");
    if !path_exists(&root)? {
        return Err("relocation_plan_mismatch".into());
    }
    let _lock = acquire_selection_lock(&root)?;
    let target = crate::git_basis::fingerprint_candidates(workspace)?.0;
    let mut file = plan_file(&root, id, false)?;
    let plan = if path_exists(&file)? {
        read_plan(&root, id, MAX_CAPSULE_BYTES)?.0
    } else {
        let scan = management::relocation_sources(&root, &target, source)?;
        if let Some(refusal) = scan.refusal(source) {
            return Ok(refusal);
        }
        let groups = scan.groups;
        let selected = match source {
            Some(p) => p,
            None if groups.len() == 1 && groups[0]["source_live"] == false => Path::new(
                groups[0]["workspace"]
                    .as_str()
                    .ok_or("workspace_required")?,
            ),
            _ => return Err("relocation_source_required".into()),
        };
        let reply = preview_groups(&root, &target, selected, &groups)?;
        if reply["result"] != "preview" || reply["plan_sha256"] != id {
            return Err("relocation_plan_mismatch".into());
        }
        reply["plan"].clone()
    };
    let old_site = Path::new(
        plan["source"]["workspace"]
            .as_str()
            .ok_or("relocation_plan_invalid")?,
    );
    if plan["destination"] != target
        || source.is_some_and(|p| p != old_site)
        || source.is_none() && plan["source_live"] == true
    {
        return Err("relocation_plan_mismatch".into());
    }
    let top = Path::new(target["workspace"].as_str().ok_or("workspace_required")?);
    let members = plan["members"]
        .as_array()
        .ok_or("relocation_plan_invalid")?;
    let stored = path_exists(&file)?;
    let receipts: Vec<_> = members
        .iter()
        .map(|member| {
            if !stored {
                return Ok(None);
            }
            match receipt::verified(&root, &plan, id, member)? {
                Some(_) => Ok(Some("already_published")),
                None if member["shared_slot"] == true => {
                    let work = Selection::parse(member["work_id"].as_str())?;
                    let registered = member["registered"]
                        .as_bool()
                        .ok_or("relocation_plan_invalid")?;
                    let src = slot(&root, &plan["source"], work, registered, false)?;
                    let dst = slot(&root, &plan["destination"], work, registered, false)?;
                    if src != dst {
                        return Err("relocation_plan_invalid".to_owned());
                    }
                    let matching = load_optional_pointer(&root, &src)?
                        .is_some_and(|r| !r.retired && member["source_head"] == r.digest);
                    Ok(Some(if matching {
                        "shared_slot"
                    } else {
                        "source_changed"
                    }))
                }
                None => Ok(None),
            }
        })
        .collect();
    let writes_needed = receipts.iter().any(|r| matches!(r, Ok(None)));
    let write_check = if writes_needed {
        check_write_basis(prefix, &plan, top, old_site, members)
    } else {
        Ok(())
    };
    if let Err(e) = &write_check {
        if receipts.iter().all(|r| matches!(r, Ok(None))) {
            return Err(e.clone());
        }
    }
    if writes_needed && write_check.is_ok() {
        file = plan_file(&root, id, true)?;
        save_bytes(&root, &file, &plan_bytes(&plan)?)?;
    }
    let mut outcomes = Vec::new();
    let mut done = 0;
    let mut stop_writes = false;
    for (member, recorded) in members.iter().zip(receipts) {
        let attempt = match recorded {
            Ok(Some(outcome)) => Ok(outcome),
            Err(e) => Err(e),
            Ok(None) if stop_writes => Ok("not_attempted_after_error"),
            Ok(None) => write_check
                .clone()
                .and_then(|()| move_member(&root, &plan, id, member, &file, interrupt)),
        };
        let outcome = match attempt {
            Ok(outcome) => outcome,
            Err(reason) if interrupt == Cut::None => {
                stop_writes = write_check.is_ok();
                outcomes.push(
                    json!({"work_id":member["work_id"],"outcome":"unconfirmed","reason":reason}),
                );
                continue;
            }
            Err(reason) => return Err(reason),
        };
        if matches!(outcome, "published" | "already_published" | "shared_slot") {
            done += 1
        }
        outcomes.push(json!({"work_id":member["work_id"],"outcome":outcome}));
    }
    Ok(
        json!({"command":"migrate_identity","plan_sha256":id,"result":if done==members.len(){"pass"}else if done==0{"failed"}else{"partial"},
        "completed":done,"total":members.len(),"source":old_site,"destination":top,"members":outcomes}),
    )
}

fn check_write_basis(
    prefix: &Path,
    plan: &Value,
    top: &Path,
    old_site: &Path,
    members: &[Value],
) -> Result<(), String> {
    let head = crate::git_basis::relocation_head(top)?;
    if plan["destination_head"] != head {
        return Err("relocation_plan_mismatch".into());
    }
    let mut heads = std::collections::BTreeSet::new();
    for m in members {
        let c = read_verified_digest(
            prefix,
            m["source_head"].as_str().ok_or("relocation_plan_invalid")?,
        )?;
        heads.insert(
            c["workspace_identity"]["head"]
                .as_str()
                .ok_or("capsule_identity_invalid")?
                .to_string(),
        );
    }
    if crate::git_basis::heads_of_this_repository(top, &heads)? != heads
        || crate::git_basis::relocation_source_is_live(old_site, top, &heads)?
            != plan["source_live"]
                .as_bool()
                .ok_or("relocation_plan_invalid")?
    {
        return Err("relocation_plan_mismatch".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests;
