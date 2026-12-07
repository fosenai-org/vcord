//! D2: the thin forwarding layer of `cord-plg mcp`. The long-lived process a
//! host spawns keeps only the stdio framing and the connection state package
//! (`cord-mcp-connection/v1`); every request runs the native now installed,
//! once, as `mcp-call` (D1), launched through the verified bootstrap. An
//! upgrade of the installation under a connection therefore changes which
//! binary answers the next call, not whether the connection survives.
//!
//! This layer never selects a task, reads a ledger or interprets a tool
//! result's fields. It replaces its state only with the state a complete,
//! valid reply carries; a reply it cannot trust leaves the state as it was
//! and names the call's outcome unconfirmed, never "not executed". The
//! fallback B (today's `installation_upgraded` refusal and recovery
//! projection) stays, triggered when the native's contract no longer matches
//! the one this connection negotiated.
use super::*;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;

pub const FORWARDER: &str = "cord-mcp-forward/v1";
const MODE_ENV: &str = "CORD_PLG_MCP_MODE";
/// Transport deadline for requests that run no business command.
const TRANSPORT_TIMEOUT: Duration = Duration::from_secs(120);
/// Outer deadline for start/save: the child runs the native again with its
/// own 120 s per subprocess (up to a few per call).
const BUSINESS_TIMEOUT: Duration = Duration::from_secs(600);
const VERIFY_GRACE: Duration = Duration::from_secs(60);
const TERM_GRACE: Duration = Duration::from_secs(5);
/// After the host's signal is handed to the child: how long its own
/// cancellation and recording may take before the group is terminated.
const SIGNAL_GRACE: Duration = Duration::from_secs(20);
/// The verify tool's own defaults (its description: default 900, at most 3600).
const VERIFY_DEFAULT_S: u64 = 900;
const VERIFY_MAX_S: u64 = 3600;
static CALL_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `inprocess` keeps the pre-D2 server (one process, B on upgrade) for
/// diagnosis and for the suites that judge B; anything else forwards.
pub fn forwarding() -> bool {
    std::env::var(MODE_ENV).as_deref() != Ok("inprocess")
}

/// What one spawned call came back as.
enum Outcome {
    /// A complete, valid reply: `executed` or `refused`, with its state.
    Reply(Value),
    /// No trustworthy reply: the call's effect is unknown. `trace_missing`:
    /// the child left no timing line, so this layer reports it as missing.
    Unconfirmed(String, bool),
}

struct Forwarder<'a> {
    server: &'a Server,
    state: Value,
    tools: Option<Value>,
}

fn reseal(mut state: Value) -> Value {
    if let Some(o) = state.as_object_mut() {
        o.remove("state_sha256");
    }
    let sha = call::canonical_sha256(&state);
    state["state_sha256"] = json!(format!("sha256:{sha}"));
    state
}

fn installation_from(value: &Value) -> Option<Installation> {
    let digest = value["native_sha256"].as_str()?;
    valid_digest(digest).then(|| Installation {
        native_sha256: digest.to_owned(),
        install_id: value["install_id"].as_str().map(str::to_owned),
        source: None,
    })
}

/// Deadline for one call: by what the child may legitimately run.
fn deadline_for(kind: &str, params: &Value) -> Duration {
    let base = match kind {
        "tools_call" if params["name"] == "verify" => {
            let requested = params["arguments"]["timeout_s"]
                .as_u64()
                .unwrap_or(VERIFY_DEFAULT_S)
                .min(VERIFY_MAX_S);
            Duration::from_secs(requested) + VERIFY_GRACE
        }
        "tools_call" => BUSINESS_TIMEOUT,
        _ => TRANSPORT_TIMEOUT,
    };
    // A test wrapper (CORD_PLG_MCP_NATIVE) may shorten the deadline to make
    // the timeout path observable; an installed native never reads this.
    if std::env::var_os("CORD_PLG_MCP_NATIVE").is_some() {
        if let Some(s) = std::env::var("CORD_PLG_MCP_TRANSPORT_TIMEOUT_S")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
        {
            return Duration::from_secs(s);
        }
    }
    base
}

