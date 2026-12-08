//! Cord Memory Runtime over MCP (stdio JSON-RPC 2.0): the main entry for
//! agents. Three tools (memory_start, memory_save, verify) and the workspace
//! resources.
//!
//! Every tool call is the public CLI contract run once in the given workspace:
//! this same verified native binary runs again with exactly the arguments the
//! CLI dispatch passes, so the CLI stays authoritative and there is one
//! implementation. A call pays neither the shell nor the per-call digest check
//! of the bootstrap. Management reads (memory ls / show) go through the CLI.
//! The server never selects a continuation itself, listens on a port, or
//! outlives the host that spawned it. Stderr is diagnostics only. A refused
//! call is a tool result with isError=true and the CLI's own JSON, so the
//! agent sees the reason_class it would see on the command line.
use crate::input::truthy;
use crate::work_selection::{self, Selection};
use crate::{
    checkpoint_format, checkpoint_ledger, checkpoint_store, verification_process, verify_record,
};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, BufRead, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

#[path = "mcp_call.rs"]
pub mod call;
#[path = "mcp_forward.rs"]
pub mod forward;
#[path = "mcp_recovery.rs"]
mod recovery;

const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
const SERVER_NAME: &str = "cord-memory";
const FIELDS: [&str; 6] = [
    "objective",
    "constraints",
    "stage",
    "unresolved",
    "evidenceRefs",
    "next",
];
const OPS: [&str; 10] = [
    "structure_delta",
    "project_ref",
    "stage_note",
    "unresolved_add",
    "unresolved_done",
    "constraints_add",
    "unresolved_source",
    "backed_by",
    "interpretations",
    "next",
];
const CALL_TIMEOUT: Duration = Duration::from_secs(120);
const EVIDENCE_HASH_MAX_BYTES: u64 = 64 << 20;
const OPEN_ITEMS_SHOWN: usize = 32;

static CONNECTION_ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// W3: this connection's identity for report provision scope — generated once
/// per server process (one connection per process), never a host session id.
/// D1: a `mcp-call` process adopts the id its connection state carries
/// (`adopt_connection_id`) before anything reads it, so every save reference,
/// report scope and retrieval of one connection stays one across processes.
pub fn connection_id() -> &'static str {
    CONNECTION_ID.get_or_init(|| {
        let seed = format!(
            "{}:{}:{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
            std::thread::current().id()
        );
        format!("conn-{:x}", Sha256::digest(seed.as_bytes()))[..21].to_owned()
    })
}

/// `conn-` and 16 lowercase hex digits: what this process generates.
pub fn valid_connection_id(id: &str) -> bool {
    id.len() == 21
        && id.starts_with("conn-")
        && id[5..]
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Bind this process to a connection id it did not generate. Refused once an
/// id is in use that differs: a process serves one connection.
pub fn adopt_connection_id(id: &str) -> Result<(), &'static str> {
    if !valid_connection_id(id) {
        return Err("connection_id_invalid");
    }
    match CONNECTION_ID.set(id.to_owned()) {
        Ok(()) => Ok(()),
        Err(_) if CONNECTION_ID.get().map(String::as_str) == Some(id) => Ok(()),
        Err(_) => Err("connection_id_already_bound"),
    }
}

pub struct Server {
    pub prefix: PathBuf,
    /// This native binary: tool calls run it again in the workspace.
    pub native: PathBuf,
    /// The installed CLI entry, for management reads.
    pub cli: PathBuf,
    pub workspace: PathBuf,
    pub version: String,
    pub now: fn() -> String,
    /// R1: per task, the first-screen text this connection last delivered
    /// (sha256, when), so an unchanged repeat is not sent again in full.
    pub task_context: std::sync::Mutex<Option<work_selection::TaskContext>>,
    /// First initialize metadata: compatibility evidence, never authorization.
    pub client_info: std::sync::OnceLock<Value>,
    pub delivered: std::sync::Mutex<std::collections::HashMap<String, (String, String)>>,
    /// W1: the installed generation this connection first ran under. Tool calls
    /// run the binary now on disk, while this process keeps the adapter code it
    /// started with; once the installation changes the two no longer agree.
    pub installation: std::sync::Mutex<Option<Result<Option<Installation>, String>>>,
}

/// The installed generation named by `<prefix>/manifest.json`: the native
/// digest decides compatibility; the install id is reported for diagnosis.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installation {
    pub native_sha256: String,
    pub install_id: Option<String>,
    /// Where a started generation's digest came from: `bootstrap` (handed over
    /// by the verified launch chain) or `self_digest` (this executable's own
    /// bytes, for a native started without the bootstrap). The generation now
    /// on disk has no source.
    pub source: Option<&'static str>,
}

/// The verified native digest the bootstrap hands to the process it execs.
pub const STARTUP_DIGEST_ENV: &str = "CORD_PLG_BOOT_NATIVE_SHA256";

fn valid_digest(d: &str) -> bool {
    d.len() == 64 && d.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl Installation {
    fn as_value(this: Option<&Installation>) -> Value {
        match this {
            None => Value::Null,
            Some(i) => {
                let mut v = json!({"native_sha256": i.native_sha256, "install_id": i.install_id});
                if let Some(source) = i.source {
                    v["source"] = json!(source);
                }
                v
            }
        }
    }
    fn same_generation(a: Option<&Installation>, b: Option<&Installation>) -> bool {
        a.map(|i| &i.native_sha256) == b.map(|i| &i.native_sha256)
    }
}

/// The installation as the manifest names it now. `Ok(None)` only for a
/// prefix that is not an installation at all (no manifest and no installer
/// `owner` marker: a source checkout). An owned prefix without a manifest, a
/// manifest that cannot be read or parsed, or one whose
/// `native_hotpath_sha256` is not a lowercase 64-hex digest is `Err`: that a
/// file parses does not make the identity verifiable (F3).
pub fn installation_now(prefix: &Path) -> Result<Option<Installation>, String> {
    let path = prefix.join("manifest.json");
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if prefix.join("owner").exists() {
                Err("manifest_missing".into())
            } else {
                Ok(None)
            }
        }
        Err(_) => Err("manifest_unreadable".into()),
        Ok(meta) if !meta.is_file() => Err("manifest_not_a_file".into()),
        Ok(_) => {
            let raw = fs::read(&path).map_err(|_| "manifest_unreadable".to_string())?;
            let value: Value =
                serde_json::from_slice(&raw).map_err(|_| "manifest_invalid".to_string())?;
            let digest = value["native_hotpath_sha256"]
                .as_str()
                .filter(|d| valid_digest(d))
                .ok_or_else(|| "manifest_digest_invalid".to_string())?;
            Ok(Some(Installation {
                native_sha256: digest.to_owned(),
                install_id: value["install_id"].as_str().map(str::to_owned),
                source: None,
            }))
        }
    }
}

/// W1 guard: refused before anything runs or is written when the installation
/// this connection started under is no longer the one on disk, or can no
/// longer be verified. The host reconnects (a new session) to continue.
fn installation_refusal(
    reason: &str,
    started: Option<&Installation>,
    now: Option<&Installation>,
) -> Value {
    let short = |i: Option<&Installation>| {
        i.map(|i| i.native_sha256.chars().take(12).collect::<String>())
            .unwrap_or_else(|| "none".into())
    };
    let text = match reason {
        "installation_upgraded" => format!(
            "installation_upgraded: the Cord installation changed under this MCP connection (native {} -> {}). Nothing was run or written. Preserve the task selection and establish a new MCP connection before continuing.",
            short(started),
            short(now)
        ),
        _ => format!(
            "{reason}: the Cord installation under this MCP connection can no longer be verified. Nothing was run or written. Reconnect the MCP server after the installation is repaired."
        ),
    };
    // Only the host recovery policy can opt into closing after this refusal.
    // Unknown or unverifiable installations always retain the guarded process.
    json!({"isError": true, "content": [{"type": "text", "text": text}],
        "structuredContent": {"result": "failed", "reason_class": reason,
            "human_action_required": true,
            "connection": "open",
            "installation": {"started": Installation::as_value(started), "now": Installation::as_value(now)},
            "next": "reconnect_mcp"}})
}

/// The generation this process *is*, for an installed prefix: the digest the
/// bootstrap verified and handed over (`STARTUP_DIGEST_ENV`), or, started
/// without the bootstrap, this executable's own bytes. Never the manifest on
/// disk: between the bootstrap's check and `serve` an installer may have
/// replaced native and manifest, and the loaded code is still the old one
/// (G1). A prefix that is not an installation (no manifest, no owner) has no
/// generation. The install id is reported only when the started digest is the
/// one the manifest names now.
pub fn startup_installation(
    prefix: &Path,
    handoff: Option<&str>,
    self_digest: impl FnOnce() -> Option<String>,
) -> Result<Option<Installation>, String> {
    let now = match installation_now(prefix)? {
        None => return Ok(None),
        Some(now) => now,
    };
    let (digest, source) = match handoff {
        Some(d) if valid_digest(d) => (d.to_owned(), "bootstrap"),
        Some(_) => return Err("startup_digest_invalid".into()),
        None => match self_digest() {
            Some(d) if valid_digest(&d) => (d, "self_digest"),
            _ => return Err("startup_identity_unavailable".into()),
        },
    };
    let install_id = (digest == now.native_sha256)
        .then_some(now.install_id)
        .flatten();
    Ok(Some(Installation {
        native_sha256: digest,
        install_id,
        source: Some(source),
    }))
}

/// sha256 of the executable this process is running.
pub(crate) fn self_digest() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let mut file = File::open(exe).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 1 << 16];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(format!("{:x}", hasher.finalize()))
}

impl Server {
    /// Bind this connection to the generation it started as (F1, G1):
    /// `serve` calls it before the first request is read, so an idle
    /// connection that was initialized and then upgraded under is bound to the
    /// old generation. The digest comes from the bootstrap handoff in the
    /// environment, else from this executable's bytes; the manifest is only
    /// compared against. An identity that cannot be established at start
    /// stays unverifiable for the life of the connection.
    pub fn bind_installation(&self) {
        let handoff = std::env::var(STARTUP_DIGEST_ENV).ok();
        self.bind_installation_from(handoff.as_deref(), self_digest);
    }

    /// `bind_installation` with the handoff and self digest supplied.
    pub fn bind_installation_from(
        &self,
        handoff: Option<&str>,
        self_digest: impl FnOnce() -> Option<String>,
    ) {
        if let Ok(mut slot) = self.installation.lock() {
            if slot.is_none() {
                let started = startup_installation(&self.prefix, handoff, self_digest);
                if let Ok(Some(started)) = &started {
                    if let Ok(Some(now)) = installation_now(&self.prefix) {
                        if now.native_sha256 != started.native_sha256 {
                            eprintln!(
                                "cord-plg mcp: started as native {} but the installation now names {}; every tool call will ask for a reconnect",
                                &started.native_sha256[..12],
                                &now.native_sha256[..12]
                            );
                        }
                    }
                }
                *slot = Some(started);
            }
        }
    }

    /// The generation this connection was bound to at start; embedded callers
    /// that did not call `bind_installation` are bound at their first call.
    fn installation_started(&self) -> Result<Option<Installation>, String> {
        self.bind_installation();
        let slot = self
            .installation
            .lock()
            .map_err(|_| "installation_lock_failed".to_string())?;
        match slot.as_ref() {
            Some(bound) => bound.clone(),
            None => Err("installation_lock_failed".into()),
        }
    }

    /// `Some(refusal)` when a call must not run.
    fn installation_guard(&self) -> Option<Value> {
        let started = match self.installation_started() {
            Ok(started) => started,
            Err(_) => {
                return Some(installation_refusal(
                    "installation_unverifiable",
                    None,
                    None,
                ))
            }
        };
        match installation_now(&self.prefix) {
            Err(_) => Some(installation_refusal(
                "installation_unverifiable",
                started.as_ref(),
                None,
            )),
            // A manifest that was there and is gone: not an upgrade, unverifiable.
            Ok(None) if started.is_some() => Some(installation_refusal(
                "installation_unverifiable",
                started.as_ref(),
                None,
            )),
            Ok(now) if Installation::same_generation(started.as_ref(), now.as_ref()) => None,
            Ok(now) => Some(installation_refusal(
                "installation_upgraded",
                started.as_ref(),
                now.as_ref(),
            )),
        }
    }

    /// After a call: the installation changed while it ran. The native result
    /// stands (it came from the binary that ran); what this process derived
    /// in-process (the user report) is withdrawn, and the change is named.
    fn installation_changed_during(&self, tool: &str, result: &mut Value) {
        let started = match self.installation.lock().ok().and_then(|s| s.clone()) {
            Some(Ok(started)) => started,
            // Unverifiable at start: the guard already refused; nothing ran.
            _ => return,
        };
        let now = installation_now(&self.prefix);
        let changed = match &now {
            Ok(now) => !Installation::same_generation(started.as_ref(), now.as_ref()),
            Err(_) => true,
        };
        if !changed {
            return;
        }
        let now = now.ok().flatten();
        let state = &mut result["structuredContent"];
        if !state.is_object() {
            return;
        }
        state["installation_changed_during_call"] = json!({
            "started": Installation::as_value(started.as_ref()),
            "now": Installation::as_value(now.as_ref()),
            "client_info": self.client_info.get().cloned().unwrap_or(Value::Null),
            "next": "reconnect_mcp"});
        // The reconnect is the next step for every consumer; the ordinary
        // next of a save or start must not stand in front of it.
        state["next"] = json!("reconnect_mcp");
        if state["user_report"].is_object() {
            state["user_report"] = json!({"status": "unavailable",
                "reason": "installation_upgraded_during_call",
                "capsule_sha256": state["capsule_sha256"].clone()});
        }
        let note = "installation_changed_during_call: the Cord installation changed while this call ran. The native result above stands; the in-process report is withdrawn. Reconnect the MCP server before the next call.";
        if tool == "memory_start" {
            if let Some(text) = result["content"][0]["text"].as_str() {
                let joined = format!(
                    "{text}\n\n{note}\nMCP clientInfo: {}",
                    self.client_info.get().unwrap_or(&Value::Null)
                );
                result["content"][0]["text"] = json!(joined);
            }
        } else {
            result["content"][0]["text"] = json!(pretty(&result["structuredContent"]));
        }
    }
}

enum Failure {
    UnknownTool,
    Invalid(String),
}

/// The largest `details.max_bytes` a field takes: item fields page up to the
/// item budget; byte fields and the audit keep the smaller one.
fn details_max_bytes(field: &str) -> usize {
    if crate::checkpoint_items::ITEM_FIELDS.contains(&field) {
        crate::checkpoint_items::MAX_BYTES
    } else {
        crate::checkpoint_items::COMMON_MAX_BYTES
    }
}

fn invalid<T>(message: impl Into<String>) -> Result<T, Failure> {
    Err(Failure::Invalid(message.into()))
}

struct Output {
    code: i32,
    stdout: String,
    stderr: String,
}

/// Serve one session on stdin/stdout; the exit status of the server. D2:
/// the forwarding layer by default (every call runs the native now
/// installed); `CORD_PLG_MCP_MODE=inprocess` keeps the one-process server.
pub fn serve(server: &Server) -> i32 {
    if forward::forwarding() {
        return forward::serve(server);
    }
    serve_in_process(server)
}

/// The pre-D2 server: one process answers every call with the adapter code
/// it started with, and an upgrade under it is refused (fallback B).
pub fn serve_in_process(server: &Server) -> i32 {
    crate::timing::init();
    let surface = std::env::var("CORD_PLG_MCP_TOOLS")
        .unwrap_or_else(|_| "core".into())
        .trim()
        .to_lowercase();
    if surface != "core" {
        eprintln!("cord-plg mcp: only the core surface is supported; full is retired");
        return 2;
    }
    let _signals = match verification_process::Signals::install() {
        Ok(scope) => scope,
        Err(error) => {
            eprintln!("cord-plg mcp: signal setup failed: {error}");
            return 2;
        }
    };
    // W1: the installed generation this process serves is fixed here, before
    // any request, not at the first tool call.
    server.bind_installation();
    // A reader may block on a partial line. The server must still observe
    // cancellation while idle, without changing tool execution or stdin EOF.
    let (input_tx, input_rx) = mpsc::channel();
    thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            if input_tx.send(line).is_err() {
                break;
            }
        }
    });
    loop {
        if verification_process::signal() != 0 {
            break;
        }
        let line = match input_rx.recv_timeout(Duration::from_millis(25)) {
            Ok(Ok(line)) => line,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            _ => break,
        };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let request: Value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(_) => {
                emit(&error(Value::Null, -32700, "parse error", None));
                continue;
            }
        };
        if !request.is_object() || request["jsonrpc"] != "2.0" || request.get("method").is_none() {
            let id = request.get("id").cloned().unwrap_or(Value::Null);
            emit(&error(id, -32600, "invalid request", None));
            continue;
        }
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        // One request never ends the session.
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle(server, &request))) {
            Ok(Some(response)) => {
                emit(&response);
                // W1: after refusing a call because the installation was
                // upgraded under it, this process ends the session. The host
                // starts the new version for the next call; nothing else is
                // answered by the old one.
                if closes_connection(&response) {
                    let _ = writeln!(io::stderr().lock(), "cord-plg mcp: installation upgraded; exiting so the host starts the new version");
                    break;
                }
            }
            Ok(None) => {}
            Err(_) => emit(&error(id, -32603, "internal error", Some(json!("panic")))),
        }
    }
    let signal = verification_process::signal();
    if signal == 0 {
        0
    } else {
        128 + signal
    }
}

fn closes_connection(response: &Value) -> bool {
    response["result"]["structuredContent"]["reason_class"] == "installation_upgraded"
        && response["result"]["structuredContent"]["connection"] == "closing"
}

fn emit(value: &Value) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}

fn error(id: Value, code: i64, message: &str, data: Option<Value>) -> Value {
    let mut err = json!({"code": code, "message": message});
    if let Some(data) = data {
        err["data"] = data;
    }
    json!({"jsonrpc": "2.0", "id": id, "error": err})
}

fn ok(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn python_str(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// What `cord-plg mcp` and `mcp-call` both serve: one request of a kind, one
/// result. The JSON-RPC framing (ids, method names, error codes) stays in
/// `handle`; the transport of a `mcp-call` envelope stays in `call`. Neither
/// has a second implementation of a tool, a resource or the description.
pub(crate) fn dispatch(server: &Server, kind: &str, params: &Value) -> Result<Value, RpcError> {
    match kind {
        "describe" => Ok(describe(server, params)),
        "tools_call" => tools_call(server, params),
        "tools_list" => Ok(json!({"tools": tools()})),
        "resource_list" => list_resources(server)
            .map(|resources| json!({"resources": resources}))
            .map_err(|message| RpcError::new(-32002, message)),
        "resource_read" => read_resource(server, params["uri"].as_str().unwrap_or(""))
            .map(|contents| json!({"contents": contents}))
            .map_err(|message| RpcError::new(-32002, message)),
        _ => Err(RpcError::new(-32601, format!("method not found: {kind}"))),
    }
}

/// A JSON-RPC error the dispatch produced, before framing.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcError {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }
    pub(crate) fn as_value(&self) -> Value {
        let mut err = json!({"code": self.code, "message": self.message});
        if let Some(data) = &self.data {
            err["data"] = data.clone();
        }
        err
    }
}

/// The protocol version this server answers for a requested one.
fn negotiate_protocol(want: Option<&str>) -> &'static str {
    want.and_then(|v| PROTOCOL_VERSIONS.iter().find(|p| **p == v))
        .copied()
        .unwrap_or(PROTOCOL_VERSIONS[0])
}

