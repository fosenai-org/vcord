//! Local verification continuation. Control requests and execution facts share
//! the existing session journal. The worker calls the ordinary native verifier;
//! it owns no second executor, task state, receipt store or terminal decision.
use crate::{session, verification, verification_events as events, work_selection::TaskContext};
use serde_json::{json, Map, Value};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

const KIND: &str = "verification_control";
const SCHEMA: &str = "cord-local-verification/v1";

pub fn is_control(args: &Map<String, Value>) -> bool {
    args.contains_key("execution_id")
        && matches!(
            args.get("operation").and_then(Value::as_str),
            Some("query" | "cancel")
        )
}
fn records(prefix: &Path, sid: &str) -> Result<Vec<Value>, String> {
    validate_id(sid)?;
    let source = session::read_for_feedback(prefix, sid)?;
    if !source["meta"]
        .as_object()
        .is_some_and(events::is_unassigned_source)
    {
        return Err("verification_source_identity_mismatch".into());
    }
    let rows = source["events"]
        .as_array()
        .cloned()
        .ok_or("verification_source_unavailable")?;
    validate_records(sid, &rows)?;
    Ok(rows)
}

/// The records of a request that was submitted before, or none when there is
/// no such source yet. Two connections submitting one identity at once both
/// arrive here: the loser may find the winner's directory before anything is
/// in it. That is a source being opened, not a damaged one, so the read waits
/// for the opener and an untouched directory is left to `open_once`, which
/// serialises both. Anything already written is still read strictly.
fn prior_records(prefix: &Path, sid: &str) -> Result<Option<Vec<Value>>, String> {
    match std::fs::symlink_metadata(prefix.join("sessions").join(sid)) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("verification_source_unavailable:{e}")),
    }
    validate_id(sid)?;
    if !session::opened(prefix, sid)? {
        return Ok(None);
    }
    records(prefix, sid).map(Some)
}

fn validate_id(sid: &str) -> Result<(), String> {
    if sid.len() != 36
        || !sid.starts_with("mcp-")
        || !sid[4..]
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err("verification_execution_id_invalid".into());
    }
    Ok(())
}

// Legacy ids included the command cwd (which can be a subdirectory). Find
// those original requests in the proven source location before allocating a
// repository request. This is bounded original reading, not an alias table.
fn prior_request(
    prefix: &Path,
    origin: &str,
    work: &str,
    request_id: &str,
) -> Result<Option<String>, String> {
    session::query_budget::run(|| {
        let metas = session::sessions_for(prefix, origin)?;
        let mut found = None;
        for meta in metas.as_array().into_iter().flatten() {
            let sid = meta["session_id"]
                .as_str()
                .ok_or("verification_source_identity_mismatch")?;
            // Only this namespace can contain a local verification journal.
            if validate_id(sid).is_err() {
                continue;
            }
            let source = session::read_for_feedback(prefix, sid)?;
            let rows = source["events"]
                .as_array()
                .ok_or("verification_source_unavailable")?;
            if !rows.iter().any(|e| {
                e["kind"] == KIND
                    && e["action"] == "submit"
                    && e["payload"]["work_id"] == work
                    && e["payload"]["request"]["request_id"] == request_id
            }) {
                continue;
            }
            let rows = records(prefix, sid)?;
            registration_reference(sid, &rows, origin, work)?
                .ok_or("verification_source_identity_mismatch")?;
            if found.as_deref().is_some_and(|prior| prior != sid) {
                return Err("verification_request_conflict".into());
            }
            found = Some(sid.to_owned());
        }
        Ok(found)
    })
}

fn validate_records(sid: &str, rows: &[Value]) -> Result<(), String> {
    validate_id(sid)?;
    for row in rows.iter().filter(|row| row["kind"] == KIND) {
        let original = json!({"kind":row["kind"],"schema":row["schema"],
            "action":row["action"],"payload":row["payload"],"request_id":row["request_id"]});
        if row["schema"] != SCHEMA || row["request_sha256"] != events::digest(&original) {
            return Err("verification_control_digest_mismatch".into());
        }
    }
    Ok(())
}

