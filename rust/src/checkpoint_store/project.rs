//! Project goals have one versioned source; task adoption is a separate save.
//! Reuses the checkpoint publisher's private files, lock and atomic pointer.
//! A proposal is never effective. Confirmation names its exact bytes in a
//! complete, recorded host instruction of the proposal's canonical task.
use super::*;
use crate::{session, work_selection::TaskContext};
use serde_json::Map;
const PROPOSAL: &str = "cord-plg-project-proposal/v1";
const REVISION: &str = "cord-plg-project-revision/v1";
const POINTER: &str = "cord-plg-project-pointer/v1";
const LIMIT: u64 = 64 * 1024;

fn exact(v: &Value, names: &[&str]) -> Result<(), String> {
    let o = v.as_object().ok_or("project_object_required")?;
    if o.len() != names.len() || names.iter().any(|k| !o.contains_key(*k)) {
        return Err("project_fields_invalid".into());
    }
    Ok(())
}
fn text<'a>(v: &'a Value, k: &str) -> Result<&'a str, String> {
    v[k].as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("project_field_invalid:{k}"))
}
fn id(s: &str) -> Result<(), String> {
    if s.len() != 40
        || !s.starts_with("project-")
        || !s[8..]
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return Err("project_id_invalid".into());
    }
    Ok(())
}
fn root(prefix: &Path, create: bool) -> Result<PathBuf, String> {
    let prefix = trusted_prefix(prefix)?;
    let checkpoints = prefix.join("workspace-checkpoints");
    let root = checkpoints.join("projects");
    for dir in [&checkpoints, &root] {
        if create {
            ensure_private_dir(dir)?;
        } else if path_exists(dir)? {
            strict_dir(dir, Some(0o700))?;
        } else {
            return Ok(root.clone());
        }
    }
    Ok(root)
}
fn object_path(root: &Path, digest: &str) -> Result<PathBuf, String> {
    require_digest(digest)?;
    Ok(root.join(format!("{}.json", &digest[7..])))
}
fn read_object(root: &Path, digest: &str) -> Result<Value, String> {
    strict_dir(root, Some(0o700))?;
    let raw = read_private_file(&object_path(root, digest)?, LIMIT)?;
    if checkpoint_format::digest(&raw) != digest {
        return Err("project_digest_mismatch".into());
    }
    checkpoint_format::parse_exact(&raw)
}
fn write_object(root: &Path, value: &Value) -> Result<String, String> {
    let raw = checkpoint_format::python_json(value, false, false)?;
    if raw.len() as u64 > LIMIT {
        return Err("project_object_too_large".into());
    }
    let digest = checkpoint_format::digest(&raw);
    let path = object_path(root, &digest)?;
    if path_exists(&path)? {
        if read_private_file(&path, LIMIT)? != raw {
            return Err("project_existing_object_mismatch".into());
        }
    } else {
        write_exclusive(&path, &raw)?;
    }
    Ok(digest)
}
fn pointer_path(root: &Path, project: &str) -> Result<PathBuf, String> {
    id(project)?;
    Ok(root.join(format!("{project}.json")))
}
fn current(root: &Path, project: &str) -> Result<Option<Value>, String> {
    let path = pointer_path(root, project)?;
    if !path_exists(root)? {
        return Ok(None);
    }
    strict_dir(root, Some(0o700))?;
    if !path_exists(&path)? {
        return Ok(None);
    }
    let p = checkpoint_format::parse_exact(&read_private_file(&path, MAX_POINTER_BYTES)?)?;
    exact(&p, &["schema_version", "project_id", "revision", "digest"])?;
    if p["schema_version"] != POINTER || p["project_id"] != project {
        return Err("project_pointer_invalid".into());
    }
    validate_ref(
        &json!({"project_id": project, "adopted_revision":p["revision"], "adopted_digest":p["digest"]}),
    )?;
    let r = revision(root, text(&p, "digest")?, project)?;
    if r["revision"] != p["revision"] {
        return Err("project_pointer_invalid".into());
    }
    Ok(Some(p))
}
fn proposal(value: &Value) -> Result<(), String> {
    exact(
        value,
        &[
            "schema_version",
            "project_id",
            "expected",
            "goal_text",
            "task_id",
            "workspace",
            "storage_work_id",
            "nonce",
        ],
    )?;
    if value["schema_version"] != PROPOSAL {
        return Err("project_proposal_invalid".into());
    }
    id(text(value, "project_id")?)?;
    Selection::parse(Some(text(value, "task_id")?))?;
    if !value["storage_work_id"].is_null() && !value["storage_work_id"].is_string() {
        return Err("work_id_invalid".into());
    }
    Selection::parse(value["storage_work_id"].as_str())?;
    if !value["expected"].is_null() {
        require_digest(text(value, "expected")?)?;
    }
    let goal = text(value, "goal_text")?;
    if goal.trim().is_empty() || goal.chars().count() > 1000 {
        return Err("project_goal_invalid".into());
    }
    if !Path::new(text(value, "workspace")?).is_absolute() {
        return Err("project_workspace_invalid".into());
    }
    Selection::parse(Some(text(value, "nonce")?))?;
    Ok(())
}
fn revision(root: &Path, digest: &str, project: &str) -> Result<Value, String> {
    let v = read_object(root, digest)?;
    exact(
        &v,
        &[
            "schema_version",
            "project_id",
            "revision",
            "parent_digest",
            "proposal_digest",
            "source",
        ],
    )?;
    if v["schema_version"] != REVISION
        || v["project_id"] != project
        || v["revision"].as_u64().is_none_or(|n| n == 0)
    {
        return Err("project_revision_invalid".into());
    }
    let n = v["revision"].as_u64().unwrap();
    if n == 1 {
        if !v["parent_digest"].is_null() {
            return Err("project_parent_invalid".into());
        }
    } else {
        require_digest(text(&v, "parent_digest")?)?;
    }
    let p = read_object(root, text(&v, "proposal_digest")?)?;
    proposal(&p)?;
    if p["project_id"] != project || p["expected"] != v["parent_digest"] {
        return Err("project_proposal_mismatch".into());
    }
    exact(&v["source"], &["session", "sha256", "task_id", "workspace"])?;
    require_digest(text(&v["source"], "sha256")?)?;
    if v["source"]["task_id"] != p["task_id"] || v["source"]["workspace"] != p["workspace"] {
        return Err("project_source_mismatch".into());
    }
    text(&v["source"], "session")?;
    Ok(v)
}

