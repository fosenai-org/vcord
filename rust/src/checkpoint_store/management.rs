//! Read-only management observations. The store owns physical interpretation;
//! callers may present records or compute graph closure, never infer reclaimability.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

mod registration;

const MAX_FILES: usize = 16384;
const MAX_BYTES: u64 = 256 * 1024 * 1024;
type Stamp = (u64, u64, u32, u64, i64, i64, i64, i64);
#[derive(Default)]
struct Scan {
    stamps: BTreeMap<PathBuf, Option<Stamp>>,
    listings: BTreeMap<PathBuf, Vec<String>>,
    files: usize,
    bytes: u64,
    entries: usize,
}
fn stamp(path: &Path) -> Result<Option<Stamp>, String> {
    let m = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    if m.file_type().is_symlink() {
        return Err("symlink_in_inventory".into());
    }
    Ok(Some((
        m.dev(),
        m.ino(),
        m.mode(),
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
    )))
}
impl Scan {
    fn names(&mut self, path: &Path) -> Result<Vec<String>, String> {
        let before = stamp(path)?;
        self.stamps.insert(path.to_owned(), before);
        let Some(m) = before else {
            return Ok(vec![]);
        };
        if m.2 & (libc::S_IFMT as u32) != (libc::S_IFDIR as u32) {
            return Err("directory_expected".into());
        }
        let mut names = fs::read_dir(path)
            .map_err(|e| e.to_string())?
            .take(MAX_FILES + 1)
            .map(|e| {
                e.map_err(|e| e.to_string()).and_then(|e| {
                    e.file_name()
                        .into_string()
                        .map_err(|_| "unknown_store_entry".into())
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        if names.len() > MAX_FILES {
            return Err("inventory_limit".into());
        }
        names.sort();
        self.entries += names.len();
        if self.entries > MAX_FILES {
            return Err("inventory_limit".into());
        }
        self.listings.insert(path.to_owned(), names.clone());
        Ok(names)
    }
    fn raw(&mut self, path: &Path, private: bool) -> Result<Vec<u8>, String> {
        let before = stamp(path)?.ok_or("file_unavailable")?;
        if before.2 & (libc::S_IFMT as u32) != (libc::S_IFREG as u32) {
            return Err("regular_file_expected".into());
        }
        self.files += 1;
        if self.files > MAX_FILES || before.3 > MAX_CAPSULE_BYTES {
            return Err("inventory_limit".into());
        }
        let raw = if private {
            read_private_file(path, MAX_CAPSULE_BYTES)?
        } else {
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(path)
                .map_err(|e| e.to_string())?;
            let opened = file.metadata().map_err(|e| e.to_string())?;
            if opened.dev() != before.0 || opened.ino() != before.1 {
                return Err("inventory_changed".into());
            }
            let mut raw = Vec::new();
            file.take(MAX_CAPSULE_BYTES + 1)
                .read_to_end(&mut raw)
                .map_err(|e| e.to_string())?;
            raw
        };
        self.bytes += raw.len() as u64;
        if self.bytes > MAX_BYTES || raw.len() as u64 > MAX_CAPSULE_BYTES {
            return Err("inventory_limit".into());
        }
        if stamp(path)? != Some(before) {
            return Err("inventory_changed".into());
        }
        self.stamps.insert(path.to_owned(), Some(before));
        Ok(raw)
    }
    fn watch(&mut self, path: &Path) -> Result<(), String> {
        self.stamps.insert(path.to_owned(), stamp(path)?);
        Ok(())
    }
    fn unchanged(&self) -> Result<(), String> {
        for (path, before) in &self.stamps {
            if &stamp(path)? != before {
                return Err("inventory_changed".into());
            }
        }
        for (path, names) in &self.listings {
            if Scan::default().names(path)? != *names {
                return Err("inventory_changed".into());
            }
        }
        Ok(())
    }
}
fn hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn object(raw: &[u8]) -> Result<Value, String> {
    let v = checkpoint_format::parse_exact(raw)?;
    if !v.is_object() {
        return Err("json_object_expected".into());
    }
    Ok(v)
}
fn verified_raw(scan: &mut Scan, path: &Path, digest: &str) -> Result<Vec<u8>, String> {
    let raw = scan.raw(path, true)?;
    if checkpoint_format::digest(&raw) != digest {
        return Err("capsule_digest_mismatch".into());
    }
    Ok(raw)
}
fn entry(
    root: &Path,
    path: &Path,
    digest: &str,
    capsule: Value,
    retired: bool,
) -> Result<Value, String> {
    let m = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    let archived = root.join("archive").join(&digest[7..]);
    Ok(json!({"digest":digest,"capsule":capsule,"read_path":path,
        "authority_path":capsule_path_for_digest(root,digest)?,"mtime":m.mtime() as f64 + m.mtime_nsec() as f64 / 1e9,
        "retired":retired,"storage":if path.starts_with(root.join("archive")) {"archive"} else {"loose"},
        "entry_path":path.parent(),"archive_path":archived}))
}
fn pointers(root: &Path, scan: &mut Scan) -> Result<Vec<(Option<String>, PathBuf)>, String> {
    let mut out = vec![];
    scan.watch(&root.join("active.json"))?;
    if stamp(&root.join("active.json"))?.is_some() {
        out.push((None, root.join("active.json")));
    }
    let selections = root.join("selections");
    if scan.names(&selections)?.iter().any(|n| n != SCOPE_VERSION) {
        return Err("unknown_selection_layout".into());
    }
    let version = selections.join(SCOPE_VERSION);
    for name in scan.names(&version)? {
        if !hex(&name) {
            return Err("unknown_selection_layout".into());
        }
        let path = version.join(&name);
        // A pointer retired by an identity rotation stays beside the slot.
        if scan.names(&path)?.iter().any(|n| {
            n != "active.json"
                && relocation::pending_name(n).is_none()
                && !(n.starts_with("rotated-") && n.ends_with(".json"))
        }) {
            return Err("unknown_selection_layout".into());
        }
        scan.watch(&path.join("active.json"))?;
        if stamp(&path.join("active.json"))?.is_some() {
            out.push((Some(name), path.join("active.json")));
        }
    }
    Ok(out)
}
fn records(root: &Path, scan: &mut Scan) -> Result<Vec<Value>, String> {
    if !path_exists(root)? {
        scan.names(root)?;
        return Ok(vec![]);
    }
    strict_dir(root, Some(0o700))?;
    let mut records = vec![];
    let mut seen = HashSet::new();
    for (scope, path) in pointers(root, scan)? {
        scan.raw(&path, true)?;
        let (record, raw) = load_pointer_head(root, &path, None)?;
        if scan.raw(&record.read_path, true)? != raw {
            return Err("inventory_changed".into());
        }
        if let Some(scope) = scope {
            if record_scope(&record)?.as_deref() != Some(&scope) {
                if record.retired
                    && record.capsule["source_scope"] == scope
                    && record.capsule.get("relocation_plan").is_some()
                {
                    let retained = record.capsule["retained_checkpoint"]["capsule_sha256"]
                        .as_str()
                        .ok_or("relocation_source_invalid")?;
                    let source =
                        read_verified_digest(root.parent().ok_or("prefix_invalid")?, retained)?;
                    if capsule_scope(&source)? != scope {
                        return Err("relocation_source_mismatch".into());
                    }
                    continue;
                }
                if repo_task::resolver::fence(root, &record, &raw, &scope)?.is_some() {
                    continue;
                }
                return Err("scoped_pointer_identity_mismatch".into());
            }
        } else if !record.retired {
            // The legacy global pointer remains original evidence after
            // registration; it is no longer a second active task selection.
            let scope = capsule_scope(&record.capsule)?;
            let current = scope_pointer_path(root, &scope, false)?;
            scan.watch(&current)?;
            if path_exists(&current)? {
                let (fenced, bytes) = load_pointer_head(root, &current, None)?;
                if relocation::shadows_legacy(root, &fenced, &record)? {
                    continue;
                }
                if let Some(claim) = repo_task::resolver::fence(root, &fenced, &bytes, &scope)? {
                    if claim.facts()["source_head"] == record.digest {
                        continue;
                    }
                }
            }
        }
        if !record.retired {
            validate_capsule_and_parents(root, &record.capsule, &raw, &record.digest)?;
        }
        if seen.insert(record.digest.clone()) {
            records.push(entry(
                root,
                &record.read_path,
                &record.digest,
                record.capsule,
                record.retired,
            )?);
        }
    }
    records.extend(registration::selections(root, scan)?);
    Ok(records)
}

fn relate(entries: &mut [Value], current: &Value) -> Result<usize, String> {
    let place = |entry: &Value| capsule_identity(&entry["capsule"]).ok().cloned();
    let same = |saved: &Value, key: &str| saved[key] == current[key];
    let heads = entries
        .iter()
        .filter_map(place)
        .filter(|saved| !same(saved, "repository_fingerprint"))
        .filter_map(|saved| saved["head"].as_str().map(str::to_owned))
        .collect();
    let workspace = Path::new(current["workspace"].as_str().ok_or("pointer_invalid")?);
    let proven = crate::git_basis::heads_of_this_repository(workspace, &heads)?;
    let mut elsewhere = 0;
    for entry in entries {
        let Some(saved) = place(entry) else {
            continue;
        };
        let shares_history = saved["head"].as_str().is_some_and(|h| proven.contains(h));
        let relation = match (
            same(&saved, "repository_fingerprint"),
            same(&saved, "workspace"),
        ) {
            (true, true) => "here",
            (true, false) => "same_repository_other_worktree",
            (false, true) if shares_history && same_physical_locality(&saved, current) => {
                "earlier_identity_here"
            }
            (false, true) if shares_history => "shared_history_here",
            (false, false) if shares_history => {
                elsewhere += 1;
                "shared_history_elsewhere"
            }
            _ => continue,
        };
        entry["relation"] = json!(relation);
        entry["place_exists"] = json!(saved["workspace"]
            .as_str()
            .is_some_and(|path| Path::new(path).is_dir()));
    }
    Ok(elsewhere)
}

pub(super) struct RelocationSources {
    pub groups: Vec<Value>,
    unverifiable: BTreeSet<String>,
}

impl RelocationSources {
    pub fn refusal(&self, source: Option<&Path>) -> Option<Value> {
        if self.unverifiable.is_empty() {
            return None;
        }
        let next = if source.is_some() {
            "Check the selected source and the destination's local commit history, then retry."
        } else {
            "Check the listed workspaces, or preview a known source with --from <absolute-path>."
        };
        Some(json!({"command":"migrate_identity","result":"failed",
            "reason":"repository_history_unverifiable","retryable":true,
            "unverifiable_sources":self.unverifiable,"next":next}))
    }
}

pub(super) fn relocation_sources(
    root: &Path,
    target: &Value,
    selected: Option<&Path>,
) -> Result<RelocationSources, String> {
    let mut scan = Scan::default();
    let mut groups = BTreeMap::<String, Vec<Value>>::new();
    for entry in records(root, &mut scan)? {
        let capsule = &entry["capsule"];
        if entry["retired"] == true || capsule["basis_provider"] == crate::dataset_basis::NAME {
            continue;
        }
        let identity = capsule_identity(capsule)?;
        let source = Path::new(
            identity["workspace"]
                .as_str()
                .ok_or("capsule_identity_invalid")?,
        );
        if identity["workspace"] != target["workspace"]
            && selected.is_none_or(|path| path == source)
        {
            groups
                .entry(checkpoint_format::scope_digest(identity)?)
                .or_default()
                .push(entry);
        }
    }
    let workspace = Path::new(target["workspace"].as_str().ok_or("workspace_required")?);
    let mut candidates = Vec::new();
    let mut all_heads = BTreeSet::new();
    for entries in groups.values() {
        for entry in entries {
            all_heads.insert(
                entry["capsule"]["workspace_identity"]["head"]
                    .as_str()
                    .ok_or("capsule_identity_invalid")?
                    .to_owned(),
            );
        }
    }
    let proven = crate::git_basis::heads_of_this_repository(workspace, &all_heads)?;
    let incomplete = proven.len() != all_heads.len()
        && crate::git_basis::repository_may_omit_commits(workspace)?;
    let mut unverifiable = BTreeSet::new();
    for entries in groups.values() {
        let identity = &entries[0]["capsule"]["workspace_identity"];
        let source = identity["workspace"]
            .as_str()
            .ok_or("capsule_identity_invalid")?;
        let heads: BTreeSet<_> = entries
            .iter()
            .map(|e| {
                e["capsule"]["workspace_identity"]["head"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        let sibling = identity["repository_common_dir"] == target["repository_common_dir"];
        if !heads.is_subset(&proven) {
            if incomplete {
                unverifiable.insert(source.to_owned());
            }
            continue;
        }
        let live =
            match crate::git_basis::relocation_source_is_live(Path::new(source), workspace, &heads)
            {
                Ok(live) => live,
                Err(reason) if reason == "repository_history_unverifiable" => {
                    unverifiable.insert(source.to_owned());
                    continue;
                }
                Err(reason) => return Err(reason),
            };
        if sibling && live {
            continue;
        }
        let mut members = Vec::new();
        for entry in entries.iter() {
            let cap = &entry["capsule"];
            members.push(
                json!({"work_id":cap["work_id"],"registered":cap.get("task_address").is_some(),
                "capsule_sha256":entry["digest"],"head":cap["workspace_identity"]["head"],
                "objective":cap["fields"]["objective"],"unresolved":cap["fields"]["unresolved"]}),
            );
        }
        members.sort_by(|a, b| {
            a["capsule_sha256"]
                .as_str()
                .cmp(&b["capsule_sha256"].as_str())
        });
        candidates.push(json!({"workspace":source,"repository_common_dir":identity["repository_common_dir"],
            "worktree_git_dir":identity["worktree_git_dir"],"repository_fingerprint":identity["repository_fingerprint"],
            "source_live":live,"members":members}));
    }
    scan.unchanged()?;
    Ok(RelocationSources {
        groups: candidates,
        unverifiable,
    })
}

fn source_has_plan_fence(
    root: &Path,
    src: &Path,
    plan_id: &str,
    member: &Value,
) -> Result<bool, String> {
    if !path_exists(src)? {
        return Ok(false);
    }
    let (record, raw) = load_pointer_head(root, src, None)?;
    if !record.retired {
        return Ok(false);
    }
    if member["registered"] == true {
        let Some(proof) = record.capsule["registration"]["proof_sha256"].as_str() else {
            return Ok(false);
        };
        let mut budget = MAX_CAPSULE_BYTES;
        let claim = repo_task::address::read_claim(root, proof, &mut budget)?;
        let facts = claim.facts();
        if facts["relocation_plan"] != plan_id
            || facts["source_head"] != member["source_head"]
            || facts["work_id"] != member["work_id"]
        {
            return Ok(false);
        }
        claim.check_fence(
            &raw,
            facts["source_scope"]
                .as_str()
                .ok_or("relocation_plan_invalid")?,
        )?;
        return Ok(true);
    }
    Ok(record.capsule["relocation_plan"] == plan_id
        && record.capsule["retained_checkpoint"]["capsule_sha256"] == member["source_head"])
}

fn is_relocation_copy(node: &Value, plan_id: &str, plan: &Value, member: &Value) -> bool {
    node["lineage"]["relocation_plan"] == plan_id
        && node["lineage"]["parent_capsule_sha256"] == member["source_head"]
        && node["work_id"] == member["work_id"]
        && member["registered"] == node.get("task_address").is_some()
        && relocation::LOCATION
            .iter()
            .all(|k| node["workspace_identity"][*k] == plan["destination"][*k])
}

fn destination_contains_member(
    root: &Path,
    record: &PointerRecord,
    plan_id: &str,
    plan: &Value,
    member: &Value,
) -> Result<bool, String> {
    let prefix = root.parent().ok_or("prefix_invalid")?;
    if record.retired {
        return Ok(false);
    }
    let matches = |digest: &str, node: &Value| {
        (member["shared_slot"] == true && member["source_head"] == digest)
            || is_relocation_copy(node, plan_id, plan, member)
    };
    let chain = query_read::read_primary_until(
        prefix,
        &record.digest,
        TASK_HISTORY_NODES,
        TASK_HISTORY_BYTES,
        matches,
    )?;
    Ok(chain
        .nodes
        .last()
        .is_some_and(|(digest, node)| matches(digest, node)))
}

pub(super) fn incomplete_relocations(root: &Path, target: &Value) -> Result<Vec<Value>, String> {
    let mut scan = Scan::default();
    let base = root.join("relocations/v1");
    let mut out = Vec::new();
    for name in scan.names(&base)? {
        if !hex(&name) {
            return Err("relocation_plan_invalid".into());
        }
        let id = format!("sha256:{name}");
        let path = base.join(name).join("plan.json");
        if stamp(&path)?.is_none() {
            continue;
        }
        let raw = scan.raw(&path, true)?;
        if checkpoint_format::digest(&raw) != id {
            return Err("relocation_plan_mismatch".into());
        }
        let plan = checkpoint_format::parse_exact(&raw)?;
        if plan["destination"] != *target && plan["source"] != *target {
            continue;
        }
        let members = plan["members"]
            .as_array()
            .ok_or("relocation_plan_invalid")?;
        let mut advice = None;
        let mut completed = 0;
        let mut occupied = Vec::new();
        let mut unconfirmed = Vec::new();
        for member in members {
            use relocation::RecoveryAdvice::{ManualReview, PreparedPointerMismatch, RetryPlan};
            let work = Selection::parse(member["work_id"].as_str())?;
            let registered = member["registered"]
                .as_bool()
                .ok_or("relocation_plan_invalid")?;
            let head = member["source_head"]
                .as_str()
                .ok_or("relocation_plan_invalid")?;
            let dst = relocation::slot(root, &plan["destination"], work, registered, false)?;
            scan.watch(&dst)?;
            let staged = relocation::pending_path(&dst, &id, head)?;
            scan.watch(&staged)?;
            let has_stage = member["shared_slot"] != true && path_exists(&staged)?;
            let src = relocation::slot(root, &plan["source"], work, registered, false)?;
            scan.watch(&src)?;
            scan.watch(&relocation::receipt::path(&path, member)?)?;
            match relocation::receipt::verified(root, &plan, &id, member) {
                Ok(Some(_)) => {
                    completed += 1;
                    continue;
                }
                Err(reason) => {
                    advice = Some(ManualReview);
                    unconfirmed.push(
                        json!({"work_id":member["work_id"],"source_head":head,"reason":reason}),
                    );
                    continue;
                }
                Ok(None) => {}
            }
            if let Some(record) = load_optional_pointer(root, &dst)? {
                if !has_stage {
                    occupied.push((member, record));
                    continue;
                }
                if destination_contains_member(root, &record, &id, &plan, member)? {
                    completed += 1;
                    continue;
                }
            }
            if member["shared_slot"] == true {
                continue;
            }
            if has_stage {
                match load_pointer_head(root, &staged, None) {
                    Ok((record, raw))
                        if !record.retired
                            && is_relocation_copy(&record.capsule, &id, &plan, member)
                            && record.raw == pointer_bytes(root, &record.digest)?
                            && validate_capsule_and_parents(
                                root,
                                &record.capsule,
                                &raw,
                                &record.digest,
                            )
                            .is_ok() =>
                    {
                        advice.get_or_insert(RetryPlan);
                    }
                    _ => {
                        if advice != Some(ManualReview) {
                            advice = Some(PreparedPointerMismatch);
                        }
                    }
                }
            } else if source_has_plan_fence(root, &src, &id, member)? {
                advice = Some(ManualReview);
            } else if path_exists(&src)? {
                let backup = path.with_file_name(format!("source-{}.json", &head[7..]));
                scan.watch(&backup)?;
                if !path_exists(&backup)?
                    && checkpoint_format::digest(&scan.raw(&src, true)?)
                        == member["source_pointer_sha256"]
                {
                    advice.get_or_insert(RetryPlan);
                }
            }
        }
        if let Some(advice) = advice {
            for (member, record) in occupied {
                if destination_contains_member(root, &record, &id, &plan, member)? {
                    completed += 1;
                }
            }
            let mut row = advice.guidance(&plan, &id);
            if !unconfirmed.is_empty() {
                row["unconfirmed_members"] = json!(unconfirmed);
            }
            row["source"] = plan["source"]["workspace"].clone();
            row["completed"] = json!(completed);
            row["total"] = json!(members.len());
            out.push(row);
        }
    }
    scan.unchanged()?;
    Ok(out)
}

pub fn query(prefix: &Path, args: &serde_json::Map<String, Value>) -> Result<Value, String> {
    let prefix = trusted_prefix(prefix)?;
    crate::session_sqlite::ensure_file_store(&prefix)?;
    let root = prefix.join("workspace-checkpoints");
    let op = args
        .get("operation")
        .and_then(Value::as_str)
        .ok_or("store_operation_required")?;
    let allowed: &[&str] = match op {
        "read" => &["operation", "digest", "locator"],
        "selected" => &["operation", "workspace", "work_id"],
        "selections" => &["operation", "workspace"],
        "inventory" => &["operation", "scope"],
        _ => return Err("store_operation_unknown".into()),
    };
    if args.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err("store_query_unknown_argument".into());
    }
    let mut scan = Scan::default();
    if op == "inventory" {
        let scope = match args.get("scope") {
            None => "full",
            Some(Value::String(scope)) if matches!(scope.as_str(), "full" | "capsules") => scope,
            _ => return Err("store_inventory_scope_invalid".into()),
        };
        return inventory(&prefix, &mut scan, scope);
    }
    scan.watch(&root)?;
    let mut result = json!({"result":"pass","operation":op,"read_only":true});
    match op {
        "selections" => {
            let mut entries = records(&root, &mut scan)?;
            if let Some(workspace) = args
                .get("workspace")
                .and_then(Value::as_str)
                .map(Path::new)
                .filter(|workspace| !crate::dataset_basis::detect(workspace))
            {
                let _local = crate::git_basis::LocalHistoryRead::enter();
                match crate::git_basis::probe_scope(workspace)
                    .and_then(|scope| scope.map(|s| relate(&mut entries, s.stable())).transpose())
                {
                    Ok(Some(count)) => {
                        result["shared_history_elsewhere"] = json!(count);
                        if path_exists(&root.join("relocations"))? {
                            let stable = crate::git_basis::fingerprint_candidates(workspace)?.0;
                            let incomplete = incomplete_relocations(&root, &stable)?;
                            if !incomplete.is_empty() {
                                result["incomplete_relocations"] = json!(incomplete)
                            }
                        }
                    }
                    Ok(None) => {}
                    Err(_) => result["relation_check"] = json!("repository_history_unverifiable"),
                }
            }
            result["entries"] = json!(entries);
        }
        "selected" => {
            let workspace = args
                .get("workspace")
                .and_then(Value::as_str)
                .ok_or("workspace_required")?;
            let work_id = crate::work_selection::request_work_id(args)?;
            let work = Selection::parse(work_id.as_deref())?;
            let identity = crate::git_basis::identity(Path::new(workspace))?;
            let scope = work.scope(&checkpoint_format::scope_digest(&identity)?)?;
            let pointer = scope_pointer_path(&root, &scope, false)?;
            // Observe selection authority, not unrelated immutable history.
            for path in [
                root.join("active.json"),
                root.join("selections"),
                root.join("selections").join(SCOPE_VERSION),
                pointer.parent().unwrap().to_owned(),
                pointer,
            ] {
                scan.watch(&path)?;
            }
            if let Some(id) = work.id() {
                let mut path = root.clone();
                for component in [
                    "repo-selections",
                    "v1",
                    &repo_task::lookup_repo_key(&identity)?,
                    id,
                    "active.json",
                ] {
                    path.push(component);
                    scan.watch(&path)?;
                }
            }
            if let Some(s) = read_selected_scope_observed(&prefix, &scope, &identity, work, false)?
            {
                let path = Path::new(s["read_path"].as_str().ok_or("pointer_invalid")?);
                let digest = s["digest"].as_str().ok_or("digest_invalid")?;
                let raw = verified_raw(&mut scan, path, digest)?;
                result["entry"] = entry(
                    &root,
                    path,
                    digest,
                    s["capsule"].clone(),
                    s["retired"] == true,
                )?;
                result["history_check"] = match require_native_format(&raw).and_then(|()| {
                    validate_lineage_with_budget(
                        &root,
                        &s["capsule"],
                        &raw,
                        digest,
                        MAX_LINEAGE_BYTES,
                    )
                }) {
                    Ok(()) => json!({"result":"pass"}),
                    Err(reason) => json!({"result":"failed","reason":reason}),
                };
            } else {
                result["entry"] = Value::Null;
            }
        }
        "read" => {
            let want = args
                .get("digest")
                .and_then(Value::as_str)
                .ok_or("digest_required")?;
            let suffix = want.strip_prefix("sha256:").unwrap_or(want);
            if suffix.is_empty()
                || suffix.len() > 64
                || !suffix
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err("digest_invalid".into());
            }
            let mut hits = BTreeSet::new();
            for parent in [&root, &root.join("archive")] {
                for name in scan.names(parent)? {
                    if hex(&name) && name.starts_with(suffix) {
                        hits.insert(name);
                    }
                }
            }
            if hits.len() != 1 {
                return Err(if hits.is_empty() {
                    "capsule_not_found"
                } else {
                    "capsule_not_unique"
                }
                .into());
            }
            let digest = format!("sha256:{}", hits.first().unwrap());
            let authority = match args.get("locator") {
                None => capsule_path_for_digest(&root, &digest)?,
                Some(Value::String(p)) => PathBuf::from(p),
                _ => return Err("capsule_locator_invalid".into()),
            };
            strict_dir(&root, Some(0o700))?;
            let path = resolve_capsule_read_path(&root, &authority, &digest)?;
            let raw = verified_raw(&mut scan, &path, &digest)?;
            let retired = retired_format(&raw)?;
            let capsule = if retired {
                object(&raw)?
            } else {
                checkpoint_format::parse_stored_capsule(&raw)?
            };
            if !retired {
                require_supported_capsule(&capsule)?;
            }
            result["entry"] = entry(&root, &path, &digest, capsule, retired)?;
        }
        _ => return Err("store_operation_unknown".into()),
    }
    scan.unchanged()?;
    Ok(result)
}

fn token(s: &str, dots: bool) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || dots && b == b'.')
}
fn session_layout(path: &Path, scan: &mut Scan) -> Result<(), String> {
    for name in scan.names(path)? {
        let child = path.join(&name);
        match name.as_str() {
            "catalog" => {
                strict_dir(&child, Some(0o700))?;
                scan.watch(&child)?;
            }
            ".lock" | ".session-v1.lock" | "candidates.json" | "listing.json" => {
                scan.raw(&child, false)?;
            }
            "dirty" => {
                for sid in scan.names(&child)? {
                    if !token(&sid, true)
                        || sid.len() > 80
                        || matches!(sid.as_str(), "." | ".." | ".active-index")
                    {
                        return Err("unknown_session_layout".into());
                    }
                    scan.raw(&child.join(sid), false)?;
                }
            }
            _ => return Err("unknown_session_layout".into()),
        }
    }
    Ok(())
}
fn fold_layout(path: &Path, scan: &mut Scan, allow_coverage: bool) -> Result<(), String> {
    for generation in scan.names(path)? {
        let child = path.join(&generation);
        if generation == "snapshot.json" || allow_coverage && generation == "coverage.json" {
            scan.raw(&child, false)?;
            continue;
        }
        if !token(&generation, false) {
            return Err("unknown_session_layout".into());
        }
        for epoch in scan.names(&child)? {
            let suffix = epoch
                .strip_prefix("epoch-")
                .ok_or("unknown_session_layout")?;
            if suffix.len() != 16
                || !suffix
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err("unknown_session_layout".into());
            }
            for digest in scan.names(&child.join(&epoch))? {
                if !hex(&digest) {
                    return Err("unknown_session_layout".into());
                }
                scan.raw(&child.join(&epoch).join(digest), false)?;
            }
        }
    }
    Ok(())
}
fn recorded_path(root: &Path, path: &Path, paths: &BTreeMap<PathBuf, String>) -> Option<String> {
    if let Some(d) = paths.get(path) {
        return Some(d.clone());
    }
    let rel = path.strip_prefix(root).ok()?;
    let parts = rel.components().collect::<Vec<_>>();
    if parts.len() == 2 && parts[1].as_os_str() == "capsule.json" {
        let name = parts[0].as_os_str().to_str()?;
        if hex(name) {
            return paths
                .get(&root.join("archive").join(name).join("capsule.json"))
                .cloned();
        }
    }
    None
}
fn reference(
    root: &Path,
    value: &Value,
    paths: &BTreeMap<PathBuf, String>,
) -> Result<String, String> {
    let d = value["capsule_sha256"]
        .as_str()
        .ok_or("invalid_capsule_reference")?;
    require_digest(d).map_err(|_| "invalid_capsule_reference")?;
    let p = value["capsule_path"]
        .as_str()
        .ok_or("invalid_capsule_reference")?;
    if recorded_path(root, Path::new(p), paths).as_deref() != Some(d) {
        return Err("unresolved_capsule_reference".into());
    }
    Ok(d.to_owned())
}
fn local_locator(locator: &str) -> Result<Option<PathBuf>, String> {
    if !locator
        .get(..5)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:"))
    {
        return Ok(Path::new(locator)
            .is_absolute()
            .then(|| PathBuf::from(locator)));
    }
    // Preserve the former GC file-URI forms, without treating remote hosts as
    // local evidence. Decoding is the same primitive as native projections.
    let uri = locator[5..].split(['?', '#']).next().unwrap_or("");
    let path = if let Some(authority) = uri.strip_prefix("//") {
        let Some((host, tail)) = authority.split_once('/') else {
            return Ok(None);
        };
        if !matches!(host, "" | "localhost") {
            return Ok(None);
        }
        format!("/{tail}")
    } else {
        uri.to_owned()
    };
    let decoded = crate::input::decode_uri(&path).ok_or("invalid_local_evidence")?;
    Ok(Path::new(&decoded)
        .is_absolute()
        .then(|| PathBuf::from(decoded)))
}

fn inventory(prefix: &Path, scan: &mut Scan, scope: &str) -> Result<Value, String> {
    let root = prefix.join("workspace-checkpoints");
    let mut nodes = BTreeMap::<String, Value>::new();
    let mut paths = BTreeMap::new();
    let mut edges = BTreeMap::<String, BTreeSet<String>>::new();
    let mut roots = BTreeSet::new();
    let mut held = BTreeSet::new();
    for parent in [&root, &root.join("archive")] {
        for name in scan.names(parent)? {
            let path = parent.join(&name);
            // Derived roots/build leases and the separate audit latch are not
            // capsule candidates. Recognize only these exact owned entries;
            // unknown entries and unsafe paths still fail closed.
            if parent == &root
                && matches!(name.as_str(), generation::DIRECTORY | generation::BUILDS)
            {
                strict_dir(&path, Some(0o700))?;
                scan.watch(&path)?;
                continue;
            }
            if parent == &root && matches!(name.as_str(), generation::LOCK | generation::FAILED) {
                scan.raw(&path, true)?;
                continue;
            }
            // Project objects are retained by their own version pointers, not
            // candidates for capsule-only prune or the read-only GC graph.
            if parent == &root && name == "projects" {
                strict_dir(&path, Some(0o700))?;
                continue;
            }
            if parent == &root
                && matches!(
                    name.as_str(),
                    "archive"
                        | "selections"
                        | "repo-selections"
                        | "registration-proofs"
                        | "imported-registration-proofs"
                        | "registration-sources"
                        | "relocations"
                )
            {
                continue;
            }
            if parent == &root && matches!(name.as_str(), "active.json" | LOCK_NAME) {
                scan.raw(&path, false)?;
                continue;
            }
            if !hex(&name) {
                return Err("unknown_store_entry".into());
            }
            let members = scan.names(&path)?;
            if members.len() != 1
                || !matches!(members[0].as_str(), "capsule.json" | "selection.json")
            {
                return Err("unknown_capsule_layout".into());
            }
            let physical = path.join(&members[0]);
            let raw = scan.raw(&physical, false)?;
            let digest = checkpoint_format::digest(&raw);
            if digest != format!("sha256:{name}") {
                return Err("capsule_digest_mismatch".into());
            }
            if nodes.contains_key(&digest) {
                return Err("ambiguous_capsule_location".into());
            }
            let capsule = object(&raw)?;
            let retired = capsule["schema_version"] != CAPSULE_SCHEMA;
            nodes.insert(
                digest.clone(),
                entry(&root, &physical, &digest, capsule, retired)?,
            );
            edges.insert(digest.clone(), BTreeSet::new());
            paths.insert(physical, digest);
        }
    }
    let registrations = registration::observe(&root, scan, &nodes, &paths, &mut roots, &mut held)?;
    for (digest, node) in &nodes {
        let cap = &node["capsule"];
        match cap["schema_version"].as_str() {
            Some(
                "cord-plg-workspace-checkpoint/v1"
                | "cord-plg-workspace-checkpoint/v2"
                | CAPSULE_SCHEMA,
            ) => {
                if cap["kind"] != "workspace_continuation" {
                    return Err("unknown_capsule_schema".into());
                }
                if cap["schema_version"] != "cord-plg-workspace-checkpoint/v1" {
                    for (parent, _) in checkpoint_format::lineage_parents(cap)
                        .map_err(|_| "unknown_lineage_shape")?
                    {
                        if !nodes.contains_key(parent) {
                            return Err("missing_lineage_parent".into());
                        }
                        edges.get_mut(digest).unwrap().insert(parent.to_owned());
                    }
                }
                if let Some(address) = cap.get("task_address") {
                    let proof = registrations
                        .get(
                            address["proof_sha256"]
                                .as_str()
                                .ok_or("task_address_invalid")?,
                        )
                        .ok_or("task_registration_proof_missing")?;
                    proof.check_node(cap)?;
                }
                let refs = &cap["fields"]["evidenceRefs"];
                if refs["state"] == "known" {
                    for item in refs["value"].as_array().ok_or("invalid_local_evidence")? {
                        let locator = item["locator"].as_str().ok_or("invalid_local_evidence")?;
                        if let Some(path) = local_locator(locator)? {
                            let resolved = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                            let touches = path.starts_with(&root)
                                || resolved.starts_with(&root)
                                || paths.contains_key(&resolved);
                            if touches
                                && (resolved.as_os_str() != path.as_os_str()
                                    || path.components().any(|c| {
                                        matches!(c, Component::ParentDir | Component::CurDir)
                                    }))
                            {
                                return Err("noncanonical_local_evidence".into());
                            }
                            if let Some(target) = recorded_path(&root, &path, &paths) {
                                held.insert(target);
                            } else if path.starts_with(&root) {
                                return Err("unresolved_local_evidence".into());
                            }
                        }
                    }
                }
            }
            Some(RETIRED_FRESH_SELECTION) => {
                let d = if let Some(registration) = cap.get("registration") {
                    let proof = registrations
                        .get(
                            registration["proof_sha256"]
                                .as_str()
                                .ok_or("task_registration_invalid")?,
                        )
                        .ok_or("task_registration_proof_missing")?;
                    proof.check_fence(
                        &serde_json::to_vec(cap).map_err(|e| e.to_string())?,
                        proof.facts()["source_scope"]
                            .as_str()
                            .ok_or("task_registration_invalid")?,
                    )?;
                    proof.facts()["source_head"]
                        .as_str()
                        .ok_or("task_registration_invalid")?
                        .to_owned()
                } else {
                    reference(&root, &cap["retained_checkpoint"], &paths)?
                };
                edges.get_mut(digest).unwrap().insert(d.clone());
                held.insert(d);
            }
            _ => return Err("unknown_capsule_schema".into()),
        }
    }
    // Stats needs capsule lineage, not the GC proof that every session root
    // was understood. Incomplete session diagnostics remain independently
    // observable; this view makes no reachability or reclaimability claim.
    if scope == "capsules" {
        scan.unchanged()?;
        return Ok(
            json!({"result":"pass","operation":"inventory","read_only":true,
            "scope":"capsules","observation":"capsule_catalog_only","nodes":nodes,
            "bytes_observed":scan.bytes,"files_observed":scan.files}),
        );
    }
    for (_, path) in pointers(&root, scan)? {
        let pointer = object(&scan.raw(&path, false)?)?;
        if pointer["schema_version"] != POINTER_SCHEMA {
            return Err("unknown_pointer_schema".into());
        }
        roots.insert(reference(&root, &pointer, &paths)?);
    }
    let mut open = 0usize;
    let mut ended = 0usize;
    let sessions = prefix.join("sessions");
    for sid in scan.names(&sessions)? {
        let dir = sessions.join(&sid);
        if sid == ".active-index" {
            session_layout(&dir, scan)?;
            continue;
        }
        if sid == ".index-invalidated" {
            if scan.raw(&dir, false)?.len() != 16 {
                return Err("unknown_session_layout".into());
            }
            continue;
        }
        if !token(&sid, true) || sid.len() > 80 || matches!(sid.as_str(), "." | "..") {
            return Err("unknown_session_layout".into());
        }
        let names = scan.names(&dir)?;
        if !names.iter().any(|n| n == "meta.json") || !names.iter().any(|n| n == "events.jsonl") {
            return Err("unknown_session_layout".into());
        }
        for name in &names {
            match name.as_str() {
                "meta.json" | "events.jsonl" => {}
                // This exact presentation-only root carries no authoritative
                // references. Treat it like the existing generation projection;
                // do not enumerate cached copies as source retention claims.
                ".report-inputs" => {
                    strict_dir(&dir.join(name), Some(0o700))?;
                    scan.watch(&dir.join(name))?;
                }
                ".file-fold-v1" => fold_layout(&dir.join(name), scan, false)?,
                name if name
                    .strip_prefix(".file-fold-v1-")
                    .is_some_and(|id| Selection::parse(Some(id)).is_ok()) =>
                {
                    fold_layout(&dir.join(name), scan, true)?;
                }
                ".session-v1.lock" | ".source-origin-v1" | ".validated-v1.json" => {
                    scan.raw(&dir.join(name), false)?;
                }
                _ => return Err("unknown_session_layout".into()),
            }
        }
        let meta = object(&scan.raw(&dir.join("meta.json"), false)?)?;
        if meta["schema"] != "cord-plg-session/v1" {
            return Err("unknown_session_schema".into());
        }
        if crate::input::truthy(meta.get("ended")) {
            ended += 1;
        } else {
            open += 1;
        }
        let raw = scan.raw(&dir.join("events.jsonl"), false)?;
        for line in raw.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
            let event = object(line)?;
            if let Some(d) = event.get("capsule_sha256") {
                let d = d.as_str().ok_or("invalid_capsule_reference")?;
                require_digest(d).map_err(|_| "invalid_capsule_reference")?;
                if !nodes.contains_key(d) {
                    return Err("unresolved_session_capsule".into());
                }
                held.insert(d.to_owned());
            }
        }
    }
    scan.unchanged()?;
    Ok(
        json!({"result":"pass","operation":"inventory","read_only":true,"scope":"full",
        "observation":"structural_reachability_only","nodes":nodes,"edges":edges,"roots":roots,"held":held,
        "sessions":{"open":open,"ended":ended},"bytes_observed":scan.bytes,"files_observed":scan.files}),
    )
}

#[cfg(test)]
mod tests {
    use super::super::tests::{capsule, raw, test_prefix};
    use super::*;
    fn ask(prefix: &Path, args: Value) -> Result<Value, String> {
        query(prefix, args.as_object().unwrap())
    }

