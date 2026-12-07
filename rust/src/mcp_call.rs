//! D1: one MCP request as a process. `cord-plg-native mcp-call` reads one
//! envelope (`cord-mcp-call/v1`) on stdin, admits it, runs the same
//! `dispatch` the stdio server runs in-process, and writes one reply with the
//! connection state as it is afterwards. The state package
//! (`cord-mcp-connection/v1`) is what a long-lived forwarder keeps between
//! calls: the connection id, the first client identity, the task binding, the
//! delivered first screens, the contract snapshot the host negotiated. Every
//! field is re-verified on import; a binding the store no longer backs is
//! refused, never repaired or replaced by the default task.
//!
//! Caller: the thin forwarding layer of `cord-plg mcp` (D2) and the
//! acceptance suite `tests/acceptance/mcp-call.sh`. Not a user command.
use super::*;

pub const CALL_SCHEMA: &str = "cord-mcp-call/v1";
pub const STATE_SCHEMA: &str = "cord-mcp-connection/v1";
pub const CONTRACT_ID: &str = "cord-mcp-contract/v1";
/// Limits of the transport (D1 parameter table, first values).
pub const REQUEST_MAX_BYTES: usize = 1 << 20;
pub const REPLY_MAX_BYTES: usize = 16 << 20;
pub const STDERR_MAX_BYTES: usize = 1 << 20;
pub const DELIVERED_MAX: usize = 64;
const CALL_ID_MAX: usize = 128;
const KINDS: [&str; 5] = [
    "describe",
    "tools_call",
    "tools_list",
    "resource_list",
    "resource_read",
];

/// A refusal before admission: nothing ran, nothing was written.
#[derive(Debug, Clone, PartialEq)]
pub struct Refusal {
    pub reason_class: &'static str,
    pub detail: String,
}

fn refuse(reason_class: &'static str, detail: impl Into<String>) -> Refusal {
    Refusal {
        reason_class,
        detail: detail.into(),
    }
}

/// JSON with object keys in sorted order at every depth, arrays as given.
pub fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = Map::new();
            for key in keys {
                out.insert(key.clone(), canonical(&map[key]));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        other => other.clone(),
    }
}

pub fn canonical_sha256(value: &Value) -> String {
    format!(
        "{:x}",
        Sha256::digest(canonical(value).to_string().as_bytes())
    )
}

/// The public contract this binary serves, as a host would observe it: the
/// complete tool catalog and the instructions text. Any change to either
/// (an added optional field included) is a different contract.
pub fn contract_snapshot(protocol_version: &str) -> Value {
    json!({
        "protocol_version": protocol_version,
        "contract_id": CONTRACT_ID,
        "tools_sha256": canonical_sha256(&tools()),
        "instructions_sha256": format!("{:x}", Sha256::digest(instructions().as_bytes())),
    })
}

/// `Ok` when the snapshot a connection negotiated is what this binary serves.
fn check_snapshot(snapshot: &Value) -> Result<(), Refusal> {
    let Some(version) = snapshot["protocol_version"].as_str() else {
        return Err(refuse("contract_mismatch", "snapshot_missing"));
    };
    if !PROTOCOL_VERSIONS.contains(&version) {
        return Err(refuse("contract_mismatch", "protocol_version"));
    }
    let current = contract_snapshot(version);
    for key in ["contract_id", "tools_sha256", "instructions_sha256"] {
        if snapshot[key] != current[key] {
            return Err(refuse("contract_mismatch", key));
        }
    }
    Ok(())
}

/// One request as the forwarder sends it.
#[derive(Debug, Clone)]
pub struct Envelope {
    pub call_id: String,
    pub kind: String,
    pub params: Value,
    /// The workspace tool calls default to (the server's cwd otherwise).
    pub workspace: Option<PathBuf>,
    pub state: Option<Value>,
}