/// Registration retains the existing request identity; this is a read-only
/// qualification of its original journal, never a launch or terminal reducer.
pub(crate) fn registration_reference(
    sid: &str,
    rows: &[Value],
    workspace: &str,
    work_id: &str,
) -> Result<Option<Value>, String> {
    if !rows.iter().any(|e| e["kind"] == KIND) {
        return Ok(None);
    }
    validate_records(sid, rows)?;
    let submit = registration(rows)?;
    let payload = &submit["payload"];
    if payload["work_id"] != work_id {
        return Ok(None);
    }
    let original_workspace = payload["workspace"]
        .as_str()
        .ok_or("verification_source_identity_mismatch")?;
    if original_workspace != workspace
        && events::world(Path::new(original_workspace))?.to_str() != Some(workspace)
    {
        return Err("verification_source_identity_mismatch".into());
    }
    let request_id = payload["request"]["request_id"]
        .as_str()
        .filter(|id| crate::public_verification::valid_request_id(id))
        .ok_or("verification_submission_invalid")?;
    let identity_workspace = match payload.get("identity_workspace") {
        None => original_workspace,
        Some(Value::String(s)) if Path::new(s).is_absolute() => s,
        _ => return Err("verification_source_identity_mismatch".into()),
    };
    let digest = events::digest(&json!([identity_workspace, work_id, request_id]));
    if sid != format!("mcp-{}", &digest[7..39])
        || !payload["request"].is_object()
        || !payload["execution"].is_object()
        || payload["request"]["workspace"] != original_workspace
        || payload["execution"]["workspace"] != original_workspace
    {
        return Err("verification_source_identity_mismatch".into());
    }
    for event in rows.iter().filter(|e| events::is_execution(e)) {
        if event["work_id"] != work_id
            || event["cord_verification"]["execution_id"] != sid
            || event["cord_verification"]["observation_id"] != sid
        {
            return Err("verification_result_identity_mismatch".into());
        }
    }
    Ok(Some(
        json!({"session":sid,"submission_sha256":submit["request_sha256"],
        "workspace":original_workspace,"work_id":work_id}),
    ))
}
fn registration(rows: &[Value]) -> Result<&Value, String> {
    let mut found = rows
        .iter()
        .filter(|e| e["kind"] == KIND && e["action"] == "submit");
    let first = found.next().ok_or("verification_submission_missing")?;
    if found.next().is_some() || first["schema"] != SCHEMA {
        return Err("verification_submission_invalid".into());
    }
    Ok(first)
}
fn control(
    prefix: &Path,
    sid: &str,
    action: &str,
    payload: Value,
    now: &str,
) -> Result<bool, String> {
    let mut event = json!({"kind":KIND,"schema":SCHEMA,"action":action,"payload":payload,
        "request_id":format!("local-verification:{action}")});
    // Wall time is not part of request identity: retries remain idempotent.
    event["request_sha256"] = json!(events::digest(&event));
    Ok(session::record_once(prefix, sid, &event, now)? == true)
}
pub(crate) fn cancelled(prefix: &Path, sid: &str) -> Result<bool, String> {
    Ok(records(prefix, sid)?
        .iter()
        .any(|e| e["kind"] == KIND && e["action"] == "cancel"))
}
fn next_call(sid: &str, submit: &Value) -> Value {
    json!({"operation":"query", "execution_id":sid,
        "workspace":submit["payload"]["workspace"], "work_id":submit["payload"]["work_id"]})
}
fn projection(prefix: &Path, sid: &str) -> Result<Value, String> {
    let rows = records(prefix, sid)?;
    let submit = registration(&rows)?;
    let next = next_call(sid, submit);
    if let Some(event) = rows.iter().find(|e| events::is_execution(e)) {
        if event["work_id"] != submit["payload"]["work_id"]
            || event["cord_verification"]["execution_id"] != sid
            || event["cord_verification"]["observation_id"] != sid
        {
            return Err("verification_result_identity_mismatch".into());
        }
        let mut receipt = events::event_facts(event);
        receipt["kind"] = json!(crate::verify_record::KIND);
        receipt["output_tail"] = event["output_tail"].clone();
        receipt["recording"] = json!({"schema":events::SCHEMA,
            "source":"cord_mcp","status":"recorded", "work_id":event["work_id"],
            "observation_id":sid,"execution_id":sid,"event_ref":events::event_reference(sid,event)});
        receipt["facts_sha256"] = json!(events::facts_digest(&receipt));
        receipt["continuation"] = json!({"execution_id":sid,"execution_complete":true,"next_call":next,
            "cancel_requested":rows.iter().any(|e| e["kind"] == KIND && e["action"] == "cancel")});
        events::resolve(
            prefix,
            submit["payload"]["workspace"]
                .as_str()
                .ok_or("missing workspace")?,
            &receipt,
        )?;
        return Ok(receipt);
    }
    let failure = rows
        .iter()
        .find(|e| e["kind"] == KIND && e["action"] == "unavailable");
    let claimed = rows
        .iter()
        .any(|e| e["kind"] == KIND && e["action"] == "worker_claim");
    // A spawn error describes one launch attempt, not the outcome of another
    // concurrent launcher. Older records used executed:false for that error;
    // keep the journal immutable but do not repeat that request-wide claim.
    let spawn_failed = failure.is_some_and(|e| {
        e["payload"]["stage"] == "worker_spawn" || e["payload"]["executed"] == false
    });
    let reason = failure.map(|e| {
        let mut payload = e["payload"].clone();
        if spawn_failed {
            if let Some(fields) = payload.as_object_mut() {
                fields.remove("executed");
                fields.insert("stage".into(), json!("worker_spawn"));
                fields.insert("execution_outcome".into(), json!("unconfirmed"));
            }
        }
        payload
    });
    Ok(json!({"result":"inconclusive", "continuation":{
        "execution_id":sid,"execution_complete":false,
        "status":if claimed && spawn_failed {"result_unconfirmed"} else if failure.is_some() {"unavailable"} else if claimed {"result_unconfirmed"} else {"accepted"},
        "reason":reason,
        "cancel_requested":rows.iter().any(|e| e["kind"] == KIND && e["action"] == "cancel"),
        "next_call":next,
        "notice":"No native result yet: the worker may still run or its outcome may be lost. Query this handle; inspect the source before deciding to run again. Transport timeout does not authorize replay."}}))
}