/// Task references carry adoption, not a copy of the project goal.
pub fn validate_ref(value: &Value) -> Result<(), String> {
    exact(value, &["project_id", "adopted_revision", "adopted_digest"])?;
    id(text(value, "project_id")?)?;
    require_digest(text(value, "adopted_digest")?)?;
    if value["adopted_revision"].as_u64().is_none_or(|r| r == 0) {
        return Err("project_revision_invalid".into());
    }
    Ok(())
}
pub fn validate_adoption(prefix: &Path, value: &Value) -> Result<(), String> {
    validate_ref(value)?;
    let root = root(prefix, false)?;
    let project = text(value, "project_id")?;
    let r = revision(&root, text(value, "adopted_digest")?, project)?;
    let head = current(&root, project)?.ok_or("project_unpublished")?;
    // An adoption is deliberate and binds exactly the current version. A
    // project update after this check is visible as needs_review, never an
    // implicit adoption. The task still publishes with its ordinary CAS.
    if r["revision"] != value["adopted_revision"] || head["digest"] != value["adopted_digest"] {
        // R3: name the current version and both ways out; never adopt it here.
        return Err(format!(
            "project_adoption_stale:{project} is now r{} ({}); after reviewing it, send project_ref {{\"project_id\":\"{project}\",\"adopted_revision\":{},\"adopted_digest\":\"{}\"}}, or omit project_ref to keep the earlier adoption (it stays needs_review)",
            head["revision"], head["digest"].as_str().unwrap_or(""),
            head["revision"], head["digest"].as_str().unwrap_or("")
        ));
    }
    Ok(())
}