impl Envelope {
    /// Parse the bytes read from stdin. Over the limit or not an envelope is
    /// `envelope_invalid`; a state that is present but not an object too.
    pub fn parse(raw: &[u8]) -> Result<Self, Refusal> {
        if raw.len() > REQUEST_MAX_BYTES {
            return Err(refuse("envelope_invalid", "request_too_large"));
        }
        let value: Value =
            serde_json::from_slice(raw).map_err(|_| refuse("envelope_invalid", "not_json"))?;
        if !value.is_object() || value["schema"] != CALL_SCHEMA {
            return Err(refuse("envelope_invalid", "schema"));
        }
        let call_id = match value["call_id"].as_str() {
            Some(id)
                if !id.is_empty()
                    && id.len() <= CALL_ID_MAX
                    && !id.chars().any(char::is_control) =>
            {
                id.to_owned()
            }
            _ => return Err(refuse("envelope_invalid", "call_id")),
        };
        let kind = match value["kind"].as_str() {
            Some(kind) if KINDS.contains(&kind) => kind.to_owned(),
            _ => return Err(refuse("envelope_invalid", "kind")),
        };
        let params = match value.get("params") {
            None | Some(Value::Null) => Value::Object(Map::new()),
            Some(params) if params.is_object() => params.clone(),
            Some(_) => return Err(refuse("envelope_invalid", "params")),
        };
        let workspace = match value["context"].get("workspace") {
            None | Some(Value::Null) => None,
            Some(Value::String(path)) if !path.is_empty() => Some(PathBuf::from(path)),
            Some(_) => return Err(refuse("envelope_invalid", "context.workspace")),
        };
        let state = match value.get("state") {
            None | Some(Value::Null) => None,
            Some(state) if state.is_object() => Some(state.clone()),
            Some(_) => return Err(refuse("envelope_invalid", "state")),
        };
        Ok(Self {
            call_id,
            kind,
            params,
            workspace,
            state,
        })
    }
}

/// The three states of the first client identity.
fn client_info_export(server: &Server) -> Value {
    match server.client_info.get() {
        None => json!({"state": "uninitialized"}),
        Some(Value::Null) => json!({"state": "frozen_null"}),
        Some(value) => json!({"state": "value", "value": value}),
    }
}

/// The task binding as this process holds it.
fn binding_export(server: &Server) -> Value {
    match server.task_context.lock() {
        Ok(slot) => match slot.as_ref() {
            Some(context) => context.export(),
            None => json!({"state": "unbound"}),
        },
        Err(_) => json!({"state": "unbound"}),
    }
}

/// The delivered first screens, newest last, at most `DELIVERED_MAX`: the
/// oldest are dropped (the cost is one repeated first screen, never binding).
fn delivered_export(server: &Server) -> Value {
    let mut rows: Vec<(String, String, String)> = match server.delivered.lock() {
        Ok(map) => map
            .iter()
            .map(|(key, (sha, when))| (when.clone(), key.clone(), sha.clone()))
            .collect(),
        Err(_) => Vec::new(),
    };
    rows.sort();
    let skip = rows.len().saturating_sub(DELIVERED_MAX);
    Value::Array(
        rows.into_iter()
            .skip(skip)
            .map(|(when, key, sha)| json!({"key": key, "sha256": sha, "when": when}))
            .collect(),
    )
}

/// The connection state after this process: `snapshot` is the negotiated
/// contract (from the imported state, or this call's `describe`), `binding`
/// the override a refusal leaves (an invalid binding stays invalid).
pub fn export_state(server: &Server, snapshot: &Value, binding: Option<Value>) -> Value {
    let started = match server.installation.lock().ok().and_then(|s| s.clone()) {
        Some(Ok(started)) => Installation::as_value(started.as_ref()),
        _ => Value::Null,
    };
    let mut state = json!({
        "schema": STATE_SCHEMA,
        "connection_id": connection_id(),
        "client_info": client_info_export(server),
        "binding": binding.unwrap_or_else(|| binding_export(server)),
        "delivered": delivered_export(server),
        "installation_started": started,
        "snapshot": snapshot,
    });
    let sha = canonical_sha256(&state);
    state["state_sha256"] = json!(format!("sha256:{sha}"));
    state
}

/// `Ok(sha)` when `state_sha256` is the digest of the rest of the state.
pub fn verify_state(state: &Value) -> Result<String, Refusal> {
    if !state.is_object() || state["schema"] != STATE_SCHEMA {
        return Err(refuse("state_invalid", "schema"));
    }
    let Some(claimed) = state["state_sha256"].as_str() else {
        return Err(refuse("state_invalid", "state_sha256_missing"));
    };
    let mut rest = state.clone();
    rest.as_object_mut().map(|o| o.remove("state_sha256"));
    let actual = format!("sha256:{}", canonical_sha256(&rest));
    if claimed != actual {
        return Err(refuse("state_invalid", "state_sha256_mismatch"));
    }
    Ok(actual)
}

