use super::*;

pub(super) struct Receipt {
    path: PathBuf,
    bytes: Vec<u8>,
}

pub(in crate::checkpoint_store) fn path(file: &Path, member: &Value) -> Result<PathBuf, String> {
    let head = member["source_head"]
        .as_str()
        .ok_or("relocation_plan_invalid")?;
    require_digest(head)?;
    Ok(file.with_file_name(format!("published-{}.json", &head[7..])))
}

impl Receipt {
    pub(super) fn new(
        file: &Path,
        id: &str,
        member: &Value,
        pointers: &MemberPointers,
        child: &str,
    ) -> Result<Self, String> {
        let root = pointers.root;
        let data = json!({"schema":"relocation-publication/v1","plan_sha256":id,
            "source_head":member["source_head"],"work_id":member["work_id"],
            "source_pointer_sha256":member["source_pointer_sha256"],
            "source_slot":pointers.src.strip_prefix(root).map_err(|_| "relocation_slot_invalid")?,
            "destination_slot":pointers.dst.strip_prefix(root).map_err(|_| "relocation_slot_invalid")?,
            "destination_capsule_sha256":child});
        Ok(Self {
            path: path(file, member)?,
            bytes: plan_bytes(&data)?,
        })
    }

    pub(super) fn publish(&self, root: &Path) -> Result<(), String> {
        write_exclusive(&self.path, &self.bytes)?;
        repo_task::source::publication::sync_file(root, &self.path, &self.bytes, MAX_CAPSULE_BYTES)
    }
}

pub(in crate::checkpoint_store) fn verified(
    root: &Path,
    plan: &Value,
    id: &str,
    member: &Value,
) -> Result<Option<String>, String> {
    let file = plan_file(root, id, false)?;
    let receipt_path = path(&file, member)?;
    if !path_exists(&receipt_path)? {
        return Ok(None);
    }
    let head = member["source_head"]
        .as_str()
        .ok_or("relocation_plan_invalid")?;
    let prefix = root.parent().ok_or("prefix_invalid")?;
    let cap = read_verified_digest(prefix, head)?;
    let work = Selection::from_value(&cap)?;
    let registered = cap.get("task_address").is_some();
    let identity = capsule_identity(&cap)?;
    if work.id() != member["work_id"].as_str()
        || registered != member["registered"]
        || member["shared_slot"] != false
        || !LOCATION.iter().all(|k| identity[*k] == plan["source"][*k])
    {
        return Err("relocation_receipt_invalid".into());
    }
    let mut target = identity.clone();
    for k in LOCATION {
        target[k] = plan["destination"][k].clone();
    }
    let src = slot(root, identity, work, registered, false)?;
    let dst = slot(root, &target, work, registered, false)?;
    let pending = pending_path(&dst, id, head)?;
    if path_exists(&pending)? {
        return Err("relocation_receipt_pending_conflict".into());
    }
    let original = read_private_file(
        &file.with_file_name(format!("source-{}.json", &head[7..])),
        MAX_POINTER_BYTES,
    )?;
    if member["source_pointer_sha256"] != checkpoint_format::digest(&original) || src == dst {
        return Err("relocation_receipt_invalid".into());
    }
    let MemberObjects {
        child,
        fence: fence_bytes,
        ..
    } = member_objects(root, &cap, head, &original, &target, id)?;
    let child_sha =
        checkpoint_format::digest(&serde_json::to_vec(&child).map_err(|e| e.to_string())?);
    if read_verified_digest(prefix, &child_sha)? != child {
        return Err("relocation_receipt_invalid".into());
    }
    let fence_sha = checkpoint_format::digest(&fence_bytes);
    let pointers = MemberPointers {
        root,
        src,
        dst,
        pending,
        original,
        fence: pointer_bytes(root, &fence_sha)?,
        next: pointer_bytes(root, &child_sha)?,
    };
    let receipt = Receipt::new(&file, id, member, &pointers, &child_sha)?;
    if read_private_file(&receipt.path, MAX_POINTER_BYTES)? != receipt.bytes {
        return Err("relocation_receipt_invalid".into());
    }
    let (current_record, _) = load_pointer_head(root, &pointers.src, None)?;
    let current = current_record.raw;
    if current != pointers.fence {
        let archived = pointers
            .src
            .with_file_name(format!("rotated-{}.json", &fence_sha[7..19]));
        if current == pointers.original
            || load_pointer_head(root, &archived, None)?.0.raw != pointers.fence
        {
            return Err("relocation_receipt_source_mismatch".into());
        }
    }
    Ok(Some(child_sha))
}