/// The `initialize` result. The first client identity a process sees is the
/// connection's; a retransmission cannot replace it.
fn describe(server: &Server, params: &Value) -> Value {
    server
        .client_info
        .get_or_init(|| recovery::client_info(&params["clientInfo"]));
    let version = negotiate_protocol(params["protocolVersion"].as_str());
    json!({
        "protocolVersion": version,
        "capabilities": {"tools": {"listChanged": false},
            "resources": {"subscribe": false, "listChanged": false}},
        "serverInfo": {"name": SERVER_NAME, "version": server.version},
        "instructions": instructions(),
    })
}

/// The server instructions as the host receives them.
fn instructions() -> String {
    format!("Start with memory_start(workspace); its summary is navigation, not authority. \
                Run tests via verify. Before stopping, memory_save only changes \
                (stage_note, unresolved_add/unresolved_done, next); other fields inherit. Record the goal \
                and constraints once. Use backed_by for evidence and interpretations for readings. \
                For a report alone use report:true. Set report_language only on explicit request this turn; return user_report.text directly then. Otherwise omit it for preference or auto. \
                {}", if crate::hook_runtime::message_display_registered() {
                    "Ordinary turns carry no report. Otherwise at a delivery point (review, settled batch, merge, install or request) end the reply with a line that says only `Cord report:`; the display hook expands it."
                } else {
                    "Ordinary turns carry no report. At a delivery point (review, settled batch, merge, install or request) call memory_save with report:true and append its user_report.text verbatim, unfolded, to the reply. If unavailable, say so. A bare `Cord report:` is not expanded here."
                })
}

/// One `tools/call`: the tool result (a refusal is a result with isError),
/// then the host-status record and the model-facing projection, in that
/// order, once per call. An unknown tool or malformed arguments are errors.
fn tools_call(server: &Server, params: &Value) -> Result<Value, RpcError> {
    let name = params.get("name").cloned().unwrap_or(Value::Null);
    let args = match params.get("arguments") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(value) if !truthy(Some(value)) => Map::new(),
        Some(_) => return Err(RpcError::new(-32602, "arguments must be an object")),
    };
    match call_tool(server, &name, &args) {
        Ok(result) => {
            // W3 N5: what the first screen delivered, read before the
            // model-facing projection; recorded apart from the call.
            let first_screen = (name == "memory_start")
                .then(|| first_screen_observation(&result))
                .flatten();
            // A host registration may ask for the model-facing projection;
            // machine clients keep the full native result (C2a).
            let result = if crate::mcp_compact::requested() {
                crate::mcp_compact::project(name.as_str().unwrap_or_default(), &result)
            } else {
                result
            };
            let workspace = args
                .get("workspace")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .unwrap_or_else(|| server.workspace.clone());
            let installation_refused = result["structuredContent"]["reason_class"]
                .as_str()
                .is_some_and(|r| r.starts_with("installation_"));
            if !installation_refused {
                crate::host_status::record(
                    &server.prefix,
                    &workspace,
                    "tools",
                    if result["isError"] == true {
                        "failed"
                    } else {
                        "pass"
                    },
                    if result["isError"] == true {
                        "mcp_tool_refused"
                    } else {
                        "mcp_tool_returned"
                    },
                    None,
                    &(server.now)(),
                );
                if let Some((status, detail)) = first_screen {
                    crate::host_status::record(
                        &server.prefix,
                        &workspace,
                        "first_screen",
                        status,
                        detail,
                        None,
                        &(server.now)(),
                    );
                }
            }
            Ok(result)
        }
        Err(Failure::UnknownTool) => Err(RpcError::new(
            -32602,
            format!("unknown tool: {}", python_str(&name)),
        )),
        Err(Failure::Invalid(message)) => Ok(json!({
            "isError": true,
            "content": [{"type": "text", "text": message}],
            "structuredContent": {"result": "failed", "reason_class": "invalid_arguments", "reason": message},
        })),
    }
}

fn handle(server: &Server, request: &Value) -> Option<Value> {
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let method = request["method"].as_str().unwrap_or("");
    let params = match request.get("params") {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(value) if value.is_object() => value.clone(),
        Some(_) => {
            return Some(error(
                id,
                -32603,
                "internal error",
                Some(json!("params must be an object")),
            ))
        }
    };
    let framed = |outcome: Result<Value, RpcError>| match outcome {
        Ok(result) => ok(id.clone(), result),
        Err(e) => error(id.clone(), e.code, &e.message, e.data),
    };
    match method {
        "initialize" => Some(framed(dispatch(server, "describe", &params))),
        "notifications/initialized"
        | "notifications/cancelled"
        | "notifications/roots/list_changed" => None,
        "ping" => Some(ok(id, json!({}))),
        "tools/list" => Some(ok(id, json!({"tools": tools()}))),
        "tools/call" => Some(framed(dispatch(server, "tools_call", &params))),
        "resources/list" => Some(framed(dispatch(server, "resource_list", &params))),
        "resources/read" => Some(framed(dispatch(server, "resource_read", &params))),
        "prompts/list" => Some(ok(id, json!({"prompts": []}))),
        _ if !id.is_null() => Some(error(
            id,
            -32601,
            &format!("method not found: {method}"),
            None,
        )),
        _ => None,
    }
}

/// The verify tool's description. With tiers on it no longer asks to replace
/// Bash: iterate on focused tests, run the full declared command once before
/// finishing (finishing requires it), and a declared command run in Bash
/// without a pipe counts as evidence too.
fn verify_description(tiers: bool) -> &'static str {
    if tiers {
        "Run a verification command through Cord: it records the real exit, output digest and \
    tail. Do not pipe to tail/grep. Pass command, or id declared in a committed .cord/verify.json \
    ({\"commands\": {\"all\": {\"run\": \"pytest -q\", \"scope\": \"full\"}}}; scope: focused or full). \
    Iterate on focused tests; a declared command in Bash without a pipe counts too. Run the full id \
    once at the end: finishing requires a full pass on the current code. Unchanged code and command \
    reuse the last receipt; fresh: true reruns."
    } else {
        "Run a verification command (tests, a build check) through Cord instead of Bash. Cord runs it in the workspace \
    and records its real exit, full-output digest and tail. Do not pipe through tail/grep. Pass command, or id for a command \
    the project declares in a committed .cord/verify.json ({\"commands\": {\"unit\": \"pytest -q\"}}). \
    When the code and the command are unchanged since the last run, the last receipt is returned without \
    running again (marked reused); pass fresh: true to rerun, e.g. for a flaky test."
    }
}

fn tools() -> Value {
    tools_for(verify_record::tiers_enabled())
}

/// The definitions for one verification configuration, so the budget is
/// checked for both and not only for the one the test process runs under.
fn tools_for(tiers: bool) -> Value {
    let fields: Map<String, Value> = FIELDS.iter().map(|k| (k.to_string(), json!({}))).collect();
    json!([
        {"name": "memory_start",
         "description": "Read task state and code validity; fresh if nothing is saved. Read-only except fresh/new_task. history reads original prompts, checks and saves; it does not select a task.",
         "inputSchema": {"type": "object", "properties": {
             "workspace": {"type": "string", "description": "Workspace path; default: server cwd."},
             "work_id": {"type":"string", "description":"Task id from new_task; omit to use this process binding, otherwise the default task."},
             "new_task": {"type":"boolean", "description":"Create separate task; return random work_id. Incompatible with work_id/fresh/history or a process binding."},
             "fresh": {"type": "boolean", "description": "New independent default task; retain old continuation as evidence. Incompatible with work_id or a process binding."},
             "full": {"type": "boolean", "description": "Return the full first screen even if unchanged on this connection."},
             "details": {"type":"object", "description":"Read field; context=derived sections. Items: from; bytes: offset. Join chunks and check digest. Carry observation_sha256 across pages; required after context offset 0.",
                 "properties": {
                     "field":{"enum":["context","stage","summary","evidenceRefs","unresolved","constraints","objective","next","structure","structure_audit"]},
                     "capsule_sha256":{"type":"string"},
                     "offset":{"type":"integer","minimum":0},
                     "from":{"type":"integer"},
                     "observation_sha256":{"type":"string"},
                     "max_bytes":{"type":"integer","minimum":2048,"maximum":32768}},
                 "required":["field","capsule_sha256"], "additionalProperties":false},
             "history": {"type": "object", "description": "Read this task's history, not start. kind=prompt selects earlier instructions.",
                 "properties": {
                     "kind": {"enum": ["prompt", "verification", "save", "refusal"]},
                     "unlinked": {"type": "boolean"},
                     "relation": {"type": "string"},
                     "grep": {"type": "string", "description": "Case-insensitive text to find."},
                     "last": {"type": "integer", "description": "How many of the latest matches to select (default 20)."},
                     "max_bytes": {"type":"integer", "minimum":2048, "maximum":16384, "description":"Complete tool result UTF-8 byte budget (default 4096); RPC framing excluded."},
                     "cursor": {"type":"string", "description":"Continue page.next_cursor with the same task and filters. Long records appear as lossless JSON fragments; source truncation stays explicit."}},
                 "additionalProperties": false}},
             "additionalProperties": false}},
        {"name": "memory_save",
         "description": "Save changes; omitted fields inherit. stage_note: progress; unresolved_add: obligations; unresolved_done: index or read ref plus evidence (Cord hashes workspace files). constraints_add and next add rules and plans. Whole fields replace. Runs are recorded; save conclusions. The runtime decides phase transitions.",
         "inputSchema": {"type": "object", "properties": {
             "workspace": {"type": "string"},
             "work_id": {"type":"string", "description":"Task id from memory_start; omit when bound."},
             "task_operation": {"type":"object", "description":"Fork or join explicit tasks in the same world; cannot combine with field/phase changes. Child closure never closes parent obligations.",
               "properties":{"kind":{"enum":["fork","join"]},"expected_parent":{"type":"string"},
                 "children":{"type":"array","minItems":1,"maxItems":2,"items":{"type":"object","properties":{"work_id":{"type":"string"},"capsule_sha256":{"type":"string"}},"required":["work_id","capsule_sha256"],"additionalProperties":false}}},
               "required":["kind","expected_parent"],"additionalProperties":false},
             "stage_note": {"type": "string", "description": "One line: where the work is now."},
             "unresolved_add": {"type": "array", "items": {"anyOf": [{"type": "string"},
                 {"type": "object", "description": "Short obligation linked to its recorded instruction (session + prompt sha256 from memory_start history:{kind:prompt}). Do not restate the instruction.",
                  "properties": {"text": {"type": "string"}, "source": {"type": "object", "properties": {"kind": {"const": "prompt"}, "session": {"type": "string"}, "sha256": {"type": "string"}}, "required": ["session", "sha256"], "additionalProperties": false}},
                  "required": ["text", "source"], "additionalProperties": false}]}},
             "backed_by": {"type": "array", "description": "Link a requirement (relation: its structure id, or text: its exact text or sha256:… ref) to what backs it: {check: an id in .cord/verify.json}, {run: a verify recording.execution_id}, or for a process rule {paths: {unchanged: [\"tests/**\"]}} (Cord reads from Git whether they changed). criterion: one sentence on what the check asserts; a criterion alone is a declaration without a check. Unbound claims count separately. Cord checks existence and freshness, not coverage.",
                 "items": {"type": "object", "properties": {"text": {"type": "string"}, "relation": {"type": "string"}, "check": {"type": "string"}, "run": {"type": "string"}, "criterion": {"type": "string", "maxLength": 2000},
                     "paths": {"type": "object", "properties": {"unchanged": {"type": "array", "minItems": 1, "maxItems": 10, "items": {"type": "string", "maxLength": 200}}}, "required": ["unchanged"], "additionalProperties": false}}, "additionalProperties": false}},
             "project_ref": {"type":"object", "properties":{"project_id":{"type":"string"},"adopted_revision":{"type":"integer","minimum":1},"adopted_digest":{"type":"string"}},"required":["project_id","adopted_revision","adopted_digest"],"additionalProperties":false},
             "structure_delta": {"type": "object", "description": "On a structure change: {read_revision, changes:[{op?: add|revoke|retract|review|depends_on_revise|settle_propose, kind, text, quote?: user's words, target?: id, scope?, paths?, depends_on?: files (or dataset|schema) it holds on; [] = none; else unknown}]}. review: {target, expected:{edge id: token}} = re-checked; depends_on_revise: {target, remove?: [edge ids], add?: [files]}. settle_propose: {reason:\"done\", members:[{target, item}]}; then see details structure."},
             "interpretations": {"type": "array", "description": "Your reading of a requirement: {text or relation: id, reading, unspecified: [{point, choice, kind?: conflict|unchecked}]}: what it left open and what you chose. A claim shown to the user.",
                 "items": {"type": "object", "properties": {"text": {"type": "string"}, "relation": {"type": "string"}, "reading": {"type": "string", "maxLength": 2000},
                           "unspecified": {"type": "array", "maxItems": 10, "items": {"type": "object", "properties": {"point": {"type": "string", "maxLength": 400}, "choice": {"type": "string", "maxLength": 400}, "kind": {"enum": ["choice", "conflict", "unchecked"]}}, "required": ["point", "choice"], "additionalProperties": false}}},
                           "required": ["reading"], "additionalProperties": false}},
             "unresolved_source": {"type": "array", "description": "Link recorded instruction to matching obligation text.",
                 "items": {"type": "object", "properties": {"text": {"type": "string"}, "source": {"type": "object", "properties": {"kind": {"const": "prompt"}, "session": {"type": "string"}, "sha256": {"type": "string"}}, "required": ["session", "sha256"], "additionalProperties": false}},
                           "required": ["text", "source"], "additionalProperties": false}},
             "unresolved_done": {"type": "array", "items": {"type": "object", "properties": {
                 "index": {"type": "integer"}, "text": {"type": "string"},
                 "ref":{"type":"object","properties":{"task":{"type":["string","null"]},"capsule_sha256":{"type":"string"},"field":{"const":"unresolved"},"position":{"type":"integer","minimum":0},"text_sha256":{"type":"string"}},"required":["task","capsule_sha256","field","position"],"additionalProperties":false},
                 "evidence": {"type": "object", "properties": {"locator": {"type": "string"}, "sha256": {"type": "string"}, "note": {"type": "string"}}, "required": ["locator"]}},
                 "required": ["evidence"]}},
             "constraints_add": {"type": "array", "items": {"type": "string"}},
             "next": {"type": "string", "description": "The single next step."},
             "report": {"type": "boolean", "description": "Full report at delivery; default false."},
             "report_language": {"type":"string","enum":["en","zh"],"description":"Only if explicitly requested this turn; otherwise omit."},
             "fields": {"type": "object",
                 "description": "Replace only changed whole fields (e.g. objective or constraints); omitted fields inherit.",
                 "properties": fields, "additionalProperties": false},
             "phase": {"type": "string", "description": "Workflow phase to enter (forward one step, or back to re-plan)."},
             "carry_over": {"type": "boolean", "description": "Finish with open obligations carried to the next work."}},
             "additionalProperties": false}},
        {"name": "verify",
         "description": verify_description(tiers),
         "inputSchema": {"type": "object", "properties": {
             "workspace": {"type": "string"},
             "work_id": {"type":"string", "description":"Task id from memory_start; omit when bound."},
             "command": {"type": "string", "description": "Shell command to run, e.g. \"pytest -q\"."},
             "id": {"type": "string", "description": "Id of a command declared in the committed .cord/verify.json."},
             "request_id": {"type":"string", "description":"Local submit requires a stable id; repeats do not execute again."},
             "expected_basis": {"type":"object", "description":"Refuse unless the current basis equals this object; grants nothing."},
             "expected_conditions": {"type":"string", "description":"Refuse before running when the task conditions differ; grants nothing."},
             "execution_id": {"type":"string", "description":"Local query/cancel handle."},
             "operation": {"type":"string", "enum":["wait","submit","query","cancel"], "description":"Use submit for long runs; query/cancel use returned next_call. wait blocks."},
             "timeout_s": {"type": "integer", "description": "Default 900, at most 3600."},
             "fresh": {"type": "boolean", "description": "Run again even when the code is unchanged since the last run."}},
             "additionalProperties": false}}
    ])
}

// ── running the CLI contract ────────────────────────────────────────────────

fn run(mut command: Command, cwd: &Path, input: Option<&str>, timeout: Duration) -> Output {
    let _timing = crate::timing::span("mcp.subprocess");
    command
        .current_dir(cwd)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(_) => {
            let _ = crate::timing::collect_child(String::new(), 127, _timing.id());
            return Output {
                code: 127,
                stdout: String::new(),
                stderr: "cord-plg not found".into(),
            };
        }
    };
    if let (Some(text), Some(mut stdin)) = (input, child.stdin.take()) {
        let bytes = text.as_bytes().to_vec();
        thread::spawn(move || {
            let _ = stdin.write_all(&bytes);
        });
    }
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let out = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let err = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr.read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => thread::sleep(Duration::from_millis(5)),
            Err(_) => break None,
        }
    };
    let stdout = String::from_utf8_lossy(&out.join().unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&err.join().unwrap_or_default()).into_owned();
    let code = status.as_ref().map_or(124, |s| s.code().unwrap_or(1));
    let stderr = crate::timing::collect_child(stderr, code, _timing.id());
    match status {
        Some(status) => Output {
            code: status.code().unwrap_or(1),
            stdout,
            stderr,
        },
        None => Output {
            code: 124,
            stdout: String::new(),
            stderr: "cord-plg timed out".into(),
        },
    }
}

impl Server {
    /// This binary once more, as the CLI dispatch would run it.
    fn native(
        &self,
        mode: &str,
        args: &[&str],
        cwd: &Path,
        input: Option<&str>,
        env: &[(&str, &str)],
    ) -> Output {
        let mut command = Command::new(&self.native);
        command
            .arg("--prefix")
            .arg(&self.prefix)
            .args(["--mode", mode]);
        // As the dispatch: a policy selects the projection (bundle / agent view).
        if env.iter().any(|(k, _)| *k == "CORD_PLG_MCP_START_BUNDLE") || mode == "agent" {
            if let Ok(policy) = std::env::var("CORD_PLG_POLICY") {
                if !policy.is_empty() {
                    let path = Path::new(&policy);
                    command.arg("--policy").arg(if path.is_absolute() {
                        path.to_path_buf()
                    } else {
                        cwd.join(path)
                    });
                }
            }
        }
        command.args(args);
        command
            .env("CORD_PLG_PREFIX", &self.prefix)
            .env_remove("CORD_PLG_MCP_START_BUNDLE")
            .env_remove("PWD");
        for (key, value) in env {
            command.env(key, value);
        }
        run(command, cwd, input, CALL_TIMEOUT)
    }

    fn native_for_work(
        &self,
        mode: &str,
        args: &[&str],
        cwd: &Path,
        input: Option<&str>,
        env: &[(&str, &str)],
        work: Selection<'_>,
    ) -> Output {
        let mut args = args.to_vec();
        if let Some(id) = work.id() {
            args.extend(["--work-id", id]);
        }
        self.native(mode, &args, cwd, input, env)
    }

    /// The installed CLI, for management reads.
    fn cli(&self, args: &[&str], cwd: &Path) -> Output {
        let mut command = Command::new(&self.cli);
        command
            .args(args)
            .env("CORD_PLG_PREFIX", &self.prefix)
            .env_remove("CORD_PLG_MCP_START_BUNDLE");
        run(command, cwd, None, CALL_TIMEOUT)
    }
}

fn parse_json(text: &str) -> Option<Value> {
    let last = text.trim().lines().last()?;
    serde_json::from_str(last).ok()
}