/// What an import leaves for the call: the negotiated snapshot and, for a
/// binding the store no longer backs, the binding to carry back unchanged.
struct Imported {
    snapshot: Value,
    /// `Some` when the binding is not usable: `invalid` or `unknown_after_publish`.
    blocked_binding: Option<Value>,
    installation_started: Value,
}

/// Admit a state package into this process. Order: digest, connection id,
/// client identity, binding (verified against the store), delivered cache.
/// A refusal names the first field that failed; nothing is adopted partially
/// except the connection id, which a later refusal never needs to undo.
fn import_state(server: &Server, state: &Value) -> Result<Imported, Refusal> {
    verify_state(state)?;
    let id = state["connection_id"].as_str().unwrap_or("");
    adopt_connection_id(id).map_err(|reason| refuse("connection_id_invalid", reason))?;
    match state["client_info"]["state"].as_str() {
        Some("uninitialized") => {}
        Some("frozen_null") => {
            server.client_info.get_or_init(|| Value::Null);
        }
        Some("value") => {
            let value = recovery::client_info(&state["client_info"]["value"]);
            if value.is_null() {
                return Err(refuse("state_invalid", "client_info"));
            }
            server.client_info.get_or_init(|| value);
        }
        _ => return Err(refuse("state_invalid", "client_info")),
    }
    let binding = &state["binding"];
    let blocked_binding = match binding["state"].as_str() {
        Some("unbound") => None,
        Some("bound") => {
            let context = work_selection::TaskContext::import(&server.prefix, binding)
                .map_err(|reason| refuse("task_context_binding_invalid", reason))?;
            if let Ok(mut slot) = server.task_context.lock() {
                *slot = Some(context);
            }
            None
        }
        Some("invalid" | "unknown_after_publish") => Some(binding.clone()),
        _ => return Err(refuse("state_invalid", "binding")),
    };
    let Some(rows) = state["delivered"].as_array() else {
        return Err(refuse("state_invalid", "delivered"));
    };
    if rows.len() > DELIVERED_MAX {
        return Err(refuse("state_invalid", "delivered_too_many"));
    }
    if let Ok(mut map) = server.delivered.lock() {
        for row in rows {
            match (
                row["key"].as_str(),
                row["sha256"].as_str(),
                row["when"].as_str(),
            ) {
                (Some(key), Some(sha), Some(when)) => {
                    map.insert(key.to_owned(), (sha.to_owned(), when.to_owned()));
                }
                _ => return Err(refuse("state_invalid", "delivered")),
            }
        }
    }
    Ok(Imported {
        snapshot: state["snapshot"].clone(),
        blocked_binding,
        installation_started: state["installation_started"].clone(),
    })
}

/// A blocked binding admits only a `memory_start` that names its task; the
/// forwarder's way back after a lost reply or a binding the store refused.
fn recover_binding(
    server: &Server,
    envelope: &Envelope,
    blocked: &Value,
) -> Option<work_selection::TaskContext> {
    let args = envelope.params["arguments"].as_object()?;
    let previous = blocked.get("previous")?.as_object()?;
    let id = previous.get("work_id")?.as_str()?;
    if envelope.kind != "tools_call"
        || envelope.params["name"] != "memory_start"
        || args.get("work_id").and_then(Value::as_str) != Some(id)
        || ["fresh", "new_task", "history", "details"]
            .iter()
            .any(|k| args.contains_key(*k))
    {
        return None;
    }
    // Recovery carries a known original identity. Unknown-after-publish with
    // no such identity cannot adopt an arbitrary task on this connection.
    let workspace = previous.get("workspace")?.as_str()?;
    if args
        .get("workspace")
        .is_some_and(|w| w.as_str() != Some(workspace))
    {
        return None;
    }
    let context = work_selection::TaskContext::select_readonly(
        &server.prefix,
        Path::new(workspace),
        Some(id),
    )
    .ok()?;
    let found = context.export();
    for key in ["work_id", "workspace", "storage_work_id", "generation"] {
        if found.get(key) != previous.get(key) {
            return None;
        }
    }
    if crate::checkpoint_format::scope_digest(&found["identity"]).ok()?
        != crate::checkpoint_format::scope_digest(previous.get("identity")?).ok()?
    {
        return None;
    }
    Some(context)
}