pub(crate) fn submit(
    context: &verification::Context<'_>,
    args: &Map<String, Value>,
    task: Option<&TaskContext>,
    basis: Option<&Value>,
    conditions: Option<&Value>,
) -> Result<Value, String> {
    let prefix = context
        .prefix
        .ok_or("local submit requires a stored task")?;
    let workspace = crate::input::workspace_of(context.workspace, args)?;
    let selected;
    let task = if let Some(t) = task {
        t
    } else {
        selected = TaskContext::select(
            prefix,
            &workspace,
            args.get("work_id").and_then(Value::as_str),
        )?;
        &selected
    };
    task.require_active(prefix)?;
    task.require_resource(&workspace)?;
    let request_id = args
        .get("request_id")
        .and_then(Value::as_str)
        .filter(|id| crate::public_verification::valid_request_id(id))
        .ok_or("local submit requires a stable request_id")?;
    let workspace = std::fs::canonicalize(&workspace).map_err(|e| e.to_string())?;
    let snapshot = task.snapshot(prefix)?;
    let origin =
        crate::checkpoint_store::repo_task::resolver::request_origin(prefix, &snapshot["capsule"])?;
    // The origin is read from a checked registration proof, never accepted
    // from tool arguments. Preserve old ids and use one namespace at A and B.
    let identity_workspace = origin.as_deref().map(Path::new).unwrap_or(&workspace);
    let digest = events::digest(&json!([identity_workspace, task.work_id, request_id]));
    let sid = match origin.as_deref() {
        Some(origin) => prior_request(prefix, origin, &task.work_id, request_id)?
            .unwrap_or_else(|| format!("mcp-{}", &digest[7..39])),
        None => format!("mcp-{}", &digest[7..39]),
    };
    let mut original = args.clone();
    original.insert("workspace".into(), json!(workspace));
    original.remove("work_id");
    // Freeze the requested command and task conditions. The worker rechecks
    // them before launch, then the existing verifier checks the whole window.
    let mut execution = original.clone();
    execution.insert("operation".into(), json!("wait"));
    execution.insert("fresh".into(), json!(true));
    if let Some(id) = &task.storage_work_id {
        execution.insert("work_id".into(), json!(id));
    }
    let basis = basis.ok_or("local submit requires a verifiable basis")?;
    execution.insert("expected_basis".into(), basis.clone());
    if let Some(c) = conditions {
        execution.insert("expected_conditions".into(), c["conditions_sha256"].clone());
    }
    let native = crate::mcp::self_digest().ok_or("verification_worker_identity_unavailable")?;
    if std::env::var(crate::mcp::STARTUP_DIGEST_ENV)
        .ok()
        .is_some_and(|expected| expected != native)
    {
        return Err("verification_worker_generation_changed".into());
    }
    let mut payload = json!({"native_sha256":native,"workspace":workspace,"work_id":task.work_id,
        "request":original,"execution":execution});
    if let Some(origin) = origin {
        payload["identity_workspace"] = json!(origin);
    }
    if let Some(rows) = prior_records(prefix, &sid)? {
        if let Ok(old) = registration(&rows) {
            if old["payload"]["request"] != payload["request"]
                || old["payload"]["work_id"] != task.work_id
            {
                return Err("verification_request_conflict".into());
            }
        }
    }
    let world = events::world(&workspace)?;
    session::open_once(
        prefix,
        &sid,
        world.to_str().ok_or("non-UTF8 workspace")?,
        &(context.now)(),
    )?;
    // Read a prior immutable request before considering current basis. A new
    // basis must not rewrite that request or launch a second execution.
    let rows = records(prefix, &sid)?;
    if let Ok(old) = registration(&rows) {
        if old["payload"]["request"] != payload["request"]
            || old["payload"]["work_id"] != task.work_id
        {
            return Err("verification_request_conflict".into());
        }
        // The accepted-to-spawn window: a submitter that died after the
        // request was recorded leaves it unclaimed. Resubmitting it launches
        // a worker again; the claim is inserted once, so at most one runs.
        if unclaimed(&rows) {
            launch(prefix, &sid, &(context.now)(), || {
                spawn(prefix, &sid, &workspace)
            })?;
        }
        return projection(prefix, &sid);
    }
    let inserted = control(prefix, &sid, "submit", payload, &(context.now)())?;
    if inserted {
        launch(prefix, &sid, &(context.now)(), || {
            spawn(prefix, &sid, &workspace)
        })?;
    }
    projection(prefix, &sid)
}