    #[test]
    fn inventory_empty_prefix_does_not_create_store_or_lock() {
        let p = test_prefix("management-empty");
        let result = ask(&p, json!({"operation":"inventory"})).unwrap();
        assert_eq!(result["nodes"], json!({}));
        assert_eq!(result["scope"], "full");
        assert_eq!(fs::read_dir(&p).unwrap().count(), 0);
        assert!(ask(&p, json!({"operation":"inventory","apply":true})).is_err());
        for scope in [Value::Null, json!(true), json!("other")] {
            assert_eq!(
                ask(&p, json!({"operation":"inventory","scope":scope})).unwrap_err(),
                "store_inventory_scope_invalid"
            );
        }
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn management_read_retains_native_archive_and_damage_rules() {
        let p = test_prefix("management-read");
        let cap = capsule("/repo/work", "saved");
        let saved = publish(&p, &raw(&cap), None, Fault::None).unwrap();
        let d = saved["capsule_sha256"].as_str().unwrap();
        let root = p.join("workspace-checkpoints");
        let loose = root.join(&d[7..]);
        ensure_private_dir(&root.join("archive")).unwrap();
        fs::rename(&loose, root.join("archive").join(&d[7..])).unwrap();
        let got = ask(&p, json!({"operation":"read","digest":&d[7..19]})).unwrap();
        assert_eq!(got["entry"]["capsule"], cap);
        assert_eq!(got["entry"]["storage"], "archive");
        let archived = root.join("archive").join(&d[7..]).join("capsule.json");
        let original = fs::read(&archived).unwrap();
        fs::write(&archived, b"changed between current-object reads").unwrap();
        assert_eq!(
            verified_raw(&mut Scan::default(), &archived, d).unwrap_err(),
            "capsule_digest_mismatch"
        );
        fs::write(&archived, original).unwrap();
        ensure_private_dir(&loose).unwrap();
        assert_eq!(
            ask(&p, json!({"operation":"read","digest":d})).unwrap_err(),
            "capsule_live_entry_incomplete"
        );
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn management_scan_detects_observed_file_and_directory_changes() {
        let p = test_prefix("management-race");
        let f = p.join("observed");
        write_exclusive(&f, b"one").unwrap();
        let mut scan = Scan::default();
        scan.names(&p).unwrap();
        scan.raw(&f, true).unwrap();
        fs::write(&f, b"changed").unwrap();
        assert_eq!(scan.unchanged().unwrap_err(), "inventory_changed");
        let mut scan = Scan::default();
        scan.names(&p).unwrap();
        fs::create_dir(p.join("added")).unwrap();
        assert_eq!(scan.unchanged().unwrap_err(), "inventory_changed");
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn capsule_catalog_does_not_claim_session_reachability() {
        let p = test_prefix("management-catalog");
        let saved = publish(&p, &raw(&capsule("/repo/work", "saved")), None, Fault::None).unwrap();
        let d = saved["capsule_sha256"].as_str().unwrap();
        let session = p.join("sessions/session-one");
        fs::create_dir_all(&session).unwrap();
        for (meta, events) in [
            (b"{corrupt".as_slice(), b"\n".as_slice()),
            (br#"{"schema":"cord-plg-session/v1"}"#.as_slice(),
             b"{\"capsule_sha256\":\"sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"}\n".as_slice()),
        ] {
            fs::write(session.join("meta.json"), meta).unwrap();
            fs::write(session.join("events.jsonl"), events).unwrap();
            assert!(ask(&p, json!({"operation":"inventory"})).is_err());
            let catalog = ask(&p, json!({"operation":"inventory","scope":"capsules"})).unwrap();
            assert_eq!(catalog["scope"], "capsules");
            assert_eq!(catalog["nodes"].as_object().unwrap().len(), 1);
            assert_eq!(catalog["nodes"][d]["digest"], d);
            assert!(catalog.get("roots").is_none() && catalog.get("held").is_none()
                && catalog.get("sessions").is_none());
        }
        let physical = p
            .join("workspace-checkpoints")
            .join(&d[7..])
            .join("capsule.json");
        fs::write(physical, b"changed physical capsule").unwrap();
        assert_eq!(
            ask(&p, json!({"operation":"inventory","scope":"capsules"})).unwrap_err(),
            "capsule_digest_mismatch"
        );
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn inventory_recognizes_only_exact_session_projection_roots() {
        let p = test_prefix("management-session-projections");
        publish(&p, &raw(&capsule("/repo/work", "saved")), None, Fault::None).unwrap();
        crate::session::open(&p, "s", "/repo/work", "test", None, "now").unwrap();
        crate::session::sessions_for(&p, "/repo/work").unwrap();
        assert_eq!(
            ask(&p, json!({"operation":"inventory"})).unwrap()["result"],
            "pass"
        );
        let unknown = p.join("sessions/s/.report-inputs-other");
        fs::create_dir(&unknown).unwrap();
        assert_eq!(
            ask(&p, json!({"operation":"inventory"})).unwrap_err(),
            "unknown_session_layout"
        );
        fs::remove_dir(&unknown).unwrap();
        for path in [
            p.join("sessions/s/.report-inputs"),
            p.join("sessions/.active-index/catalog"),
        ] {
            let moved = p.join("held-cache");
            fs::rename(&path, &moved).unwrap();
            std::os::unix::fs::symlink(&moved, &path).unwrap();
            assert!(ask(&p, json!({"operation":"inventory"})).is_err());
            fs::remove_file(&path).unwrap();
            fs::rename(&moved, &path).unwrap();
        }
        assert_eq!(
            ask(&p, json!({"operation":"inventory"})).unwrap()["result"],
            "pass"
        );
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn inventory_accepts_shared_fold_layout_and_task_only_coverage() {
        let p = test_prefix("management-work-coverage");
        publish(&p, &raw(&capsule("/repo/work", "saved")), None, Fault::None).unwrap();
        let session = p.join("sessions/session-one");
        fs::create_dir_all(&session).unwrap();
        fs::write(
            session.join("meta.json"),
            br#"{"schema":"cord-plg-session/v1"}"#,
        )
        .unwrap();
        fs::write(session.join("events.jsonl"), b"").unwrap();
        let name = format!(".file-fold-v1-work-{}", "a".repeat(32));
        let fold = session.join(&name);
        let legacy = session.join(".file-fold-v1");
        // Both work_coverage and file_fold::project_for_work write this root.
        // Inventory checks structural reachability, not validity of derived cache data.
        for root in [&fold, &legacy] {
            let members = root.join("generation-1/epoch-0000000000000001");
            fs::create_dir_all(&members).unwrap();
            fs::write(root.join("snapshot.json"), br#"{"format":"file-fold-v1"}"#).unwrap();
            fs::write(
                members.join("b".repeat(64)),
                br#"{"path":"f","first_offset":0}"#,
            )
            .unwrap();
        }
        fs::write(fold.join("coverage.json"), b"{}").unwrap();
        assert_eq!(
            ask(&p, json!({"operation":"inventory"})).unwrap()["result"],
            "pass"
        );
        fs::write(legacy.join("coverage.json"), b"{}").unwrap();
        assert_eq!(
            ask(&p, json!({"operation":"inventory"})).unwrap_err(),
            "unknown_session_layout"
        );
        fs::remove_file(legacy.join("coverage.json")).unwrap();
        let invalid_epoch = fold.join("generation-1/epoch-1");
        fs::create_dir(&invalid_epoch).unwrap();
        assert_eq!(
            ask(&p, json!({"operation":"inventory"})).unwrap_err(),
            "unknown_session_layout"
        );
        fs::remove_dir(invalid_epoch).unwrap();
        fs::write(fold.join("unexpected.json"), b"{}").unwrap();
        assert_eq!(
            ask(&p, json!({"operation":"inventory"})).unwrap_err(),
            "unknown_session_layout"
        );
        fs::remove_file(fold.join("unexpected.json")).unwrap();
        for id in [
            format!("work-{}", "a".repeat(31)),
            format!("work-{}", "A".repeat(32)),
            "other".into(),
        ] {
            let invalid = session.join(format!(".file-fold-v1-{id}"));
            fs::rename(&fold, &invalid).unwrap();
            assert_eq!(
                ask(&p, json!({"operation":"inventory"})).unwrap_err(),
                "unknown_session_layout"
            );
            fs::rename(invalid, &fold).unwrap();
        }
        fs::remove_file(fold.join("coverage.json")).unwrap();
        std::os::unix::fs::symlink(session.join("meta.json"), fold.join("coverage.json")).unwrap();
        assert_eq!(
            ask(&p, json!({"operation":"inventory"})).unwrap_err(),
            "symlink_in_inventory"
        );
        fs::remove_dir_all(p).unwrap();
    }

    #[test]
    fn inventory_follows_raw_references_and_refuses_unknown_or_symlink() {
        let p = test_prefix("management-graph");
        let saved = publish(&p, &raw(&capsule("/repo/work", "saved")), None, Fault::None).unwrap();
        let d = saved["capsule_sha256"].as_str().unwrap();
        let session = p.join("sessions/session-one");
        fs::create_dir_all(&session).unwrap();
        fs::write(
            session.join("meta.json"),
            br#"{"schema":"cord-plg-session/v1","ended":null}"#,
        )
        .unwrap();
        fs::write(
            session.join("events.jsonl"),
            format!("{{\"capsule_sha256\":\"{d}\"}}\n"),
        )
        .unwrap();
        let result = ask(&p, json!({"operation":"inventory"})).unwrap();
        assert_eq!(result["roots"], json!([d]));
        assert_eq!(result["held"], json!([d]));
        assert_eq!(result["sessions"], json!({"open":1,"ended":0}));
        let path = p
            .join("workspace-checkpoints")
            .join(&d[7..])
            .join("capsule.json");
        for uri in [
            format!("file:{}", path.display()),
            format!("file://{}", path.display()),
            format!("file://localhost{}?unused#fragment", path.display()),
        ] {
            assert_eq!(local_locator(&uri).unwrap(), Some(path.clone()));
        }
        assert_eq!(
            local_locator("file://remote.example.invalid/capsule.json").unwrap(),
            None
        );
        fs::write(session.join("unknown"), b"").unwrap();
        assert_eq!(
            ask(&p, json!({"operation":"inventory"})).unwrap_err(),
            "unknown_session_layout"
        );
        fs::remove_file(session.join("unknown")).unwrap();
        std::os::unix::fs::symlink("meta.json", session.join(".session-v1.lock")).unwrap();
        assert_eq!(
            ask(&p, json!({"operation":"inventory"})).unwrap_err(),
            "symlink_in_inventory"
        );
        fs::remove_file(session.join(".session-v1.lock")).unwrap();
        for retained in [Value::Null, json!({})] {
            let bad =
                json!({"schema_version":RETIRED_FRESH_SELECTION,"retained_checkpoint":retained});
            let raw = serde_json::to_vec(&bad).unwrap();
            let digest = checkpoint_format::digest(&raw);
            let dir = p.join("workspace-checkpoints").join(&digest[7..]);
            ensure_private_dir(&dir).unwrap();
            write_exclusive(&dir.join("selection.json"), &raw).unwrap();
            assert_eq!(
                ask(&p, json!({"operation":"inventory"})).unwrap_err(),
                "invalid_capsule_reference"
            );
            fs::remove_dir_all(dir).unwrap();
        }
        fs::remove_dir_all(p).unwrap();
    }
}