/// A verify `query`/`cancel` names an execution, not a task: under a marked
/// binding it is admitted unbound, with the retained identity only as the
/// claim the frozen submit record is checked against (as the one-process
/// server's bound query does). It never clears the marker.
fn control_under_marker(envelope: &Envelope, blocked: &Value) -> Option<Value> {
    if envelope.kind != "tools_call" || envelope.params["name"] != "verify" {
        return None;
    }
    let args = envelope.params["arguments"].as_object()?;
    if !crate::verification_continuation::is_control(args) {
        return None;
    }
    let id = blocked["previous"]["work_id"].as_str()?;
    // The marker retains the original scope, not permission to query any
    // handle the caller names. The frozen submit record checks this claim.
    if args.get("work_id").is_some_and(|v| v.as_str() != Some(id)) {
        return None;
    }
    let mut params = envelope.params.clone();
    params["arguments"]["work_id"] = json!(id);
    Some(params)
}

fn refusal_reply(
    envelope: Option<&Envelope>,
    input_state_sha256: Option<&str>,
    refusal: &Refusal,
    state: Value,
    installation: Value,
) -> Value {
    json!({
        "schema": CALL_SCHEMA,
        "call_id": envelope.map(|e| e.call_id.clone()),
        "connection_id": CONNECTION_ID.get(),
        "input_state_sha256": input_state_sha256,
        "admission": "refused",
        "refusal": {"reason_class": refusal.reason_class, "detail": refusal.detail,
            "executed": false},
        "state": state,
        "installation": installation,
    })
}

fn installation_report(server: &Server, started: &Value) -> Value {
    let current = match server.installation.lock().ok().and_then(|s| s.clone()) {
        Some(Ok(current)) => Installation::as_value(current.as_ref()),
        Some(Err(reason)) => json!({"error": reason}),
        None => Value::Null,
    };
    let changed = !started.is_null() && *started != current;
    json!({"started": started, "current": current, "changed": changed})
}

