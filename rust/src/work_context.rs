//! Current native context for a business guard. No action, phase or task write.
use crate::{
    checkpoint_format, checkpoint_prepare, checkpoint_store, checkpoint_workflow, git_basis,
    work_selection,
};
use serde_json::{json, Map, Value};
use std::path::Path;

pub fn observe(prefix: &Path, args: &Map<String, Value>) -> Result<Value, String> {
    let required = ["workspace", "work_id"];
    if required.iter().any(|key| {
        !args
            .get(*key)
            .is_some_and(|v| v.as_str().is_some_and(|s| !s.is_empty()))
    }) || args.keys().any(|key| {
        !required.contains(&key.as_str())
            && ![
                "workflow_spec",
                "spec_sha256",
                "expected_basis",
                "selection_lock_fd",
                "conditions_sha256",
            ]
            .contains(&key.as_str())
    }) || args.contains_key("workflow_spec") != args.contains_key("spec_sha256")
        || ["workflow_spec", "spec_sha256"].iter().any(|key| {
            args.get(*key)
                .is_some_and(|v| !v.as_str().is_some_and(|s| !s.is_empty()))
        })
        || args.get("expected_basis").is_some_and(|v| !v.is_object())
        || args
            .get("conditions_sha256")
            .is_some_and(|v| !checkpoint_format::valid_digest(v))
        || args.get("selection_lock_fd").is_some_and(|v| {
            !v.as_i64()
                .is_some_and(|fd| (3..=i32::MAX as i64).contains(&fd))
        })
    {
        return Err("work_context_invalid".into());
    }
    let workspace = Path::new(args["workspace"].as_str().unwrap());
    if !workspace.is_absolute() {
        return Err("workspace_must_be_absolute".into());
    }
    let id = work_selection::request_work_id(args)?.ok_or("explicit_task_required")?;
    let work = work_selection::Selection::parse(Some(&id))?;
    checkpoint_prepare::admission(prefix)?;
    let lock = checkpoint_store::read_selection_lock(
        prefix,
        args.get("selection_lock_fd")
            .and_then(Value::as_i64)
            .map(|fd| fd as i32),
    )?;
    let basis = git_basis::identity(workspace)?;
    if args
        .get("expected_basis")
        .is_some_and(|expected| expected != &basis)
    {
        return Err("work_context_basis_mismatch".into());
    }
    let snapshot =
        checkpoint_store::read_selected_snapshot_locked_for_work(prefix, &basis, work, &lock)?
            .ok_or("work_id_unknown")?;
    let capsule = &snapshot["capsule"];
    if capsule["work_id"] != id
        || args
            .get("workflow_spec")
            .is_some_and(|expected| expected != &capsule["workflow"]["spec"])
    {
        return Err("work_context_selection_mismatch".into());
    }
    if let Some(reason) = git_basis::basis_lost(workspace, &capsule["workspace_identity"], &basis)?
    {
        return Err(format!("inheritance_basis_lost:{reason}"));
    }
    let spec_id = capsule["workflow"]["spec"]
        .as_str()
        .ok_or("workflow_not_selected")?;
    let spec = checkpoint_workflow::load_spec_bound(prefix, spec_id)?
        .ok_or("workflow_spec_unavailable")?;
    if args
        .get("spec_sha256")
        .is_some_and(|expected| expected != &spec.1)
    {
        return Err("work_context_spec_mismatch".into());
    }
    // These are the explicitly declared action dependencies. Progress and open
    // obligations do not invalidate a legal repair or create completion rights.
    let conditions = condition_digest(&id, spec_id, &spec.1, &capsule["fields"])?;
    if args
        .get("conditions_sha256")
        .is_some_and(|expected| expected.as_str() != conditions.as_deref())
    {
        return Err("work_context_conditions_mismatch".into());
    }
    if git_basis::identity(workspace)? != basis
        || checkpoint_store::read_selected_snapshot_locked_for_work(prefix, &basis, work, &lock)?
            .as_ref()
            != Some(&snapshot)
        || checkpoint_workflow::load_spec_bound(prefix, spec_id)?.as_ref() != Some(&spec)
    {
        return Err("work_context_changed".into());
    }
    Ok(
        json!({"result":"pass", "read_only":true, "native_effect":"not_run",
        "work_id":id, "capsule_sha256":snapshot["digest"], "workflow_spec":spec_id,
        "spec_sha256":spec.1, "basis":basis, "conditions_sha256": conditions,
        "selection_lock_retained": args.contains_key("selection_lock_fd")}),
    )
}