/// One read-only context for start/delivery/report. Does not update adoption.
/// Missing references differ from unavailable or corrupt referenced state.
pub fn resolve(prefix: &Path, capsule: &Value) -> Value {
    let Some(reference) = capsule.get("project_ref") else {
        return json!({"status":"unlinked"});
    };
    let read = || -> Result<Value, String> {
        validate_ref(reference)?;
        let root = root(prefix, false)?;
        let project = text(reference, "project_id")?;
        let adopted = revision(&root, text(reference, "adopted_digest")?, project)?;
        if adopted["revision"] != reference["adopted_revision"] {
            return Err("project_adoption_invalid".into());
        }
        let p = current(&root, project)?.ok_or("project_unpublished")?;
        let r = revision(&root, text(&p, "digest")?, project)?;
        let goal = read_object(&root, text(&r, "proposal_digest")?)?;
        Ok(
            json!({"status":if p["digest"]==reference["adopted_digest"] {"current"} else {"needs_review"},
            "project_id":project,"revision":p["revision"],"digest":p["digest"],
            "adopted_revision":reference["adopted_revision"],"adopted_digest":reference["adopted_digest"],
            "goal_text":goal["goal_text"],"source":r["source"],"read_only":true}),
        )
    };
    read().unwrap_or_else(|reason|json!({"status":"unavailable","project_ref":reference,"reason":reason,"read_only":true}))
}

/// The version facts of a `resolve` result, without the goal text: what a
/// delivery or provision records about the project state it used.
pub fn version_of(context: &Value) -> Value {
    match context["status"].as_str() {
        None | Some("unlinked") => json!({"status":"unlinked"}),
        Some("unavailable") => json!({"status":"unavailable","reason":context["reason"]}),
        Some(status) => json!({"status":status,"project_id":context["project_id"],
            "revision":context["revision"],"digest":context["digest"],
            "adopted_revision":context["adopted_revision"],"adopted_digest":context["adopted_digest"]}),
    }
}

fn confirm_source(prefix: &Path, p: &Value, sha: &str, source: &Value) -> Result<(), String> {
    exact(source, &["session", "sha256"])?;
    require_digest(text(source, "sha256")?)?;
    let s = session::read_for_feedback(prefix, text(source, "session")?)
        .map_err(|e| format!("project_confirmation_source_unavailable:{e}"))?;
    // No inference from an agent-supplied quote, a CLI flag or a MCP log.
    // Require current canonical attribution and a complete narrow instruction.
    let command = format!("confirm-project {} {}", text(p, "project_id")?, sha);
    let events = s["events"]
        .as_array()
        .ok_or("project_confirmation_source_unavailable")?;
    if s["meta"]["workspace"] != p["workspace"] {
        return Err(format!(
            "project_confirmation_source_untrusted:session {} is not in the proposal's workspace",
            text(source, "session")?
        ));
    }
    // W5 S0: the same source verdict as every other consumer. A prompt whose
    // text also carries host or pasted wrappers cannot show the command came
    // from the user alone, so it never confirms; say so instead of asking the
    // user to type what they already typed.
    if let Some(e) = events.iter().find(|e| {
        // Only this proposal's task scope: the same filters as a
        // confirmation, so another task's record is not reported as a
        // source problem.
        e["kind"] == "prompt"
            && e["attribution"] != "unassigned"
            && e.get("attribution_error").is_none()
            && e["task_id"] == p["task_id"]
            && e["work_id"] == p["storage_work_id"]
            && e["sha256"] == source["sha256"]
            && e["text"].as_str().is_some_and(|t| t.contains(&command))
            && !crate::prompt_source::of_event(e).authorizes()
    }) {
        return Err(format!(
            "project_confirmation_source_unverifiable:the recorded prompt in session {} contains `{command}` together with host or pasted material ({}), so its source cannot be verified; confirm from an entry that records the user's words alone, such as the terminal",
            text(source, "session")?,
            crate::prompt_source::of_event(e).basis
        ));
    }
    let found = events.iter().any(|e| {
        crate::prompt_source::of_event(e).authorizes()
            && e["kind"] == "prompt"
            && e["attribution"] != "unassigned"
            && e.get("attribution_error").is_none()
            && e["task_id"] == p["task_id"]
            && e["work_id"] == p["storage_work_id"]
            && e["truncated"] != true
            && e["sha256"] == source["sha256"]
            && e["text"].as_str().is_some_and(|raw| {
                raw == command && checkpoint_format::digest(raw.as_bytes()) == e["sha256"]
            })
    });
    if !found {
        // R2: say exactly what must be recorded; the match is not loosened.
        return Err(format!(
            "project_confirmation_required:no complete prompt of this task in session {} equals `{command}` with sha256 {}; the user types exactly that line (no other text, spaces or newline)",
            text(source, "session")?,
            text(source, "sha256")?
        ));
    }
    Ok(())
}