/// JSON indented one space per level (as the CLI prints for people).
fn pretty(value: &Value) -> String {
    fn write(value: &Value, depth: usize, out: &mut String) {
        let pad = |n: usize| " ".repeat(n);
        match value {
            Value::Array(items) if !items.is_empty() => {
                out.push_str("[\n");
                for (i, item) in items.iter().enumerate() {
                    out.push_str(&pad(depth + 1));
                    write(item, depth + 1, out);
                    out.push_str(if i + 1 < items.len() { ",\n" } else { "\n" });
                }
                out.push_str(&pad(depth));
                out.push(']');
            }
            Value::Object(map) if !map.is_empty() => {
                out.push_str("{\n");
                for (i, (key, item)) in map.iter().enumerate() {
                    out.push_str(&pad(depth + 1));
                    out.push_str(&Value::String(key.clone()).to_string());
                    out.push_str(": ");
                    write(item, depth + 1, out);
                    out.push_str(if i + 1 < map.len() { ",\n" } else { "\n" });
                }
                out.push_str(&pad(depth));
                out.push('}');
            }
            other => out.push_str(&other.to_string()),
        }
    }
    let mut out = String::new();
    write(value, 0, &mut out);
    out
}

fn tool_result(output: &Output, text: Option<String>) -> Value {
    let obj = parse_json(&output.stdout)
        .filter(Value::is_object)
        .unwrap_or_else(|| {
            let tail: String = output
                .stderr
                .chars()
                .rev()
                .take(2000)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            json!({"result": "failed", "reason_class": "cli_output_invalid", "stderr": tail})
        });
    let failed = output.code != 0 || !matches!(obj["result"].as_str(), Some("pass" | "ready"));
    if obj["command"] == "history" && obj.get("page").is_some() && output.code == 0 {
        return crate::task_report::history_page::mcp_result(&obj);
    }
    let mut result = json!({"content": [{"type": "text", "text": text.unwrap_or_else(|| pretty(&obj))}],
        "structuredContent": obj});
    if failed {
        result["isError"] = json!(true);
    }
    result
}

/// W3 N5: a returned first screen is `view_complete` or `view_degraded` (it
/// left whole items out and said which); a shell that cannot fit is
/// `view_unfit`. A refusal, a details or history read, or an unchanged view
/// is not an observation of the first screen.
fn first_screen_observation(result: &Value) -> Option<(&'static str, &'static str)> {
    let view = &result["structuredContent"]["agent_view"];
    if view["text"].is_string() {
        return Some(if view["view_incomplete"].is_object() {
            ("pass", "view_degraded")
        } else {
            ("pass", "view_complete")
        });
    }
    match view["reason_class"].as_str() {
        Some("projection_budget_exceeded") => Some(("failed", "view_unfit")),
        _ => None,
    }
}

fn is_error(result: &Value) -> bool {
    result["isError"] == true
}

fn workspace_of(server: &Server, args: &Map<String, Value>) -> Result<PathBuf, Failure> {
    crate::input::workspace_of(&server.workspace, args).map_err(Failure::Invalid)
}