/// One condition vocabulary for action guards, verification and completion.
pub(crate) fn condition_digest(
    id: &str,
    spec_id: &str,
    spec_sha: &str,
    fields: &Value,
) -> Result<Option<String>, String> {
    if !["objective", "constraints"]
        .iter()
        .all(|k| fields[*k]["state"] == "known")
    {
        return Ok(None);
    }
    Ok(Some(checkpoint_format::digest(
        &serde_json::to_vec(&json!({
            "work_id":id, "workflow_spec":spec_id, "spec_sha256":spec_sha,
            "objective":fields["objective"]["value"], "constraints":fields["constraints"]["value"],
        }))
        .map_err(|e| e.to_string())?,
    )))
}

pub(crate) fn required_conditions(
    prefix: &Path,
    spec: &Value,
    fields: &Value,
    work: work_selection::Selection<'_>,
) -> Result<Value, String> {
    if spec.get("requirements").is_none() {
        return Ok(Value::Null);
    }
    let id = spec["id"].as_str().ok_or("workflow_spec_invalid")?;
    let bound =
        checkpoint_workflow::load_spec_bound(prefix, id)?.ok_or("workflow_spec_unavailable")?;
    if &bound.0 != spec {
        return Err("workflow_spec_changed".into());
    }
    Ok(json!(condition_digest(
        work.id().unwrap_or(""),
        id,
        &bound.1,
        fields
    )?
    .unwrap_or_else(|| "conditions_unavailable".into())))
}

/// Opt-in contracts bind verification; legacy contracts retain their semantics.
pub(crate) fn verification_context(
    prefix: &Path,
    workspace: &Path,
    work: work_selection::Selection<'_>,
) -> Result<Option<Value>, String> {
    if work.id().is_none() {
        return Ok(None);
    }
    let basis = git_basis::identity(workspace)?;
    let Some(snapshot) =
        checkpoint_store::read_selected_snapshot_readonly_for_work(prefix, &basis, work)?
    else {
        return Ok(None);
    };
    let capsule = &snapshot["capsule"];
    let Some(id) = capsule["workflow"]["spec"].as_str() else {
        return Ok(None);
    };
    let spec =
        checkpoint_workflow::load_spec_bound(prefix, id)?.ok_or("workflow_spec_unavailable")?;
    if spec.0.get("requirements").is_none() {
        return Ok(None);
    }
    if git_basis::basis_lost(workspace, &capsule["workspace_identity"], &basis)?.is_some() {
        return Err("verification_conditions_basis_lost".into());
    }
    let conditions = condition_digest(work.id().unwrap(), id, &spec.1, &capsule["fields"])?
        .ok_or("verification_conditions_unknown")?;
    Ok(Some(
        json!({"capsule_sha256":snapshot["digest"], "work_id":work.id(),
        "workflow_spec":id,"spec_sha256":spec.1,"conditions_sha256":conditions}),
    ))
}