/// Management caller: `memory project` on the installed CLI. JSON is data,
/// never authorization. Consumers call resolve; task saves own adoption.
pub fn execute(prefix: &Path, args: &Map<String, Value>) -> Result<Value, String> {
    crate::checkpoint_prepare::admission(prefix)?;
    let request = Value::Object(args.clone());
    let op = text(&request, "op")?;
    if op == "context" {
        exact(&request, &["op", "workspace", "work_id"])?;
        let ws = Path::new(text(&request, "workspace")?);
        let work = Selection::parse(request["work_id"].as_str())?;
        if !request["work_id"].is_null() && !request["work_id"].is_string() {
            return Err("work_id_invalid".into());
        }
        let requested = crate::work_selection::process_work_id(work.id())?;
        let context = TaskContext::select(prefix, ws, requested.as_deref())?;
        let s = context.snapshot(prefix)?;
        return Ok(resolve(prefix, &s["capsule"]));
    }
    if op == "propose" {
        exact(
            &request,
            &[
                "op",
                "workspace",
                "work_id",
                "project_id",
                "expected",
                "goal_text",
            ],
        )?;
        let ws = Path::new(text(&request, "workspace")?);
        if !ws.is_absolute() {
            return Err("project_workspace_invalid".into());
        }
        if !request["work_id"].is_null() && !request["work_id"].is_string() {
            return Err("work_id_invalid".into());
        }
        let work = Selection::parse(request["work_id"].as_str())?;
        let requested = crate::work_selection::process_work_id(work.id())?;
        let context = TaskContext::select(prefix, ws, requested.as_deref())?;
        context.require_active(prefix)?;
        let project = if request["project_id"].is_null() {
            format!("project-{}", &crate::work_selection::new_id()?[5..])
        } else {
            text(&request, "project_id")?.to_owned()
        };
        let p = json!({"schema_version":PROPOSAL,"project_id":project,"expected":request["expected"],
            "goal_text":request["goal_text"],"workspace":context.workspace,"task_id":context.work_id,
            "storage_work_id":context.storage_work_id,"nonce":crate::work_selection::new_id()?});
        proposal(&p)?;
        let root = root(prefix, true)?;
        let _lock = acquire_selection_lock(&root)?;
        let head = current(&root, &project)?;
        if head.as_ref().map_or(Value::Null, |h| h["digest"].clone()) != p["expected"] {
            return Err("project_conflict".into());
        }
        let sha = write_object(&root, &p)?;
        return Ok(
            json!({"result":"pass","status":"proposed","project_id":project,"proposal_digest":sha,
            "goal_text":p["goal_text"],"expected":p["expected"],
            "confirmation_command":format!("confirm-project {project} {sha}")}),
        );
    }
    if op != "confirm" {
        return Err("project_operation_invalid".into());
    }
    exact(&request, &["op", "proposal_digest", "source"])?;
    let sha = text(&request, "proposal_digest")?;
    let root = root(prefix, false)?;
    strict_dir(&root, Some(0o700))?;
    let _lock = acquire_selection_lock(&root)?;
    let p = read_object(&root, sha)?;
    proposal(&p)?;
    confirm_source(prefix, &p, sha, &request["source"])?;
    let project = text(&p, "project_id")?;
    let head = current(&root, project)?;
    if let Some(h) = &head {
        let r = revision(&root, text(h, "digest")?, project)?;
        if r["proposal_digest"] == sha {
            return Ok(json!({"result":"pass","replayed":true,"project_ref":{
            "project_id":project,"adopted_revision":h["revision"],"adopted_digest":h["digest"]}}));
        }
    }
    if head.as_ref().map_or(Value::Null, |h| h["digest"].clone()) != p["expected"] {
        return Err("project_conflict".into());
    }
    let n = head
        .as_ref()
        .map_or(0, |h| h["revision"].as_u64().unwrap())
        .checked_add(1)
        .ok_or("project_revision_overflow")?;
    let r = json!({"schema_version":REVISION,"project_id":project,"revision":n,"parent_digest":p["expected"],
        "proposal_digest":sha,"source":{"session":request["source"]["session"],"sha256":request["source"]["sha256"],
            "task_id":p["task_id"],"workspace":p["workspace"]}});
    let digest = write_object(&root, &r)?;
    let pointer =
        json!({"schema_version":POINTER,"project_id":project,"revision":n,"digest":digest});
    let raw = checkpoint_format::python_json(&pointer, false, false)?;
    let path = pointer_path(&root, project)?;
    let mut changed = false;
    if let Err(error) = atomic_replace(&path, &raw, &mut changed) {
        // A rename followed by a failed directory check is ambiguous. Confirm
        // this exact pointer, never tell a caller to blindly repeat the write.
        if !changed || read_private_file(&path, MAX_POINTER_BYTES).ok().as_deref() != Some(&raw) {
            return Err(error);
        }
    }
    Ok(
        json!({"result":"pass","project_ref":{"project_id":project,"adopted_revision":n,"adopted_digest":digest}}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn adoption_reference_rejects_aliases_and_coercions() {
        let good = json!({"project_id":format!("project-{}","a".repeat(32)),"adopted_revision":1,"adopted_digest":format!("sha256:{}","b".repeat(64))});
        assert!(validate_ref(&good).is_ok());
        for (key, value) in [
            ("adopted_revision", json!(0)),
            ("adopted_revision", json!("1")),
            ("adopted_revision", json!(1.0)),
            ("adopted_digest", json!("sha256:abc")),
            ("project_id", json!("../project")),
        ] {
            let mut bad = good.clone();
            bad[key] = value;
            assert!(validate_ref(&bad).is_err(), "{bad}");
        }
        let mut bad = good;
        bad["goal_text"] = json!("another authority");
        assert!(validate_ref(&bad).is_err());
    }
    #[test]
    fn missing_and_corrupt_project_are_distinct() {
        let prefix = super::super::tests::test_prefix("project-missing");
        assert_eq!(resolve(&prefix, &json!({}))["status"], "unlinked");
        assert_eq!(
            resolve(&prefix, &json!({"project_ref":{}}))["status"],
            "unavailable"
        );
        fs::remove_dir_all(prefix).unwrap();
    }
    #[test]
    fn imported_linked_capsule_requires_project_closure() {
        let prefix = super::super::tests::test_prefix("project-import");
        fs::write(
            prefix.join("owner"),
            "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\n",
        )
        .unwrap();
        let mut cap = super::super::tests::capsule("/synthetic/project", "linked");
        cap["project_ref"] = json!({"project_id":format!("project-{}","a".repeat(32)),"adopted_revision":1,"adopted_digest":format!("sha256:{}","b".repeat(64))});
        let raw = checkpoint_format::python_json(&cap, false, false).unwrap();
        let sha = checkpoint_format::digest(&raw);
        let objects = std::collections::BTreeMap::from([(sha.clone(), raw)]);
        assert_eq!(
            super::super::import_capsules(&prefix, &objects, &sha).unwrap_err(),
            "transfer_project_closure_unsupported"
        );
        assert!(!prefix
            .join("workspace-checkpoints")
            .join(&sha[7..])
            .exists());
        fs::remove_dir_all(prefix).unwrap();
    }
    #[test]
    fn project_objects_reject_damage_symlinks_and_duplicate_keys() {
        use std::os::unix::fs::symlink;
        let prefix = super::super::tests::test_prefix("project-objects");
        let root = root(&prefix, true).unwrap();
        let v = json!({"body":"original"});
        let sha = write_object(&root, &v).unwrap();
        assert_eq!(read_object(&root, &sha).unwrap(), v);
        let path = object_path(&root, &sha).unwrap();
        fs::write(&path, b"damaged").unwrap();
        assert!(read_object(&root, &sha)
            .unwrap_err()
            .contains("digest_mismatch"));
        fs::remove_file(&path).unwrap();
        let other = prefix.join("elsewhere");
        fs::write(&other, b"data").unwrap();
        symlink(&other, &path).unwrap();
        assert!(read_object(&root, &sha).is_err());
        let raw = b"{\"x\":1,\"x\":2}";
        let d = checkpoint_format::digest(raw);
        write_exclusive(&object_path(&root, &d).unwrap(), raw).unwrap();
        assert!(read_object(&root, &d).is_err());
        fs::remove_dir_all(prefix).unwrap();
    }
}