/// W3: the last provision recorded in this connection's session for `work`.
fn last_provision(prefix: &Path, conn_sid: &str, work: Selection<'_>) -> Value {
    let Ok(log) = crate::session::read(prefix, conn_sid) else {
        return Value::Null;
    };
    log["events"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .find(|e| {
            e["kind"] == "report_delivered"
                && Selection::parse(e["work_id"].as_str()).ok() == Some(work)
        })
        .map(|e| json!({"report_sha256": e["report_sha256"], "at": e["ts"], "channel": e["channel"]}))
        .unwrap_or(Value::Null)
}

/// Freeze this connection's event range after any real save has been recorded.
fn connection_events(
    server: &Server,
    ws: &Path,
    work: Selection<'_>,
    sid: &str,
    saved: Option<(&Value, bool)>,
) -> Result<Vec<Value>, String> {
    if crate::session::read_admission(&server.prefix, sid)?.is_none() {
        crate::session::open(
            &server.prefix,
            sid,
            &ws.to_string_lossy(),
            "cord_mcp",
            Some("mcp-connection"),
            &(server.now)(),
        )?;
    }
    if let Some((capsule, progress)) = saved {
        let mut e = json!({"kind":"mcp_save", "save_accepted":true,
        "capsule_sha256":capsule, "stage_declared":progress});
        if let Some(id) = work.id() {
            e["work_id"] = json!(id);
        }
        crate::session::record(&server.prefix, sid, &e, &(server.now)())?;
    }
    let log = crate::session::read(&server.prefix, sid)?;
    Ok(log["events"].as_array().cloned().unwrap_or_default())
}

/// W3: provide a requested report through this connection: freeze the range
/// (this connection's session events since its last provision for the task),
/// render range paragraph + body, digest, record `report_delivered`
/// (channel tool_receipt, level provided) in the connection's session, and
/// return the reply fields. Display is never confirmed here.
fn provide_report(
    server: &Server,
    ws: &Path,
    work: Selection<'_>,
    conn_sid: &str,
    capsule_now: &Value,
    report: &Value,
    language: Option<&str>,
    latest_instruction: Option<&Value>,
    events: &[Value],
    task_id: &str,
) -> Value {
    let instruction = latest_instruction.and_then(|i| i["text"].as_str());
    let fallback;
    let text = match instruction {
        Some(text) => text,
        None => {
            let result = &report["result_part"];
            fallback = format!(
                "{} {}",
                result["objective"].as_str().unwrap_or(""),
                result["stage"].as_str().unwrap_or("")
            );
            &fallback
        }
    };
    let zh = crate::task_report::report_in_chinese(&server.prefix, language, text);
    let mut counts = crate::hook_runtime::counts_for_events(
        &server.prefix,
        &ws.to_string_lossy(),
        events,
        work,
        capsule_now.as_str(),
    );
    counts.execution_coverage_unknown = true;
    let unreadable = counts
        .saves_unavailable
        .as_deref()
        .map(|reason| crate::hook_runtime::unreadable_saves_fields(events, work, reason));
    counts.saves_given_up = unreadable
        .as_ref()
        .is_some_and(|f| f.contains_key("saves_given_up"));
    let body = crate::task_report::user_report_text(report, zh, Some(counts));
    let project = &report["result_part"]["project"];
    let now = (server.now)();
    let last = events.iter().rposition(|e| {
        crate::hook_runtime::provision_advances(e)
            && Selection::parse(e["work_id"].as_str()).ok() == Some(work)
    });
    let (start, previous) = match last {
        Some(i) => (
            i + 1,
            json!({"report_sha256": events[i]["report_sha256"], "at": events[i]["ts"], "channel": events[i]["channel"]}),
        ),
        None => (0, Value::Null),
    };
    let scope = json!({"start": start, "end": events.len(), "start_imprecise": false,
        "previous": previous, "capsule_sha256": capsule_now, "connection_id": connection_id(),
        "session":conn_sid, "task_id":task_id,
        // P1: the project version and adoption this text was written with
        // (versions only); a retrieval returns this text, never a re-render.
        "project": crate::checkpoint_store::project::version_of(project)});
    let since = match &previous {
        Value::Null if zh => "本连接首次提供；其他连接的提供未计".to_owned(),
        Value::Null => {
            "first provision on this connection; other connections' provisions not counted"
                .to_owned()
        }
        prev => {
            let at = prev["at"].as_str().unwrap_or("?");
            if zh {
                format!("自本连接上次提供（{at}）以来")
            } else {
                format!("since this connection's last provision ({at})")
            }
        }
    };
    let head = if zh {
        format!(
            "范围：本连接事件 {start}–{}，{since}；显示未确认。",
            events.len()
        )
    } else {
        format!(
            "Range: this connection's events {start}–{}, {since}; display unconfirmed.",
            events.len()
        )
    };
    let text = format!("{head}\n\n{body}");
    let sha = format!("sha256:{:x}", Sha256::digest(text.as_bytes()));
    let retrieve = crate::task_report::retrieve_command(work, &sha, conn_sid);
    let mut record = json!({"kind": "report_delivered", "channel": "tool_receipt", "level": "provided",
        "sha256": sha, "report_sha256": sha, "scope": scope, "retrieve": retrieve,
        "bytes": text.len(), "text": text, "connection_id": connection_id()});
    if let Some(id) = work.id() {
        record["work_id"] = json!(id);
    }
    for (k, v) in unreadable.into_iter().flatten() {
        record[k] = v;
    }
    if let Err(reason) = crate::session::record(&server.prefix, conn_sid, &record, &now) {
        return json!({"report_status":"unavailable", "reason":format!("provision_record_failed:{reason}"), "capsule_sha256": capsule_now});
    }
    json!({"schema":"cord-user-report/v1", "report_status":"provided", "workspace": ws,
        "work_id": work.id(), "capsule_sha256": capsule_now,
        "text_sha256": sha, "scope": scope, "display": "unconfirmed",
        "delivery":"provided_to_agent", "connection_id": connection_id(), "retrieve": retrieve, "text": text})
}

fn call_tool(server: &Server, name: &Value, args: &Map<String, Value>) -> Result<Value, Failure> {
    let result = {
        let _timing = crate::timing::span("mcp.tools_call");
        call_tool_timed(server, name, args)
    };
    // W4 diagnostic: one stderr line per tool call when CORD_PLG_TIMING=1; the
    // context is the tool name only. The reply is unchanged either way.
    let tool = match name.as_str() {
        Some("memory_start" | "memory_save" | "verify") => name.as_str().unwrap_or("tool"),
        _ => "other",
    };
    crate::timing::emit(
        || format!("mcp {tool}"),
        result.as_ref().is_ok_and(|v| {
            !is_error(v)
                && !matches!(
                    v["structuredContent"]["result"].as_str(),
                    Some("fail" | "failed")
                )
        }),
    );
    result
}

fn call_tool_timed(
    server: &Server,
    name: &Value,
    args: &Map<String, Value>,
) -> Result<Value, Failure> {
    let client_info = server.client_info.get_or_init(|| Value::Null);
    if let Some(mut refusal) = server.installation_guard() {
        refusal["structuredContent"]["installation"]["client_info"] = client_info.clone();
        recovery::installation(server, name, args, &mut refusal);
        if refusal["structuredContent"]["reason_class"] != "installation_upgraded" {
            if let Some(content) = refusal["content"].as_array_mut() {
                content
                    .push(json!({"type":"text","text":format!("MCP clientInfo: {client_info}")}));
            }
        }
        return Ok(refusal);
    }
    let mut result = call_tool_admitted(server, name, args);
    if let Ok(value) = &mut result {
        server.installation_changed_during(name.as_str().unwrap_or(""), value);
    }
    result
}

fn call_tool_admitted(
    server: &Server,
    name: &Value,
    args: &Map<String, Value>,
) -> Result<Value, Failure> {
    let admitted = Instant::now();
    let result = call_tool_context(server, name, args);
    if let Err(Failure::Invalid(reason)) = &result {
        // TaskContext can detect a changed repository before native start.
        // Preserve that operational refusal; it is not malformed tool input.
        if reason == "workspace_identity_drift" {
            return Ok(json!({"isError":true,
                "content":[{"type":"text","text":reason}],
                "structuredContent":{"result":"failed","reason_class":reason,
                    "reason":reason,"human_action_required":true,
                    "next":"Inspect the recorded state; do not silently start fresh."}}));
        }
        if reason == "work_id_binding_conflict" {
            return recovery::binding_refusal(server, name, args, admitted);
        }
        if reason.starts_with("task_context_") {
            let binding = server
                .task_context
                .lock()
                .map_err(|_| Failure::Invalid("task_context_lock_failed".into()))?;
            if let Some(context) = binding.as_ref() {
                let receipt = checkpoint_ledger::record_unexecuted_refusal(
                    &server.prefix,
                    &context.workspace,
                    context.storage_selection(),
                    name.as_str().unwrap_or("unknown"),
                    reason,
                    &(server.now)(),
                    admitted.elapsed().as_millis() as u64,
                );
                return Ok(
                    json!({"isError":true,"content":[{"type":"text","text":reason}],
                    "structuredContent":{"result":"failed","reason_class":reason,
                        "task_context":context.as_value(),"refusal":receipt}}),
                );
            }
        }
    }
    result
}

fn call_tool_context(
    server: &Server,
    name: &Value,
    args: &Map<String, Value>,
) -> Result<Value, Failure> {
    let tool = name.as_str().unwrap_or("");
    // Binding changes task lookup, not the public workspace argument grammar.
    if args.contains_key("workspace") {
        workspace_of(server, args)?;
    }
    let preview =
        tool == "memory_start" && (args.contains_key("history") || args.contains_key("details"));
    // Keep the guard through admission/execution: a server connection has one
    // selected task. A second process has its own guard; restart forgets it.
    let mut binding_slot = server
        .task_context
        .lock()
        .map_err(|_| Failure::Invalid("task_context_lock_failed".into()))?;
    let mut binding = binding_slot.clone();
    if tool == "verify" && crate::verification_continuation::is_control(args) {
        return verify_with_context(server, args, binding.as_ref());
    }
    let inherited = work_selection::request_work_id(args).map_err(Failure::Invalid)?;
    if let Some(context) = binding.as_mut() {
        let old_default = context.storage_work_id.is_none();
        context
            .refresh_registration(&server.prefix)
            .map_err(Failure::Invalid)?;
        if old_default
            && context.storage_work_id.is_some()
            && !(tool == "memory_start"
                && !preview
                && inherited.as_deref() == Some(context.work_id.as_str()))
        {
            return invalid(format!("task_registration_reselect_required: call memory_start with workspace {} and work_id {}", context.workspace.display(), context.work_id));
        }
    }
    let mut input = args.clone();
    if tool == "memory_start" && !preview && args.contains_key("workspace") {
        if let Some(context) = binding.as_ref() {
            if let Err(reason) = context.require_resource(&workspace_of(server, args)?) {
                // Legacy location bindings already ignore a later cwd hint.
                // Preserve that contract; registered tasks explicitly refuse
                // changing their attachment on this connection.
                if context.snapshot(&server.prefix).map_err(Failure::Invalid)?["capsule"]
                    .get("task_address")
                    .is_some()
                {
                    return invalid(reason);
                }
            }
        }
    }
    let selection = if binding.is_none()
        && tool == "memory_start"
        && !preview
        && !truthy(args.get("fresh"))
        && !truthy(args.get("new_task"))
    {
        let ws = workspace_of(server, args)?;
        match work_selection::TaskContext::select(&server.prefix, &ws, inherited.as_deref()) {
            Ok(context) => Some(context),
            Err(e)
                if (e == "task_context_no_saved_task" || e == "task_context_no_active_task")
                    && inherited.is_none() =>
            {
                None
            }
            // W2: outside any workspace nothing can be selected; the native
            // start says so and names where saved work is.
            Err(e)
                if (e == "git_command_failed" || e == "workspace_not_git")
                    && inherited.is_none() =>
            {
                None
            }
            Err(e) => return invalid(e),
        }
    } else {
        None
    };
    if let Some(context) = binding.as_ref().or(selection.as_ref()).filter(|_| !preview) {
        if inherited.as_deref().is_some_and(|id| id != context.work_id)
            || (tool == "memory_start"
                && (truthy(args.get("fresh")) || truthy(args.get("new_task"))))
        {
            return invalid(
                "task_context_binding_conflict: use another connection to select another task",
            );
        }
        context.validate(&server.prefix).map_err(Failure::Invalid)?;
        if matches!(tool, "verify" | "memory_save") {
            context
                .require_active(&server.prefix)
                .map_err(Failure::Invalid)?;
        }
        if tool == "verify" {
            let resource = if args.contains_key("workspace") {
                workspace_of(server, args)?
            } else {
                context.workspace.clone()
            };
            context
                .require_resource(&resource)
                .map_err(Failure::Invalid)?;
        }
        if tool == "memory_save" {
            if let Some(Value::String(requested)) = args.get("workspace") {
                if crate::git_basis::observe_scope(Path::new(requested)).is_ok() {
                    context
                        .require_resource(Path::new(requested))
                        .map_err(Failure::Invalid)?;
                }
            }
        }
        // The task locator must not replace a command's actual execution cwd.
        if tool != "verify" || !args.contains_key("workspace") {
            input.insert("workspace".into(), json!(context.workspace));
        }
        input.remove("work_id");
        if let Some(id) = &context.storage_work_id {
            input.insert("work_id".into(), json!(id));
        }
    }
    if preview {
        let requested = if args.contains_key("workspace") {
            workspace_of(server, args)?
        } else {
            binding
                .as_ref()
                .map(|c| c.workspace.clone())
                .unwrap_or(server.workspace.clone())
        };
        let id = inherited.as_deref().or_else(|| {
            (!args.contains_key("workspace"))
                .then(|| binding.as_ref().map(|c| c.work_id.as_str()))
                .flatten()
        });
        let preview_context = if binding
            .as_ref()
            .is_some_and(|c| id == Some(c.work_id.as_str()))
        {
            binding.clone()
        } else {
            work_selection::TaskContext::select(&server.prefix, &requested, inherited.as_deref())
                .ok()
        };
        if let Some(context) = preview_context {
            context.validate(&server.prefix).map_err(Failure::Invalid)?;
            input.insert("workspace".into(), json!(context.workspace));
            input.remove("work_id");
            if let Some(id) = context.storage_work_id {
                input.insert("work_id".into(), json!(id));
            }
        }
    }
    // Verification takes an immutable resolved context at launch, never at
    // completion. No model-supplied source text gains authority here.
    let mut result = match tool {
        "verify" => verify_with_context(server, &input, binding.as_ref())?,
        "memory_save" => memory_save_with_context(server, &input, binding.as_ref())?,
        _ => call_tool_inner(server, name, &input)?,
    };
    if !is_error(&result) && tool == "memory_start" && !preview {
        let ws = workspace_of(server, &input)?;
        let selected = result["structuredContent"]["work_id"]
            .as_str()
            .or(inherited.as_deref());
        if let Some(context) = selection.as_ref() {
            context.validate(&server.prefix).map_err(Failure::Invalid)?;
        }
        if binding.is_none() {
            if let Some(context) = selection {
                binding = Some(context);
            } else {
                match work_selection::TaskContext::select(&server.prefix, &ws, selected) {
                    Ok(context) => binding = Some(context),
                    Err(reason)
                        if reason == "task_context_no_saved_task"
                            || reason == "task_context_no_active_task" => {}
                    Err(reason) => return invalid(reason),
                }
            }
        }
    }

    if let Some(context) = binding.as_ref().filter(|_| !preview) {
        result["structuredContent"]["task_context"] = context.as_value();
        // W2: the shared task identity says how this consumer is bound.
        if result["structuredContent"]["task"].is_object() {
            result["structuredContent"]["task"]["binding"] = json!("connection");
        }
        if result["structuredContent"]["user_report"].is_object() {
            result["structuredContent"]["user_report"]["work_id"] = json!(context.work_id);
        }
    } else if tool == "memory_start" && !preview && !is_error(&result) {
        result["structuredContent"]["task_context"] = json!({"binding":"unbound",
            "reason":"no_active_saved_task", "trusted_user_input":false});
    }
    if !is_error(&result) {
        *binding_slot = binding;
    }
    Ok(result)
}

fn call_tool_inner(
    server: &Server,
    name: &Value,
    args: &Map<String, Value>,
) -> Result<Value, Failure> {
    let admitted = Instant::now();
    let result = match name.as_str() {
        Some("memory_start") => memory_start(server, args),
        Some("memory_save") => memory_save(server, args),
        Some("verify") => verify(server, args),
        _ => Err(Failure::UnknownTool),
    };
    if let Err(Failure::Invalid(reason)) = &result {
        if reason == "work_id_binding_conflict" {
            return recovery::binding_refusal(server, name, args, admitted);
        }
    }
    result
}

// ── memory_start ────────────────────────────────────────────────────────────

/// The combined start the adapter unwraps, or `None` when the reply is not one.
/// A malformed bundle is refused, never retried through another route.
fn unwrap_bundle(output: &Output) -> Option<Result<Value, Value>> {
    let bundle = parse_json(&output.stdout)?;
    if bundle.get("cord_plg_start_bundle").is_none() {
        return None;
    }
    let valid = bundle["cord_plg_start_bundle"].as_i64() == Some(1)
        && bundle["cord_plg_start_bundle"].is_i64()
        && bundle["start"].is_object()
        && bundle
            .get("text")
            .is_some_and(|t| t.is_null() || t.is_string())
        && bundle
            .get("record")
            .is_none_or(|v| v.is_null() || v.is_object())
        && bundle
            .get("projection_error")
            .is_none_or(|v| v.is_null() || v.is_string())
        && (bundle.get("workflow").is_none()
            || bundle["workflow"].is_null()
            || bundle["workflow"].is_object());
    if !valid {
        let refused = Output {
            code: 1,
            stdout: json!({"result": "failed", "reason_class": "start_bundle_invalid"}).to_string(),
            stderr: output.stderr.clone(),
        };
        return Some(Err(tool_result(&refused, None)));
    }
    let start = Output {
        code: output.code,
        stdout: bundle["start"].to_string(),
        stderr: output.stderr.clone(),
    };
    let mut result = tool_result(&start, bundle["text"].as_str().map(str::to_owned));
    if truthy(bundle.get("workflow")) {
        result["structuredContent"]["workflow"] = bundle["workflow"].clone();
    }
    // Transport the already rendered, bounded view from this same start. Do not
    // read a capsule again or derive another interpretation of its validity.
    let mut view = json!({"text": null, "reason_class": bundle["projection_error"].as_str()
        .unwrap_or("projection_record_unavailable")});
    if bundle["text"].is_string() && bundle["record"].is_object() {
        view = json!({"text": bundle["text"]});
        for key in [
            "renderer",
            "policy",
            "capsule_sha256",
            "basis",
            "validity",
            "unknown_fields",
            "sections_given",
            "sections_omitted",
            "bytes",
            "budget",
            "text_sha256",
            "selection",
            "view_incomplete",
        ] {
            if key == "selection" || key == "view_incomplete" {
                // W3 N3: absent for a v0 pack; null when nothing was left out.
                if let Some(value) = bundle["record"].get(key) {
                    view[key] = value.clone();
                }
                continue;
            }
            view[key] = bundle["record"][key].clone();
        }
    }
    result["structuredContent"]["agent_view"] = view;
    // W3 N4: a view that left items out is a returned view (isError false);
    // only a v0 pack's overflow, or a shell that cannot fit, is a failure.
    if matches!(
        bundle["projection_error"].as_str(),
        Some("projection_budget_exceeded")
    ) {
        result["isError"] = json!(true);
        result["content"] = json!([{"type":"text", "text":
            "Required task state exceeds the first-screen budget. This view is incomplete; read the bound capsule resource before continuing."}]);
    }
    Some(Ok(result))
}

fn work_of(args: &Map<String, Value>) -> Result<Option<String>, Failure> {
    work_selection::request_work_id(args).map_err(Failure::Invalid)
}

fn memory_start(server: &Server, args: &Map<String, Value>) -> Result<Value, Failure> {
    let ws = workspace_of(server, args)?;
    let work_id = work_of(args)?;
    let work = Selection::parse(work_id.as_deref()).map_err(Failure::Invalid)?;
    if let Some(details) = args.get("details") {
        if ["history", "fresh", "new_task"]
            .iter()
            .any(|key| args.contains_key(*key))
        {
            return invalid("details cannot combine with history, fresh or new_task");
        }
        let query = details
            .as_object()
            .ok_or_else(|| Failure::Invalid("details must be an object".into()))?;
        return checkpoint_detail(server, &ws, work, query);
    }
    let new_task = match args.get("new_task") {
        None | Some(Value::Bool(false)) => false,
        Some(Value::Bool(true)) => true,
        _ => return invalid("new_task must be a boolean"),
    };
    if new_task
        && (work.id().is_some() || truthy(args.get("fresh")) || args.contains_key("history"))
    {
        return invalid(
            "new_task cannot combine with work_id, fresh, history or a process binding",
        );
    }
    if work.id().is_some() && truthy(args.get("fresh")) {
        return invalid("fresh cannot combine with work_id or a process binding; create new work from an unbound process");
    }
    if let Some(query) = args.get("history").filter(|v| !v.is_null()) {
        let Some(query) = query.as_object() else {
            return invalid("history must be an object");
        };
        let mut argv: Vec<String> = vec!["history".into()];
        for (key, flag) in [
            ("kind", "--kind"),
            ("grep", "--grep"),
            ("cursor", "--cursor"),
            ("relation", "--relation"),
        ] {
            match query.get(key) {
                None | Some(Value::Null) => {}
                Some(Value::String(v)) => argv.extend([flag.to_owned(), v.clone()]),
                Some(_) => return invalid(format!("history.{key} must be a string")),
            }
        }
        match query.get("unlinked") {
            None | Some(Value::Null) | Some(Value::Bool(false)) => {}
            Some(Value::Bool(true)) => argv.push("--unlinked".into()),
            Some(_) => return invalid("history.unlinked must be a boolean"),
        }
        match query.get("last") {
            None | Some(Value::Null) => {}
            Some(Value::Number(n)) if n.as_u64().is_some() => {
                argv.extend(["--last".into(), n.to_string()])
            }
            Some(_) => return invalid("history.last must be a non-negative integer"),
        }
        match query.get("max_bytes") {
            None => {}
            Some(Value::Number(n)) if n.as_u64().is_some_and(|n| (2048..=16384).contains(&n)) => {
                argv.extend(["--max-bytes".into(), n.to_string()]);
            }
            _ => return invalid("history.max_bytes must be an integer between 2048 and 16384"),
        }
        return Ok(tool_result(
            &server.native_for_work(
                "json",
                &argv.iter().map(String::as_str).collect::<Vec<_>>(),
                &ws,
                None,
                &[],
                work,
            ),
            None,
        ));
    }
    if new_task || truthy(args.get("fresh")) {
        return Ok(tool_result(
            &server.native_for_work(
                "json",
                &["start", if new_task { "--new-task" } else { "--fresh" }],
                &ws,
                None,
                &[],
                work,
            ),
            None,
        ));
    }
    let output = server.native_for_work(
        "json",
        &["start"],
        &ws,
        None,
        &[("CORD_PLG_MCP_START_BUNDLE", "1")],
        work,
    );
    match unwrap_bundle(&output) {
        Some(Ok(mut result)) | Some(Err(mut result)) => {
            if matches!(
                result["structuredContent"]["agent_view"]["reason_class"].as_str(),
                Some("projection_budget_exceeded")
            ) {
                let state = &result["structuredContent"];
                if let Some(sha) = state["continuation"]["capsule_sha256"]
                    .as_str()
                    .or_else(|| state["retained_checkpoint"]["capsule_sha256"].as_str())
                {
                    let task = state["work_id"]
                        .as_str()
                        .map(|id| format!("work_id={id}&"))
                        .unwrap_or_default();
                    let uri = format!(
                        "cord-memory://workspace{}/capsule?{task}capsule_sha256={sha}",
                        ws.display()
                    );
                    result["content"][0]["text"] = json!(format!("Required task state exceeds the first-screen budget. This view is incomplete; read the full verified capsule before continuing: {uri}"));
                    result["structuredContent"]["agent_view"]["capsule_resource"] = json!(uri);
                }
            }
            if !is_error(&result) && !truthy(args.get("full")) {
                unchanged_since_delivery(server, &ws, work, &mut result);
            }
            Ok(result)
        }
        None => {
            let result = tool_result(&output, None);
            if is_error(&result) {
                return Ok(result);
            }
            let view = server.native_for_work("agent", &["start"], &ws, None, &[], work);
            let mut result =
                tool_result(&output, Some(view.stdout).filter(|t| !t.trim().is_empty()));
            result["structuredContent"]["agent_view"] =
                json!({"text": null, "reason_class": "start_bundle_unavailable"});
            let wf = if work.id().is_some() {
                server.native_for_work("json", &["workflow"], &ws, None, &[], work)
            } else {
                server.cli(&["--json", "workflow", "show"], &ws)
            };
            if wf.code == 0 {
                if let Some(workflow) = parse_json(&wf.stdout)
                    .map(|w| w["workflow"].clone())
                    .filter(|w| truthy(Some(w)))
                {
                    result["structuredContent"]["workflow"] = workflow;
                }
            }
            Ok(result)
        }
    }
}

/// R1: when this connection already returned exactly this first screen for
/// this task, return a short "unchanged" view instead of the same text again.
/// Only this process's own deliveries count (it knows what it sent); a changed
/// view, a different task, `full: true`, history and details always get the
/// whole text.
fn unchanged_since_delivery(server: &Server, ws: &Path, work: Selection<'_>, result: &mut Value) {
    let Some(text) = result["structuredContent"]["agent_view"]["text"]
        .as_str()
        .map(str::to_owned)
    else {
        return;
    };
    let sha = format!("sha256:{:x}", Sha256::digest(text.as_bytes()));
    let key = format!("{}\0{}", ws.display(), work.id().unwrap_or(""));
    let Ok(mut delivered) = server.delivered.lock() else {
        return;
    };
    match delivered.get(&key) {
        Some((last, when)) if *last == sha => {
            // W3 X16: an incomplete view stays incomplete when it is not sent
            // again; reading one page of it did not deliver the rest.
            let incomplete = result["structuredContent"]["agent_view"]["view_incomplete"].clone();
            let mut note = format!(
                "The first screen is unchanged since this connection returned it at {when} ({}): nothing new. Pass full: true to get it again.",
                &sha[..19]
            );
            if incomplete.is_object() {
                note.push_str(" That view was incomplete: what it listed as not shown still holds; read it with memory_start(details) before deciding a related action.");
            }
            result["structuredContent"]["agent_view"] =
                json!({"text": null, "reason_class": "unchanged_since_last_delivery"});
            if incomplete.is_object() {
                result["structuredContent"]["agent_view"]["view_incomplete"] = incomplete;
            }
            result["structuredContent"]["view_unchanged"] = json!({"since": when, "sha256": sha});
            result["content"] = json!([{"type": "text", "text": note}]);
        }
        _ => {
            delivered.insert(key, (sha, (server.now)()));
        }
    }
}

// ── memory_save ─────────────────────────────────────────────────────────────

fn memory_save(server: &Server, args: &Map<String, Value>) -> Result<Value, Failure> {
    memory_save_with_context(server, args, None)
}

fn memory_save_with_context(
    server: &Server,
    args: &Map<String, Value>,
    context: Option<&work_selection::TaskContext>,
) -> Result<Value, Failure> {
    let language = match args.get("report_language") {
        None => None,
        Some(value) => match (args.get("report").and_then(Value::as_bool), value.as_str()) {
            (Some(true), Some(lang @ ("en" | "zh"))) => Some(lang),
            _ => return invalid("report_language requires report:true and en or zh"),
        },
    };
    let ws = workspace_of(server, args)?;
    let work_id = work_of(args)?;
    let work = Selection::parse(work_id.as_deref()).map_err(Failure::Invalid)?;
    // Pre-CLI validation owns this refusal; the CLI owns every outcome after.
    let reject = |reason: &str, message: &str| -> Result<Value, Failure> {
        checkpoint_ledger::record_refusal_for_work(
            &server.prefix,
            "mcp_save",
            reason,
            &(server.now)(),
            &ws,
            work,
        );
        invalid(message)
    };
    if let Some(operation) = args.get("task_operation") {
        if args
            .keys()
            .any(|k| !matches!(k.as_str(), "workspace" | "work_id" | "task_operation"))
        {
            return reject(
                "task_operation_conflict",
                "task_operation cannot include field or phase changes",
            );
        }
        let kind = match operation["kind"].as_str() {
            Some(k @ ("fork" | "join")) => k,
            _ => return reject("task_operation_invalid", "kind must be fork or join"),
        };
        let output = server.native_for_work(
            "json",
            &[kind],
            &ws,
            Some(&operation.to_string()),
            &[],
            work,
        );
        return Ok(tool_result(&output, None));
    }
    if crate::input::report_only(args) {
        let selected;
        let task = match context {
            Some(task) => task,
            None => {
                selected =
                    work_selection::TaskContext::select_readonly(&server.prefix, &ws, work.id())
                        .map_err(Failure::Invalid)?;
                &selected
            }
        };
        let ws = &task.workspace;
        let work = task.storage_selection();
        let (report, latest) =
            crate::task_report::report_with_latest_instruction(&server.prefix, ws, work)
                .map_err(Failure::Invalid)?;
        let snapshot = task.snapshot(&server.prefix).map_err(Failure::Invalid)?;
        if crate::checkpoint_store::parent_finished(&server.prefix, &snapshot["capsule"])
            .map_err(Failure::Invalid)?
        {
            return invalid("task_context_task_closed");
        }
        let capsule = &snapshot["digest"];
        if report["work"]["capsule_sha256"] != *capsule {
            return invalid("report_snapshot_changed");
        }
        let sid = format!("mcp-{}-{}", connection_id(), task.work_id);
        let events = connection_events(server, ws, work, &sid, None).map_err(Failure::Invalid)?;
        let provided = provide_report(
            server,
            ws,
            work,
            &sid,
            capsule,
            &report,
            language,
            latest.as_ref(),
            &events,
            &task.work_id,
        );
        if provided["report_status"] != "provided" {
            return invalid(provided["reason"].as_str().unwrap_or("report_unavailable"));
        }
        let receipt = json!({"result":"ready", "work_id":task.work_id,
            "capsule_sha256":capsule, "user_report":provided});
        return Ok(
            json!({"content":[{"type":"text","text":pretty(&receipt)}],"structuredContent":receipt}),
        );
    }
    let fields = match args.get("fields") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(value) if !truthy(Some(value)) => {
            return reject("fields_json_invalid", "fields must be an object")
        }
        Some(_) => return reject("fields_json_invalid", "fields must be an object"),
    };
    let extra: Vec<&str> = fields
        .keys()
        .map(String::as_str)
        .filter(|k| !FIELDS.contains(k))
        .collect();
    if !extra.is_empty() {
        return reject(
            "fields_unknown_key",
            &format!("unknown fields: {}", extra.join(", ")),
        );
    }
    let ops: Map<String, Value> = OPS
        .iter()
        .filter_map(|k| args.get(*k).map(|v| (k.to_string(), v.clone())))
        .collect();
    let mut payload = fields.clone();
    payload.extend(ops.clone());
    let mut notes = Vec::new();
    if let Some(Value::Array(refs)) = payload.get("evidenceRefs").cloned() {
        payload.insert(
            "evidenceRefs".into(),
            Value::Array(
                refs.into_iter()
                    .map(|r| normalize_evidence(&ws, r, &mut notes))
                    .collect(),
            ),
        );
    }
    if let Some(Value::Array(done)) = payload.get("unresolved_done").cloned() {
        let done = done
            .into_iter()
            .map(|item| match item {
                Value::Object(mut map) if map.contains_key("evidence") => {
                    let evidence = map.remove("evidence").unwrap_or(Value::Null);
                    map.insert(
                        "evidence".into(),
                        normalize_evidence(&ws, evidence, &mut notes),
                    );
                    Value::Object(map)
                }
                other => other,
            })
            .collect();
        payload.insert("unresolved_done".into(), Value::Array(done));
    }
    if payload.is_empty() {
        return reject("nothing_to_save",
            "nothing to save: give stage_note / unresolved_add / unresolved_done / constraints_add / next, or fields");
    }
    if let Some(phase) = args.get("phase").filter(|p| !p.is_null()) {
        match phase.as_str() {
            Some(p) if !p.is_empty() => {
                payload.insert("phase".into(), json!(p));
            }
            _ => return reject("phase_invalid", "phase must be a non-empty string"),
        }
    }
    if truthy(args.get("carry_over")) {
        payload.insert("carry_over".into(), json!(true));
    }
    // All five given and no ops: the classic full save; otherwise a merge.
    let full = FIELDS.iter().all(|k| payload.contains_key(*k)) && ops.is_empty();
    let body = Value::Object(payload).to_string();
    let output = server.native_for_work(
        "json",
        &[if full { "save" } else { "merge" }],
        &ws,
        Some(&body),
        &[
            (
                "CORD_PLG_EXPECT_TASK_GENERATION",
                context.and_then(|c| c.generation.as_deref()).unwrap_or(""),
            ),
            (
                "CORD_PLG_LEDGER_ORIGIN",
                if full { "mcp_save" } else { "mcp_save_merge" },
            ),
        ],
        work,
    );
    let mut result = tool_result(&output, None);
    let prepend = |result: &mut Value, text: String| {
        let mut content = vec![json!({"type": "text", "text": text})];
        content.extend(result["content"].as_array().cloned().unwrap_or_default());
        result["content"] = Value::Array(content);
    };
    if is_error(&result) {
        // The CLI's generic "inspect the recorded state" is for broken state,
        // not a request the agent can fix: say which field and how.
        let sc = &result["structuredContent"];
        let reason = sc["reason_class"]
            .as_str()
            .or_else(|| sc["reason"].as_str())
            .map(str::to_owned);
        if let Some(reason) = reason {
            if let Some(hint) = save_refusal_hint(&reason) {
                let (mut text, next) = refusal_receipt(&reason, &hint);
                // Flow relief: compact hosts drop the prepended text, so the
                // way out also replaces the generic `next` (which points at
                // broken state, not at a request the agent can fix).
                result["structuredContent"]["next"] = json!(next);
                // C1b: a backing or reading that names no requirement gets the
                // requirements it could name, each with its stable reference.
                if matches!(
                    reason.as_str(),
                    "backed_by_item_not_found"
                        | "backed_by_ambiguous"
                        | "interpretation_item_not_found"
                        | "interpretation_ambiguous"
                        | "requirement_claims_unbound_too_many"
                ) {
                    attach_requirement_candidates(server, &ws, work, &mut result, &mut text);
                }
                if matches!(
                    reason.as_str(),
                    "unresolved_item_not_found" | "index_out_of_range"
                ) {
                    if let Some(listing) = open_items_text_for_work(server, &ws, work) {
                        text.push('\n');
                        text.push_str(&listing);
                    }
                }
                // P-R: a too-long obligation or an unknown source gets the
                // recorded instructions it could reference — candidates only.
                if reason.starts_with("field_too_long:unresolved")
                    || reason == "unresolved_source_unknown"
                {
                    let candidates =
                        crate::task_report::recent_prompts(&server.prefix, &ws, work, 3);
                    if !candidates.is_empty() {
                        text.push_str("\nrecorded instructions (newest first; candidates, not a claim of origin):");
                        for c in &candidates {
                            text.push_str(&format!(
                                "\n- session {} sha256 {}: {}",
                                c["session"].as_str().unwrap_or(""),
                                c["sha256"].as_str().unwrap_or(""),
                                c["first_line"].as_str().unwrap_or("")
                            ));
                        }
                        result["structuredContent"]["source_candidates"] = Value::Array(candidates);
                    }
                }
                prepend(&mut result, text);
            }
        }
    } else {
        // Flow relief: claims kept but not bound get the requirements they
        // could name, with stable refs, in the same reply.
        if result["structuredContent"]["requirement_claims_unbound"].is_array() {
            let mut text = result["structuredContent"]["next_claims"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            attach_requirement_candidates(server, &ws, work, &mut result, &mut text);
            notes.push(text);
        }
        // One connection can issue unbound saves to different workspaces. Its
        // journal scope must include the canonical task (including default
        // generations), not just the storage selector's null/default value.
        let task = context
            .cloned()
            .map(Ok)
            .unwrap_or_else(|| work_selection::TaskContext::select(&server.prefix, &ws, work.id()));
        let task_id = task
            .as_ref()
            .map(|t| t.work_id.as_str())
            .unwrap_or("unknown");
        let conn_sid = format!("mcp-{}-{task_id}", connection_id());
        let capsule_now = result["structuredContent"]["capsule_sha256"].clone();
        let progress = args.contains_key("stage_note")
            || args.get("fields").is_some_and(|f| f.get("stage").is_some());
        let connection_events = task.as_ref().map_err(Clone::clone).and_then(|_| {
            connection_events(server, &ws, work, &conn_sid, Some((&capsule_now, progress)))
        });
        // Both views derive from one report; unavailable counts stay null.
        let mut latest_instruction = None;
        let report = if truthy(args.get("report")) {
            crate::task_report::report_with_latest_instruction(&server.prefix, &ws, work).map(
                |(report, latest)| {
                    latest_instruction = latest;
                    report
                },
            )
        } else {
            crate::task_report::report_for_work(&server.prefix, &ws, work)
        };
        let (basis, frame, lines) = crate::task_report::work_views_from_report(&ws, &report);
        result["structuredContent"]["evidence_basis"] = basis;
        for line in lines.iter().filter(|line| line.contains("unavailable:")) {
            let next = result["structuredContent"]["next"]
                .as_str()
                .unwrap_or_default();
            result["structuredContent"]["next"] =
                json!(format!("{next}; {}", line.trim_start_matches("- ")));
        }
        if !frame.is_null() {
            result["structuredContent"]["decision_frame"] = json!({
                "open": frame["open"], "closed": frame["closed"],
                "steps_since_last_closure": frame["steps_since_last_closure"],
                "edits_after_last_verification": frame["edits_after_last_verification"]});
            // P2: every save says which requirements have no current backing.
            let rb = &frame["requirements_backing"];
            if rb["total"].as_u64().is_some_and(|t| t > 0) {
                result["structuredContent"]["unbacked_requirements"] = json!({
                    "count": rb["without_current_backing"], "total": rb["total"],
                    "items": rb["unbacked"]});
                // C1: and which have no criterion (a status summary, not a completion report).
                result["structuredContent"]["requirements_without_criterion"] = json!({
                    "count": rb["without_criterion"], "total": rb["total"],
                    "items": rb["without_criterion_items"]});
            }
        }
        // C1: a request for the workflow's terminal phase is the formal completion
        // entry; refused or accepted, that save carries the completion report
        // (facts and claims kept apart). Other phase requests do not.
        let wf = &result["structuredContent"]["workflow"];
        let requested = args.get("phase").and_then(Value::as_str);
        let terminal = wf["spec"]
            .as_str()
            .and_then(|id| {
                crate::checkpoint_workflow::load_spec(&server.prefix, id)
                    .ok()
                    .flatten()
            })
            .and_then(|spec| crate::checkpoint_workflow::terminal_phase(&spec));
        // C1b: without a workflow, finishing is a carry-over save or the save
        // that leaves no obligation open (it closed the last one).
        let closed_last = args
            .get("unresolved_done")
            .is_some_and(|d| d.as_array().is_some_and(|a| !a.is_empty()))
            && result["structuredContent"]["decision_frame"]["open"] == 0;
        let completion_entry = (requested.is_some()
            && (wf["terminal"] == true || requested == terminal.as_deref()))
            || truthy(args.get("carry_over"))
            || closed_last;
        if completion_entry {
            if let Ok(report) = &report {
                let cr = crate::task_report::completion_report(&report);
                let lines = crate::task_report::completion_report_lines(&cr);
                result["structuredContent"]["completion_report"] = cr;
                notes.push(lines.join("\n"));
            }
        }
        // W3 report delivery: an ordinary save carries no user report (and
        // renders none); `report: true` at a delivery point provides one, recorded
        // as a provision in this connection's own session, display unconfirmed.
        let requested = truthy(args.get("report"));
        result["structuredContent"]["user_report"] = if !requested {
            json!({"report_status": "not_requested", "capsule_sha256": capsule_now,
                "last_provided": last_provision(&server.prefix, &conn_sid, work),
                "query": "memory_save{report:true} at a delivery point, or cord-plg --json memory report"})
        } else {
            match &report {
                _ if connection_events.is_err() => json!({"report_status":"unavailable",
                    "reason":format!("connection_event_record_failed:{}", connection_events.as_ref().unwrap_err()),
                    "capsule_sha256":capsule_now}),
                Ok(report) if report["work"]["capsule_sha256"] != capsule_now => {
                    json!({"report_status":"unavailable", "reason":"task_changed_after_save", "capsule_sha256": capsule_now})
                }
                Ok(report) => provide_report(
                    server,
                    &ws,
                    work,
                    &conn_sid,
                    &capsule_now,
                    report,
                    language,
                    latest_instruction.as_ref(),
                    connection_events.as_ref().expect("checked above"),
                    task_id,
                ),
                Err(reason) => {
                    json!({"report_status":"unavailable", "reason":reason, "capsule_sha256": capsule_now})
                }
            }
        };
        result["content"][0]["text"] = json!(pretty(&result["structuredContent"]));
        if let Some(trimmed) = result["structuredContent"]["evidence_trimmed"]
            .as_i64()
            .filter(|n| *n > 0)
        {
            notes.push(format!(
                "kept the newest 32 evidence refs; {trimmed} older one(s) stay in the history"
            ));
        }
        if !notes.is_empty() {
            prepend(&mut result, format!("saved; {}", notes.join("; ")));
        }
    }
    let wf = result["structuredContent"]["workflow"].clone();
    if truthy(wf.get("refused")) {
        // A refused phase is a saved capsule plus a message; say it in the text too.
        let blocking: Vec<String> = wf["blocking"]
            .as_array()
            .map(|b| b.iter().map(python_str).collect())
            .unwrap_or_default();
        let full: Vec<&str> = blocking
            .iter()
            .filter_map(|reason| reason.strip_prefix("full_verification_missing:"))
            .collect();
        let hint = if full.is_empty() {
            String::new()
        } else {
            format!(
                " — run verify with id {} on the current code, then save again",
                full.join(", ")
            )
        };
        prepend(
            &mut result,
            format!(
                "saved; workflow stays in {} — {}: {}{hint}",
                python_str(&wf["phase"]),
                python_str(&wf["refused"]),
                blocking.join(", ")
            ),
        );
    }
    recovery::save_feedback(&ws, work, &mut result);
    Ok(result)
}

fn file_digest(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("sha256:{:x}", hasher.finalize()))
}

