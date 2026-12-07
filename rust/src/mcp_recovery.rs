//! Recovery projections of existing native decisions. No action runs here and
//! no task, phase or verification outcome is changed by a suggested next call.
use super::*;

pub(super) fn client_info(value: &Value) -> Value {
    let valid = |key: &str| {
        value[key]
            .as_str()
            .filter(|v| !v.is_empty() && v.len() <= 128 && !v.chars().any(char::is_control))
    };
    match (valid("name"), valid("version")) {
        (Some(name), Some(version)) => json!({"name":name,"version":version}),
        _ => Value::Null,
    }
}

/// Compatibility evidence for the tested stdio client, not authentication or
/// proof of the surrounding UI. Exact wire strings only: a new version needs
/// its own recovery observation. Unknown clients keep their guarded process.
fn restarts_on_next_call(server: &Server) -> bool {
    server
        .client_info
        .get()
        .is_some_and(|client| client["name"] == "claude-code" && client["version"] == "2.1.309")
}

fn read_call(ws: &Path, work: Selection<'_>) -> Value {
    let mut arguments = json!({"workspace": ws});
    if let Some(id) = work.id() {
        arguments["work_id"] = json!(id);
    }
    json!({"name":"memory_start", "arguments":arguments})
}

fn verify_call(ws: &Path, work: Selection<'_>, id: &str) -> Value {
    let mut call = read_call(ws, work);
    call["name"] = json!("verify");
    call["arguments"]["id"] = json!(id);
    call
}

fn project(result: &mut Value, recovery: Value) {
    let text = format!(
        "{}\nNext call: {}",
        recovery["message"].as_str().unwrap_or(""),
        recovery["next_call"]
    );
    result["structuredContent"]["recovery"] = recovery;
    if let Some(content) = result["content"].as_array_mut() {
        content.insert(0, json!({"type":"text", "text":text}));
    }
}

/// Only refusals before any command/public request ran enter here. Existing
/// save/workflow refusals are already retained by the native save path.
fn refused(
    server: &Server,
    ws: &Path,
    work: Selection<'_>,
    origin: &str,
    reason: &str,
    recovery: Value,
    admitted: Instant,
) -> Value {
    let receipt = checkpoint_ledger::record_unexecuted_refusal(
        &server.prefix,
        ws,
        work,
        origin,
        reason,
        &(server.now)(),
        admitted.elapsed().as_millis() as u64,
    );
    let mut result = json!({"isError":true, "content":[], "structuredContent":receipt});
    project(&mut result, recovery);
    result
}

pub(super) fn binding_refusal(
    server: &Server,
    name: &Value,
    args: &Map<String, Value>,
    admitted: Instant,
) -> Result<Value, Failure> {
    let ws = workspace_of(server, args)?;
    // Resolve without the conflicting argument, never attach this refusal to
    // the task named by that argument and never change the process binding.
    let id = work_selection::process_work_id(None).map_err(Failure::Invalid)?;
    let work = Selection::parse(id.as_deref()).map_err(Failure::Invalid)?;
    let recovery = json!({"reason":"work_id_binding_conflict",
        "message":"This connection is bound to a different task. Read that task before continuing; do not replace or unset the binding to retry this request. No requested operation ran.",
        "next_call":read_call(&ws, work)});
    Ok(refused(
        server,
        &ws,
        work,
        name.as_str().unwrap_or("unknown"),
        "work_id_binding_conflict",
        recovery,
        admitted,
    ))
}

pub(super) fn route_refusal(receipt: Value, refusal: crate::verification::RouteRefusal) -> Value {
    let work = refusal
        .work_id
        .as_deref()
        .map(Selection::Work)
        .unwrap_or(Selection::Default);
    let next = refusal
        .next_call
        .unwrap_or_else(|| read_call(&refusal.workspace, work));
    let mut result = json!({"isError":true, "content":[], "structuredContent":receipt});
    project(
        &mut result,
        json!({
        "reason":"managed_verification_unavailable",
        "message":format!("{}. The next call is only the currently available check, not a substitute for the unavailable obligation. That obligation needs its trusted environment opportunity; do not locate or recreate the isolated checker.", refusal.message),
        "next_call":next}),
    );
    result
}