/// Accepted, with no worker claim, recorded failure or native result.
fn unclaimed(rows: &[Value]) -> bool {
    !rows.iter().any(|e| {
        events::is_execution(e)
            || (e["kind"] == KIND
                && matches!(e["action"].as_str(), Some("worker_claim" | "unavailable")))
    })
}

/// Start one worker; failure does not establish the request's execution outcome.
fn launch(
    prefix: &Path,
    sid: &str,
    now: &str,
    start: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    if let Err(error) = start() {
        control(
            prefix,
            sid,
            "unavailable",
            json!({"reason":error,"stage":"worker_spawn","execution_outcome":"unconfirmed"}),
            now,
        )?;
    }
    Ok(())
}

fn spawn(prefix: &Path, sid: &str, workspace: &Path) -> Result<(), String> {
    let executable = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut child = Command::new(executable)
        .args([
            "--prefix",
            prefix.to_str().ok_or("non-UTF8 prefix")?,
            "verification-worker",
            "--session",
            sid,
        ])
        .current_dir(workspace)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| e.to_string())?;
    // Reap while this process lives; exiting the MCP process does not
    // cancel this independent native worker or its owned command group.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

pub fn query(
    context: &verification::Context<'_>,
    args: &Map<String, Value>,
    bound: Option<&TaskContext>,
) -> Result<Value, String> {
    let prefix = context
        .prefix
        .ok_or("stateless verification has no continuation")?;
    let sid = args
        .get("execution_id")
        .and_then(Value::as_str)
        .ok_or("missing execution_id")?;
    let rows = records(prefix, sid)?;
    let submit = registration(&rows)?;
    let work = submit["payload"]["work_id"]
        .as_str()
        .ok_or("missing frozen task")?;
    let requested = args
        .get("work_id")
        .and_then(Value::as_str)
        .or_else(|| bound.map(|b| b.work_id.as_str()));
    if requested != Some(work) || bound.is_some_and(|b| b.work_id != work) {
        return Err("verification_task_scope_mismatch".into());
    }
    let ws = crate::input::workspace_of(context.workspace, args)?;
    let ws = std::fs::canonicalize(ws).map_err(|e| e.to_string())?;
    if json!(ws) != submit["payload"]["workspace"] {
        return Err("verification_workspace_scope_mismatch".into());
    }
    if args.get("operation").and_then(Value::as_str) == Some("cancel")
        && !rows.iter().any(events::is_execution)
    {
        control(prefix, sid, "cancel", json!({}), &(context.now)())?;
    }
    projection(prefix, sid)
}