/// The regular file inside ws that locator names, or None.
fn workspace_file(ws: &Path, locator: &str) -> Option<PathBuf> {
    let path = locator.strip_prefix("file://").unwrap_or(locator);
    if path.is_empty() {
        return None;
    }
    let root = fs::canonicalize(ws).ok()?;
    let candidate = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        root.join(path)
    };
    let full = fs::canonicalize(candidate).ok()?;
    if !full.starts_with(&root) || !full.is_file() {
        return None;
    }
    if fs::metadata(&full).ok()?.len() > EVIDENCE_HASH_MAX_BYTES {
        return None;
    }
    Some(full)
}

fn is_hex(s: &str) -> bool {
    s.bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Agents name evidence; Cord binds it. A bare string is a locator. A workspace
/// file gets its digest from Cord, so a mistyped hash never refuses a save; a
/// 64-hex digest without the prefix is accepted. A hash that is neither valid
/// nor computable is dropped and said so.
fn normalize_evidence(ws: &Path, reference: Value, notes: &mut Vec<String>) -> Value {
    let reference = match reference {
        Value::String(locator) => json!({"locator": locator}),
        other => other,
    };
    let Value::Object(mut map) = reference else {
        return reference;
    };
    let Some(locator) = map
        .get("locator")
        .and_then(Value::as_str)
        .map(str::to_owned)
    else {
        return Value::Object(map); // the CLI refuses it with the field named
    };
    let given = map.get("sha256").cloned();
    if let Some(Value::String(given)) = &given {
        let mut low = given.trim().to_lowercase();
        if low.len() == 64 && is_hex(&low) {
            low = format!("sha256:{low}");
        }
        if low.len() == 71 && low.starts_with("sha256:") && is_hex(&low[7..]) {
            map.insert("sha256".into(), json!(low));
            return Value::Object(map);
        }
    }
    if let Some(path) = workspace_file(ws, locator.trim()) {
        if let Ok(digest) = file_digest(&path) {
            map.insert("sha256".into(), json!(digest));
            return Value::Object(map);
        }
    }
    if given.is_some() {
        map.remove("sha256");
        let shown: String = locator.chars().take(120).collect();
        notes.push(format!(
            "ignored sha256 for '{shown}': not a sha256 digest and not a workspace file"
        ));
    }
    Value::Object(map)
}

/// The requirements an agent can name in backed_by/interpretations, each with
/// the field that names it: attached as `requirement_candidates` and listed in
/// text. The list is the task as its report read it when the list was made,
/// which need not be the capsule a save in the same reply published, so it
/// carries the capsule it was read from, taken from that same report and not
/// from a second look at the selection. A report without one gives no list:
/// a way to refresh is said instead, and the save's own answer is unchanged.
fn attach_requirement_candidates(
    server: &Server,
    ws: &Path,
    work: Selection<'_>,
    result: &mut Value,
    text: &mut String,
) {
    let report = crate::task_report::report_for_work_value(&server.prefix, ws, work);
    candidates_from_report(report.as_ref(), result, text);
}

const CANDIDATES_UNAVAILABLE: &str =
    "the requirements that can be named could not be listed: refresh with memory_start and name the requirement from its view";

fn candidates_from_report(report: Option<&Value>, result: &mut Value, text: &mut String) {
    let Some((report, source)) =
        report.and_then(|r| Some((r, r["work"]["capsule_sha256"].as_str()?)))
    else {
        text.push_str(&format!("\n{CANDIDATES_UNAVAILABLE}"));
        result["structuredContent"]["requirement_candidates_unavailable"] =
            json!(CANDIDATES_UNAVAILABLE);
        return;
    };
    let items: Vec<Value> = report["result_part"]["requirements_backing"]["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|i| {
            let mut item = json!({"ref": i["text_sha256"].as_str().map(|d| d.chars().take(19).collect::<String>()), "kind": i["kind"], "text": i["text"]});
            if let Some(id) = i["relation"].as_str() {
                item["relation"] = json!(id);
            }
            item
        })
        .collect();
    if items.is_empty() {
        return;
    }
    // A refusal published nothing: there is no saved capsule to compare with.
    let same = result["structuredContent"]["capsule_sha256"]
        .as_str()
        .map(|saved| saved == source);
    let short: String = source.chars().take(19).collect();
    text.push_str(&format!(
        "\nrequirements you can name, as the task stood at {short} when this list was made{}; the text shown is a preview of at most 60 characters, not the complete text:",
        if same == Some(false) {
            " (not the capsule this save published)"
        } else {
            ""
        }
    ));
    for i in &items {
        let name = match i["relation"].as_str() {
            Some(id) => format!("relation: \"{id}\""),
            None => format!("text: \"{}\"", i["ref"].as_str().unwrap_or("")),
        };
        text.push_str(&format!(
            "\n- {name} [{}] {}",
            i["kind"].as_str().unwrap_or(""),
            i["text"].as_str().unwrap_or("")
        ));
    }
    result["structuredContent"]["requirement_candidates"] = Value::Array(items);
    result["structuredContent"]["requirement_candidates_source"] =
        json!({"capsule_sha256": source, "same_as_saved": same});
}

/// The text and the `next` of a refused save that has a hint. A refusal the
/// agent can fix says to fix it and save again. A refused consent cannot be
/// fixed by saving again: only the user's new words can agree.
fn refusal_receipt(reason: &str, hint: &str) -> (String, String) {
    if crate::task_structure::settle_refusal_next(reason).is_some() {
        return (format!("not saved — {reason}: {hint}."), hint.to_owned());
    }
    (
        format!(
            "not saved — {reason}: {hint}. Nothing else needs inspecting; fix it and save again."
        ),
        format!("{hint}; fix it and save again"),
    )
}

fn save_refusal_hint(reason: &str) -> Option<String> {
    let fixed = match reason {
        "field_invalid:evidenceRefs" => Some("evidenceRefs is a list of {\"locator\": \"<file path, command or URL>\", \"note\": \"...\"}; Cord adds sha256 for workspace files"),
        "field_invalid:evidenceRefs.metric" => Some("evidenceRefs[].metric must be a finite number"),
        "field_invalid:constraints" => Some("constraints is a list of non-empty strings"),
        "field_invalid:unresolved" => Some("unresolved is a list of non-empty strings"),
        "field_invalid:objective" => Some("objective is a non-empty string"),
        "field_invalid:stage" => Some("stage is a non-empty string"),
        "field_invalid:next" => Some("next is a string (the single next step)"),
        "field_invalid:stage_note" => Some("stage_note is a non-empty string"),
        "field_invalid:constraints_add" => Some("constraints_add is a list of non-empty strings"),
        "field_invalid:unresolved_add" => Some("unresolved_add items are non-empty strings, or {\"text\": \"<short statement>\", \"source\": {\"session\": \"...\", \"sha256\": \"sha256:...\"}} naming a recorded instruction"),
        "field_invalid:unresolved_source" => Some("unresolved_source items are {\"text\": \"<an open item>\", \"source\": {\"session\": \"...\", \"sha256\": \"sha256:...\"}}; session and sha256 come from memory_start(history:{kind:prompt})"),
        "field_invalid:backed_by" => Some("backed_by items are {\"text\": \"<a constraint or open obligation>\", \"check\": \"<declared id>\"}, {\"text\": ..., \"run\": \"<verify recording.execution_id>\"}, {\"text\": ..., \"paths\": {\"unchanged\": [\"tests/**\"]}} or {\"text\": ..., \"criterion\": ...} (at most one of check/run/paths)"),
        "backed_by_unknown_check" => Some("no declared check with that id in this workspace's committed .cord/verify.json; nothing was saved"),
        "backed_by_unknown_run" => Some("no recorded Cord verification run of this workspace has that id (use the verify result's recording.execution_id); nothing was saved"),
        "backed_by_item_not_found" => Some("backed_by.text must be a constraint or open obligation exactly (whitespace aside), or its ref (sha256:… from the list below); nothing was saved"),
        "backed_by_ambiguous" => Some("two requirements have the same text, so backing cannot be attached by text: reword one first; nothing was saved"),
        "field_invalid:backed_by.paths" => Some("backed_by.paths is {\"unchanged\": [\"tests/**\", ...]}: 1–10 relative globs of at most 200 characters, no '..', no absolute paths; nothing was saved"),
        "field_too_long:backed_by.criterion" => Some("backed_by.criterion is at most 2000 characters; nothing was saved"),
        "field_invalid:interpretations" => Some("interpretations items are {\"text\": \"<a constraint or open obligation>\", \"reading\": \"<one sentence>\", \"unspecified\": [{\"point\": ..., \"choice\": ...}]}; nothing was saved"),
        "field_invalid:interpretations.reading" => Some("interpretations[].reading is a non-empty sentence; nothing was saved"),
        "field_too_long:interpretations.reading" => Some("interpretations[].reading is at most 2000 characters; nothing was saved"),
        "field_invalid:interpretations.unspecified" => Some("interpretations[].unspecified items are {\"point\": \"<what the instruction left open>\", \"choice\": \"<what you chose>\"}, optionally \"kind\": \"conflict\" (the requirement conflicts with an existing test or constraint) or \"unchecked\" (a risk you saw and did not check); nothing was saved"),
        "requirement_claims_unbound_too_many" => Some("more than 10 backed_by/interpretations items name no single requirement: bind them by ref (sha256:… from memory_start's requirement list) or exact text; nothing was saved"),
        "field_too_long:interpretations.unspecified" => Some("interpretations[].unspecified holds at most 10 items of 400 characters each; nothing was saved"),
        "interpretation_item_not_found" => Some("interpretations[].text must be a constraint or open obligation exactly (whitespace aside), or its ref (sha256:… from the list below); nothing was saved"),
        "interpretation_ambiguous" => Some("two requirements have the same text, so a reading cannot be attached by text: reword one first; nothing was saved"),
        "unresolved_source_ambiguous" => Some("two open obligations have the same text, so a source cannot be attached by text: reword one of them first; nothing was saved"),
        "unresolved_source_unknown" => Some("no recorded instruction of this workspace matches that source (session + prompt sha256): take both from memory_start(history:{kind:prompt}); the obligation was not saved"),
        "field_invalid:unresolved_done" => Some(DONE_HINT),
        "evidence_required" => Some("each unresolved_done item needs \"evidence\": {\"locator\": \"...\"}"),
        "unresolved_item_not_found" => Some("no open item matches: close by index alone (the open items are listed below); text must match an item (whitespace and case aside) or be the start of exactly one"),
        "index_out_of_range" => Some("unresolved_done.index is past the end of the open items (listed below)"),
        "structure_overflow" => Some("the task already holds 64 current relations (proposals included), so this change set was refused whole and nothing in this save was written. A relation leaves the current set when the user revokes it in their own words or the agent retracts its own proposal; retract one and add one in the same set to replace. To keep the other fields of this save, send it again without structure_delta"),
        "structure_proposals_overflow" => Some("the task already holds 16 unconfirmed proposals, so this change set was refused whole and nothing in this save was written. Retract the agent's own proposals that are finished or mistaken (one may be retracted and one added in the same set); a registration that takes effect from the user's words is not counted. To keep the other fields of this save, send it again without structure_delta"),
        "summary_too_large" => Some("this request itself is over 8 KB (the inherited state does not count): shorten what you send"),
        _ => None,
    };
    if let Some(hint) = fixed {
        return Some(hint.into());
    }
    if let Some((field, limit)) = reason
        .strip_prefix("field_too_long:")
        .and_then(|rest| rest.rsplit_once(':'))
    {
        if field == "unresolved" {
            return Some(format!("{field} holds at most {limit} Unicode characters after field normalization: state the obligation briefly and name the recorded instruction it comes from as {{\"text\": ..., \"source\": {{\"session\": ..., \"sha256\": ...}}}} (candidates below); the instruction text is read back with memory_start(history:{{kind:prompt}}). The previous checkpoint is unchanged"));
        }
        return Some(format!("{field} holds at most {limit} Unicode characters after field normalization; shorten it explicitly or reference the complete source. The previous checkpoint is unchanged"));
    }
    // The user sees nothing of a refused consent unless the agent says it.
    if let Some(next) = crate::task_structure::settle_refusal_next(reason) {
        return Some(next.into());
    }
    if let Some(field) = reason.strip_prefix("field_overflow:") {
        return Some(if field == "evidenceRefs" {
            "evidenceRefs holds at most 32 items: send a shorter list, or leave the field out (Cord then keeps the newest 32)".into()
        } else {
            format!("{field} holds at most 32 items: close finished ones with unresolved_done, or restate the field shorter")
        });
    }
    if reason.starts_with("field_invalid:unresolved_done.") {
        return Some(DONE_HINT.into());
    }
    if reason.starts_with("field_invalid:") || reason.starts_with("fields_unknown_key") {
        return Some("fix the named field and save again; unchanged fields can be left out".into());
    }
    None
}

const DONE_HINT: &str = "unresolved_done items are {\"index\": <n> and/or \"text\": \"<the item>\", \"evidence\": {\"locator\": \"...\"}}";