/// All three pipes share the request deadline, including after the direct
/// child exits. No detached reader/writer can retain a descriptor past it.
fn nonblocking(pipe: &impl AsRawFd) -> io::Result<()> {
    // SAFETY: the descriptor is owned by the live pipe; only its flags change.
    let flags = unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_GETFL) };
    if flags < 0
        || unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn read_chunk(
    pipe: &mut Option<impl Read>,
    bytes: &mut Vec<u8>,
    limit: usize,
) -> Result<(), &'static str> {
    let Some(reader) = pipe.as_mut() else {
        return Ok(());
    };
    let mut chunk = [0; 65536];
    match reader.read(&mut chunk) {
        Ok(0) => {
            *pipe = None;
        }
        Ok(n) if n > limit.saturating_sub(bytes.len()) => return Err("pipe_too_large"),
        Ok(n) => bytes.extend_from_slice(&chunk[..n]),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) => {}
        Err(_) => return Err("pipe_read_failed"),
    }
    Ok(())
}

fn terminate_group(pid: u32) {
    // SAFETY: plain libc calls on a process group this process created.
    unsafe {
        libc::killpg(pid as libc::pid_t, libc::SIGTERM);
    }
    let until = Instant::now() + TERM_GRACE;
    while Instant::now() < until {
        // SAFETY: a probe signal; no memory is touched.
        if unsafe { libc::killpg(pid as libc::pid_t, 0) } != 0 {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    // SAFETY: as above.
    unsafe {
        libc::killpg(pid as libc::pid_t, libc::SIGKILL);
    }
}

impl<'a> Forwarder<'a> {
    fn new(server: &'a Server) -> Self {
        // The connection starts as this process would: its own connection
        // id, no client, unbound, nothing delivered, no negotiated contract.
        let state = call::export_state(server, &Value::Null, None);
        Self {
            server,
            state,
            tools: None,
        }
    }

    /// The command that runs one call: the verified bootstrap of an installed
    /// prefix (it hands the native its own digest), else the native directly
    /// (a source checkout, or a test wrapper standing in for it).
    fn command(&self) -> Command {
        let prefix = &self.server.prefix;
        let bootstrap = prefix.join("bin").join("cord-plg-bootstrap");
        let wrapped = std::env::var_os("CORD_PLG_MCP_NATIVE").is_some_and(|v| !v.is_empty());
        let mut command = if !wrapped && bootstrap.is_file() {
            let mut c = Command::new(bootstrap);
            // JSON diagnostics are retained; only a valid mcp-call envelope
            // can prove admission, never the shape of bootstrap output.
            c.arg("mcp").arg("1").arg("0").arg(prefix).arg("--");
            c
        } else {
            Command::new(&self.server.native)
        };
        command
            .arg("--prefix")
            .arg(prefix)
            .args(["--mode", "json", "--cli"])
            .arg(&self.server.cli)
            .arg("mcp-call")
            .env("CORD_PLG_PREFIX", prefix)
            .env_remove("CORD_PLG_MCP_START_BUNDLE")
            .env_remove("PWD")
            .env_remove(STARTUP_DIGEST_ENV)
            .current_dir(&self.server.workspace)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        command
    }

    /// Run one envelope to its reply. The state is sent as it is; it is
    /// replaced by the caller only from a reply this function accepted.
    fn call(&self, kind: &str, params: &Value) -> Outcome {
        let _timing = crate::timing::span("mcp.forward_call");
        let seq = CALL_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let call_id = format!("{}-{seq}", connection_id());
        let envelope = json!({
            "schema": call::CALL_SCHEMA,
            "call_id": call_id,
            "kind": kind,
            "params": params,
            "context": {"workspace": self.server.workspace},
            "state": self.state,
        })
        .to_string();
        let mut child = match self.command().spawn() {
            Ok(child) => child,
            Err(e) => return Outcome::Unconfirmed(format!("spawn_failed:{e}"), true),
        };
        let pid = child.id();
        let mut stdin = child.stdin.take();
        let mut stdout_pipe = child.stdout.take();
        let mut stderr_pipe = child.stderr.take();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let setup = nonblocking(stdin.as_ref().expect("piped stdin"))
            .and_then(|_| nonblocking(stdout_pipe.as_ref().expect("piped stdout")))
            .and_then(|_| nonblocking(stderr_pipe.as_ref().expect("piped stderr")));
        let mut failure = setup.err().map(|_| "pipe_setup_failed");
        let mut deadline = Instant::now() + deadline_for(kind, params);
        let mut forwarded_signal = false;
        let mut status = None;
        let mut written = 0;
        while failure.is_none() {
            if Instant::now() >= deadline {
                failure = Some("transport_timeout");
                break;
            }
            let signal = verification_process::signal();
            if signal != 0 && !forwarded_signal {
                forwarded_signal = true;
                // SAFETY: the process group was created for this request.
                unsafe {
                    libc::killpg(pid as libc::pid_t, signal);
                }
                deadline = deadline.min(Instant::now() + SIGNAL_GRACE);
            }
            if let Some(writer) = stdin.as_mut() {
                match writer.write(&envelope.as_bytes()[written..]) {
                    Ok(n) => {
                        written += n;
                        if written == envelope.len() {
                            stdin = None;
                        }
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) => {}
                    Err(_) => {
                        failure = Some("pipe_write_failed");
                        break;
                    }
                }
            }
            if let Err(reason) = read_chunk(&mut stdout_pipe, &mut stdout, call::REPLY_MAX_BYTES) {
                failure = Some(if reason == "pipe_too_large" {
                    "reply_too_large"
                } else {
                    reason
                });
                break;
            }
            if let Err(reason) = read_chunk(&mut stderr_pipe, &mut stderr, call::STDERR_MAX_BYTES) {
                failure = Some(if reason == "pipe_too_large" {
                    "stderr_too_large"
                } else {
                    reason
                });
                break;
            }
            if status.is_none() {
                match child.try_wait() {
                    Ok(s) => status = s,
                    Err(_) => {
                        failure = Some("child_wait_failed");
                        break;
                    }
                }
            }
            if status.is_some() && stdout_pipe.is_none() && stderr_pipe.is_none() && stdin.is_none()
            {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        // Close even inherited descriptors before cleanup; never join an
        // EOF reader. Detached verification workers own separate stdio/groups.
        drop((stdin, stdout_pipe, stderr_pipe));
        if failure.is_some() {
            terminate_group(pid);
            let _ = child.wait();
        }
        let stderr = String::from_utf8_lossy(&stderr).into_owned();
        // The child's own timing line (one per MCP call) passes through as
        // it is; a child that left none is reported by this layer's trace as
        // a missing child, never as zero time.
        let traced = stderr
            .lines()
            .any(|l| l.starts_with("{\"schema\":\"cord-plg-timing/"));
        let code = status.as_ref().map_or(124, |s| s.code().unwrap_or(1));
        let stderr = if traced {
            stderr
        } else {
            crate::timing::collect_child(stderr, code, _timing.id())
        };
        if !stderr.is_empty() {
            let mut e = io::stderr().lock();
            let _ = e.write_all(stderr.as_bytes());
            if !stderr.ends_with('\n') {
                let _ = e.write_all(b"\n");
            }
        }
        let missing = !traced;
        if let Some(reason) = failure {
            return Outcome::Unconfirmed(reason.into(), missing);
        }
        let Some(status) = status else {
            return Outcome::Unconfirmed("child_status_missing".into(), missing);
        };
        if stdout.iter().all(u8::is_ascii_whitespace) {
            return Outcome::Unconfirmed(
                format!("no_reply:exit_{}", status.code().unwrap_or(-1)),
                missing,
            );
        }
        if !status.success() {
            return Outcome::Unconfirmed(
                format!("child_failed:exit_{}", status.code().unwrap_or(-1)),
                missing,
            );
        }
        // Exactly one complete reply. A bootstrap-shaped JSON object is not
        // proof of pre-execution refusal: wrappers/native can emit it too.
        let Ok(reply) = serde_json::from_slice::<Value>(&stdout) else {
            return Outcome::Unconfirmed("reply_not_json".into(), missing);
        };
        if reply["schema"] != call::CALL_SCHEMA || reply["call_id"] != call_id {
            return Outcome::Unconfirmed("reply_identity_mismatch".into(), missing);
        }
        if reply["input_state_sha256"] != self.state["state_sha256"] {
            return Outcome::Unconfirmed("reply_state_mismatch".into(), missing);
        }
        let admission = reply["admission"].as_str().unwrap_or("");
        let state = &reply["state"];
        let state_valid = state.is_object()
            && call::verify_state(state).is_ok()
            && state["connection_id"] == self.state["connection_id"];
        match admission {
            "executed"
                if state_valid
                    && ((reply.get("result").is_some() && reply.get("error").is_none())
                        || (reply.get("result").is_none()
                            && reply["error"]["code"].as_i64().is_some()
                            && reply["error"]["message"].is_string())) =>
            {
                Outcome::Reply(reply)
            }
            // A refusal before admission carries the input state back (or a
            // marked binding); it is complete when that state verifies.
            "refused"
                if (state_valid || state.is_null())
                    && reply["refusal"]["executed"] == false
                    && reply["refusal"]["reason_class"].is_string()
                    && reply["refusal"]["detail"].is_string() =>
            {
                Outcome::Reply(reply)
            }
            _ => Outcome::Unconfirmed("reply_state_invalid".into(), missing),
        }
    }

    /// Adopt the state a complete reply carries.
    fn adopt(&mut self, reply: &Value) {
        if reply["state"].is_object() {
            self.state = reply["state"].clone();
        }
    }

    /// The host said what it is; the connection keeps that forever.
    fn describe(&mut self, params: &Value) -> Value {
        self.server
            .client_info
            .get_or_init(|| recovery::client_info(&params["clientInfo"]));
        match self.call("describe", params) {
            Outcome::Reply(reply)
                if reply["admission"] == "executed" && reply["result"].is_object() =>
            {
                self.adopt(&reply);
                self.tools = None;
                reply["result"].clone()
            }
            // The connection is established either way: the host gets this
            // process's own description and every later call re-negotiates.
            _ => describe(self.server, params),
        }
    }

    /// Before any call that needs the contract: negotiate it when the state
    /// has none yet (a describe that failed, or that was refused). `Some` is
    /// the outcome that stopped the call: a refused or unconfirmed describe.
    fn ensure_contract(&mut self) -> Option<Outcome> {
        if self.state["snapshot"].is_object() {
            return None;
        }
        let client = self
            .server
            .client_info
            .get()
            .cloned()
            .unwrap_or(Value::Null);
        let params = json!({"protocolVersion": PROTOCOL_VERSIONS[0], "clientInfo": client});
        match self.call("describe", &params) {
            Outcome::Reply(reply) if reply["admission"] == "executed" => {
                self.adopt(&reply);
                None
            }
            other => Some(other),
        }
    }

    /// A refused call as the host sees it. The contract no longer matching
    /// is fallback B: the installation changed under this connection.
    fn refused(&mut self, reply: &Value, name: &Value, args: &Map<String, Value>) -> Value {
        let reason = reply["refusal"]["reason_class"]
            .as_str()
            .unwrap_or("refused");
        let detail = reply["refusal"]["detail"].as_str().unwrap_or("");
        let started = installation_from(&self.state["installation_started"]);
        let now = installation_from(&reply["installation"]["current"]);
        let mut result = match reason {
            "contract_mismatch" => {
                let mut refusal =
                    installation_refusal("installation_upgraded", started.as_ref(), now.as_ref());
                refusal["structuredContent"]["installation"]["client_info"] = self
                    .server
                    .client_info
                    .get()
                    .cloned()
                    .unwrap_or(Value::Null);
                refusal["structuredContent"]["contract"] = json!({"mismatch": detail,
                    "negotiated": self.state["snapshot"]});
                let selection = self.state["binding"]["state"]
                    .as_str()
                    .filter(|s| *s == "bound")
                    .map(|_| {
                        json!({"workspace": self.state["binding"]["workspace"],
                        "work_id": self.state["binding"]["work_id"]})
                    });
                recovery::installation_with(self.server, name, args, &mut refusal, selection);
                refusal
            }
            "installation_unverifiable" | "installation_upgraded" => {
                let mut refusal = installation_refusal(reason, started.as_ref(), now.as_ref());
                let text = format!("{reason}: the installed Cord native could not verify itself for this call. Nothing was run or written. Repair the installation; the next call checks again, the connection stays.");
                refusal["content"] = json!([{"type": "text", "text": text}]);
                refusal["structuredContent"]["next"] = json!("retry_after_repair");
                refusal["structuredContent"]["human_action_required"] = json!(true);
                refusal
            }
            _ => {
                // The binding the store refused comes back marked: adopt it,
                // so the next call is judged on the marked state.
                if reason == "task_context_binding_invalid" {
                    self.adopt(reply);
                }
                let text = format!("{reason}: this request was not admitted ({detail}). Nothing was run or written.");
                let next = if reason == "task_context_binding_invalid" {
                    "memory_start with the previous work_id, or a new connection"
                } else {
                    "reconnect_mcp"
                };
                json!({"isError": true, "content": [{"type": "text", "text": text}],
                    "structuredContent": {"result": "failed", "reason_class": reason,
                        "reason": detail, "executed": false, "connection": "open",
                        "binding": self.state["binding"]["state"], "next": next}})
            }
        };
        result["structuredContent"]["forwarded"] = json!({"forwarder": FORWARDER,
            "native_sha256": reply["installation"]["current"]["native_sha256"]});
        result
    }

    /// No trustworthy reply: the effect is unknown, the state unchanged,
    /// and nothing is resent. A start that may have published a selection
    /// marks the binding unknown until an explicit start confirms it.
    fn unconfirmed(&mut self, detail: &str, name: &Value, args: &Map<String, Value>) -> Value {
        let publishes =
            name == "memory_start" && (truthy(args.get("fresh")) || truthy(args.get("new_task")));
        if publishes {
            let previous = self.state["binding"].clone();
            let mut marked = json!({"state": "unknown_after_publish"});
            if previous["state"] == "bound" {
                marked["previous"] = previous;
            }
            let mut state = self.state.clone();
            state["binding"] = marked;
            self.state = reseal(state);
        }
        let text = format!("call_result_unconfirmed: the native did not return a usable reply ({detail}). Whether this request ran is unknown; it is not retried. Read the task (memory_start, history) or query the verification before deciding; do not resend a save, a fresh start or a verify blindly.");
        json!({"isError": true, "content": [{"type": "text", "text": text}],
            "structuredContent": {"result": "failed", "reason_class": "call_result_unconfirmed",
                "reason": detail, "execution": "unconfirmed", "connection": "open",
                "binding": self.state["binding"]["state"],
                "next": "read_before_retry",
                "forwarded": {"forwarder": FORWARDER}}})
    }

    /// Run a request kind to the host's result object or RPC error.
    fn forward(&mut self, kind: &str, params: &Value) -> Result<Value, RpcError> {
        let name = params.get("name").cloned().unwrap_or(Value::Null);
        let args = params["arguments"].as_object().cloned().unwrap_or_default();
        // The negotiation a call needs first counts as that call: its
        // failure is this call's outcome, with no arguments to judge.
        let (outcome, negotiating) = {
            let _span = crate::timing::span("mcp.tools_call");
            match self.ensure_contract() {
                Some(stopped) => (stopped, true),
                None => (self.call(kind, params), false),
            }
        };
        // One diagnostic line per call when the child left none of its own.
        if let Outcome::Unconfirmed(_, true) = &outcome {
            let tool = name.as_str().unwrap_or("other").to_owned();
            crate::timing::emit(|| format!("mcp {tool}"), false);
        }
        if negotiating {
            return Ok(match outcome {
                Outcome::Reply(reply) => self.refused(&reply, &Value::Null, &Map::new()),
                Outcome::Unconfirmed(detail, _) => {
                    self.unconfirmed(&detail, &Value::Null, &Map::new())
                }
            });
        }
        match outcome {
            Outcome::Reply(reply) if reply["admission"] == "executed" => {
                self.adopt(&reply);
                if let Some(error) = reply.get("error").filter(|e| e.is_object()) {
                    return Err(RpcError {
                        code: error["code"].as_i64().unwrap_or(-32603),
                        message: error["message"].as_str().unwrap_or("error").to_owned(),
                        data: error.get("data").cloned(),
                    });
                }
                // The result is the native's, byte for byte: tool results
                // carry a byte budget (details max_bytes) and a compact text
                // that equals structuredContent, so this layer adds nothing.
                // Which generation answered is on stderr (the child's own
                // diagnostics) and in this layer's refusals only.
                Ok(reply["result"].clone())
            }
            Outcome::Reply(reply) => Ok(self.refused(&reply, &name, &args)),
            Outcome::Unconfirmed(detail, _) => Ok(self.unconfirmed(&detail, &name, &args)),
        }
    }

    /// The tool catalog of the negotiated contract, from the native, checked
    /// against the snapshot's digest: a different catalog is fallback B.
    fn tools_list(&mut self) -> Result<Value, RpcError> {
        if let Some(tools) = &self.tools {
            return Ok(json!({"tools": tools}));
        }
        let listed = self.forward("tools_list", &Value::Object(Map::new()))?;
        if listed["isError"] == true {
            return Ok(listed);
        }
        let tools = listed["tools"].clone();
        if !tools.is_array()
            || call::canonical_sha256(&tools) != self.state["snapshot"]["tools_sha256"]
        {
            let reply = json!({"refusal": {"reason_class": "contract_mismatch", "detail": "tools_sha256"},
                "installation": {"current": Value::Null}});
            return Ok(self.refused(&reply, &Value::Null, &Map::new()));
        }
        self.tools = Some(tools.clone());
        Ok(json!({"tools": tools}))
    }

    fn handle(&mut self, request: &Value) -> Option<Value> {
        crate::timing::discard();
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
            "initialize" => Some(ok(id, self.describe(&params))),
            "notifications/initialized"
            | "notifications/cancelled"
            | "notifications/roots/list_changed" => None,
            "ping" => Some(ok(id, json!({}))),
            "tools/list" => Some(framed(self.tools_list())),
            "tools/call" => {
                // Malformed arguments are judged here as the server judges
                // them: the native would refuse them the same way.
                if let Some(value) = params.get("arguments") {
                    if !value.is_null() && !value.is_object() && truthy(Some(value)) {
                        return Some(error(id, -32602, "arguments must be an object", None));
                    }
                }
                Some(framed(self.forward("tools_call", &params)))
            }
            "resources/list" => Some(framed(self.forward("resource_list", &params))),
            "resources/read" => Some(framed(self.forward("resource_read", &params))),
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
}

/// Serve one session on stdin/stdout through the forwarder.
pub(super) fn serve(server: &Server) -> i32 {
    crate::timing::init();
    let _signals = match verification_process::Signals::install() {
        Ok(scope) => scope,
        Err(error) => {
            eprintln!("cord-plg mcp: signal setup failed: {error}");
            return 2;
        }
    };
    // This process's own generation is diagnostic only under forwarding: it
    // names what the connection started as, never what answers a call.
    server.bind_installation();
    let mut forwarder = Forwarder::new(server);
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
        let outcome =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| forwarder.handle(&request)));
        match outcome {
            Ok(Some(response)) => {
                emit(&response);
                if closes_connection(&response) {
                    let _ = writeln!(io::stderr().lock(), "cord-plg mcp: contract changed under this connection; exiting so the host starts the new version");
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadlines_follow_what_the_child_may_run() {
        assert_eq!(deadline_for("describe", &json!({})), TRANSPORT_TIMEOUT);
        assert_eq!(
            deadline_for("tools_call", &json!({"name": "memory_save"})),
            BUSINESS_TIMEOUT
        );
        let verify = json!({"name": "verify", "arguments": {"timeout_s": 3600}});
        assert_eq!(
            deadline_for("tools_call", &verify),
            Duration::from_secs(3600) + VERIFY_GRACE
        );
        let capped = json!({"name": "verify", "arguments": {"timeout_s": 99999}});
        assert_eq!(
            deadline_for("tools_call", &capped),
            deadline_for("tools_call", &verify)
        );
    }

    #[test]
    fn an_unconfirmed_publishing_start_marks_the_binding_unknown() {
        let server = Server {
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
        let mut f = Forwarder::new(&server);
        let before = f.state.clone();
        let mut args = Map::new();
        args.insert("stage_note".into(), json!("x"));
        let r = f.unconfirmed("transport_timeout", &json!("memory_save"), &args);
        assert_eq!(
            r["structuredContent"]["reason_class"],
            "call_result_unconfirmed"
        );
        assert_eq!(f.state, before, "a lost save leaves the state as it was");
        let mut args = Map::new();
        args.insert("new_task".into(), json!(true));
        let r = f.unconfirmed("no_reply:exit_1", &json!("memory_start"), &args);
        assert_eq!(r["structuredContent"]["binding"], "unknown_after_publish");
        assert_eq!(f.state["binding"]["state"], "unknown_after_publish");
        assert!(call::verify_state(&f.state).is_ok());
    }

    #[test]
    fn pipe_limits_fail_without_waiting_for_eof() {
        let data = vec![b'x'; 100];
        let mut pipe = Some(&data[..]);
        let mut got = Vec::new();
        assert_eq!(read_chunk(&mut pipe, &mut got, 40), Err("pipe_too_large"));
        assert!(got.is_empty());
        let mut pipe = Some(&data[..]);
        read_chunk(&mut pipe, &mut got, 200).unwrap();
        assert_eq!(got.len(), 100);
        read_chunk(&mut pipe, &mut got, 200).unwrap();
        assert!(pipe.is_none());
    }
}