pub(super) fn save_feedback(ws: &Path, work: Selection<'_>, result: &mut Value) {
    let sc = &result["structuredContent"];
    if sc["reason_class"] == "work_closed" || sc["reason"] == "work_closed" {
        project(
            result,
            json!({"reason":"work_closed",
            "message":"This task is closed. Read its saved result using the same task identity. Do not repeat this save, clear obligations, reopen, or create another task to represent this completion.",
            "next_call":read_call(ws, work)}),
        );
        return;
    }
    let workflow = &sc["workflow"];
    if !truthy(workflow.get("refused")) {
        return;
    }
    let required: Vec<_> = workflow["blocking"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|v| v.strip_prefix("required_verification:"))
        .filter_map(|v| {
            v.split_once(':')
                .map(|(id, reason)| (id.to_owned(), reason.to_owned()))
        })
        .collect();
    let Some((id, reason)) = required.first() else {
        return;
    };
    let mut next = verify_call(ws, work, id);
    let mut message = format!("The continuation was saved, but completion was refused: {id} ({reason}). Run the declared check on the current source, repair any failure, then retry the requested phase. A different check or a claim cannot discharge this obligation.");
    match crate::public_verification::Route::load() {
        Ok(Some(route)) => match route.applies(Some(id)) {
            Err(_) => {
                next = route
                    .available_call(ws, work)
                    .unwrap_or_else(|| read_call(ws, work));
                message = format!("The continuation was saved, but {id} is still required and unavailable in this opportunity. The next call cannot discharge {id}; completion must wait for the trusted environment to open that check. Do not repeat the unavailable request or recreate the isolated checker.");
            }
            Ok(true) if route.available_call(ws, work).is_none() => {
                next = read_call(ws, work);
                message = "The continuation was saved, but the current public route belongs to a different task or workspace. Read this task and ask the environment owner to correct the route; completion remains refused.".into();
            }
            _ => {}
        },
        Err(_) => {
            next = read_call(ws, work);
            message = "The continuation was saved, but the public route is invalid. Read this task; the environment owner must repair the route before managed verification. Do not fall back to a local checker. Completion remains refused.".into();
        }
        Ok(None) => {}
    }
    project(
        result,
        json!({"reason":"required_verification", "required":required,
        "message":message, "next_call":next}),
    );
}

/// Do not discard an implicit task binding while inviting a blind retry. The
/// caller first carries the existing selection in a memory_start request; that
/// request is refused/closed here and repeated on the new process. TaskContext
/// remains the sole selector and validates the task/generation there. No new
/// persistent binding or recovery store is created.
pub(super) fn installation(
    server: &Server,
    name: &Value,
    args: &Map<String, Value>,
    refusal: &mut Value,
) {
    if refusal["structuredContent"]["reason_class"] != "installation_upgraded" {
        return;
    }
    // The in-process server's binding; `Err` = the lock itself failed.
    let selection = match server.task_context.lock() {
        Ok(binding) => Ok(binding
            .as_ref()
            .map(|c| json!({"workspace":c.workspace,"work_id":c.work_id}))),
        Err(_) => Err(()),
    };
    installation_projection(server, name, args, refusal, selection);
}

/// D2: the same projection for the forwarder, whose binding lives in the
/// connection state (`Some(selection)` = bound, `None` = unbound).
pub(super) fn installation_with(
    server: &Server,
    name: &Value,
    args: &Map<String, Value>,
    refusal: &mut Value,
    selection: Option<Value>,
) {
    if refusal["structuredContent"]["reason_class"] != "installation_upgraded" {
        return;
    }
    installation_projection(server, name, args, refusal, Ok(selection));
}