/// The open items with the indices unresolved_done takes, for a refusal about
/// them (so the agent can retry at once instead of reading them back).
fn open_items_text_for_work(server: &Server, ws: &Path, work: Selection<'_>) -> Option<String> {
    let scope = crate::git_basis::observe_scope(ws).ok()?;
    let snapshot =
        checkpoint_store::read_selected_for_scope_for_work(&server.prefix, scope.stable(), work)
            .ok()??;
    let items = snapshot["capsule"]["fields"]["unresolved"].clone();
    if items["state"] != "known" {
        return None;
    }
    let values = items["value"].as_array()?;
    let lines: Vec<String> = values
        .iter()
        .take(OPEN_ITEMS_SHOWN)
        .enumerate()
        .filter_map(|(i, x)| x.as_str().map(|s| format!("[{i}] {s}")))
        .collect();
    Some(format!(
        "open items: {}",
        if lines.is_empty() {
            "none".into()
        } else {
            lines.join("; ")
        }
    ))
}

// ── verify ──────────────────────────────────────────────────────────────────

#[cfg(test)]
fn run_verification(
    ws: &Path,
    command: &str,
    timeout: Duration,
) -> io::Result<verification_process::Verification> {
    let admitted = Instant::now();
    verification_process::run(ws, command, admitted, admitted + timeout)
}

fn verify(server: &Server, args: &Map<String, Value>) -> Result<Value, Failure> {
    verify_with_context(server, args, None)
}

fn verify_with_context(
    server: &Server,
    args: &Map<String, Value>,
    task: Option<&work_selection::TaskContext>,
) -> Result<Value, Failure> {
    let outcome = crate::verification::execute_with_task(
        &crate::verification::Context {
            prefix: Some(&server.prefix),
            workspace: &server.workspace,
            now: server.now,
        },
        args,
        task,
    )
    .map_err(Failure::Invalid)?;
    if let Some(refusal) = outcome.refusal {
        return Ok(recovery::route_refusal(outcome.receipt, refusal));
    }
    Ok(verify_reply(outcome.receipt, outcome.summary))
}

fn verify_reply(receipt: Value, mut head: String) -> Value {
    if receipt["recording"]["status"] == "failed" {
        head.push_str(&format!(
            "recording failed: {}\n",
            receipt["recording"]["error"]
        ));
    }
    let tail = receipt["output_tail"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    // Hosts hand hooks the text content, so its first line is the receipt the
    // hook records (evidence keeps a 512-byte tail); the rest is for the agent.
    let bytes = tail.as_bytes();
    let short = String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(512)..])
        .trim_start_matches('\u{fffd}')
        .to_owned();
    let mut line = receipt.clone();
    line["output_tail"] = json!(short);
    let text = format!("{line}\n\n{head}{tail}");
    // A failing verification is a result, not a tool error: the host must pass
    // the receipt to the hook as an ordinary PostToolUse.
    json!({"content": [{"type": "text", "text": text}], "structuredContent": receipt})
}

// ── resources ───────────────────────────────────────────────────────────────

fn workspace_listing(server: &Server) -> Result<(String, Vec<String>), String> {
    let listed = server.cli(&["--json", "memory", "ls"], &server.workspace);
    let obj = parse_json(&listed.stdout);
    let ok = listed.code == 0 && obj.as_ref().is_some_and(|o| o["result"] == "pass");
    if !ok {
        return Err(obj
            .and_then(|o| o["reason"].as_str().map(str::to_owned))
            .unwrap_or_else(|| "workspace listing unavailable".into()));
    }
    let rows = obj
        .and_then(|o| o["workspaces"].as_array().cloned())
        .ok_or("workspace listing has an invalid shape")?;
    let mut workspaces = Vec::new();
    for row in rows {
        match row["workspace"].as_str() {
            Some(ws) if !ws.is_empty() => workspaces.push(ws.to_owned()),
            _ => return Err("workspace listing has an invalid shape".into()),
        }
    }
    Ok((listed.stdout, workspaces))
}

fn list_resources(server: &Server) -> Result<Value, String> {
    let (_, rows) = workspace_listing(server)?;
    let mut resources = vec![
        json!({"uri": "cord-memory://workspaces", "name": "workspaces",
        "mimeType": "application/json", "description": "Every workspace with a saved continuation"}),
    ];
    for ws in rows {
        resources.push(json!({"uri": format!("cord-memory://workspace{ws}/projection"), "name": ws,
            "mimeType": "text/markdown", "description": format!("Session-start projection for {ws}")}));
    }
    Ok(Value::Array(resources))
}

/// A capsule only from a verified, ready resume start: its locator and digest.
fn current_capsule(start: &Output) -> Result<(String, String), String> {
    selected_capsule(start, false)
}

// Explicit resource reads may inspect a retained closed capsule; this never
// changes its closed state or makes details eligible as a current continuation.
fn selected_capsule(start: &Output, retained: bool) -> Result<(String, String), String> {
    let obj = parse_json(&start.stdout)
        .filter(|o| {
            start.code == 0
                && o["result"] == "ready"
                && (o["mode"] == "resume" || (retained && o["mode"] == "closed"))
        })
        .ok_or("no verified current capsule")?;
    let continuation = obj[if obj["mode"] == "closed" {
        "retained_checkpoint"
    } else {
        "continuation"
    }]
    .as_object()
    .ok_or("no verified current capsule")?;
    let locator = continuation
        .get("capsule_locator")
        .and_then(Value::as_str)
        .unwrap_or("");
    let digest = continuation
        .get("capsule_sha256")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !locator.starts_with("file://")
        || digest.len() != 71
        || !digest.starts_with("sha256:")
        || !is_hex(&digest[7..])
    {
        return Err("no current capsule".into());
    }
    Ok((locator.to_owned(), digest.to_owned()))
}

fn decode_uri(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Read a CLI-verified capsule through the store's strict loose/archive resolver.
fn read_capsule(server: &Server, locator: &str, digest: &str) -> Result<String, String> {
    let root = fs::canonicalize(&server.prefix)
        .map_err(|_| "no current capsule")?
        .join("workspace-checkpoints");
    let path = PathBuf::from(decode_uri(&locator[7..]).ok_or("capsule_locator_invalid")?);
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("capsule_locator_invalid".into());
    }
    let physical = checkpoint_store::resolve_capsule_read_path(&root, &path, digest)?;
    let raw = fs::read(&physical).map_err(|_| "capsule_unreadable")?;
    if format!("sha256:{:x}", Sha256::digest(&raw)) != digest {
        return Err("capsule_digest_mismatch".into());
    }
    String::from_utf8(raw).map_err(|_| "capsule_unreadable".into())
}

/// Select through the existing native start, then resolve its verified bytes.
/// This is transport of a field, not a new memory store or completion decision.
/// W3 N3: the CLI form of `memory_start(details)` for hook/CLI hosts — the
/// same reader and the same result, printed as JSON (`memory details`).
pub fn details_cli(
    server: &Server,
    ws: &Path,
    work_id: Option<&str>,
    query: &Map<String, Value>,
) -> Result<Value, String> {
    let work = Selection::parse(work_id)?;
    match checkpoint_detail(server, ws, work, query) {
        Ok(result) => Ok(result["structuredContent"].clone()),
        Err(Failure::Invalid(message)) => Err(message),
        Err(Failure::UnknownTool) => Err("unsupported details read".into()),
    }
}

/// Open items carry their sources and the context sections carry the decision
/// frame, both from the task report; every other field is the stored capsule.
fn bundle_for_field(field: &str) -> &'static str {
    match field {
        "context" => "1",
        "unresolved" => crate::start_projection::BUNDLE_WITH_OPEN_SOURCES,
        _ => crate::start_projection::BUNDLE_WITHOUT_REPORT,
    }
}