/// Inspect only the execution window, not all task history. A broken/long
/// lineage is unknown, never a stable condition. No lock spans arbitrary tools.
pub(crate) fn verification_window(
    prefix: &Path,
    workspace: &Path,
    work: work_selection::Selection<'_>,
    before: &Value,
) -> Result<bool, String> {
    let Some(after) = verification_context(prefix, workspace, work)? else {
        return Ok(false);
    };
    if [
        "work_id",
        "workflow_spec",
        "spec_sha256",
        "conditions_sha256",
    ]
    .iter()
    .any(|k| before[*k] != after[*k])
    {
        return Ok(false);
    }
    let mut digest = after["capsule_sha256"]
        .as_str()
        .ok_or("capsule_digest_missing")?
        .to_owned();
    let mut bytes = 0;
    for _ in 0..64 {
        if Some(digest.as_str()) == before["capsule_sha256"].as_str() {
            return Ok(true);
        }
        let capsule = checkpoint_store::read_verified_digest(prefix, &digest)?;
        bytes += serde_json::to_vec(&capsule)
            .map_err(|e| e.to_string())?
            .len();
        if bytes > 512 * 1024
            || capsule["work_id"] != before["work_id"]
            || capsule["workflow"]["spec"] != before["workflow_spec"]
            || !matches!(capsule["lineage"]["kind"].as_str(), Some("resume" | "join"))
            || condition_digest(
                work.id().unwrap_or(""),
                before["workflow_spec"].as_str().unwrap_or(""),
                before["spec_sha256"].as_str().unwrap_or(""),
                &capsule["fields"],
            )?
            .as_deref()
                != before["conditions_sha256"].as_str()
        {
            return Ok(false);
        }
        digest = capsule["lineage"]["parent_capsule_sha256"]
            .as_str()
            .ok_or("verification_window_disconnected")?
            .to_owned();
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::fd::AsRawFd,
        os::unix::fs::{symlink, PermissionsExt},
        process::Command,
    };

    #[test]
    fn work_context_publication_worker() {
        let Ok(raw) = std::env::var("CORD_CONTEXT_SAVE") else {
            return;
        };
        let value: Value = serde_json::from_str(&raw).unwrap();
        fs::write(value["started"].as_str().unwrap(), "started").unwrap();
        checkpoint_prepare::save_declared_for_work(
            Path::new(value["prefix"].as_str().unwrap()),
            Path::new(value["workspace"].as_str().unwrap()),
            &serde_json::to_vec(&value["fields"]).unwrap(),
            "2026-10-19T00:00:01Z",
            "fixture",
            work_selection::Selection::parse(value["work_id"].as_str()).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn work_context_process_binding_worker() {
        if std::env::var_os("CORD_CONTEXT_TEST_WORKER").is_none() {
            return;
        }
        let request = json!({"workspace":"/", "work_id":"work-00000000000000000000000000000000"});
        let error = observe(Path::new("/"), request.as_object().unwrap()).unwrap_err();
        assert_eq!(error, "work_id_binding_conflict");
    }

    #[test]
    fn work_context_binds_exact_native_inputs_without_completion_gate() {
        let temp = std::env::temp_dir().join(work_selection::new_id().unwrap());
        fs::create_dir(&temp).unwrap();
        let temp = temp.canonicalize().unwrap();
        let prefix = temp.join("prefix");
        let ws = temp.join("world");
        fs::create_dir_all(prefix.join("bin/workflows")).unwrap();
        fs::set_permissions(&prefix, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            prefix.join("owner"),
            "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\n",
        )
        .unwrap();
        fs::create_dir(&ws).unwrap();
        fs::write(ws.join("data"), "original").unwrap();
        fs::write(
            ws.join("cord-basis.json"),
            json!({"kind":"cord-dataset-manifest",
            "dataset_id":"context-test", "version":"1", "schema_version":"1",
            "files":[{"path":"data", "sha256":null}]})
            .to_string(),
        )
        .unwrap();
        let spec_path = prefix.join("bin/workflows/context-v0.json");
        let spec = json!({"kind":"cord-workflow-spec", "id":"context/v0", "phases":[
            {"name":"work"}, {"name":"finish", "terminal":true,
            "enter":{"unresolved_empty_or_carry_over":true}}]});
        fs::write(&spec_path, format!("{spec}\n")).unwrap();
        let created = checkpoint_prepare::new_task(&prefix, &ws, "2026-10-16T00:00:00Z").unwrap();
        let id = created["work_id"].as_str().unwrap();
        let fields = json!({"objective":"repair", "constraints":["keep latest"], "unresolved":["still open"],
            "stage":"work", "evidenceRefs":[], "next":"repair", "phase":"work", "workflow_spec":"context/v0"});
        let saved = checkpoint_prepare::save_declared_for_work(
            &prefix,
            &ws,
            &serde_json::to_vec(&fields).unwrap(),
            "2026-10-16T00:00:01Z",
            "fixture",
            work_selection::Selection::parse(Some(id)).unwrap(),
        )
        .unwrap();
        let initial = json!({"workspace":ws, "work_id":id});
        let call = |request: &Value| observe(&prefix, request.as_object().unwrap());
        let first = call(&initial).unwrap();
        assert_eq!(first["capsule_sha256"], saved["capsule_sha256"]);
        assert_eq!(first["native_effect"], "not_run");
        assert_eq!(
            first["spec_sha256"],
            crate::checkpoint_format::digest(&fs::read(&spec_path).unwrap())
        );
        let mut request = json!({"workspace":ws, "work_id":id, "workflow_spec":"context/v0",
            "spec_sha256":first["spec_sha256"], "expected_basis":first["basis"],
            "conditions_sha256": first["conditions_sha256"]});
        assert_eq!(call(&request).unwrap(), first);
        let lock_path = prefix.join("workspace-checkpoints/.selection-scope-v1.lock");
        let held_fd = fs::File::open(&lock_path).unwrap();
        let mut window = request.clone();
        window["selection_lock_fd"] = json!(held_fd.as_raw_fd());
        assert_eq!(call(&window).unwrap()["selection_lock_retained"], true);
        let contender = fs::File::open(&lock_path).unwrap();
        assert_eq!(
            unsafe { libc::flock(contender.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            -1
        );
        let started = temp.join("save-started");
        let mut progress = fields.clone();
        progress["stage"] = json!("progress only");
        let mut publication = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "work_context::tests::work_context_publication_worker",
            ])
            .env(
                "CORD_CONTEXT_SAVE",
                json!({"prefix":prefix, "workspace":ws, "fields":progress,
                "work_id":id, "started":started})
                .to_string(),
            )
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !started.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(started.exists());
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(
            publication.try_wait().unwrap().is_none(),
            "save published inside action window"
        );
        drop(held_fd);
        assert!(publication.wait().unwrap().success());
        assert_eq!(
            call(&request).unwrap()["conditions_sha256"],
            first["conditions_sha256"]
        );
        progress["constraints"] = json!(["changed condition"]);
        let save = |fields: &Value| {
            checkpoint_prepare::save_declared_for_work(
                &prefix,
                &ws,
                &serde_json::to_vec(fields).unwrap(),
                "2026-10-19T00:00:02Z",
                "fixture",
                work_selection::Selection::parse(Some(id)).unwrap(),
            )
            .unwrap()
        };
        save(&progress);
        assert_eq!(
            call(&request).unwrap_err(),
            "work_context_conditions_mismatch"
        );
        save(&fields);
        assert!(call(&request).is_ok());
        let wrong_fd = fs::File::open(ws.join("data")).unwrap();
        window["selection_lock_fd"] = json!(wrong_fd.as_raw_fd());
        assert!(call(&window).is_err());
        for (key, value) in [
            ("work_id", json!("work-00000000000000000000000000000000")),
            ("workflow_spec", json!("other/v0")),
            ("spec_sha256", json!("sha256:wrong")),
            ("expected_basis", json!({})),
            ("unexpected", json!(true)),
            ("selection_lock_fd", json!(2)),
            ("selection_lock_fd", json!(i32::MAX)),
            ("conditions_sha256", json!("sha256:wrong")),
        ] {
            let mut bad = request.clone();
            bad[key] = value;
            assert!(call(&bad).is_err(), "{key}");
        }
        for key in ["workflow_spec", "spec_sha256", "work_id"] {
            let mut bad = request.clone();
            bad.as_object_mut().unwrap().remove(key);
            assert!(call(&bad).is_err(), "missing {key}");
        }
        fs::write(ws.join("data"), "legal repair").unwrap();
        assert_eq!(call(&request).unwrap_err(), "work_context_basis_mismatch");
        request.as_object_mut().unwrap().remove("expected_basis");
        assert_ne!(call(&request).unwrap()["basis"], first["basis"]);
        fs::write(&spec_path, format!("{spec}\n\n")).unwrap();
        assert_eq!(call(&request).unwrap_err(), "work_context_spec_mismatch");
        let refreshed = call(&initial).unwrap();
        request["spec_sha256"] = refreshed["spec_sha256"].clone();
        request["conditions_sha256"] = refreshed["conditions_sha256"].clone();
        assert!(call(&request).is_ok());
        let lock = prefix.join("workspace-checkpoints/.selection-scope-v1.lock");
        let held = lock.with_extension("held");
        fs::rename(&lock, &held).unwrap();
        assert!(call(&request).is_err());
        assert!(!lock.exists());
        symlink(&held, &lock).unwrap();
        assert!(call(&request).is_err());
        fs::remove_file(&lock).unwrap();
        fs::rename(&held, &lock).unwrap();
        fs::set_permissions(&lock, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(call(&request).is_err());
        assert_eq!(
            fs::metadata(&lock).unwrap().permissions().mode() & 0o777,
            0o640
        );
        fs::set_permissions(&lock, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "work_context::tests::work_context_process_binding_worker"
            ])
            .env("CORD_CONTEXT_TEST_WORKER", "1")
            .env("CORD_PLG_WORK_ID", "work-ffffffffffffffffffffffffffffffff")
            .status()
            .unwrap()
            .success());
        fs::remove_dir_all(temp).unwrap();
    }
}