fn installation_projection(
    server: &Server,
    name: &Value,
    args: &Map<String, Value>,
    refusal: &mut Value,
    selection: Result<Option<Value>, ()>,
) {
    let sc = &mut refusal["structuredContent"];
    let automatic = restarts_on_next_call(server);
    sc["connection"] = json!(if automatic { "closing" } else { "open" });
    sc["human_action_required"] = json!(!automatic);
    sc["host_recovery"] = json!(if automatic {
        "observed_restart_on_next_call"
    } else {
        "manual_reconnect"
    });
    let fallback = "If the tools stay unavailable, reconnect the MCP server, then follow this recovery request before saving or verifying.";
    match selection {
        Ok(binding) => match binding {
            Some(selection) => {
                let acknowledged = name == "memory_start" && selection.as_object() == Some(args);
                sc["connection"] = json!(if automatic && acknowledged {
                    "closing"
                } else {
                    "open"
                });
                sc["next"] = json!(if automatic {
                    "memory_start"
                } else {
                    "reconnect_mcp"
                });
                sc["recovery"] = json!({
                    "next_call":{"name":"memory_start", "arguments":selection},
                    "message": if !automatic {
                        "This request did not run. Automatic restart is not verified for this client. The old connection stays open for diagnosis and refuses all work. Reconnect this server (registered as vcord; a window opened before the rename lists it as cord-memory or cord_memory) using the host's reconnect or reload facility, then make this exact memory_start the first task call on the new connection. Do not repeatedly retry here or clear the task binding. Only after it succeeds may you retry the refused save or verify."
                    } else if acknowledged {
                        "This request did not run. Repeat this exact memory_start on the new connection; only after it succeeds may you retry the refused save or verify."
                    } else {
                        "The old connection remains open to preserve its task identity. Call this exact memory_start to close it, then repeat that memory_start on the new connection. Do not blindly retry save or verify."
                    },
                    "fallback":fallback
                });
            }
            None => {
                sc["recovery"] = json!({"message":if automatic {
                    "This connection had no selected task. The server closes; call again with the intended task selection. No previous task binding will be restored."
                } else {
                    "This request did not run and this connection had no selected task. Automatic restart is not verified for this client. The old connection stays open for diagnosis and refuses all work. Reconnect this server (registered as vcord; a window opened before the rename lists it as cord-memory or cord_memory) using the host's reconnect or reload facility, then explicitly select the intended task with memory_start before saving or verifying. Do not repeatedly retry here."
                },"fallback":fallback});
            }
        },
        Err(_) => {
            sc["connection"] = json!("open");
            sc["human_action_required"] = json!(true);
            sc["next"] = json!("reconnect_mcp");
            sc["host_recovery"] = json!("manual_reconnect");
            sc["recovery"] = json!({"message":"Task binding is unavailable. Reconnect and explicitly select the intended task with memory_start before saving or verifying.","fallback":fallback});
        }
    }
    // Full and compact both carry actionable structured recovery, including
    // explicit false. Never retain the old unconditional 'call again' prose.
    refusal["content"] = json!([{"type":"text","text":sc.to_string()}]);
}

#[cfg(test)]
mod client_info_tests {
    use super::*;
    #[test]
    fn bounded_client_identity_preserves_only_complete_wire_strings() {
        let valid = json!({"name":"fixture","version":"1.2.3","other":"not retained"});
        assert_eq!(
            client_info(&valid),
            json!({"name":"fixture","version":"1.2.3"})
        );
        for invalid in [
            Value::Null,
            json!({"name":"fixture"}),
            json!({"name":"fixture","version":123}),
            json!({"name":"fixture","version":""}),
            json!({"name":"fixture\n","version":"1"}),
            json!({"name":"x".repeat(129),"version":"1"}),
        ] {
            assert!(client_info(&invalid).is_null());
        }
        assert!(client_info(&json!({"name":"x".repeat(128),"version":"1"})).is_object());
    }
}