fn checkpoint_detail(
    server: &Server,
    ws: &Path,
    work: Selection<'_>,
    q: &Map<String, Value>,
) -> Result<Value, Failure> {
    let field = q
        .get("field")
        .and_then(Value::as_str)
        .filter(|s| {
            [
                "context",
                "stage",
                "summary",
                "evidenceRefs",
                "structure_audit",
            ]
            .contains(s)
                || crate::checkpoint_items::ITEM_FIELDS.contains(s)
        })
        .ok_or_else(|| Failure::Invalid("unsupported details field".into()))?;
    // W3 N1: list and single fields are read by whole items; the older byte
    // reader stays for stage, summary and evidenceRefs.
    let items = crate::checkpoint_items::ITEM_FIELDS.contains(&field);
    let allowed: &[&str] = if field == "structure_audit" {
        // W5 step 6: the same read-only audit as `memory audit-structure`,
        // paged by whole relations; an ordinary start never runs it.
        &[
            "field",
            "capsule_sha256",
            "from",
            "max_bytes",
            "observation_sha256",
        ]
    } else if items {
        &[
            "field",
            "capsule_sha256",
            "from",
            "offset",
            "max_bytes",
            "observation_sha256",
        ]
    } else if field == "context" {
        &[
            "field",
            "capsule_sha256",
            "offset",
            "max_bytes",
            "observation_sha256",
        ]
    } else {
        &["field", "capsule_sha256", "offset", "max_bytes"]
    };
    if q.keys().any(|k| !allowed.contains(&k.as_str())) {
        return invalid("unsupported details parameter");
    }
    let expected = q
        .get("capsule_sha256")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            Failure::Invalid("details requires capsule_sha256 from current start".into())
        })?;
    let number = |name: &str, default: usize| -> Result<usize, Failure> {
        match q.get(name) {
            None => Ok(default),
            Some(n) => n
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| {
                    Failure::Invalid(format!("details.{name} must be an unsigned integer"))
                }),
        }
    };
    let offset = number(
        if items || field == "structure_audit" {
            "from"
        } else {
            "offset"
        },
        0,
    )?;
    // Item mode: `offset` continues a chunked item (item `from`) by bytes.
    let budget = number("max_bytes", 4096)?;
    let limit = details_max_bytes(field);
    if !(crate::checkpoint_items::MIN_BYTES..=limit).contains(&budget) {
        return invalid(format!(
            "details.max_bytes must be between 2048 and {limit}"
        ));
    }
    let chunk_offset = match q.get("offset") {
        Some(_) if items => Some(number("offset", 0)?),
        _ => None,
    };
    if field == "structure_audit" {
        if offset > 0 && !q.get("observation_sha256").is_some_and(Value::is_string) {
            return invalid("audit continuation requires observation_sha256; restart from 0");
        }
        let full = crate::structure_audit::read(&server.prefix, ws, work.id(), Some(expected))
            .map_err(Failure::Invalid)?;
        if let Some(observed) = q.get("observation_sha256") {
            if !observed.is_string() || observed != &full["observation_sha256"] {
                return invalid("audit observation changed; restart from 0");
            }
        }
        let wrap = crate::task_report::history_page::mcp_result;
        let page =
            crate::structure_audit::page(&full, offset, budget, |v| wrap(v).to_string().len())
                .map_err(Failure::Invalid)?;
        return Ok(wrap(&page));
    }
    let output = server.native_for_work(
        "json",
        &["start"],
        ws,
        None,
        &[("CORD_PLG_MCP_START_BUNDLE", bundle_for_field(field))],
        work,
    );
    let bundle = parse_json(&output.stdout)
        .ok_or_else(|| Failure::Invalid("current start unavailable".into()))?;
    let raw = Output {
        code: output.code,
        stdout: bundle["start"].to_string(),
        stderr: output.stderr,
    };
    let (locator, digest) = current_capsule(&raw).map_err(Failure::Invalid)?;
    if digest != expected {
        return invalid("checkpoint changed or belongs to another task; refresh memory_start");
    }
    let source = read_capsule(server, &locator, &digest).map_err(Failure::Invalid)?;
    let capsule = checkpoint_format::parse_exact(source.as_bytes()).map_err(Failure::Invalid)?;
    if items {
        let settlement = if field == "structure" {
            crate::session::settlement_view(
                &server.prefix,
                ws.to_str().unwrap_or_default(),
                work.id(),
                &capsule["structure"],
            )
        } else {
            Value::Null
        };
        let snapshot = crate::checkpoint_items::Snapshot {
            task: &bundle["start"]["work_id"],
            capsule: &capsule,
            capsule_sha256: &digest,
            validity: &bundle["record"]["validity"],
            structure_review: &bundle["inputs"]["structure_review"],
            structure_undeclared: &bundle["inputs"]["structure_undeclared"],
            now_identity: &bundle["inputs"]["now_identity"],
            obligation_sources: &bundle["inputs"]["obligation_sources"],
            settlement: &settlement,
        };
        let request = crate::checkpoint_items::Request {
            field,
            from: offset,
            budget,
            chunk_offset,
        };
        let wrap = crate::task_report::history_page::mcp_result;
        let page = crate::checkpoint_items::page(&snapshot, &request, |v| {
            let mut v = v.clone();
            v["projection_error"] = bundle["projection_error"].clone();
            wrap(&v).to_string().len()
        })
        .map_err(Failure::Invalid)?;
        if let Some(expected) = q.get("observation_sha256") {
            if !expected.is_string() || expected != &page["observation_sha256"] {
                return invalid("details observation changed; restart this field from 0");
            }
        }
        let mut page = page;
        page["projection_error"] = bundle["projection_error"].clone();
        return Ok(wrap(&page));
    }
    let value = if field == "context" {
        bundle.get("context").filter(|v| v.is_object())
    } else if field == "summary" {
        capsule.get(field)
    } else {
        capsule["fields"].get(field)
    }
    .ok_or_else(|| Failure::Invalid("checkpoint field unavailable".into()))?;
    let text = value.to_string();
    if offset >= text.len() || !text.is_char_boundary(offset) {
        return invalid("invalid details offset");
    }
    let sha = checkpoint_format::digest(text.as_bytes());
    // Context is observed now, not stored in the capsule. Never concatenate
    // pages from different resource / decision observations under one capsule.
    if field == "context" {
        if let Some(expected) = q.get("observation_sha256") {
            if expected.as_str() != Some(&sha) {
                return invalid("details observation changed; restart this field from 0");
            }
        } else if offset > 0 {
            return invalid("context continuation requires observation_sha256");
        }
    }
    let reply = |end: usize| {
        let mut page = json!({
            "result":"pass", "command":"checkpoint_detail", "work_id":bundle["start"]["work_id"],
            "capsule_sha256":digest, "field":field, "sha256":sha,
            "basis_validity": if field == "context" { json!("current_observation") } else if field == "summary" { json!("untrusted_navigation") } else { bundle["record"]["validity"][field].as_str().unwrap_or("unknown").into() },
            "evidence_validities": if field == "evidenceRefs" { bundle["record"]["evidence_validities"].clone() } else { Value::Null },
            "projection_error": bundle["projection_error"],
            "offset":offset, "total_bytes":text.len(), "text":&text[offset..end],
            "next_offset":if end == text.len() { Value::Null } else { json!(end) }
        });
        if field == "context" {
            page["observation_sha256"] = json!(sha);
        }
        crate::task_report::history_page::mcp_result(&page)
    };
    // The same complete-result budget as history; Unicode boundaries survive.
    let (mut low, mut high) = (offset, text.len().min(offset.saturating_add(budget)));
    while low < high {
        let mut mid = low + (high - low).div_ceil(2);
        while !text.is_char_boundary(mid) {
            mid -= 1;
        }
        if mid == low {
            mid = low + text[low..].chars().next().unwrap().len_utf8();
            if mid > high {
                break;
            }
        }
        if reply(mid).to_string().len() <= budget {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    if low == offset {
        return invalid("details metadata exceeds budget");
    }
    Ok(reply(low))
}

fn read_resource(server: &Server, uri: &str) -> Result<Value, String> {
    if uri == "cord-memory://workspaces" {
        let (listing, _) = workspace_listing(server)?;
        return Ok(json!([{"uri": uri, "mimeType": "application/json", "text": listing}]));
    }
    if let Some(rest) = uri.strip_prefix("cord-memory://workspace") {
        let (rest, query) = rest
            .split_once('?')
            .map_or((rest, None), |(p, q)| (p, Some(q)));
        let mut requested = None;
        let mut expected = None;
        if let Some(query) = query {
            for pair in query.split('&') {
                match pair.split_once('=') {
                    Some(("work_id", v)) if requested.is_none() => requested = Some(v),
                    Some(("capsule_sha256", v)) if expected.is_none() => expected = Some(v),
                    _ => return Err("invalid capsule resource query".into()),
                }
            }
            if expected.is_none() {
                return Err("resource requires capsule digest".into());
            }
        }
        let selected = work_selection::process_work_id(requested)?;
        let work = Selection::parse(selected.as_deref())?;
        for (tail, kind) in [("/projection", "projection"), ("/capsule", "capsule")] {
            let Some(ws) = rest.strip_suffix(tail) else {
                continue;
            };
            let ws = Path::new(ws);
            if !ws.is_dir() {
                return Err("unknown workspace".into());
            }
            if kind == "projection" {
                if query.is_some() {
                    return Err("query requires capsule resource".into());
                }
                let view = server.native("agent", &["start"], ws, None, &[]);
                if view.code != 0 {
                    return Err("workspace projection unavailable".into());
                }
                return Ok(json!([{"uri": uri, "mimeType": "text/markdown", "text": view.stdout}]));
            }
            let start = server.native_for_work("json", &["start"], ws, None, &[], work);
            let (locator, digest) = selected_capsule(&start, expected.is_some())?;
            if expected.is_some_and(|value| value != digest) {
                return Err("resource capsule changed or belongs to another task".into());
            }
            let text = read_capsule(server, &locator, &digest)?;
            return Ok(json!([{"uri": uri, "mimeType": "application/json", "text": text}]));
        }
    }
    Err(format!("unknown resource: {uri}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_item_fields_take_the_larger_page() {
        for field in crate::checkpoint_items::ITEM_FIELDS {
            assert_eq!(super::details_max_bytes(field), 32768, "{field}");
        }
        for field in [
            "context",
            "stage",
            "summary",
            "evidenceRefs",
            "structure_audit",
        ] {
            assert_eq!(super::details_max_bytes(field), 16384, "{field}");
        }
    }

    #[test]
    fn an_upgraded_installation_is_refused_before_anything_runs() {
        let root = std::env::temp_dir().join(format!("cord-mcp-install-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let prefix = root.join("prefix");
        fs::create_dir_all(&prefix).unwrap();
        let manifest = prefix.join("manifest.json");
        let write = |sha: &str, id: &str| {
            fs::write(
                &manifest,
                format!(r#"{{"native_hotpath_sha256":"{sha}","install_id":"{id}"}}"#),
            )
            .unwrap()
        };
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        write(&a, "one");
        let server = Server {
            prefix: prefix.clone(),
            native: PathBuf::from("/nonexistent/cord-plg-native"),
            cli: PathBuf::new(),
            workspace: root.clone(),
            version: String::new(),
            now: || "2026-10-28T00:00:00Z".into(),
            delivered: Default::default(),
            task_context: Default::default(),
            installation: Default::default(),
            client_info: Default::default(),
        };
        // Bound when serving starts; an idle connection that never called a
        // tool is still bound to the generation it started under (F1).
        server.bind_installation_from(Some(&a), || None);
        write(&b, "idle");
        let refusal = call_tool(&server, &json!("memory_save"), &Map::new())
            .unwrap_or_else(|_| panic!("guard must answer, not fail"));
        assert_eq!(
            refusal["structuredContent"]["reason_class"],
            "installation_upgraded"
        );
        write(&a, "one");
        // Same generation: no guard.
        assert!(server.installation_guard().is_none());
        // A different native digest: refused, naming both, nothing run.
        write(&b, "two");
        let refusal = call_tool(&server, &json!("memory_save"), &Map::new())
            .unwrap_or_else(|_| panic!("guard must answer, not fail"));
        assert_eq!(refusal["isError"], true);
        assert_eq!(
            refusal["structuredContent"]["reason_class"],
            "installation_upgraded"
        );
        assert_eq!(
            refusal["structuredContent"]["installation"]["started"]["native_sha256"],
            a
        );
        assert_eq!(
            refusal["structuredContent"]["installation"]["now"]["native_sha256"],
            b
        );
        assert_eq!(refusal["structuredContent"]["next"], "reconnect_mcp");
        // No initialize identity: preserve the guarded diagnostic connection.
        assert_eq!(refusal["structuredContent"]["connection"], "open");
        assert_eq!(refusal["structuredContent"]["human_action_required"], true);
        assert!(!closes_connection(&json!({"result": refusal})));
        let unverifiable = installation_refusal("installation_unverifiable", None, None);
        assert_eq!(
            unverifiable["structuredContent"]["human_action_required"],
            true
        );
        assert!(!closes_connection(&json!({"result": unverifiable})));
        assert!(!closes_connection(
            &json!({"result": {"structuredContent": {"result": "pass"}}})
        ));
        let text = refusal["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("Automatic restart is not verified"));
        assert!(text.contains("Do not repeatedly retry here"));
        // Rolled back to the same bytes: compatible again.
        write(&a, "three");
        assert!(server.installation_guard().is_none());
        // Same digest, new install id (reinstall of the same pack): compatible.
        write(&a, "four");
        assert!(server.installation_guard().is_none());
        // Manifest gone or unreadable: unverifiable, refused.
        fs::remove_file(&manifest).unwrap();
        let refusal = server.installation_guard().unwrap();
        assert_eq!(
            refusal["structuredContent"]["reason_class"],
            "installation_unverifiable"
        );
        fs::write(&manifest, b"not json").unwrap();
        let refusal = server.installation_guard().unwrap();
        assert_eq!(
            refusal["structuredContent"]["reason_class"],
            "installation_unverifiable"
        );
        // Parses, but names no valid digest: unverifiable, not compatible (F3).
        for bad in [
            r#"{}"#,
            r#"{"native_hotpath_sha256": 12}"#,
            r#"{"native_hotpath_sha256": "abc"}"#,
        ] {
            fs::write(&manifest, bad).unwrap();
            assert_eq!(
                server.installation_guard().unwrap()["structuredContent"]["reason_class"],
                "installation_unverifiable",
                "{bad}"
            );
        }
        // A change during a call withdraws the in-process report, keeps the save.
        write(&a, "five");
        let mut result = json!({"content":[{"type":"text","text":"old"}],
            "structuredContent":{"result":"pass","capsule_sha256":"sha256:abc",
                "user_report":{"status":"ok","text":"report"}}});
        write(&b, "six");
        server.installation_changed_during("memory_save", &mut result);
        let state = &result["structuredContent"];
        assert_eq!(state["capsule_sha256"], "sha256:abc");
        assert_eq!(state["user_report"]["status"], "unavailable");
        assert_eq!(
            state["user_report"]["reason"],
            "installation_upgraded_during_call"
        );
        assert_eq!(state["user_report"]["capsule_sha256"], "sha256:abc");
        assert_eq!(state["next"], "reconnect_mcp");
        assert_eq!(
            state["installation_changed_during_call"]["now"]["native_sha256"],
            b
        );
        assert!(result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("installation_upgraded_during_call"));
        // And the next call is refused.
        assert_eq!(
            server.installation_guard().unwrap()["structuredContent"]["reason_class"],
            "installation_upgraded"
        );
        // G1: loaded as `a`, but by the time it serves the disk names `b`:
        // bound to `a` (what it is), so the first call is refused as upgraded.
        write(&b, "swapped-before-serve");
        let mk = || Server {
            prefix: prefix.clone(),
            native: PathBuf::new(),
            cli: PathBuf::new(),
            workspace: root.clone(),
            version: String::new(),
            now: || String::new(),
            delivered: Default::default(),
            task_context: Default::default(),
            installation: Default::default(),
            client_info: Default::default(),
        };
        let loaded = mk();
        loaded.bind_installation_from(Some(&a), || None);
        let refusal = loaded.installation_guard().unwrap();
        assert_eq!(
            refusal["structuredContent"]["reason_class"],
            "installation_upgraded"
        );
        assert_eq!(
            refusal["structuredContent"]["installation"]["started"]["native_sha256"],
            a
        );
        assert_eq!(
            refusal["structuredContent"]["installation"]["started"]["source"],
            "bootstrap"
        );
        assert!(refusal["structuredContent"]["installation"]["started"]["install_id"].is_null());
        // Without the bootstrap, the executable's own bytes are the identity.
        let direct = mk();
        direct.bind_installation_from(None, || Some(b.clone()));
        assert!(direct.installation_guard().is_none());
        // Neither: unverifiable; the manifest is not read in their place.
        let blind = mk();
        blind.bind_installation_from(None, || None);
        assert_eq!(
            blind.installation_guard().unwrap()["structuredContent"]["reason_class"],
            "installation_unverifiable"
        );
        // A handoff that is not a digest: unverifiable.
        let garbage = mk();
        garbage.bind_installation_from(Some("not-a-digest"), || Some(b.clone()));
        assert_eq!(
            garbage.installation_guard().unwrap()["structuredContent"]["reason_class"],
            "installation_unverifiable"
        );
        write(&a, "one");
        // A connection whose identity could not be read at start stays
        // unverifiable even after the manifest is repaired.
        fs::write(&manifest, b"not json").unwrap();
        let late = Server {
            prefix: prefix.clone(),
            native: PathBuf::new(),
            cli: PathBuf::new(),
            workspace: root.clone(),
            version: String::new(),
            now: || String::new(),
            delivered: Default::default(),
            task_context: Default::default(),
            installation: Default::default(),
            client_info: Default::default(),
        };
        late.bind_installation_from(Some(&a), || None);
        write(&b, "repaired");
        assert_eq!(
            late.installation_guard().unwrap()["structuredContent"]["reason_class"],
            "installation_unverifiable"
        );
        // An owned (installed) prefix without a manifest is unverifiable, not a source install.
        let owned = root.join("owned");
        fs::create_dir_all(&owned).unwrap();
        fs::write(owned.join("owner"), b"kind=cord-plg-prefix\n").unwrap();
        let owned_server = Server {
            prefix: owned,
            native: PathBuf::new(),
            cli: PathBuf::new(),
            workspace: root.clone(),
            version: String::new(),
            now: || String::new(),
            delivered: Default::default(),
            task_context: Default::default(),
            installation: Default::default(),
            client_info: Default::default(),
        };
        assert_eq!(
            owned_server.installation_guard().unwrap()["structuredContent"]["reason_class"],
            "installation_unverifiable"
        );
        // A source prefix without any manifest or owner stays compatible with itself.
        let bare = root.join("bare");
        fs::create_dir_all(&bare).unwrap();
        let source = Server {
            prefix: bare,
            native: PathBuf::new(),
            cli: PathBuf::new(),
            workspace: root.clone(),
            version: String::new(),
            now: || String::new(),
            delivered: Default::default(),
            task_context: Default::default(),
            installation: Default::default(),
            client_info: Default::default(),
        };
        assert!(source.installation_guard().is_none());
        assert!(source.installation_guard().is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn expected_basis_refuses_before_execution_and_request_identity_is_native() {
        let root =
            std::env::temp_dir().join(format!("cord-mcp-request-condition-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let ws = root.join("work");
        let prefix = root.join("prefix");
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(&prefix).unwrap();
        let git = |args: &[&str]| {
            assert!(Command::new("git")
                .args(args)
                .current_dir(&ws)
                .output()
                .unwrap()
                .status
                .success())
        };
        git(&["init", "-q"]);
        fs::write(ws.join("tracked"), "old").unwrap();
        git(&["add", "tracked"]);
        git(&[
            "-c",
            "user.email=x@y",
            "-c",
            "user.name=x",
            "commit",
            "-qm",
            "fixture",
        ]);
        let server = Server {
            prefix: prefix.clone(),
            native: PathBuf::new(),
            cli: PathBuf::new(),
            workspace: ws.clone(),
            version: String::new(),
            now: || "2026-10-05T00:00:00Z".into(),
            delivered: Default::default(),
            task_context: Default::default(),
            installation: Default::default(),
            client_info: Default::default(),
        };
        let basis = crate::git_basis::identity(&ws).unwrap();
        let marker = root.join("executed");
        let command = format!("echo ran >> {}", marker.display());
        let args =
            json!({"command":command,"expected_basis":{"wrong":"basis"},"request_id":"first"});
        assert!(verify(&server, args.as_object().unwrap()).is_err());
        assert!(!marker.exists());
        let args = json!({"command":command,"expected_basis":basis,"request_id":"first"});
        let result = verify(&server, args.as_object().unwrap())
            .unwrap_or_else(|_| panic!("condition rejected"));
        let receipt = &result["structuredContent"];
        assert_eq!(receipt["verification_request_id"], "first");
        assert_eq!(receipt["basis"], basis);
        assert!(
            crate::verification_events::resolve(&prefix, ws.to_str().unwrap(), receipt).is_ok()
        );
        let mut forged = receipt.clone();
        forged["verification_request_id"] = json!("another");
        assert!(
            crate::verification_events::resolve(&prefix, ws.to_str().unwrap(), &forged).is_err()
        );
        fs::remove_dir_all(root).unwrap();
    }

    fn output(code: i32, stdout: &str) -> Output {
        Output {
            code,
            stdout: stdout.into(),
            stderr: String::new(),
        }
    }

    #[test]
    fn a_bundle_gives_both_views_and_its_workflow() {
        let record = json!({"renderer":"agent-projection/4", "policy":"v0", "capsule_sha256":"sha256:capsule",
            "basis":{"kind":"git", "head":"current"}, "validity":{"stage":"stale"},
            "unknown_fields":["evidenceRefs"], "sections_given":["objective"], "sections_omitted":["constraints"],
            "bytes":6, "budget":8192, "text_sha256":crate::checkpoint_format::digest(b"# view"),
            "workspace":"private diagnostic context"});
        let out = output(
            0,
            &json!({"cord_plg_start_bundle":1,"start":{"result":"ready","mode":"resume"},
            "text":"# view","record":record,"workflow":{"phase":"build"}})
            .to_string(),
        );
        let result = unwrap_bundle(&out).unwrap().unwrap();
        assert_eq!(result["content"][0]["text"], "# view");
        assert_eq!(result["structuredContent"]["mode"], "resume");
        assert_eq!(result["structuredContent"]["workflow"]["phase"], "build");
        assert!(!is_error(&result));
        let view = &result["structuredContent"]["agent_view"];
        assert_eq!(view["text"], result["content"][0]["text"]);
        for key in [
            "renderer",
            "policy",
            "capsule_sha256",
            "basis",
            "validity",
            "unknown_fields",
            "sections_given",
            "sections_omitted",
            "bytes",
            "budget",
            "text_sha256",
        ] {
            assert_eq!(view[key], record[key], "{key}");
        }
        assert!(view.get("workspace").is_none());
    }

    #[test]
    fn unavailable_presentation_preserves_native_facts_and_legacy_text() {
        for (text, record, error, reason) in [
            (
                Value::Null,
                Value::Null,
                json!("projection_budget_exceeded"),
                "projection_budget_exceeded",
            ),
            (
                json!("legacy text"),
                Value::Null,
                Value::Null,
                "projection_record_unavailable",
            ),
        ] {
            let result = unwrap_bundle(&output(
                0,
                &json!({"cord_plg_start_bundle":1,
                "start":{"result":"ready","mode":"resume"}, "text":text, "record":record,
                "projection_error":error, "workflow":{"phase":"work"}})
                .to_string(),
            ))
            .unwrap()
            .unwrap();
            assert_eq!(is_error(&result), reason == "projection_budget_exceeded");
            assert_eq!(result["structuredContent"]["mode"], "resume");
            assert_eq!(result["structuredContent"]["workflow"]["phase"], "work");
            assert_eq!(
                result["structuredContent"]["agent_view"],
                json!({"text":null,"reason_class":reason})
            );
            if text.is_string() {
                assert_eq!(result["content"][0]["text"], text);
            }
        }
    }

    #[test]
    fn a_malformed_bundle_is_refused_never_retried() {
        for bad in [
            json!({"cord_plg_start_bundle":2,"start":{},"text":null}),
            json!({"cord_plg_start_bundle":1,"start":"x","text":null}),
            json!({"cord_plg_start_bundle":1,"start":{},"text":3}),
            json!({"cord_plg_start_bundle":true,"start":{},"text":null}),
            json!({"cord_plg_start_bundle":1,"start":{},"text":"view","record":[]}),
            json!({"cord_plg_start_bundle":1,"start":{},"text":null,"projection_error":true}),
        ] {
            let result = unwrap_bundle(&output(0, &bad.to_string()))
                .unwrap()
                .unwrap_err();
            assert!(is_error(&result));
            assert_eq!(
                result["structuredContent"]["reason_class"],
                "start_bundle_invalid"
            );
        }
    }

    #[test]
    fn a_bundle_refusal_stays_a_refusal() {
        let out = output(1, &json!({"cord_plg_start_bundle":1,"start":{"result":"failed","reason_class":"workspace_head_drift"},
            "text":"# failed","workflow":null}).to_string());
        let result = unwrap_bundle(&out).unwrap().unwrap();
        assert!(is_error(&result));
        assert_eq!(
            result["structuredContent"]["reason_class"],
            "workspace_head_drift"
        );
    }

    #[test]
    fn a_plain_reply_is_not_a_bundle() {
        assert!(unwrap_bundle(&output(1, r#"{"result":"failed"}"#)).is_none());
        assert!(unwrap_bundle(&output(1, "not json")).is_none());
    }

    #[test]
    fn a_capsule_resource_needs_a_ready_resume_with_a_digest() {
        let good = json!({"result":"ready","mode":"resume","continuation":{"capsule_locator":"file:///s/c.json",
            "capsule_sha256": format!("sha256:{}", "a".repeat(64))}});
        assert!(current_capsule(&output(0, &good.to_string())).is_ok());
        assert!(current_capsule(&output(1, &good.to_string())).is_err());
        let closed = output(
            0,
            &json!({"result":"ready", "mode":"closed",
            "retained_checkpoint":good["continuation"]})
            .to_string(),
        );
        assert!(current_capsule(&closed).is_err());
        assert!(selected_capsule(&closed, true).is_ok());
        for bad in [
            json!({"result":"ready","mode":"fresh"}),
            json!({"result":"failed"}),
            json!({"result":"ready","mode":"resume","continuation":{"capsule_locator":"/s","capsule_sha256":"sha256:x"}}),
        ] {
            assert!(current_capsule(&output(0, &bad.to_string())).is_err());
        }
    }

    #[test]
    fn evidence_is_bound_by_cord_and_a_bad_hash_is_dropped_and_said() {
        let dir = std::env::temp_dir().join(format!("cord-mcp-evidence-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("f.txt"), b"x").unwrap();
        let mut notes = vec![];
        let bound = normalize_evidence(&dir, json!("f.txt"), &mut notes);
        assert_eq!(
            bound["sha256"],
            format!("sha256:{:x}", Sha256::digest(b"x"))
        );
        let upper = normalize_evidence(
            &dir,
            json!({"locator":"x","sha256": "A".repeat(64)}),
            &mut notes,
        );
        assert_eq!(upper["sha256"], format!("sha256:{}", "a".repeat(64)));
        let dropped = normalize_evidence(
            &dir,
            json!({"locator":"nowhere","sha256":"bad"}),
            &mut notes,
        );
        assert!(dropped.get("sha256").is_none());
        assert_eq!(notes.len(), 1);
        let outside = normalize_evidence(&dir, json!({"locator":"/etc/hosts"}), &mut notes);
        assert!(outside.get("sha256").is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_capsule_resource_reads_through_the_archive_and_checks_the_digest() {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let prefix = std::env::temp_dir().join(format!("cord-mcp-capsule-{}", std::process::id()));
        let _ = fs::remove_dir_all(&prefix);
        let raw = b"{\"kind\":\"workspace_continuation\"}\n";
        let digest = format!("sha256:{:x}", Sha256::digest(raw));
        let root = prefix.join("workspace-checkpoints");
        let archived = root.join("archive").join(&digest[7..]).join("capsule.json");
        let mut dirs = fs::DirBuilder::new();
        dirs.recursive(true)
            .mode(0o700)
            .create(archived.parent().unwrap())
            .unwrap();
        fs::write(&archived, raw).unwrap();
        fs::set_permissions(&archived, fs::Permissions::from_mode(0o600)).unwrap();
        let prefix = fs::canonicalize(&prefix).unwrap();
        let server = Server {
            prefix: prefix.clone(),
            native: PathBuf::new(),
            cli: PathBuf::new(),
            workspace: PathBuf::new(),
            version: String::new(),
            now: String::new,
            delivered: Default::default(),
            task_context: Default::default(),
            installation: Default::default(),
            client_info: Default::default(),
        };
        let loose = prefix
            .join("workspace-checkpoints")
            .join(&digest[7..])
            .join("capsule.json");
        let locator = format!("file://{}", loose.display());
        assert_eq!(
            read_capsule(&server, &locator, &digest).unwrap(),
            String::from_utf8(raw.to_vec()).unwrap()
        );
        let missing = format!(
            "file://{}",
            prefix
                .join("workspace-checkpoints/arbitrary-missing.json")
                .display()
        );
        assert!(
            read_capsule(&server, &missing, &digest)
                .unwrap_err()
                .contains("capsule_locator_invalid")
                || read_capsule(&server, &missing, &digest)
                    .unwrap_err()
                    .contains("pointer_invalid")
        );
        fs::write(
            prefix
                .join("workspace-checkpoints/archive")
                .join(&digest[7..])
                .join("capsule.json"),
            [raw.as_slice(), b" "].concat(),
        )
        .unwrap();
        assert_eq!(
            read_capsule(&server, &locator, &digest).unwrap_err(),
            "capsule_digest_mismatch"
        );
        let _ = fs::remove_dir_all(&prefix);
    }

    #[test]
    fn candidates_name_relations_by_id_and_say_which_capsule_they_were_read_from() {
        let report = json!({"work": {"capsule_sha256": "sha256:bbbbbbbbbbbbbbbb"},
            "result_part": {"requirements_backing": {"items": [
                {"kind":"relation","text":"Implement shorten(text, width) in shorten.py: return text un",
                 "text_sha256":"sha256:5eb5553236601111","relation":"r1.1"},
                {"kind":"relation","text":"Implement shorten(text, width) in shorten.py: return text un",
                 "text_sha256":"sha256:2d0d4aad41152222","relation":"r3.1"},
                {"kind":"constraint","text":"ship the pager","text_sha256":"sha256:0123456789abcdef","relation":null}]}}});
        // A save that published another capsule than the list was read from.
        let mut result = json!({"structuredContent": {"result": "pass", "capsule_sha256": "sha256:aaaaaaaaaaaaaaaa"}});
        let mut text = String::new();
        candidates_from_report(Some(&report), &mut result, &mut text);
        let sc = &result["structuredContent"];
        assert_eq!(sc["capsule_sha256"], "sha256:aaaaaaaaaaaaaaaa");
        assert_eq!(
            sc["requirement_candidates_source"],
            json!({"capsule_sha256": "sha256:bbbbbbbbbbbbbbbb", "same_as_saved": false})
        );
        let items = sc["requirement_candidates"].as_array().unwrap();
        assert_eq!(items[0]["relation"], "r1.1");
        assert_eq!(items[1]["relation"], "r3.1");
        assert_eq!(items[0]["text"], items[1]["text"]);
        assert!(items[2].get("relation").is_none() && items[2]["ref"] == "sha256:0123456789ab");
        assert!(
            text.contains("relation: \"r1.1\"")
                && text.contains("relation: \"r3.1\"")
                && text.contains("text: \"sha256:0123456789ab\"")
                && text.contains("(not the capsule this save published)")
                && text.contains("a preview of at most 60 characters")
                && !text.contains("pass ref as text"),
            "{text}"
        );
        // The same capsule, and a refusal that published nothing.
        for (saved, same) in [
            (json!("sha256:bbbbbbbbbbbbbbbb"), json!(true)),
            (Value::Null, Value::Null),
        ] {
            let mut result = json!({"structuredContent": {"capsule_sha256": saved}});
            let mut text = String::new();
            candidates_from_report(Some(&report), &mut result, &mut text);
            assert_eq!(
                result["structuredContent"]["requirement_candidates_source"]["same_as_saved"],
                same
            );
            assert!(!text.contains("not the capsule"), "{text}");
        }
        // No report, or a report that does not say which capsule it read: no
        // list without a source; a way to refresh, and the save's answer stays.
        for report in [
            None,
            Some(json!({"result_part": report["result_part"].clone()})),
        ] {
            let mut result = json!({"structuredContent": {"result": "pass", "capsule_sha256": "sha256:aaaaaaaaaaaaaaaa"}});
            let mut text = String::new();
            candidates_from_report(report.as_ref(), &mut result, &mut text);
            let sc = &result["structuredContent"];
            assert!(
                sc.get("requirement_candidates").is_none()
                    && sc.get("requirement_candidates_source").is_none()
            );
            assert!(sc["requirement_candidates_unavailable"]
                .as_str()
                .unwrap()
                .contains("memory_start"));
            assert!(text.contains("refresh with memory_start"));
            assert_eq!(sc["result"], "pass");
        }
    }

    #[test]
    fn refusal_hints_name_the_field() {
        assert!(save_refusal_hint("field_too_long:unresolved:500")
            .unwrap()
            .contains("unresolved holds at most 500 Unicode characters"));
        assert!(save_refusal_hint("field_overflow:unresolved")
            .unwrap()
            .starts_with("unresolved holds at most 32"));
        // SR-6b-1: a full structure says what is full, the ways out, and how
        // to keep the rest of the save.
        for (reason, count) in [
            ("structure_overflow", "64 current relations"),
            ("structure_proposals_overflow", "16 unconfirmed proposals"),
        ] {
            let hint = save_refusal_hint(reason).unwrap();
            assert!(
                hint.contains(count)
                    && hint.contains("nothing in this save was written")
                    && hint.contains("retract")
                    && hint.contains("without structure_delta"),
                "{hint}"
            );
        }
        assert!(save_refusal_hint("field_invalid:unresolved_done.0")
            .unwrap()
            .starts_with("unresolved_done items"));
        assert!(save_refusal_hint("fields_unknown_key:x").is_some());
        // A refused consent tells the agent the user was shown nothing, and
        // both ways forward; a refusal that is not about the user's words
        // does not.
        for reason in [
            "structure_settle_not_provided:0",
            "structure_settle_ambiguous:3",
            "structure_settle_not_approval:1",
        ] {
            let hint = save_refusal_hint(reason).unwrap();
            for needed in [
                "nothing was settled",
                "still pending",
                "The user sees no notice",
                "Cord settlement: s<revision>.<index>",
                // The command holds only on a display of this session.
                "only if this session already showed this same group",
                // A host that does not expand the line opens no consent.
                "no consent can be opened in this session",
                "another session does not count",
            ] {
                assert!(hint.contains(needed), "{reason}: {needed}");
            }
            // Saving again is not a way out: neither receipt says so.
            let (text, next) = refusal_receipt(reason, &hint);
            assert!(!text.contains("save again") && !next.contains("save again"));
            assert!(text.contains("Do not save `settle` again") && next == hint);
        }
        let (text, next) = refusal_receipt("structure_overflow", "h");
        assert!(text.ends_with("fix it and save again.") && next == "h; fix it and save again");
        assert!(save_refusal_hint("structure_settle_digest_mismatch:0").is_none());
        assert!(save_refusal_hint("checkpoint_storage_unavailable").is_none());
    }

    #[test]
    fn required_workflow_checks_native_basis_task_and_allows_repair() {
        use crate::{checkpoint_prepare, git_basis, memory_save, start_projection};
        let root =
            std::env::temp_dir().join(format!("cord-required-workflow-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (ws, prefix) = (root.join("work"), root.join("prefix"));
        fs::create_dir_all(ws.join(".cord")).unwrap();
        fs::create_dir_all(prefix.join("bin/workflows")).unwrap();
        fs::write(
            prefix.join("owner"),
            "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\n",
        )
        .unwrap();
        let ws = fs::canonicalize(ws).unwrap();
        let prefix = fs::canonicalize(prefix).unwrap();
        let git = |args: &[&str]| {
            assert!(Command::new("git")
                .args(args)
                .current_dir(&ws)
                .output()
                .unwrap()
                .status
                .success());
        };
        git(&["init", "-q"]);
        git(&["config", "user.name", "Cord Test"]);
        git(&["config", "user.email", "cord@example.invalid"]);
        git(&["config", "commit.gpgsign", "false"]);
        fs::write(ws.join("new.txt"), "pending").unwrap();
        fs::write(ws.join("old.txt"), "preserved").unwrap();
        let command = "test \"$(cat new.txt)\" = ready && test \"$(cat old.txt)\" = preserved";
        let mut declaration = json!({"commands":{"overall":{"run":command,"scope":"full"}}});
        fs::write(ws.join(".cord/verify.json"), declaration.to_string()).unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "contract"]);
        fs::write(
            prefix.join("bin/workflows/required-test-v0.json"),
            json!({
            "kind":"cord-workflow-spec","id":"required-test/v0","phases":[
                {"name":"work","exit":{"known":["objective","constraints"]}},
                {"name":"finish","terminal":true,"enter":{
                    "required_verifications":["overall"],"unresolved_empty_or_carry_over":true}}
            ]})
            .to_string(),
        )
        .unwrap();
        let now = "2026-10-05T00:00:00Z";
        let created = checkpoint_prepare::new_task(&prefix, &ws, now).unwrap();
        let id = created["work_id"].as_str().unwrap();
        let work = Selection::parse(Some(id)).unwrap();
        let other = checkpoint_prepare::new_task(&prefix, &ws, now).unwrap();
        let other_id = other["work_id"].as_str().unwrap();
        let save = |extra: Value| {
            let mut fields = json!({"objective":"new behavior and preserve old behavior",
                "constraints":["old behavior stays"],"stage":"working","unresolved":[],
                "evidenceRefs":[],"next":"repair or verify"})
            .as_object()
            .unwrap()
            .clone();
            fields.extend(extra.as_object().unwrap().clone());
            checkpoint_prepare::save_declared_for_work(
                &prefix,
                &ws,
                &serde_json::to_vec(&fields).unwrap(),
                now,
                "test",
                work,
            )
            .unwrap()
        };
        save(json!({"phase":"work","workflow_spec":"required-test/v0","unresolved":["implement"]}));
        let ordinary = memory_save::merge_with_origin_for_work(
            &prefix,
            &ws,
            br#"{"stage_note":"exploring"}"#,
            now,
            "test",
            work,
        )
        .unwrap();
        assert!(ordinary["workflow"]["refused"].is_null());
        let no_evidence =
            save(json!({"phase":"finish","evidenceRefs":[{"locator":"echo local-pass"}]}));
        assert_eq!(no_evidence["workflow"]["refused"], "phase_blocked");
        let direct = save(json!({"closed":true}));
        assert_eq!(direct["close_refused"], true);
        let server = Server {
            prefix: prefix.clone(),
            native: PathBuf::new(),
            cli: PathBuf::new(),
            workspace: ws.clone(),
            version: String::new(),
            now: || "2026-10-05T00:00:00Z".into(),
            delivered: Default::default(),
            task_context: Default::default(),
            installation: Default::default(),
            client_info: Default::default(),
        };
        let run = |task: &str, extra: Value| {
            let mut args = json!({"work_id":task,"fresh":true})
                .as_object()
                .unwrap()
                .clone();
            args.extend(extra.as_object().unwrap().clone());
            verify(&server, &args).unwrap_or_else(|_| panic!("verify failed"))["structuredContent"]
                .clone()
        };
        let checks = || verify_record::required_results(&prefix, &ws, &["overall".into()], work);
        fs::write(ws.join("new.txt"), "ready").unwrap();
        fs::write(ws.join("old.txt"), "broken").unwrap();
        assert_eq!(
            run(id, json!({"command":"echo local-pass"}))["exit_code"],
            0
        );
        assert_ne!(run(id, json!({"id":"overall"}))["exit_code"], 0);
        assert_eq!(checks()["overall"], "verification_failed");
        assert_eq!(
            save(json!({"phase":"finish"}))["workflow"]["refused"],
            "phase_blocked"
        );
        fs::write(ws.join("old.txt"), "preserved").unwrap();
        assert_eq!(run(other_id, json!({"id":"overall"}))["exit_code"], 0);
        assert_eq!(checks()["overall"], "task_mismatch");
        assert_eq!(run(id, json!({"id":"overall"}))["exit_code"], 0);
        assert_eq!(checks()["overall"], "pass");
        let resume = start_projection::run_raw_for_work(&prefix, &ws, now, work).unwrap();
        assert_eq!(
            resume["start"]["workflow"]["verification_results"]["overall"],
            "pass"
        );
        assert_eq!(
            resume["start"]["workflow"]["can_advance_to"],
            json!(["finish"])
        );

        // Rewriting only the rebuildable cache basis cannot rebase a real old
        // receipt; rewriting its receipt facts invalidates the native source.
        fs::write(ws.join("old.txt"), "broken").unwrap();
        assert_eq!(checks()["overall"], "current_receipt_missing");
        let cache_path = fs::read_dir(prefix.join("verify-cache"))
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| {
                serde_json::from_slice::<Value>(&fs::read(p).unwrap()).unwrap()["key"]["id"]
                    == "overall"
            })
            .unwrap();
        let mut cached: Value = serde_json::from_slice(&fs::read(&cache_path).unwrap()).unwrap();
        cached["basis"] = git_basis::identity(&ws).unwrap();
        fs::write(&cache_path, cached.to_string()).unwrap();
        assert_eq!(checks()["overall"], "execution_basis_mismatch");
        cached["receipt"]["basis"] = cached["basis"].clone();
        fs::write(&cache_path, cached.to_string()).unwrap();
        assert_eq!(checks()["overall"], "current_receipt_missing");
        let resumed = start_projection::run_raw_for_work(&prefix, &ws, now, work).unwrap();
        assert!(!resumed["start"]["workflow"]["blocking"]
            .as_array()
            .unwrap()
            .is_empty());
        assert_eq!(save(json!({"closed":true}))["close_refused"], true);

        // A changed declared contract cannot inherit its predecessor's pass.
        declaration["commands"]["overall"]["run"] = json!(format!("{command} && true"));
        fs::write(ws.join(".cord/verify.json"), declaration.to_string()).unwrap();
        assert_eq!(checks()["overall"], "declaration_unavailable");
        git(&["add", ".cord/verify.json"]);
        git(&["commit", "-qm", "authorized contract revision"]);
        assert_eq!(checks()["overall"], "current_receipt_missing");
        fs::write(ws.join("old.txt"), "preserved").unwrap();
        assert_eq!(run(id, json!({"id":"overall"}))["exit_code"], 0);
        let finished = save(json!({"phase":"finish"}));
        assert!(finished["workflow"]["refused"].is_null());
        let closed = start_projection::run_raw_for_work(&prefix, &ws, now, work).unwrap();
        assert_eq!(closed["start"]["mode"], "closed");
        let reopened = memory_save::merge_with_origin_for_work(
            &prefix,
            &ws,
            br#"{"phase":"finish","unresolved_add":["review new responsibility"]}"#,
            now,
            "test",
            work,
        )
        .unwrap();
        assert_eq!(reopened["workflow"]["phase"], "work");
        assert_eq!(reopened["workflow"]["from"], "finish");
        assert_eq!(reopened["workflow"]["terminal"], false);
        assert_eq!(reopened["workflow"]["refused"], "phase_blocked");
        let resumed = start_projection::run_raw_for_work(&prefix, &ws, now, work).unwrap();
        assert_eq!(resumed["start"]["mode"], "resume");
        assert_eq!(resumed["start"]["workflow"]["phase"], "work");
        assert_eq!(
            resumed["start"]["workflow"]["verification_results"]["overall"],
            "pass"
        );
        assert!(save(json!({"phase":"finish"}))["workflow"]["refused"].is_null());
        fs::write(ws.join("old.txt"), "broken again").unwrap();
        let repeated = save(json!({"phase":"finish","closed":true}));
        assert_eq!(repeated["workflow"]["refused"], "phase_blocked");
        assert_eq!(repeated["close_refused"], true);
        save(json!({"phase":"work"}));
        save(json!({"closed":true,"carry_over":true}));
        let identity = git_basis::identity(&ws).unwrap();
        let handoff = checkpoint_store::read_selected_snapshot_for_work(&prefix, &identity, work)
            .unwrap()
            .unwrap();
        assert_eq!(handoff["capsule"]["closed"]["carry_over"], true);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn verify_reuses_the_receipt_only_while_the_code_and_command_are_unchanged() {
        let base = std::env::temp_dir().join(format!("cord-mcp-reuse-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (ws, prefix) = (base.join("work"), base.join("prefix"));
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(&prefix).unwrap();
        let sh = |c: &str| {
            assert!(Command::new("sh")
                .args(["-c", c])
                .current_dir(&ws)
                .status()
                .unwrap()
                .success())
        };
        sh("git init -q && echo a > a.txt && git add a.txt && git -c user.email=x@y -c user.name=x commit -q -m a");
        let server = Server {
            prefix: prefix.clone(),
            native: PathBuf::new(),
            cli: PathBuf::new(),
            workspace: ws.clone(),
            version: String::new(),
            now: || "2026-09-30T00:00:00Z".into(),
            delivered: Default::default(),
            task_context: Default::default(),
            installation: Default::default(),
            client_info: Default::default(),
        };
        let runs = base.join("runs");
        let command = format!("echo run >> {}; echo ok", runs.display());
        let call = |extra: Value| {
            let mut args = json!({"command": command}).as_object().unwrap().clone();
            args.extend(extra.as_object().unwrap().clone());
            let out = verify(&server, &args).unwrap_or_else(|_| panic!("verify failed"));
            out["structuredContent"].clone()
        };
        let count = || {
            fs::read_to_string(&runs)
                .map(|t| t.lines().count())
                .unwrap_or(0)
        };

        let first = call(json!({}));
        assert_eq!((count(), first.get("reused")), (1, None));
        assert_eq!(first["ran_at"], "2026-09-30T00:00:00Z");
        assert!(crate::verification_events::resolve(&prefix, ws.to_str().unwrap(), &first).is_ok());
        let mut altered = first.clone();
        altered["cancelled"] = json!(true);
        altered["signal"] = json!(15);
        assert!(
            crate::verification_events::resolve(&prefix, ws.to_str().unwrap(), &altered).is_err()
        );
        // The compact projection drops facts but keeps their digest and the
        // recording identity: the host still resolves it, and not an altered one.
        let compact =
            crate::mcp_compact::project("verify", &verify_reply(first.clone(), String::new()))
                ["structuredContent"]
                .clone();
        assert!(compact.get("basis").is_none() && compact["facts_sha256"].is_string());
        assert!(
            crate::verification_events::resolve(&prefix, ws.to_str().unwrap(), &compact).is_ok()
        );
        let mut altered = compact.clone();
        altered["exit_code"] = json!(1);
        assert!(
            crate::verification_events::resolve(&prefix, ws.to_str().unwrap(), &altered).is_err()
        );
        let again = call(json!({}));
        assert_eq!((count(), &again["reused"]), (1, &json!(true)));
        let compact_reuse =
            crate::mcp_compact::project("verify", &verify_reply(again.clone(), String::new()))
                ["structuredContent"]
                .clone();
        assert!(
            crate::verification_events::resolve(&prefix, ws.to_str().unwrap(), &compact_reuse)
                .is_ok()
        );
        assert_eq!(again["output_sha256"], first["output_sha256"]);
        // The hook records a reused receipt like any other.
        let line = verify_reply(again.clone(), String::new());
        let text = line["content"][0]["text"].as_str().unwrap();
        let recorded = crate::event::verify_receipt(Some(&json!(text)))
            .unwrap()
            .unwrap();
        assert_eq!(recorded["exit_code"], 0);

        call(json!({"fresh": true}));
        assert_eq!(count(), 2);
        call(json!({}));
        assert_eq!(count(), 2, "a fresh run refreshes the receipt");

        sh("echo b >> a.txt");
        call(json!({}));
        assert_eq!(count(), 3, "uncommitted change reruns");
        call(json!({}));
        assert_eq!(count(), 3);

        for entry in fs::read_dir(prefix.join("verify-cache")).unwrap() {
            fs::write(entry.unwrap().path(), b"{not json").unwrap();
        }
        call(json!({}));
        assert_eq!(count(), 4, "a damaged cache is a miss");

        // A command that changes the workspace leaves no receipt to reuse.
        let writes = format!("echo run >> {}; date +%s%N >> out.log", runs.display());
        let mut args = json!({"command": writes}).as_object().unwrap().clone();
        verify(&server, &args).ok().unwrap();
        verify(&server, &args).ok().unwrap();
        assert_eq!(count(), 6);
        args.insert("fresh".into(), json!("yes"));
        assert!(verify(&server, &args).is_err());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn verification_keeps_the_real_exit_code_through_a_pipe() {
        let dir = std::env::temp_dir();
        let run = run_verification(&dir, "echo hi; false | cat", Duration::from_secs(20)).unwrap();
        assert_ne!(run.code, 0);
        assert!(run.tail.contains("hi"));
        let run = run_verification(&dir, "sleep 5", Duration::from_secs(1)).unwrap();
        assert!(run.timed_out);
        assert_eq!(run.code, 124);
    }

    #[test]
    fn only_a_field_that_shows_report_content_asks_for_the_report() {
        assert_eq!(bundle_for_field("context"), "1");
        assert_eq!(
            bundle_for_field("unresolved"),
            crate::start_projection::BUNDLE_WITH_OPEN_SOURCES
        );
        for field in [
            "constraints",
            "objective",
            "next",
            "structure",
            "stage",
            "summary",
            "evidenceRefs",
        ] {
            assert_eq!(
                bundle_for_field(field),
                crate::start_projection::BUNDLE_WITHOUT_REPORT,
                "{field}"
            );
        }
    }
}

#[cfg(test)]
mod definition_budget {
    /// R1: tool definitions and server instructions ride on every model
    /// request. They may not grow unnoticed: raising a limit is a decision
    /// recorded in the change that needs it.
    #[test]
    fn tool_definitions_and_instructions_stay_within_budget() {
        // Keep the approved budget; shorten redundant prose when adding fields.
        // The reply wraps the list ({"tools": …}) and a black-box check counts
        // the whole reply, so the list itself stays a little under the limit.
        for tiers in [false, true] {
            let tools = super::tools_for(tiers).to_string().chars().count();
            assert!(
                tools <= 10_080,
                "tools/list is {tools} characters with tiers={tiers} (budget 10100, 20 kept for the reply)"
            );
        }
        let server = super::Server {
            prefix: "/nonexistent".into(),
            native: "/nonexistent".into(),
            cli: "/nonexistent".into(),
            workspace: "/nonexistent".into(),
            version: "0".into(),
            now: || "now".into(),
            delivered: Default::default(),
            task_context: Default::default(),
            installation: Default::default(),
            client_info: Default::default(),
        };
        let reply = super::handle(
            &server,
            &serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        )
        .unwrap();
        let instructions = reply["result"]["instructions"]
            .as_str()
            .unwrap()
            .chars()
            .count();
        // 700 → 760 (R1-G): one sentence asks for the report line.
        assert!(
            instructions <= 760,
            "instructions are {instructions} characters (budget 760)"
        );
    }
}