/// Run one envelope to its reply. `server.installation` is this process's
/// own generation (bound by the entry before this), never the one the state
/// names: that one is diagnostic. Admission before any side effect: envelope,
/// state, contract; then the shared dispatch; then the state as it is now.
pub fn run(server: &Server, envelope: &Envelope) -> Value {
    let input_sha = envelope
        .state
        .as_ref()
        .and_then(|s| s["state_sha256"].as_str().map(str::to_owned));
    // The existing installation owner decides admission for every new kind,
    // including describe/resources. The stdio entry keeps its existing policy.
    if let Some(result) = server.installation_guard() {
        let reason = if result["structuredContent"]["reason_class"] == "installation_upgraded" {
            "installation_upgraded"
        } else {
            "installation_unverifiable"
        };
        return refusal_reply(
            Some(envelope),
            input_sha.as_deref(),
            &refuse(reason, "native_installation_guard"),
            envelope.state.clone().unwrap_or(Value::Null),
            installation_report(
                server,
                &envelope
                    .state
                    .as_ref()
                    .map(|s| s["installation_started"].clone())
                    .unwrap_or(Value::Null),
            ),
        );
    }
    let mut started = Value::Null;
    let (snapshot, blocked) = match &envelope.state {
        Some(state) => match import_state(server, state) {
            Ok(imported) => {
                started = imported.installation_started;
                (imported.snapshot, imported.blocked_binding)
            }
            Err(refusal) => {
                // Not admitted: the state goes back as it came, with the
                // binding marked when the binding itself was what failed.
                let mut state = state.clone();
                if refusal.reason_class == "task_context_binding_invalid" {
                    let previous = state["binding"].clone();
                    state["binding"] = json!({"state": "invalid",
                        "reason": refusal.detail, "previous": previous});
                    state.as_object_mut().map(|o| o.remove("state_sha256"));
                    let sha = canonical_sha256(&state);
                    state["state_sha256"] = json!(format!("sha256:{sha}"));
                }
                let installation = installation_report(server, &state["installation_started"]);
                return refusal_reply(
                    Some(envelope),
                    input_sha.as_deref(),
                    &refusal,
                    state,
                    installation,
                );
            }
        },
        None => (Value::Null, None),
    };
    let installation = installation_report(server, &started);
    let recovery = blocked
        .as_ref()
        .and_then(|b| recover_binding(server, envelope, b));
    let control = blocked
        .as_ref()
        .and_then(|b| control_under_marker(envelope, b));
    if let Some(binding) = &blocked {
        if recovery.is_none() && control.is_none() {
            let refusal = refuse(
                "task_context_binding_invalid",
                binding["state"].as_str().unwrap_or("invalid"),
            );
            let state = export_state(server, &snapshot, Some(binding.clone()));
            return refusal_reply(
                Some(envelope),
                input_sha.as_deref(),
                &refusal,
                state,
                installation,
            );
        }
    }
    // The contract is checked before anything runs; `describe` negotiates it.
    let snapshot = if envelope.kind == "describe" {
        contract_snapshot(negotiate_protocol(
            envelope.params["protocolVersion"].as_str(),
        ))
    } else {
        if let Err(refusal) = check_snapshot(&snapshot) {
            let state = export_state(server, &snapshot, blocked.clone());
            return refusal_reply(
                Some(envelope),
                input_sha.as_deref(),
                &refusal,
                state,
                installation,
            );
        }
        snapshot
    };
    let before = export_state(server, &snapshot, blocked.clone());
    if let Some(context) = recovery {
        let Ok(mut slot) = server.task_context.lock() else {
            return refusal_reply(
                Some(envelope),
                input_sha.as_deref(),
                &refuse("task_context_binding_invalid", "task_context_lock_failed"),
                before,
                installation,
            );
        };
        *slot = Some(context);
    }
    let params = control.as_ref().unwrap_or(&envelope.params);
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        dispatch(server, &envelope.kind, params)
    }));
    let mut reply = json!({
        "schema": CALL_SCHEMA,
        "call_id": envelope.call_id,
        "connection_id": connection_id(),
        "input_state_sha256": input_sha,
        "admission": "executed",
        "installation": installation,
    });
    match outcome {
        Ok(Ok(result)) => {
            reply["result"] = result;
            // A memory_start that named its task re-bound this process; the
            // blocked marker is gone only when a binding replaced it.
            let rebound = blocked.is_some()
                && !is_error(&reply["result"])
                && reply["result"]["structuredContent"]["result"] == "ready"
                && server.task_context.lock().is_ok_and(|slot| slot.is_some());
            reply["state"] = export_state(server, &snapshot, if rebound { None } else { blocked });
        }
        Ok(Err(error)) => {
            reply["error"] = error.as_value();
            reply["state"] = export_state(server, &snapshot, blocked);
        }
        Err(_) => {
            // The state does not move on a panic: what the reply carries is
            // what was admitted, and the effect of the call is unconfirmed.
            reply["error"] = RpcError {
                code: -32603,
                message: "internal error".into(),
                data: Some(json!("panic")),
            }
            .as_value();
            reply["state"] = before;
        }
    }
    reply
}

/// `serve_once` with the one-process server's signal handlers installed for
/// the call: the host's TERM/INT, handed over by the forwarder, cancels and
/// records a running verification instead of killing this process silently.
pub fn serve_once_guarded(server: &Server, raw: &[u8]) -> Result<Value, String> {
    let _signals = verification_process::Signals::install()
        .map_err(|e| format!("signal setup failed: {e}"))?;
    Ok(serve_once(server, raw))
}