/// Automation entry for one accepted local request. Public callers cannot
/// supply a command or bypass admission here; the existing source owns it.
pub fn worker(prefix: &Path, sid: &str, now: fn() -> String) -> Result<(), String> {
    let rows = records(prefix, sid)?;
    let submit = registration(&rows)?.clone();
    if !control(prefix, sid, "worker_claim", json!({}), &now())? {
        return Ok(());
    }
    let result = (|| -> Result<(), String> {
        let payload = &submit["payload"];
        if crate::mcp::self_digest().as_deref() != payload["native_sha256"].as_str() {
            return Err("verification_worker_generation_changed".into());
        }
        let ws = Path::new(payload["workspace"].as_str().ok_or("missing workspace")?);
        let task = TaskContext::select(prefix, ws, payload["work_id"].as_str())?;
        let args = payload["execution"]
            .as_object()
            .ok_or("missing execution request")?;
        let outcome = verification::execute_worker(
            &verification::Context {
                prefix: Some(prefix),
                workspace: ws,
                now,
            },
            args,
            &task,
            sid,
        )?;
        if outcome.receipt["recording"]["status"] != "recorded" {
            return Err(format!(
                "native result not recorded: {}",
                outcome.receipt["recording"]
            ));
        }
        Ok(())
    })();
    if let Err(error) = result {
        control(
            prefix,
            sid,
            "unavailable",
            json!({"reason":error,"execution_outcome":"unconfirmed"}),
            &now(),
        )?;
        session::end(prefix, sid, "stopped", &now())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fixture(std::path::PathBuf, String);
    impl Fixture {
        fn new() -> Self {
            let sid = events::source_id().unwrap();
            let root = std::env::temp_dir().join(format!("local-verification-{}", sid));
            std::fs::create_dir(&root).unwrap();
            session::open_once(&root, &sid, root.to_str().unwrap(), "1").unwrap();
            control(
                &root,
                &sid,
                "submit",
                json!({"workspace":root,"work_id":"work-fixture",
                "native_sha256":"different", "request":{},"execution":{}}),
                "1",
            )
            .unwrap();
            Self(root, sid)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    /// A session root of its own, removed when the test ends however it ends.
    struct Root(std::path::PathBuf);
    impl Root {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "local-verification-{}",
                events::source_id().unwrap()
            ));
            std::fs::create_dir(&root).unwrap();
            Self(root)
        }
    }
    impl Drop for Root {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn registration_rows() -> (String, Vec<Value>) {
        let request = "registration-fixture";
        let digest = events::digest(&json!(["/workspace", "work-fixture", request]));
        let sid = format!("mcp-{}", &digest[7..39]);
        let mut submit = json!({"kind":KIND,"schema":SCHEMA,"action":"submit",
            "request_id":"local-verification:submit","payload":{"workspace":"/workspace","work_id":"work-fixture",
            "request":{"request_id":request,"workspace":"/workspace","command":"check-original"},
            "execution":{"workspace":"/workspace","command":"check-original"}}});
        submit["request_sha256"] = json!(events::digest(&submit));
        (sid, vec![submit])
    }
    #[test]
    fn registration_retains_unclaimed_claimed_and_cancelled_request_without_replay() {
        let (sid, mut rows) = registration_rows();
        let expected = registration_reference(&sid, &rows, "/workspace", "work-fixture")
            .unwrap()
            .unwrap();
        for action in ["worker_claim", "cancel"] {
            let mut e = json!({"kind":KIND,"schema":SCHEMA,"action":action,"request_id":format!("local-verification:{action}"),"payload":{}});
            e["request_sha256"] = json!(events::digest(&e));
            rows.push(e);
            let before = rows.clone();
            assert_eq!(
                registration_reference(&sid, &rows, "/workspace", "work-fixture").unwrap(),
                Some(expected.clone())
            );
            assert_eq!(rows, before);
        }
        assert!(registration_reference(&sid, &rows, "/workspace", "another")
            .unwrap()
            .is_none());
    }
    #[test]
    fn registration_keeps_worker_subdirectory_instead_of_rebinding_to_repo_root() {
        let f = Fixture::new();
        let ws = std::fs::canonicalize(&f.0).unwrap();
        assert!(Command::new("git")
            .args(["init", "-q"])
            .current_dir(&ws)
            .status()
            .unwrap()
            .success());
        let sub = ws.join("sub");
        std::fs::create_dir(&sub).unwrap();
        let (_, mut rows) = registration_rows();
        rows[0]["payload"]["workspace"] = json!(sub);
        rows[0]["payload"]["request"]["workspace"] = json!(sub);
        rows[0]["payload"]["execution"]["workspace"] = json!(sub);
        rows[0].as_object_mut().unwrap().remove("request_sha256");
        rows[0]["request_sha256"] = json!(events::digest(&rows[0]));
        let digest = events::digest(&json!([sub, "work-fixture", "registration-fixture"]));
        let sid = format!("mcp-{}", &digest[7..39]);
        let before = rows.clone();
        let reference = registration_reference(&sid, &rows, ws.to_str().unwrap(), "work-fixture")
            .unwrap()
            .unwrap();
        assert_eq!(reference["workspace"], json!(sub));
        assert_eq!(rows, before);
    }
    #[test]
    fn registration_worker_request_digest_and_original_location_are_mandatory() {
        let (sid, rows) = registration_rows();
        let mut bad = rows.clone();
        bad[0]["payload"]["execution"]["command"] = json!("changed");
        assert_eq!(
            registration_reference(&sid, &bad, "/workspace", "work-fixture").unwrap_err(),
            "verification_control_digest_mismatch"
        );
        let mut bad = rows.clone();
        bad[0]["payload"]["execution"]["workspace"] = json!("/other");
        bad[0].as_object_mut().unwrap().remove("request_sha256");
        bad[0]["request_sha256"] = json!(events::digest(&bad[0]));
        assert_eq!(
            registration_reference(&sid, &bad, "/workspace", "work-fixture").unwrap_err(),
            "verification_source_identity_mismatch"
        );
        assert_eq!(
            registration_reference(
                &format!("mcp-{}", "0".repeat(32)),
                &rows,
                "/workspace",
                "work-fixture"
            )
            .unwrap_err(),
            "verification_source_identity_mismatch"
        );
        let mut duplicate = rows.clone();
        duplicate.extend(rows);
        assert_eq!(
            registration_reference(&sid, &duplicate, "/workspace", "work-fixture").unwrap_err(),
            "verification_submission_invalid"
        );
    }

    #[test]
    fn repository_request_namespace_does_not_retarget_original_execution() {
        let (sid, mut rows) = registration_rows();
        rows[0]["payload"]["identity_workspace"] = json!("/workspace");
        for field in ["request", "execution"] {
            rows[0]["payload"][field]["workspace"] = json!("/peer");
        }
        rows[0]["payload"]["workspace"] = json!("/peer");
        rows[0].as_object_mut().unwrap().remove("request_sha256");
        rows[0]["request_sha256"] = json!(events::digest(&rows[0]));
        let original = rows.clone();
        let r = registration_reference(&sid, &rows, "/peer", "work-fixture")
            .unwrap()
            .unwrap();
        assert_eq!(r["workspace"], "/peer");
        assert_eq!(rows, original);
        rows[0]["payload"]["identity_workspace"] = json!("relative");
        rows[0].as_object_mut().unwrap().remove("request_sha256");
        rows[0]["request_sha256"] = json!(events::digest(&rows[0]));
        assert_eq!(
            registration_reference(&sid, &rows, "/peer", "work-fixture").unwrap_err(),
            "verification_source_identity_mismatch"
        );
    }
    #[test]
    fn concurrent_claim_is_inserted_once_and_source_is_not_reopened() {
        let f = Fixture::new();
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let root = f.0.clone();
                let sid = f.1.clone();
                std::thread::spawn(move || {
                    control(&root, &sid, "worker_claim", json!({}), "2").unwrap()
                })
            })
            .collect();
        assert_eq!(
            handles
                .into_iter()
                .filter_map(|h| h.join().ok())
                .filter(|x| *x)
                .count(),
            1
        );
        session::end(&f.0, &f.1, "stopped", "3").unwrap();
        let before = records(&f.0, &f.1).unwrap();
        session::open_once(&f.0, &f.1, f.0.to_str().unwrap(), "4").unwrap();
        assert_eq!(records(&f.0, &f.1).unwrap(), before);
        assert!(control(&f.0, &f.1, "worker_claim", json!({"different":true}), "5").is_err());
    }
    fn bare_directory(root: &Path, sid: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let directory = root.join("sessions").join(sid);
        std::fs::create_dir_all(&directory).unwrap();
        for d in [root.join("sessions"), directory.clone()] {
            std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        directory
    }
    #[test]
    fn a_directory_nothing_was_written_to_is_not_a_prior_request() {
        let sid = events::source_id().unwrap();
        let kept = Root::new();
        let root = kept.0.clone();
        assert_eq!(prior_records(&root, &sid).unwrap(), None);
        bare_directory(&root, &sid);
        // What the submitter used to be told while the other one was opening.
        assert!(records(&root, &sid)
            .unwrap_err()
            .contains("session events missing"));
        assert_eq!(prior_records(&root, &sid).unwrap(), None);
        // The opener is not disturbed by the look, and its source is then read.
        session::open_once(&root, &sid, root.to_str().unwrap(), "1").unwrap();
        assert_eq!(prior_records(&root, &sid).unwrap().unwrap().len(), 1);
        std::fs::remove_dir_all(&root).unwrap();
    }
    #[test]
    fn a_written_source_is_still_read_strictly() {
        let f = Fixture::new();
        assert_eq!(
            prior_records(&f.0, &f.1).unwrap().unwrap(),
            records(&f.0, &f.1).unwrap()
        );
        // The opener stopped between its two writes: its own start event and
        // no metadata. The metadata is rebuilt from that event and the source
        // is read; the request is then recorded as on any other opening.
        let own = events::source_id().unwrap();
        session::open_once(&f.0, &own, f.0.to_str().unwrap(), "1").unwrap();
        std::fs::remove_file(f.0.join("sessions").join(&own).join("meta.json")).unwrap();
        assert_eq!(prior_records(&f.0, &own).unwrap().unwrap().len(), 1);
        // Another session's history under this name is refused for whose it is.
        let other = events::source_id().unwrap();
        let directory = bare_directory(&f.0, &other);
        std::fs::copy(
            f.0.join("sessions").join(&f.1).join("events.jsonl"),
            directory.join("events.jsonl"),
        )
        .unwrap();
        let refused = prior_records(&f.0, &other).unwrap_err();
        assert!(!refused.contains("events missing"), "{refused}");
        // Metadata without history is not a source being opened.
        let third = events::source_id().unwrap();
        let directory = bare_directory(&f.0, &third);
        std::fs::copy(
            f.0.join("sessions").join(&f.1).join("meta.json"),
            directory.join("meta.json"),
        )
        .unwrap();
        assert!(prior_records(&f.0, &third).is_err());
    }
    #[test]
    fn a_look_during_an_opening_never_reports_a_damaged_source() {
        let kept = Root::new();
        let root = kept.0.clone();
        for _ in 0..200 {
            let sid = events::source_id().unwrap();
            std::thread::scope(|scope| {
                let opener =
                    scope.spawn(|| session::open_once(&root, &sid, root.to_str().unwrap(), "1"));
                while !opener.is_finished() {
                    let seen = prior_records(&root, &sid).unwrap();
                    assert!(seen.as_ref().is_none_or(|rows| rows.len() == 1), "{seen:?}");
                    std::thread::yield_now();
                }
                opener.join().unwrap().unwrap();
            });
            assert_eq!(prior_records(&root, &sid).unwrap().unwrap().len(), 1);
        }
    }
    #[test]
    fn missing_outcome_is_unknown_and_failed_admission_is_never_reexecuted() {
        let f = Fixture::new();
        let initial = projection(&f.0, &f.1).unwrap();
        assert_eq!(initial["result"], "inconclusive");
        assert_eq!(initial["continuation"]["execution_complete"], false);
        worker(&f.0, &f.1, || "2".into()).unwrap();
        let failed = projection(&f.0, &f.1).unwrap();
        assert_eq!(failed["continuation"]["status"], "unavailable");
        assert!(failed["exit_code"].is_null());
        let before = records(&f.0, &f.1).unwrap();
        worker(&f.0, &f.1, || "3".into()).unwrap();
        assert_eq!(records(&f.0, &f.1).unwrap(), before);
    }
    #[test]
    fn only_an_unclaimed_request_is_relaunched() {
        let f = Fixture::new();
        assert!(unclaimed(&records(&f.0, &f.1).unwrap()));
        // A cancellation intent alone does not finish it: the relaunched
        // worker still claims it and records the refused run.
        control(&f.0, &f.1, "cancel", json!({}), "2").unwrap();
        assert!(unclaimed(&records(&f.0, &f.1).unwrap()));
        let mut started = 0;
        launch(&f.0, &f.1, "3", || {
            started += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(started, 1);
        assert!(unclaimed(&records(&f.0, &f.1).unwrap()));
        control(&f.0, &f.1, "worker_claim", json!({}), "4").unwrap();
        assert!(!unclaimed(&records(&f.0, &f.1).unwrap()));
    }

    #[test]
    fn a_failed_relaunch_is_recorded_and_ends_relaunching() {
        let f = Fixture::new();
        launch(&f.0, &f.1, "2", || Err("no executable".into())).unwrap();
        let rows = records(&f.0, &f.1).unwrap();
        assert!(!unclaimed(&rows));
        assert!(rows.iter().any(|e| e["action"] == "unavailable"
            && e["payload"]["stage"] == "worker_spawn"
            && e["payload"]["execution_outcome"] == "unconfirmed"
            && e["payload"].get("executed").is_none()));
        assert_eq!(
            projection(&f.0, &f.1).unwrap()["continuation"]["status"],
            "unavailable"
        );
    }

    #[test]
    fn concurrent_spawn_failure_cannot_hide_a_later_claim() {
        let f = Fixture::new();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let root = f.0.clone();
        let sid = f.1.clone();
        let other = std::thread::spawn(move || {
            assert!(unclaimed(&records(&root, &sid).unwrap()));
            launch(&root, &sid, "2", || {
                ready_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                assert!(control(&root, &sid, "worker_claim", json!({}), "4").unwrap());
                Ok(())
            })
            .unwrap();
        });
        ready_rx.recv().unwrap();
        launch(&f.0, &f.1, "3", || Err("spawn resource limit".into())).unwrap();
        let waiting = projection(&f.0, &f.1).unwrap();
        assert_eq!(waiting["continuation"]["status"], "unavailable");
        assert_eq!(
            waiting["continuation"]["reason"]["execution_outcome"],
            "unconfirmed"
        );
        assert!(waiting["continuation"]["reason"].get("executed").is_none());
        release_tx.send(()).unwrap();
        other.join().unwrap();
        let claimed = projection(&f.0, &f.1).unwrap();
        assert_eq!(claimed["continuation"]["status"], "result_unconfirmed");
        assert_eq!(claimed["continuation"]["execution_complete"], false);
        assert!(claimed["continuation"]["reason"].get("executed").is_none());
        assert!(!unclaimed(&records(&f.0, &f.1).unwrap()));
    }

    #[test]
    fn spawn_failure_after_a_claim_is_only_an_attempt_error() {
        let f = Fixture::new();
        control(&f.0, &f.1, "worker_claim", json!({}), "2").unwrap();
        launch(&f.0, &f.1, "3", || Err("another launch failed".into())).unwrap();
        let view = projection(&f.0, &f.1).unwrap();
        assert_eq!(view["continuation"]["status"], "result_unconfirmed");
        assert_eq!(view["continuation"]["reason"]["stage"], "worker_spawn");
        assert!(view["continuation"]["reason"].get("executed").is_none());
    }

    #[test]
    fn legacy_spawn_failure_is_projected_conservatively_without_rewriting() {
        let f = Fixture::new();
        control(
            &f.0,
            &f.1,
            "unavailable",
            json!({"reason":"old spawn failure","executed":false}),
            "2",
        )
        .unwrap();
        for claimed in [false, true] {
            if claimed {
                control(&f.0, &f.1, "worker_claim", json!({}), "3").unwrap();
            }
            let before = records(&f.0, &f.1).unwrap();
            let view = projection(&f.0, &f.1).unwrap();
            assert_eq!(
                view["continuation"]["status"],
                if claimed {
                    "result_unconfirmed"
                } else {
                    "unavailable"
                }
            );
            assert_eq!(
                view["continuation"]["reason"]["execution_outcome"],
                "unconfirmed"
            );
            assert!(view["continuation"]["reason"].get("executed").is_none());
            assert_eq!(records(&f.0, &f.1).unwrap(), before);
        }
    }

    #[test]
    fn changed_control_body_cannot_reuse_its_stored_digest() {
        let f = Fixture::new();
        let path = f.0.join("sessions").join(&f.1).join("events.jsonl");
        let mut rows: Vec<Value> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let submit = rows
            .iter_mut()
            .find(|row| row["action"] == "submit")
            .unwrap();
        submit["payload"]["request"]["command"] = json!("different");
        let text = rows
            .iter()
            .map(|row| format!("{row}\n"))
            .collect::<String>();
        std::fs::write(path, text).unwrap();
        assert_eq!(
            records(&f.0, &f.1).unwrap_err(),
            "verification_control_digest_mismatch"
        );
        assert!(worker(&f.0, &f.1, || "2".into()).is_err());
    }
}