/// The entry `mcp-call` runs: read the envelope, answer once. The reply is
/// always one JSON line on stdout; a refusal is in-band, never an exit code.
pub fn serve_once(server: &Server, raw: &[u8]) -> Value {
    match Envelope::parse(raw) {
        Ok(envelope) => run(server, &envelope),
        Err(refusal) => {
            let installation = installation_report(server, &Value::Null);
            refusal_reply(None, None, &refusal, Value::Null, installation)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(prefix: &str) -> Server {
        Server {
            prefix: prefix.into(),
            native: "/nonexistent".into(),
            cli: "/nonexistent".into(),
            workspace: "/nonexistent".into(),
            version: "0".into(),
            now: || "now".into(),
            delivered: Default::default(),
            task_context: Default::default(),
            installation: Default::default(),
            client_info: Default::default(),
        }
    }

    fn envelope(kind: &str, params: Value, state: Option<Value>) -> Vec<u8> {
        json!({"schema": CALL_SCHEMA, "call_id": "c1", "kind": kind, "params": params,
            "state": state})
        .to_string()
        .into_bytes()
    }

    #[test]
    fn marked_control_never_widens_the_retained_task() {
        let blocked = json!({"previous": {"work_id": "original"}});
        let mut request = Envelope {
            call_id: "t".into(),
            kind: "tools_call".into(),
            params: json!({"name": "verify", "arguments": {"operation": "query", "execution_id": "x"}}),
            workspace: None,
            state: None,
        };
        assert_eq!(
            control_under_marker(&request, &blocked).unwrap()["arguments"]["work_id"],
            "original"
        );
        for operation in ["query", "cancel"] {
            request.params["arguments"]["operation"] = json!(operation);
            for id in [Value::Null, json!(123), json!("foreign")] {
                request.params["arguments"]["work_id"] = id;
                assert!(control_under_marker(&request, &blocked).is_none());
            }
            request.params["arguments"]["work_id"] = json!("original");
            assert!(control_under_marker(&request, &blocked).is_some());
            assert!(control_under_marker(&request, &json!({})).is_none());
        }
    }

    #[test]
    fn canonical_digest_ignores_key_order_but_not_array_order() {
        let a = json!({"b": [1, 2], "a": {"y": 1, "x": 2}});
        let b = json!({"a": {"x": 2, "y": 1}, "b": [1, 2]});
        let c = json!({"a": {"x": 2, "y": 1}, "b": [2, 1]});
        assert_eq!(canonical_sha256(&a), canonical_sha256(&b));
        assert_ne!(canonical_sha256(&a), canonical_sha256(&c));
    }

    #[test]
    fn describe_negotiates_and_the_state_carries_a_verifiable_snapshot() {
        let s = server("/nonexistent");
        let reply = serve_once(
            &s,
            &envelope(
                "describe",
                json!({"protocolVersion": "2025-03-26", "clientInfo": {"name": "t", "version": "1"}}),
                None,
            ),
        );
        assert_eq!(reply["admission"], "executed");
        assert_eq!(reply["result"]["protocolVersion"], "2025-03-26");
        let state = &reply["state"];
        assert!(verify_state(state).is_ok());
        assert_eq!(state["snapshot"], contract_snapshot("2025-03-26"));
        assert_eq!(state["client_info"]["state"], "value");
        assert_eq!(state["binding"]["state"], "unbound");
        assert!(valid_connection_id(
            state["connection_id"].as_str().unwrap()
        ));
        assert_eq!(reply["connection_id"], state["connection_id"]);
    }

    #[test]
    fn a_tampered_state_digest_is_refused_before_anything_runs() {
        let s = server("/nonexistent");
        let mut state = export_state(&s, &contract_snapshot("2025-06-18"), None);
        state["delivered"] = json!([{"key": "k", "sha256": "x", "when": "w"}]);
        let reply = serve_once(
            &s,
            &envelope("tools_call", json!({"name": "memory_start"}), Some(state)),
        );
        assert_eq!(reply["admission"], "refused");
        assert_eq!(reply["refusal"]["reason_class"], "state_invalid");
        assert_eq!(reply["refusal"]["detail"], "state_sha256_mismatch");
        assert!(reply.get("result").is_none());
        assert!(s.delivered.lock().unwrap().is_empty());
    }

    #[test]
    fn a_changed_contract_is_refused_before_execution() {
        let s = server("/nonexistent");
        let mut snapshot = contract_snapshot("2025-06-18");
        snapshot["tools_sha256"] = json!("0".repeat(64));
        let state = export_state(&s, &snapshot, None);
        let reply = serve_once(
            &s,
            &envelope("resource_list", json!({}), Some(state.clone())),
        );
        assert_eq!(reply["refusal"]["reason_class"], "contract_mismatch");
        assert_eq!(reply["refusal"]["detail"], "tools_sha256");
        assert_eq!(reply["state"]["snapshot"], snapshot);
        // Without a negotiated contract no call but describe runs.
        let none = export_state(&s, &Value::Null, None);
        let reply = serve_once(&s, &envelope("resource_list", json!({}), Some(none)));
        assert_eq!(reply["refusal"]["reason_class"], "contract_mismatch");
        assert_eq!(reply["refusal"]["detail"], "snapshot_missing");
    }

    #[test]
    fn an_unknown_binding_is_refused_and_marked_without_falling_back() {
        let s = server("/nonexistent");
        let mut state = export_state(&s, &contract_snapshot("2025-06-18"), None);
        state["binding"] = json!({"state": "bound", "work_id": format!("work-{}", "a".repeat(32)),
            "workspace": "/nonexistent", "storage_work_id": format!("work-{}", "a".repeat(32)),
            "generation": null, "identity": {}, "anchor_digest": "sha256:deadbeef"});
        state.as_object_mut().unwrap().remove("state_sha256");
        let sha = canonical_sha256(&state);
        state["state_sha256"] = json!(format!("sha256:{sha}"));
        let reply = serve_once(
            &s,
            &envelope(
                "tools_call",
                json!({"name": "memory_save", "arguments": {"stage_note": "x"}}),
                Some(state),
            ),
        );
        assert_eq!(
            reply["refusal"]["reason_class"],
            "task_context_binding_invalid"
        );
        assert_eq!(reply["state"]["binding"]["state"], "invalid");
        assert!(verify_state(&reply["state"]).is_ok());
        assert!(s.task_context.lock().unwrap().is_none());
        // Marked invalid, the state admits only a memory_start that names its task.
        let marked = reply["state"].clone();
        let again = serve_once(
            &s,
            &envelope(
                "tools_call",
                json!({"name": "memory_save", "arguments": {"stage_note": "x"}}),
                Some(marked),
            ),
        );
        assert_eq!(
            again["refusal"]["reason_class"],
            "task_context_binding_invalid"
        );
        assert_eq!(again["refusal"]["detail"], "invalid");
    }

    #[test]
    fn malformed_envelopes_are_named() {
        let s = server("/nonexistent");
        let big = vec![b' '; REQUEST_MAX_BYTES + 1];
        assert_eq!(
            serve_once(&s, &big)["refusal"]["detail"],
            "request_too_large"
        );
        assert_eq!(serve_once(&s, b"{")["refusal"]["detail"], "not_json");
        let bad_kind = json!({"schema": CALL_SCHEMA, "call_id": "c", "kind": "initialize"});
        let reply = serve_once(&s, bad_kind.to_string().as_bytes());
        assert_eq!(reply["refusal"]["reason_class"], "envelope_invalid");
        assert_eq!(reply["refusal"]["detail"], "kind");
        assert_eq!(reply["admission"], "refused");
        let mut state = export_state(&s, &contract_snapshot("2025-06-18"), None);
        state["connection_id"] = json!("session-1");
        state.as_object_mut().unwrap().remove("state_sha256");
        let sha = canonical_sha256(&state);
        state["state_sha256"] = json!(format!("sha256:{sha}"));
        let reply = serve_once(&s, &envelope("resource_list", json!({}), Some(state)));
        assert_eq!(reply["refusal"]["reason_class"], "connection_id_invalid");
    }

    #[test]
    fn a_panic_in_the_call_keeps_the_admitted_state() {
        let mut s = server("/nonexistent");
        s.now = || panic!("clock");
        let state = export_state(&s, &contract_snapshot("2025-06-18"), None);
        let reply = serve_once(
            &s,
            &envelope(
                "tools_call",
                json!({"name": "memory_start", "arguments": {"workspace": "/"}}),
                Some(state.clone()),
            ),
        );
        assert_eq!(reply["admission"], "executed");
        assert_eq!(reply["error"]["code"], -32603);
        assert_eq!(reply["error"]["data"], "panic");
        assert_eq!(reply["state"]["state_sha256"], state["state_sha256"]);
    }
}
