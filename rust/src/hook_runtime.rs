//! Workshop composition for the existing host hook path.
//!
//! The runtime reuses the existing session/event/derive objects and calls an
//! injected native auto-save function.  It never spawns Python or the CLI and
//! never interprets a callback as Core truth.  Host output is kept under
//! `output`; diagnostics, observed successful capsule digests, and fold
//! failures are separate workshop fields.  This remains a candidate: the
//! caller owns prefix admission, Git readiness, and auto-save CAS binding.
//!
//! Session-start consumes `SweepError::marked` even when sweeping later fails.
//! A crash after marking a killed session but before folding it is still not a
//! proven recovery path; `fold_failures` is diagnostic state, not a retry
//! ledger or a claim that the facts were saved.

use crate::event::reported_failure;
use crate::session::Fold;
use crate::work_selection::{self, Selection};
use crate::{checkpoint_format, derive, event, hook_state, session};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

use crate::rules::load_rules_for;

const MAX_BASH_SAVE_STDOUT: usize = 64 * 1024;
// Advisory presentation state, scoped by the existing workspace/session/work key.
const SAVE_REMINDER_SAID: &str = "save_reminder_said";

struct Reply {
    output: Value,
    errors: Vec<String>,
    session_timeout_stages: std::collections::BTreeSet<String>,
    saved: Vec<Value>,
    fold_failures: Vec<Value>,
    recovery_left: RecoveryLeft,
}

/// What a session start left for a later one. `pending` counts only sessions
/// it found with facts to fold; `unchecked` says it stopped before knowing.
#[derive(Default)]
struct RecoveryLeft {
    pending: usize,
    unchecked: bool,
}

impl Reply {
    fn new() -> Self {
        Self {
            output: Value::Null,
            errors: Vec::new(),
            session_timeout_stages: Default::default(),
            saved: Vec::new(),
            fold_failures: Vec::new(),
            recovery_left: RecoveryLeft::default(),
        }
    }

    fn finish(self) -> Value {
        let mut value = Map::new();
        value.insert("output".into(), self.output);
        value.insert(
            "errors".into(),
            Value::Array(self.errors.into_iter().map(Value::String).collect()),
        );
        if !self.saved.is_empty() {
            value.insert("saved".into(), Value::Array(self.saved));
        }
        if !self.fold_failures.is_empty() {
            value.insert("fold_failures".into(), Value::Array(self.fold_failures));
        }
        if self.recovery_left.pending > 0 {
            value.insert(
                "folds_deferred".into(),
                Value::from(self.recovery_left.pending),
            );
        }
        if self.recovery_left.unchecked {
            value.insert("recovery_unchecked".into(), Value::Bool(true));
        }
        Value::Object(value)
    }

    fn error(&mut self, context: &str, error: impl std::fmt::Display) {
        self.errors.push(format!("{context}: {error}"));
    }

    fn mark_session_timeout(&mut self, stage: &str, error: &str) {
        if error.split_once(": ").map(|(code, _)| code) == Some(session::SESSION_LOCK_TIMEOUT) {
            self.session_timeout_stages.insert(stage.to_owned());
        }
    }

    fn session_error(&mut self, stage: &str, error: String) {
        self.mark_session_timeout(stage, &error);
        self.error(stage, error);
    }

    fn saved(&mut self, sid: Option<&str>, digest: String) {
        self.saved.push(json!({
            "session_id": sid,
            "capsule_sha256": digest,
        }));
    }

    fn fold_failure(&mut self, sid: &str, error: impl std::fmt::Display) {
        let message = error.to_string();
        self.error(&format!("fold {sid}"), &message);
        self.fold_failures
            .push(json!({"session_id":sid,"error":message}));
    }
}

/// Execute one workshop hook event. The callback is the only save path and is
/// successful only when it returns `Ok` with a valid capsule digest and no
/// explicit failed/error status.
#[allow(clippy::too_many_arguments)]
pub fn run<F>(
    prefix: &Path,
    workspace: &Path,
    sub: &str,
    event: &Value,
    now: &str,
    unix_time: f64,
    host: &str,
    mut auto: F,
) -> Result<Value, String>
where
    F: FnMut(Option<&str>, &str) -> Result<Value, String>,
{
    run_for_work(
        prefix,
        workspace,
        sub,
        event,
        now,
        unix_time,
        host,
        |sid, note, _, _| auto(sid, note),
        Selection::Default,
    )
}

pub fn run_for_work<F>(
    prefix: &Path,
    workspace: &Path,
    sub: &str,
    event: &Value,
    now: &str,
    unix_time: f64,
    host: &str,
    mut auto: F,
    work: Selection<'_>,
) -> Result<Value, String>
where
    F: FnMut(Option<&str>, &str, Selection<'_>, Fold) -> Result<Value, String>,
{
    // Two instructions of one session that arrive together run in turn: the
    // second sees the binding and the structure cursor the first left.
    // Without its turn an instruction decides nothing about the session: it
    // is recorded unassigned and the binding and what was delivered stay.
    let turn = (sub == "user-prompt")
        .then(|| event["session_id"].as_str().filter(|sid| !sid.is_empty()))
        .flatten()
        .map(|sid| hook_state::serialize(prefix, sid));
    let out_of_turn = matches!(turn, Some(None));
    let mut normalized = event.clone();
    // The request itself may carry the explicit ID inside a Cord MCP call.
    let cord_call = event["tool_name"].as_str().is_some_and(|name| {
        ["memory_start", "memory_save", "verify"]
            .iter()
            .any(|tool| name == *tool || name.ends_with(&format!("__{tool}")))
    });
    if normalized.get("work_id").is_none() && cord_call {
        if let Some(id) = event["tool_input"].get("work_id") {
            normalized["work_id"] = id.clone();
        }
    }
    // C package: the host session's binding decides the task before any
    // selection is made (storage selection for state and saves, stable id for
    // records); a stale binding (its task closed or replaced) is refused, not
    // followed to whatever is current now.
    let mut stale: Option<String> = None;
    // W1 follow-up: a session bound to a default task names it by its stable
    // id (the generation id) when it repeats an upgrade-recovery memory_start.
    // That id is this default task, not an explicit selection of another one.
    let mut bound_default: Option<String> = None;
    if let Some(id) = normalized.get("work_id").and_then(Value::as_str) {
        if bound_default_task(prefix, workspace, sub, &normalized).as_deref() == Some(id) {
            bound_default = Some(id.to_owned());
        }
    }
    if bound_default.is_some() {
        if let Some(object) = normalized.as_object_mut() {
            object.remove("work_id");
        }
    }
    let binding = if out_of_turn {
        Binding::UnreadablePrompt
    } else {
        resolve_binding(prefix, workspace, sub, &normalized)
    };
    let unreadable_prompt = matches!(binding, Binding::UnreadablePrompt);
    match binding {
        Binding::Bound {
            storage_work_id,
            task_id,
        } => {
            if let Some(object) = normalized.as_object_mut() {
                if object.get("work_id").is_none() {
                    if let Some(id) = &storage_work_id {
                        object.insert("work_id".into(), json!(id));
                    }
                }
                object.insert("task_id".into(), json!(task_id));
            }
        }
        Binding::Stale(reason) => stale = Some(reason),
        Binding::None | Binding::UnreadablePrompt => {}
    }
    let input = normalized.clone();
    let chosen = (|| -> Result<Option<String>, String> {
        if let Some(reason) = &stale {
            return Err(reason.clone());
        }
        let supplied = Selection::from_value(&input)?;
        if cord_call && event["tool_input"].get("work_id").is_some() {
            let tool_work = Selection::from_value(&event["tool_input"])?;
            let tool_work = match (&bound_default, tool_work.id()) {
                (Some(default), Some(id)) if id == default => Selection::Default,
                _ => tool_work,
            };
            if supplied != tool_work {
                return Err("work_id_conflict".into());
            }
        }
        // Resolving a bound default alias removes work_id from the storage
        // input, but the request still explicitly selected that default.
        // A CLI selection of another task must not overwrite that choice.
        if work.id().is_some()
            && (input.get("work_id").is_some() || bound_default.is_some())
            && supplied != work
        {
            return Err("work_id_conflict".into());
        }
        let selected = if work.id().is_some() { work } else { supplied };
        work_selection::require_registered(prefix, workspace, selected)?;
        Ok(selected.id().map(str::to_owned))
    })();
    let error = chosen.as_ref().err().cloned();
    let id = chosen.ok().flatten();
    if let Some(object) = normalized.as_object_mut() {
        if let Some(error) = &error {
            if let Some(requested) = object
                .remove("work_id")
                .or_else(|| work.id().map(|id| json!(id)))
            {
                object.insert("requested_work_id".into(), requested);
            }
            if cord_call {
                if let Some(requested) = event["tool_input"].get("work_id") {
                    object.insert("requested_tool_work_id".into(), requested.clone());
                }
            }
            object.insert("attribution".into(), json!("unassigned"));
            object.insert("attribution_error".into(), json!(error));
        } else if let Some(id) = &id {
            object.insert("work_id".into(), json!(id));
        } else if unreadable_prompt || out_of_turn {
            object.remove("task_id");
            object.remove("work_id");
            object.insert("attribution".into(), json!("unassigned"));
            if out_of_turn {
                object.insert("attribution_error".into(), json!(TURN_UNAVAILABLE));
            }
        }
    }
    let mut reply = run_normalized(
        prefix,
        workspace,
        sub,
        &normalized,
        now,
        unix_time,
        host,
        |sid, note, fold| {
            if let Some(error) = &error {
                return Err(error.clone());
            }
            auto(sid, note, Selection::parse(id.as_deref())?, fold)
        },
    )?;
    if let Some(error) = error {
        reply["attribution"] = json!("unassigned");
        reply["attribution_error"] = json!(error);
    }
    Ok(reply)
}

fn copy_attribution(record: &mut Value, source: &Map<String, Value>) {
    for key in [
        "work_id",
        "requested_work_id",
        "requested_tool_work_id",
        "attribution",
        "attribution_error",
        // C package: the bound task's stable id (work_selection::TaskContext),
        // beside the storage attribution above, which stays as it was.
        "task_id",
        "host_cwd",
    ] {
        if let Some(value) = source.get(key) {
            record[key] = value.clone();
        }
    }
}

fn scoped_hook_state(sid: &str, event: &Map<String, Value>) -> String {
    if !event.contains_key("work_id") && !event.contains_key("attribution_error") {
        return sid.to_owned();
    }
    let key = format!(
        "{sid}\0{}\0{}",
        event.get("work_id").unwrap_or(&Value::Null),
        event.get("requested_work_id").unwrap_or(&Value::Null)
    );
    format!("task-{:x}", Sha256::digest(key.as_bytes()))
}

fn selected_work(event: &Map<String, Value>) -> Selection<'_> {
    Selection::parse(event.get("work_id").and_then(Value::as_str)).unwrap_or(Selection::Default)
}

/// The open obligations of the selected work, verbatim, from the current
/// capsule. Read-only; unavailable state yields an empty list, never a stop.
fn open_obligations(prefix: &Path, workspace: &str, work: Selection<'_>) -> Vec<String> {
    (|| -> Result<Vec<String>, String> {
        let basis = crate::git_basis::identity(Path::new(workspace))?;
        let Some(snapshot) = crate::checkpoint_store::read_selected_snapshot_readonly_for_work(
            prefix, &basis, work,
        )?
        else {
            return Ok(Vec::new());
        };
        let field = &snapshot["capsule"]["fields"]["unresolved"];
        if field["state"] != "known" {
            return Ok(Vec::new());
        }
        Ok(field["value"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|item| item.chars().take(120).collect())
            .collect())
    })()
    .unwrap_or_default()
}

fn run_normalized<F>(
    prefix: &Path,
    workspace: &Path,
    sub: &str,
    event: &Value,
    now: &str,
    unix_time: f64,
    host: &str,
    mut auto: F,
) -> Result<Value, String>
where
    F: FnMut(Option<&str>, &str, Fold) -> Result<Value, String>,
{
    if !matches!(
        sub,
        "post-tool"
            | "stop"
            | "pre-compact"
            | "session-start"
            | "user-prompt"
            | "message-display"
            | "pre-tool"
    ) {
        return Err(format!("unsupported hook subcommand {sub:?}"));
    }
    if !unix_time.is_finite() {
        return Err("hook unix_time must be finite".into());
    }
    if now.is_empty() {
        return Err("hook timestamp must not be empty".into());
    }
    let object = event
        .as_object()
        .ok_or_else(|| "host hook event must be an object".to_string())?;

    let mut reply = Reply::new();
    let (workspace, sid) = match event_identity(workspace, object) {
        Ok(value) => value,
        Err(error) => {
            reply.error("hook identity", error);
            return Ok(finish(prefix, sub, now, reply));
        }
    };
    let host_sid = sid.clone();
    // Record first, attribute later: a host session that moves to another
    // workspace keeps being recorded, in its own log for that workspace,
    // instead of every event being refused (and silently lost).
    // PF03: a pre-tool edit whose log cannot be admitted is still judged:
    // the binding and the structure are the task's own state, not the log.
    // Nothing is recorded into a log that failed admission.
    let mut admitted = true;
    let sid = match world_session(prefix, &sid, &workspace) {
        Ok(sid) => sid,
        Err(error) => {
            reply.session_error(&format!("{sub} session"), error);
            if sub != "pre-tool" {
                return Ok(finish(prefix, sub, now, reply));
            }
            admitted = false;
            host_sid.clone()
        }
    };
    if sub != "session-start" && admitted {
        if let Err(error) = require_or_recover_session(prefix, &sid, &workspace, host, sub, now) {
            reply.session_error(&format!("{sub} session"), error);
            if sub != "pre-tool" {
                return Ok(finish(prefix, sub, now, reply));
            }
            admitted = false;
        }
    }
    // C package (session -> task): the host session binds to the task it
    // works on, once, from a workspace that has one; cwd never rebinds it.
    // The binding is the host session's (its own hook state); the record
    // goes to this workspace's log, after admission. A session start neither
    // creates nor replaces a binding; the binding happens at the session's
    // first instruction. A session recorded in another workspace's log (world_session derived its
    // id) is not bound from there: binding is where the session started.
    // Only an instruction may select (selection observes Git): every other
    // event reads the existing binding and runs no Git child.
    let bound = if sub == "session-start" {
        object.clone()
    } else if sid != host_sid {
        said_away_from_bound_task(prefix, &workspace, &host_sid, object, sub == "user-prompt")
    } else {
        bind_task(
            prefix,
            &workspace,
            &host_sid,
            &sid,
            object,
            now,
            sub == "user-prompt",
        )
    };
    let object = &bound;

    // A failed explicit selection is as unusable as a stale binding. Its
    // work_id was removed during normalization; never interpret that as a
    // successful selection of the default task for permission checks.
    if sub == "pre-tool" {
        if let Some(reason) = object.get("attribution_error").and_then(Value::as_str) {
            pre_tool_binding_unusable(prefix, &workspace, object, reason, &mut reply);
            return Ok(finish(prefix, sub, now, reply));
        }
    }

    // A stale binding: nothing of this session is this task's any more. The
    // instruction is told once and recorded unassigned; the report line
    // becomes a sentence; saves are refused by the attribution error.
    if object
        .get("attribution_error")
        .and_then(Value::as_str)
        .is_some_and(|e| e.starts_with("task_binding_"))
    {
        let zh = object
            .get("prompt")
            .and_then(Value::as_str)
            .or(object.get("delta").and_then(Value::as_str))
            .is_some_and(crate::task_report::speaks_chinese);
        if sub == "message-display" {
            if let Some(delta) = object
                .get("delta")
                .and_then(Value::as_str)
                .filter(|d| has_display_marker(d))
            {
                // SR-6b-2a: a proposal or settlement marker shown now belongs
                // to no task, and the user saw it. What this session had
                // open for the task it was bound to is shown again before it
                // can be approved, also after the binding works again.
                let marker = !proposal_markers(delta).is_empty()
                    || !settlement_markers(delta).is_empty()
                    || !registration_markers(delta).is_empty();
                let recorded = marker && {
                    let mut record = json!({"kind": "display_unbound",
                        "reason": object.get("attribution_error"),
                        "message_id": object.get("message_id"), "turn_id": object.get("turn_id")});
                    if let Some(id) = hook_state::load(prefix, &host_sid).ok().and_then(|s| {
                        s.as_value()[TASK_BINDING]["work_id"]
                            .as_str()
                            .map(str::to_owned)
                    }) {
                        record["bound_task"] = json!(id);
                    }
                    record["attribution"] = json!("unassigned");
                    match session::record(prefix, &sid, &record, now) {
                        Ok(_) => true,
                        Err(error) => {
                            reply.session_error("message-display unbound record", error);
                            false
                        }
                    }
                };
                let text = match (marker, recorded, zh) {
                    (false, _, true) => "Cord：这个会话绑定的任务已结束或被替换，本轮没有报告；请显式重新选择任务。",
                    (false, _, false) => "Cord: the task this session was bound to has ended or been replaced; there is no report for this turn. Select a task explicitly.",
                    (true, true, true) => "Cord：这个会话绑定的任务已结束或被替换，这里的标记不提供，也不开放批准；此前显示过的提议要重新显示后才能批准。请显式重新选择任务。",
                    (true, true, false) => "Cord: the task this session was bound to has ended or been replaced; nothing is provided for this marker and no approval opens. A proposal shown earlier is shown again before it can be approved. Select a task explicitly.",
                    (true, false, true) => "Cord：这个会话绑定的任务已结束或被替换，这里的标记不提供；这次显示没能记下来，此前显示过的提议仍可能按原窗口处理，批准前请让它重新显示。",
                    (true, false, false) => "Cord: the task this session was bound to has ended or been replaced; nothing is provided for this marker. This display could not be recorded, so a proposal shown earlier may still be handled in its old window; have it shown again before approving.",
                };
                let registered = (object.get("attribution_error").and_then(Value::as_str)
                    == Some(BINDING_REGISTERED))
                .then(|| hook_state::load(prefix, &host_sid).ok())
                .flatten()
                .and_then(|state| {
                    state.as_value()[TASK_BINDING]["work_id"]
                        .as_str()
                        .map(|id| registered_display_text(text, zh, &workspace, id))
                });
                let text = registered.as_deref().unwrap_or(text);
                reply.output = json!({"hookSpecificOutput": {"hookEventName": "MessageDisplay",
                    "displayContent": replace_display_markers(delta, text)}});
            }
            return Ok(finish(prefix, sub, now, reply));
        }
        if sub == "user-prompt" {
            user_prompt(prefix, &workspace, &sid, object, now, &mut reply);
            if let Some(mut state) = is_instruction(object)
                .then(|| hook_state::load(prefix, &host_sid).ok())
                .flatten()
            {
                if state.as_value()[BINDING_STALE_ASKED] != true {
                    state.set_value(BINDING_STALE_ASKED, Value::Bool(true));
                    let _ = hook_state::save(prefix, &host_sid, &mut state);
                    let registered = (object.get("attribution_error").and_then(Value::as_str)
                        == Some(BINDING_REGISTERED))
                    .then(|| {
                        state.as_value()[TASK_BINDING]["work_id"]
                            .as_str()
                            .map(|id| registered_binding_text(zh, &workspace, id))
                    })
                    .flatten();
                    let moved = crate::git_basis::scope_fast(Path::new(&workspace))
                        .ok()
                        .flatten()
                        .and_then(|scope| {
                            crate::checkpoint_store::repo_task::resolver::default_fence(
                                prefix,
                                scope.stable(),
                            )
                            .err()
                        })
                        .and_then(|error| {
                            crate::checkpoint_store::relocated_registered_task(&error)
                        })
                        .filter(|(_, id)| state.as_value()[TASK_BINDING]["work_id"] == *id)
                        .map(|(dst, id)| moved_task_notice(zh, &dst, &id));
                    let text = moved.or(registered).unwrap_or_else(|| if zh {
                        "Cord：这个会话原来绑定的任务已结束或被替换（例如另一处执行了 start --fresh）。这里的指令不再记入那个任务，也不会自动归到现在的任务；请显式重新选择任务。"
                    } else {
                        "Cord: the task this session was bound to has ended or been replaced (for example by start --fresh elsewhere). Instructions here are no longer that task's and are not assigned to the current one; select a task explicitly."
                    }.to_owned());
                    reply.output = json!({"hookSpecificOutput": {"hookEventName": "UserPromptSubmit",
                        "additionalContext": text}});
                }
            }
            return Ok(finish(prefix, sub, now, reply));
        }
    }

    match sub {
        "post-tool" => post_tool(
            prefix,
            &workspace,
            &sid,
            &Value::Object(object.clone()),
            now,
            unix_time,
            host,
            &mut auto,
            &mut reply,
        ),
        "stop" => stop(prefix, &workspace, &sid, object, now, &mut auto, &mut reply),
        "pre-compact" => pre_compact(prefix, &workspace, &sid, object, now, &mut auto, &mut reply),
        "user-prompt" => {
            user_prompt(prefix, &workspace, &sid, object, now, &mut reply);
            if reply.output.is_null()
                && is_instruction(object)
                && object.get("attribution_error").and_then(Value::as_str) == Some(TURN_UNAVAILABLE)
            {
                let zh = object
                    .get("prompt")
                    .and_then(Value::as_str)
                    .is_some_and(crate::task_report::speaks_chinese);
                let text = if zh {
                    "Cord：暂时无法确认这条指令属于哪个任务，因此没有把它记入任何任务。需要它算数时请再说一遍。"
                } else {
                    "Cord: the task for this instruction could not be confirmed, so it is assigned to no task. Say it again if it should count."
                };
                reply.output = json!({"hookSpecificOutput": {"hookEventName": "UserPromptSubmit",
                    "additionalContext": text}});
            }
            if sid == host_sid {
                registered_default_notice(prefix, &workspace, &host_sid, object, &mut reply);
            } else if reply.output.is_null() {
                bound_elsewhere_notice(prefix, &workspace, &host_sid, object, &mut reply);
            }
        }
        "pre-tool" => pre_tool(
            prefix,
            &workspace,
            admitted.then_some(sid.as_str()),
            object,
            now,
            &mut reply,
        ),
        "message-display" => message_display(prefix, &workspace, &sid, object, now, &mut reply),
        "session-start" => session_start(
            prefix, &workspace, &sid, object, now, host, &mut auto, &mut reply,
        ),
        _ => unreachable!("subcommand checked above"),
    }
    Ok(finish(prefix, sub, now, reply))
}

/// Hook-state key: the task this host session is bound to
/// (`{work_id, storage_work_id, workspace}`), set by `bind_task`.
pub const TASK_BINDING: &str = "task_binding";
/// Asked once per session while the session has no binding and the cwd is
/// not a workspace.
const BINDING_ASKED: &str = "binding_missing_asked";
/// Said once per session after its binding went stale.
const BINDING_STALE_ASKED: &str = "binding_stale_asked";

const RESELECT_REQUIRED: &str = "task_registration_reselect_required";
const TURN_UNAVAILABLE: &str = "session_turn_unavailable";
pub const BINDING_REGISTERED: &str = "task_binding_registered";

fn unverified_binding(error: &str) -> &'static str {
    if error == RESELECT_REQUIRED {
        BINDING_REGISTERED
    } else {
        "task_binding_unverifiable"
    }
}

/// Hook-state key: the workspaces where this session was told that its
/// words there belong to no task.
const AWAY_TOLD: &str = "bound_elsewhere_told";

enum Away {
    Bound(String),
    /// Neither a readable binding nor a log that shows there never was one.
    Unverified,
}

fn away_from_binding(prefix: &Path, workspace: &str, host_sid: &str) -> Option<Away> {
    let Ok(state) = hook_state::load(prefix, host_sid) else {
        return Some(Away::Unverified);
    };
    let binding = state.as_value()[TASK_BINDING].clone();
    match binding["workspace"].as_str() {
        Some(bound) if bound == workspace => None,
        Some(bound) => Some(Away::Bound(bound.to_owned())),
        None if binding.is_object() => Some(Away::Unverified),
        None => match session::has_binding_record(prefix, host_sid) {
            Ok(false) => None,
            _ => Some(Away::Unverified),
        },
    }
}

/// A session bound to a task in one workspace that speaks from another: the
/// words are neither that task's (they were not said there) nor the default
/// task's here (this session never selected it). Recorded unassigned.
fn said_away_from_bound_task(
    prefix: &Path,
    workspace: &str,
    host_sid: &str,
    event: &Map<String, Value>,
    prompt: bool,
) -> Map<String, Value> {
    let mut event = event.clone();
    if prompt
        && !event.contains_key("work_id")
        && away_from_binding(prefix, workspace, host_sid).is_some()
    {
        event.remove("task_id");
        event.insert("attribution".into(), json!("unassigned"));
    }
    event
}

fn bound_elsewhere_notice(
    prefix: &Path,
    workspace: &str,
    host_sid: &str,
    event: &Map<String, Value>,
    reply: &mut Reply,
) {
    if event.get("attribution").and_then(Value::as_str) != Some("unassigned")
        || !is_instruction(event)
    {
        return;
    }
    let Some(away) = away_from_binding(prefix, workspace, host_sid) else {
        return;
    };
    let Ok(mut state) = hook_state::load(prefix, host_sid) else {
        return;
    };
    let mut told = state.as_value()[AWAY_TOLD]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if told.iter().any(|place| place == workspace) {
        return;
    }
    told.push(json!(workspace));
    state.set_value(AWAY_TOLD, Value::Array(told));
    let _ = hook_state::save(prefix, host_sid, &mut state);
    let zh = event
        .get("prompt")
        .and_then(Value::as_str)
        .is_some_and(crate::task_report::speaks_chinese);
    let text = match (away, zh) {
        (Away::Bound(bound), true) => format!("Cord：这个会话绑定的任务在 {bound}，当前目录是另一个工作区。在这里说的指令不记入任何任务，两边的任务都不能引用它。要继续原任务，请回到 {bound} 再说；要做这里的任务，请在这个目录开一个新会话。"),
        (Away::Bound(bound), false) => format!("Cord: this session is bound to a task at {bound}, and the current directory is another workspace. Instructions said here are recorded for no task, and neither task can cite them. To continue the bound task, say it again from {bound}; to work on the task here, open a new session in this directory."),
        (Away::Unverified, true) => "Cord：目前无法核实这个会话的任务归属。这句话已记为未归属。若要在当前工作区继续，请开新会话再说一次。".to_owned(),
        (Away::Unverified, false) => "Cord: the task this session belongs to cannot be verified now. This instruction is recorded for no task. To continue in the current workspace, open a new session and say it again.".to_owned(),
    };
    reply.output = json!({"hookSpecificOutput": {"hookEventName": "UserPromptSubmit",
        "additionalContext": text}});
}

fn is_instruction(event: &Map<String, Value>) -> bool {
    event
        .get("prompt")
        .and_then(Value::as_str)
        .is_some_and(|text| crate::prompt_source::classify("prompt", text, false).instruction())
}

fn reselect_step(zh: bool, workspace: &str, id: &str) -> String {
    if zh {
        format!("请调用 memory_start（workspace {workspace}，work_id {id}）选择它；选择成功之后的指令才会记入该任务。")
    } else {
        format!("Call memory_start with workspace {workspace} and work_id {id}; instructions after that selection succeeds are recorded under it.")
    }
}

fn moved_task_notice(zh: bool, destination: &str, id: &str) -> String {
    let step = reselect_step(zh, destination, id);
    if zh {
        format!("Cord：登记任务已迁到 {destination}，这里的指令记为未归属。{step}")
    } else {
        format!("Cord: the registered task moved to {destination}. This instruction is unassigned. {step}")
    }
}

fn registered_binding_text(zh: bool, workspace: &str, id: &str) -> String {
    let step = reselect_step(zh, workspace, id);
    if zh {
        format!("Cord：这个会话绑定的默认任务已登记为仓库任务 {id}。重新选择之前，这里的指令不记入任何任务，保存也到不了它。{step}")
    } else {
        format!("Cord: the default task this session was bound to is now the registered repository task {id}. Until it is selected again, instructions here are assigned to no task and saves do not reach it. {step}")
    }
}

/// The stale-display sentence for a binding refused by a registration: the
/// consequence stays, the cause and the way back are the registration's.
fn registered_display_text(stale: &str, zh: bool, workspace: &str, id: &str) -> String {
    let (cause, registered, select) = if zh {
        (
            "这个会话绑定的任务已结束或被替换",
            format!("这个会话绑定的默认任务已登记为仓库任务 {id}，重新选择之前这里不属于它"),
            "请显式重新选择任务。",
        )
    } else {
        (
            "the task this session was bound to has ended or been replaced",
            format!("the default task this session was bound to is now the registered repository task {id}, and nothing here is its until it is selected again"),
            "Select a task explicitly.",
        )
    };
    let text = stale.replacen(cause, &registered, 1);
    let text = text.strip_suffix(select).unwrap_or(&text).to_owned();
    format!("{text}{}", reselect_step(zh, workspace, id))
}

/// The first instruction of an unbound session where the default task was
/// registered: the id comes from the verified fence, said once.
fn registered_default_notice(
    prefix: &Path,
    workspace: &str,
    host_sid: &str,
    event: &Map<String, Value>,
    reply: &mut Reply,
) {
    if ["task_id", "work_id", "attribution_error"]
        .iter()
        .any(|key| event.get(*key).is_some())
        || !reply.output.is_null()
        || !is_instruction(event)
    {
        return;
    }
    let Ok(mut state) = hook_state::load(prefix, host_sid) else {
        return;
    };
    if state.as_value()[TASK_BINDING].is_object() || state.as_value()[BINDING_STALE_ASKED] == true {
        return;
    }
    let Some(scope) = crate::git_basis::scope_fast(Path::new(workspace))
        .ok()
        .flatten()
    else {
        return;
    };
    let zh = event
        .get("prompt")
        .and_then(Value::as_str)
        .is_some_and(crate::task_report::speaks_chinese);
    let fence = crate::checkpoint_store::repo_task::resolver::default_fence(prefix, scope.stable());
    let text = match fence {
        Err(error) => {
            let Some((destination, id)) =
                crate::checkpoint_store::relocated_registered_task(&error)
            else {
                return;
            };
            moved_task_notice(zh, &destination, &id)
        }
        Ok(None) => return,
        Ok(Some((_, id))) => {
            let active = crate::work_selection::TaskContext::select_readonly(
                prefix,
                Path::new(workspace),
                Some(&id),
            )
            .and_then(|context| context.require_active(prefix));
            match active {
                Ok(()) => {
                    let step = reselect_step(zh, workspace, &id);
                    if zh {
                        format!("Cord：这个工作区的默认任务已登记为仓库任务 {id}。这条指令没有记入任何任务。{step}")
                    } else {
                        format!("Cord: this workspace's default task is now the registered repository task {id}. This instruction is assigned to no task. {step}")
                    }
                }
                Err(error) if error == "task_context_task_closed" => {
                    if zh {
                        format!("Cord：这个工作区的默认任务已登记为仓库任务 {id}，并且已经关闭。这条指令没有记入任何任务；该任务的历史仍可按这个 work_id 查看，但不再接收指令或保存。")
                    } else {
                        format!("Cord: this workspace's default task was registered as repository task {id} and has been closed. This instruction is assigned to no task; that task's history can still be read by this work_id, but it takes no more instructions or saves.")
                    }
                }
                Err(_) => return,
            }
        }
    };
    state.set_value(BINDING_STALE_ASKED, Value::Bool(true));
    if hook_state::save(prefix, host_sid, &mut state).is_err() {
        return;
    }
    reply.output = json!({"hookSpecificOutput": {"hookEventName": "UserPromptSubmit",
        "additionalContext": text}});
}

enum Binding {
    None,
    UnreadablePrompt,
    Bound {
        storage_work_id: Option<String>,
        task_id: String,
    },
    Stale(String),
}

/// The host session's binding for an event in `workspace`, validated against
/// the task's current state (codex #344 F2): an explicit task must still be
/// selected; a default task must still be the same generation and not closed.
/// A binding to another workspace does not apply here. Runs no Git child
/// beyond the cached scope read every hook already does.
fn resolve_binding(prefix: &Path, workspace: &Path, sub: &str, event: &Value) -> Binding {
    if sub == "session-start" {
        return Binding::None;
    }
    // An event that carries its own work_id is the host's attribution
    // (explicit-task-selection-v1): the session binding neither overrides it
    // nor follows it. The binding governs the events the host leaves unnamed.
    if event.get("work_id").is_some() {
        return Binding::None;
    }
    let Some(sid) = event["session_id"].as_str().filter(|s| !s.is_empty()) else {
        return Binding::None;
    };
    let state = match hook_state::load(prefix, sid) {
        Ok(state) => state,
        // PF05: an edit cannot treat an unreadable binding as "unbound" and
        // fall back to the current default task's boundaries.
        Err(_) if sub == "pre-tool" => return Binding::Stale("task_binding_unreadable".into()),
        Err(_) if sub == "user-prompt" => return Binding::UnreadablePrompt,
        Err(_) => return Binding::None,
    };
    let state = state.as_value();
    let Some(binding) = state.get(TASK_BINDING) else {
        return Binding::None;
    };
    if sub == "pre-tool" && !binding_shape_valid(binding) {
        return Binding::Stale("task_binding_malformed".into());
    }
    let (Some(bound_ws), Some(task_id)) =
        (binding["workspace"].as_str(), binding["work_id"].as_str())
    else {
        return Binding::None;
    };
    if Path::new(bound_ws) != workspace {
        return Binding::None;
    }
    match binding_valid(prefix, workspace, &binding) {
        Ok(Some(storage_work_id)) => Binding::Bound {
            storage_work_id,
            task_id: task_id.to_owned(),
        },
        Ok(None) => Binding::Stale("task_binding_stale".into()),
        Err(error) => Binding::Stale(unverified_binding(&error).into()),
    }
}

/// Absence is handled by the caller. A present but incomplete object is not
/// evidence of a never-bound session. Optional old-generation hints remain
/// optional; current selection/generation validation still follows this check.
fn binding_shape_valid(binding: &Value) -> bool {
    binding["workspace"]
        .as_str()
        .is_some_and(|s| !s.is_empty() && Path::new(s).is_absolute())
        && binding["work_id"]
            .as_str()
            .is_some_and(|s| Selection::parse(Some(s)).is_ok())
        && match binding.get("storage_work_id") {
            None | Some(Value::Null) => true,
            Some(Value::String(s)) => Selection::parse(Some(s)).is_ok(),
            _ => false,
        }
}

/// W1 follow-up: the stable id of the default task this session is bound to
/// in `workspace`, if any. Read only; `resolve_binding` still validates the
/// binding (generation, closure) for the event.
fn bound_default_task(prefix: &Path, workspace: &Path, sub: &str, event: &Value) -> Option<String> {
    if sub == "session-start" {
        return None;
    }
    let sid = event["session_id"].as_str().filter(|s| !s.is_empty())?;
    let state = hook_state::load(prefix, sid).ok()?;
    let binding = state.as_value()[TASK_BINDING].clone();
    // Once registered, naming the canonical id is an explicit re-selection,
    // not a default alias. Keep it on the successful start receipt.
    if binding["storage_work_id"].is_null() {
        if let Some(scope) = crate::git_basis::scope_fast(workspace).ok().flatten() {
            if work_selection::promoted_binding(
                prefix,
                scope.stable(),
                binding["work_id"].as_str()?,
                binding["generation"].as_str(),
                binding["anchor_digest"].as_str(),
            )
            .ok()
            .flatten()
            .is_some()
            {
                return None;
            }
        }
    }
    (binding["workspace"].as_str() == workspace.to_str() && binding["storage_work_id"].is_null())
        .then(|| binding["work_id"].as_str().map(str::to_owned))
        .flatten()
}

/// Whether a recorded binding still names a selectable task in `workspace`:
/// an explicit task must still be selected and not closed; a default task
/// must still be the same generation and not closed.
fn binding_valid(
    prefix: &Path,
    workspace: &Path,
    binding: &Value,
) -> Result<Option<Option<String>>, String> {
    let Some(task_id) = binding["work_id"].as_str() else {
        return Ok(None);
    };
    let storage_work_id = binding["storage_work_id"].as_str();
    let selection = storage_work_id
        .map(Selection::Work)
        .unwrap_or(Selection::Default);
    let Some(scope) = crate::git_basis::scope_fast(workspace)? else {
        return Ok(None);
    };
    if storage_work_id.is_none() {
        if let Some(snapshot) = work_selection::promoted_binding(
            prefix,
            scope.stable(),
            task_id,
            binding["generation"].as_str(),
            binding["anchor_digest"].as_str(),
        )? {
            if crate::checkpoint_store::parent_finished(prefix, &snapshot["capsule"])? {
                return Ok(None);
            }
            return Err(RESELECT_REQUIRED.into());
        }
    }
    let Some(snapshot) = crate::checkpoint_store::read_selected_for_scope_for_work(
        prefix,
        scope.stable(),
        selection,
    )?
    else {
        return Ok(None);
    };
    if crate::checkpoint_store::parent_finished(prefix, &snapshot["capsule"])? {
        return Ok(None);
    }
    if storage_work_id.is_some() {
        return Ok(Some(storage_work_id.map(str::to_owned)));
    }
    let anchor = binding["anchor_digest"]
        .as_str()
        .zip(binding["generation"].as_str());
    let generation = crate::work_selection::default_generation_from(prefix, &snapshot, anchor)?;
    Ok((crate::work_selection::default_generation_id(&generation) == task_id).then_some(None))
}

/// The host session's task binding, validated against the bound workspace's
/// current state, before a start consumer classifies its cwd.
pub enum BoundTask {
    Bound {
        workspace: PathBuf,
        task_id: String,
        storage_work_id: Option<String>,
    },
    /// The bound task is no longer selectable there (replaced by a fresh
    /// start, closed, gone) or cannot be verified: nothing may be loaded in
    /// its name, and the binding is not replaced here.
    Stale {
        workspace: PathBuf,
        task_id: String,
        reason: &'static str,
    },
}

/// The session binding the event's `session_id` carries, if any, checked
/// now. `None` when the session has no binding (or no usable id).
pub fn session_task_binding(prefix: &Path, event: &Value) -> Option<BoundTask> {
    let sid = event["session_id"].as_str().filter(|s| !s.is_empty())?;
    if hook_state::safe_id(sid).ok().as_deref() != Some(sid) {
        return None;
    }
    let state = hook_state::load(prefix, sid).ok()?;
    let binding = state.as_value()[TASK_BINDING].clone();
    let workspace = PathBuf::from(binding["workspace"].as_str()?);
    let task_id = binding["work_id"].as_str()?.to_owned();
    Some(match binding_valid(prefix, &workspace, &binding) {
        Ok(Some(storage_work_id)) => BoundTask::Bound {
            workspace,
            task_id,
            storage_work_id,
        },
        Ok(None) => BoundTask::Stale {
            workspace,
            task_id,
            reason: "task_binding_stale",
        },
        Err(error) => BoundTask::Stale {
            workspace,
            task_id,
            reason: unverified_binding(&error),
        },
    })
}

/// The registered task this workspace's own default task became: the fence
/// at this location proves it and the task still takes instructions. Another
/// worktree of the repository has no such fence and gets nothing here.
fn source_registered_task(
    prefix: &Path,
    workspace: &str,
) -> Option<crate::work_selection::TaskContext> {
    let scope = crate::git_basis::scope_fast(Path::new(workspace)).ok()??;
    let (_, id) =
        crate::checkpoint_store::repo_task::resolver::default_fence(prefix, scope.stable())
            .ok()??;
    let context = crate::work_selection::TaskContext::select_readonly(
        prefix,
        Path::new(workspace),
        Some(&id),
    )
    .ok()?;
    context.snapshot(prefix).ok()?["capsule"].get("task_address")?;
    context.require_active(prefix).ok()?;
    Some(context)
}

/// What the start of a session known to have no binding shows at a workspace
/// whose default task was registered: that task, by the proof an instruction
/// binds on. A session whose state cannot be read is not known to be unbound.
pub fn unbound_start_task(prefix: &Path, workspace: &Path, event: &Value) -> Option<String> {
    let sid = event["session_id"].as_str().filter(|s| !s.is_empty())?;
    if hook_state::safe_id(sid).ok().as_deref() != Some(sid) {
        return None;
    }
    let work_id = source_registered_task(prefix, workspace.to_str()?)?.storage_work_id?;
    session_is_unbound_at_start(prefix, sid)
        .ok()?
        .then_some(work_id)
}

fn session_is_unbound_at_start(prefix: &Path, sid: &str) -> Result<bool, String> {
    let state = hook_state::load(prefix, sid)?;
    if state.as_value().get(TASK_BINDING).is_some() {
        return Ok(false);
    }
    Ok(!session::has_binding_record(prefix, sid)?)
}

/// Bind the host session to the task selectable from this (Git) workspace,
/// once: the first event from a workspace with a saved task, or an explicit
/// `work_id` naming another task (a visible switch, recorded). A cwd change
/// alone never rebinds. Returns the event with `task_id` (the bound task's
/// stable id) attached for recording.
fn bind_task(
    prefix: &Path,
    workspace: &str,
    host_sid: &str,
    log_sid: &str,
    event: &Map<String, Value>,
    now: &str,
    may_select: bool,
) -> Map<String, Value> {
    let mut event = event.clone();
    // A named event is the host's own attribution: it is recorded as named
    // and leaves the session binding alone (no bind, no switch).
    if event.contains_key("work_id")
        || (may_select && event.get("attribution").and_then(Value::as_str) == Some("unassigned"))
    {
        return event;
    }
    let Ok(mut state) = hook_state::load(prefix, host_sid) else {
        if may_select {
            event.remove("task_id");
            event.insert("attribution".into(), json!("unassigned"));
        }
        return event;
    };
    let current = state.as_value()[TASK_BINDING].clone();
    let requested: Option<&str> = None;
    let keep = current.is_object();
    if !keep && !may_select {
        return event;
    }
    // A stale binding (refused above, attribution_error on the event) is not
    // replaced by whatever is current: the user re-selects explicitly.
    if current.is_object()
        && event
            .get("attribution_error")
            .and_then(Value::as_str)
            .is_some_and(|e| e.starts_with("task_binding_"))
        && requested.is_none()
    {
        return event;
    }
    // Another workspace is another world: the session stays bound to its
    // task, but events recorded there are not tagged as that task's (an
    // operation's location is not its task, and never its evidence).
    if keep && current["workspace"] != workspace {
        return event;
    }
    let binding = if keep {
        current
    } else {
        let selected =
            crate::work_selection::TaskContext::select(prefix, Path::new(workspace), requested)
                .or_else(|error| {
                    // Only the user's own instruction takes the session there.
                    if error.starts_with("task_registered:") && is_instruction(&event) {
                        source_registered_task(prefix, workspace).ok_or(error)
                    } else {
                        Err(error)
                    }
                });
        match selected {
            Ok(context) => {
                let binding = json!({"work_id": context.work_id,
                    "storage_work_id": context.storage_work_id, "workspace": workspace,
                    "generation": context.generation, "anchor_digest": context.anchor_digest()});
                state.set_value(TASK_BINDING, binding.clone());
                // The attempt is on record before the binding takes effect,
                // and `task_bound` is written only once it has: an attempt
                // alone says nothing was bound, and nothing is ever undone.
                let record = |kind: &str| {
                    session::record(
                        prefix,
                        log_sid,
                        &json!({"kind": kind, "task_id": binding["work_id"], "workspace": workspace}),
                        now,
                    ) == Ok(Value::Bool(true))
                };
                if !record("task_bind_attempted")
                    || hook_state::save(prefix, host_sid, &mut state).is_err()
                {
                    event.insert("attribution".into(), json!("unassigned"));
                    return event;
                }
                record("task_bound");
                // This event reads the task where every later one will.
                if let Some(id) = binding["storage_work_id"].as_str() {
                    event.insert("work_id".into(), json!(id));
                }
                binding
            }
            Err(error) => {
                let none_to_bind = matches!(
                    error.as_str(),
                    "task_context_no_saved_task" | "task_context_no_active_task"
                );
                if !none_to_bind {
                    event.insert("attribution".into(), json!("unassigned"));
                }
                return event;
            }
        }
    };
    if let Some(id) = binding["work_id"].as_str() {
        event.insert("task_id".into(), json!(id));
    }
    event
}

/// The real location a tool target names: joined to `cwd` when relative,
/// canonicalized at its nearest existing ancestor (the file may not exist
/// yet), with no `..` left in the tail. None when it cannot be resolved.
fn resolve_target(cwd: &Path, target: &Path) -> Option<PathBuf> {
    let absolute = if target.is_absolute() {
        target.to_path_buf()
    } else {
        cwd.join(target)
    };
    if let Ok(real) = std::fs::canonicalize(&absolute) {
        return Some(real);
    }
    let mut rest = Vec::new();
    let mut base = absolute.as_path();
    loop {
        if let Ok(real) = std::fs::canonicalize(base) {
            let tail: PathBuf = rest.iter().rev().collect();
            return Some(real.join(tail));
        }
        let name = base.file_name()?;
        if name == ".." || name == "." {
            return None;
        }
        rest.push(name.to_owned());
        base = base.parent()?;
    }
}

/// What a hook does when its cwd is not a workspace.
pub enum Outside {
    /// The session is bound: run the hook against the bound workspace; the
    /// event carries the real cwd as `host_cwd`.
    Rebound {
        workspace: PathBuf,
        event: Value,
    },
    /// Nothing is bound: a one-line notice (hook output JSON) for the user.
    Notice(String),
    /// Routing could not establish the applicable policy. The native caller
    /// emits the same fault reply and hook_error as the in-workspace route.
    PolicyUnavailable(&'static str),
    Silent,
}

fn outside_edit_fault(
    sub: &str,
    event: &Value,
    bound: Option<&Path>,
    reason: &'static str,
) -> Outside {
    let Some((_, _, target)) = event.as_object().and_then(edit_call) else {
        return Outside::Silent;
    };
    if sub != "pre-tool" {
        return Outside::Silent;
    }
    let resolved = event["cwd"]
        .as_str()
        .and_then(|cwd| resolve_target(Path::new(cwd), Path::new(&target)));
    let Some(real) = resolved else {
        return Outside::PolicyUnavailable("target_unresolvable");
    };
    if let Some(bound) = bound {
        if let Ok(top) = bound.canonicalize() {
            return if real.starts_with(top) {
                Outside::PolicyUnavailable(reason)
            } else {
                Outside::Silent
            };
        }
        // The resource can disappear while the session outlives it. Preserve
        // protection of its original locator, resolving existing ancestors
        // (including aliases) without requiring the missing tail to exist.
        let Some(original) = resolve_target(Path::new("/"), bound) else {
            return Outside::PolicyUnavailable(reason);
        };
        if real.starts_with(original) {
            return Outside::PolicyUnavailable(reason);
        }
    }
    // A missing resource or broken binding gives no usable task identity.
    // Discover only target scope; never borrow another workspace's task.
    let mut ancestor = real.as_path();
    while !ancestor.is_dir() {
        let Some(parent) = ancestor.parent() else {
            return Outside::PolicyUnavailable(reason);
        };
        ancestor = parent;
    }
    // Git discovery walks parents, dataset discovery normally expects its
    // root. A nested dataset target must not be mislabeled non-workspace.
    if !ancestor.ancestors().any(crate::dataset_basis::detect)
        && matches!(crate::git_basis::scope_fast(ancestor), Ok(None))
    {
        return Outside::Silent;
    }
    Outside::PolicyUnavailable(reason)
}

/// C package (C02/C03): a cwd outside any workspace does not end the task.
/// Instructions, reports, stops and compactions of a bound session continue
/// in the bound workspace; tool events stay out (a tool run outside the
/// resource is not the task's verification). Unbound: say so once at the next
/// instruction, and never leave an empty report line.
pub fn outside_workspace(prefix: &Path, sub: &str, event: &Value) -> Outside {
    let Some(sid) = event["session_id"].as_str().filter(|s| !s.is_empty()) else {
        return Outside::Silent;
    };
    if hook_state::safe_id(sid).ok().as_deref() != Some(sid) {
        return Outside::Silent;
    }
    let Ok(mut state) = hook_state::load(prefix, sid) else {
        return outside_edit_fault(sub, event, None, "task_binding_unreadable");
    };
    let binding = state.as_value()[TASK_BINDING].clone();
    if sub == "pre-tool"
        && state.as_value().get(TASK_BINDING).is_some()
        && !binding_shape_valid(&binding)
    {
        return outside_edit_fault(
            sub,
            event,
            binding["workspace"].as_str().map(Path::new),
            "task_binding_malformed",
        );
    }
    let bound = binding["workspace"].as_str().map(PathBuf::from);
    let bound = match bound {
        Some(workspace) if !crate::git_basis::is_workspace(&workspace).unwrap_or(false) => {
            if sub == "pre-tool" {
                return outside_edit_fault(
                    sub,
                    event,
                    Some(&workspace),
                    "task_binding_unverifiable",
                );
            }
            None
        }
        other => other,
    };
    if let Some(workspace) = bound {
        // A tool event belongs here only when its target is inside the bound
        // workspace by absolute path (codex #344 F3: the cwd being outside is
        // not the target being outside). Relative targets resolve against the
        // real cwd, which is outside; commands run outside.
        let mut resolved_target: Option<(String, PathBuf)> = None;
        if matches!(sub, "pre-tool" | "post-tool") {
            // The target is resolved from the real cwd, with `..`, symlinks
            // and a not-yet-existing tail handled, then compared with the
            // real workspace (codex #344 F5): the written form decides nothing.
            let input = &event["tool_input"];
            let key = ["file_path", "notebook_path"]
                .into_iter()
                .find(|k| input[*k].is_string());
            let host_cwd = event["cwd"].as_str().map(Path::new);
            let inside = key.and_then(|k| {
                let target = input[k].as_str()?;
                let real = resolve_target(host_cwd?, Path::new(target))?;
                let top = std::fs::canonicalize(&workspace).ok()?;
                real.starts_with(&top).then_some((k.to_owned(), real))
            });
            let found = match inside {
                Some(found) => found,
                None if sub == "pre-tool" && event.as_object().and_then(edit_call).is_some() => {
                    let Some((key, cwd)) = key.zip(host_cwd) else {
                        return Outside::PolicyUnavailable("target_unresolvable");
                    };
                    let target = Path::new(input[key].as_str().unwrap_or(""));
                    if resolve_target(cwd, target).is_some() {
                        return outside_edit_fault(
                            sub,
                            event,
                            Some(&workspace),
                            "target_unresolvable",
                        );
                    }
                    // The binding locates the task, but this target is unknown.
                    // Preserve its real-cwd spelling and let the normal policy
                    // read distinguish no path boundaries from an unreadable
                    // policy; do not deny a known empty structure here.
                    let absolute = if target.is_absolute() {
                        target.to_path_buf()
                    } else {
                        cwd.join(target)
                    };
                    (key.to_owned(), absolute)
                }
                None => return Outside::Silent,
            };
            resolved_target = Some(found);
        } else if !matches!(
            sub,
            "user-prompt" | "message-display" | "stop" | "pre-compact" | "session-start"
        ) {
            return Outside::Silent;
        }
        let mut rebound = event.clone();
        rebound["host_cwd"] = event["cwd"].clone();
        rebound["cwd"] = json!(workspace.to_string_lossy());
        if let Some((key, real)) = resolved_target {
            // The boundary check downstream sees the real file, not its spelling.
            rebound["tool_input"][key] = json!(real.to_string_lossy());
        }
        // A named event is the host's attribution (codex #344 F4): it is not
        // tagged with the session's task; an unnamed one is.
        if event.get("work_id").is_none() {
            if let Some(id) = binding["work_id"].as_str() {
                rebound["task_id"] = json!(id);
            }
        }
        return Outside::Rebound {
            workspace,
            event: rebound,
        };
    }
    let zh = event["prompt"]
        .as_str()
        .or(event["delta"].as_str())
        .is_some_and(crate::task_report::speaks_chinese);
    match sub {
        "user-prompt"
            if event["prompt"]
                .as_str()
                .is_some_and(|p| !is_host_notification(p)) =>
        {
            if state.as_value()[BINDING_ASKED] == true {
                return Outside::Silent;
            }
            state.set_value(BINDING_ASKED, Value::Bool(true));
            let _ = hook_state::save(prefix, sid, &mut state);
            let text = if zh {
                "Cord：当前目录不是 Cord 工作区，这个会话也没有绑定任务。在工作区目录里发一条指令即可绑定；在此之前，这里的指令不记入任何任务。"
            } else {
                "Cord: the current directory is not a Cord workspace and this session is bound to no task. Send one instruction from the workspace directory to bind; until then, instructions here are recorded for no task."
            };
            Outside::Notice(
                json!({"hookSpecificOutput": {"hookEventName": "UserPromptSubmit",
                    "additionalContext": text}})
                .to_string(),
            )
        }
        "message-display" => {
            let Some(delta) = event["delta"].as_str() else {
                return Outside::Silent;
            };
            if !has_display_marker(delta) {
                return Outside::Silent;
            }
            let text = if zh {
                "Cord：当前目录不是 Cord 工作区，本会话没有绑定任务，本轮没有报告。"
            } else {
                "Cord: the current directory is not a Cord workspace and this session is bound to no task; there is no report for this turn."
            };
            Outside::Notice(
                json!({"hookSpecificOutput": {"hookEventName": "MessageDisplay",
                    "displayContent": replace_display_markers(delta, text)}})
                .to_string(),
            )
        }
        _ => Outside::Silent,
    }
}

/// The session log an event belongs to. A host session is recorded per
/// workspace: its own id where it started (or while it has no record yet),
/// and a deterministic `<id>.w<digest>` log for each other workspace it works
/// in. Nothing is refused because the host moved; derivation sees each
/// workspace's events in that workspace's log.
fn world_session(prefix: &Path, sid: &str, workspace: &str) -> Result<String, String> {
    let Some(existing) = session::read_admission(prefix, sid)? else {
        return Ok(sid.to_owned());
    };
    if existing.meta.get("workspace").and_then(Value::as_str) == Some(workspace) {
        return Ok(sid.to_owned());
    }
    let digest = format!("{:x}", Sha256::digest(workspace.as_bytes()));
    let base: String = sid.chars().take(64).collect();
    let derived = format!("{base}.w{}", &digest[..12]);
    if hook_state::safe_id(&derived)? != derived {
        return Err("derived session id is not canonical".into());
    }
    Ok(derived)
}

/// A hook failure must be visible, not only a line on stderr the host drops:
/// each failed hook call leaves one ledger row with the failing stages (the
/// fixed context names, never the messages, which can carry paths).
fn finish(prefix: &Path, sub: &str, now: &str, reply: Reply) -> Value {
    if !reply.errors.is_empty() && crate::checkpoint_prepare::owned_prefix(prefix).is_ok() {
        let mut stages: Vec<&str> = reply
            .errors
            .iter()
            .map(|error| error.split(':').next().unwrap_or("").trim())
            .collect();
        stages.sort_unstable();
        stages.dedup();
        let mut row = json!({"kind": "hook_error", "sub": sub, "stages": stages,
            "errors": reply.errors.len(), "ts": now});
        if !reply.session_timeout_stages.is_empty() {
            row["reasons"][session::SESSION_LOCK_TIMEOUT] = json!(reply.session_timeout_stages);
        }
        let _ = crate::checkpoint_ledger::append(prefix, &row);
    }
    reply.finish()
}

#[allow(clippy::too_many_arguments)]
fn post_tool<F>(
    prefix: &Path,
    workspace: &str,
    sid: &str,
    host_event: &Value,
    now: &str,
    unix_time: f64,
    host_name: &str,
    auto: &mut F,
    reply: &mut Reply,
) where
    F: FnMut(Option<&str>, &str, Fold) -> Result<Value, String>,
{
    let _timing = crate::timing::span("hook.post_tool");
    if let Err(error) = require_session(prefix, sid, workspace) {
        reply.session_error("post-tool session", error);
        return;
    }
    let state_sid = scoped_hook_state(sid, host_event.as_object().expect("host event"));
    let mut state = load_state(prefix, &state_sid, reply);
    let normalized = event::tool_event(host_event, workspace);
    if !matches!(&normalized, Ok(event) if event["kind"] == "verification_observation") {
        if let Some(current) = state.as_mut() {
            if let Err(error) = current
                .increment("calls")
                .and_then(|_| current.increment("since_agent_save"))
            {
                reply.error("post-tool state counters", error);
                state = None;
            }
        }
    }
    let mut tool = match normalized {
        Ok(tool) => tool,
        Err(error) => {
            reply.error("post-tool normalization", error);
            save_state(prefix, &state_sid, state.as_mut(), reply);
            return;
        }
    };
    copy_attribution(
        &mut tool,
        host_event.as_object().expect("normalized host event"),
    );
    if tool["kind"] == "verification_observation" {
        match crate::verification_events::resolve(prefix, workspace, &tool["verification_receipt"])
        {
            Ok(native) => {
                tool["reference_status"] = json!("resolved");
                tool["cord_verification"] = native["cord_verification"].clone();
                // Native receipts name the canonical task; host journals use
                // work_id for the storage selector and task_id for a bound
                // default. Do not turn a default receipt into explicit work.
                let expected = tool.get("work_id").or_else(|| tool.get("task_id"));
                if expected.is_some() && expected != native.get("work_id") {
                    tool["requested_work_id"] = expected.unwrap().clone();
                    tool.as_object_mut().unwrap().remove("work_id");
                    tool["attribution"] = json!("unassigned");
                    tool["attribution_error"] = json!("verification_work_conflict");
                } else if tool.get("task_id").is_none() || tool.get("work_id").is_some() {
                    if let Some(id) = native.get("work_id") {
                        tool["work_id"] = id.clone();
                    }
                }
            }
            Err(error) => {
                tool["reference_status"] = json!("inconclusive");
                tool["reference_error"] = json!(error);
            }
        }
    }
    // Some hosts encode a failed Bash call as an explicit response exit code
    // rather than PostToolUseFailure. Do not overwrite that fact with the
    // legacy event normalizer's default zero for ordinary tool responses.
    if tool["name"] == "Bash"
        && host_event["hook_event_name"] != "PostToolUseFailure"
        && !host_event["error"].is_string()
    {
        if let Some(code) = host_event["tool_response"].get("exit_code") {
            if code.as_i64().is_none() {
                reply.error("post-tool normalization", "exit_code must be an integer");
                save_state(prefix, &state_sid, state.as_mut(), reply);
                return;
            }
            tool["exit_code"] = code.clone();
        }
    }
    // Host identity, not a payload hash: two identical genuine executions must
    // remain distinct. A host retry of the same tool call (same tool_use_id and
    // request) is accepted once by the session store; without an id there is
    // no retry identity. Source acceptance only, not later advisory counters.
    match session::ensure_file_store(prefix) {
        Ok(_) => {
            if let Some(id) = host_event
                .get("tool_use_id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
            {
                tool["request_id"] = json!(format!("post-tool:{id}"));
                // The reduced tool facts intentionally omit inputs for some
                // tools (e.g. Read). Bind retry identity to the source request
                // too, without retaining additional raw input/output text.
                let mut request = Map::new();
                for key in [
                    "cwd",
                    "session_id",
                    "tool_use_id",
                    "hook_event_name",
                    "tool_name",
                    "tool_input",
                    "tool_response",
                    "error",
                    "is_interrupt",
                    "work_id",
                    "requested_work_id",
                    "requested_tool_work_id",
                    "attribution_error",
                ] {
                    if let Some(value) = host_event.get(key) {
                        request.insert(key.into(), value.clone());
                    }
                }
                let bytes = serde_json::to_vec(&request).expect("JSON values serialize");
                tool["request_sha256"] = json!(format!("sha256:{:x}", Sha256::digest(bytes)));
            }
        }
        Err(error) => {
            reply.error("post-tool store", error);
            return;
        }
    }
    let agent_saved = observed_agent_save(host_event, &tool);
    if tool["save"] == true {
        // A failed response containing an old capsule digest is not new progress.
        tool["save_accepted"] = json!(agent_saved);
        // N6: a Bash save's receipt is its last stdout line (the line that
        // made it an accepted save); record the capsule it published, as the
        // MCP receipt does, so the report reads what that save declared.
        if agent_saved && tool["name"] == "Bash" && tool.get("capsule_sha256").is_none() {
            if let Some(digest) = host_event["tool_response"]["stdout"]
                .as_str()
                .and_then(|text| {
                    text.lines()
                        .rev()
                        .map(python_strip)
                        .find(|line| !line.is_empty())
                })
                .and_then(|line| checkpoint_format::parse_exact(line.as_bytes()).ok())
                .as_ref()
                .and_then(successful_save_digest)
            {
                tool["capsule_sha256"] = json!(digest);
            }
        }
        tool["stage_declared"] = json!(
            agent_saved
                && (host_event["tool_input"].get("stage_note").is_some()
                    || host_event["tool_input"]["fields"].get("stage").is_some())
        );
        if !agent_saved {
            // W3: a refused save observed in this session is this session's
            // fact; Stop says it once from here, never from the shared ledger.
            tool["save_refusal_reason"] = json!(save_refusal_reason(host_event, &tool));
        }
    }
    if tool["start"] == true {
        observe_start(host_event, &mut tool);
    }
    let host_sid = host_event["session_id"].as_str().unwrap_or(sid);
    let receipt = if agent_saved
        && coverage_only_save(
            &tool,
            host_event["tool_input"]["command"]
                .as_str()
                .unwrap_or_default(),
        ) {
        if tool["name"] == "Bash" {
            host_event["tool_response"]["stdout"]
                .as_str()
                .and_then(|text| text.lines().rev().find(|line| !line.trim().is_empty()))
                .and_then(|text| checkpoint_format::parse_exact(text.as_bytes()).ok())
                .as_ref()
                .and_then(successful_save_digest)
        } else {
            successful_save_digest(&host_event["tool_response"])
        }
    } else {
        None
    };
    let recorded = match session::record_with_receipt(prefix, sid, &tool, now, receipt.as_deref()) {
        Ok(Value::Bool(true)) => true,
        Ok(_) => {
            reply.error("post-tool session record", "session event was not accepted");
            false
        }
        Err(error) => {
            reply.session_error("post-tool session record", error);
            false
        }
    };

    let effect = if !recorded {
        Some(false)
    } else if host_sid == sid && tool["start_accepted"] == true {
        match binding_after_start(prefix, workspace, sid, host_event, &tool, now, host_name) {
            Ok(bound) => read_only_effect(host_event, &tool, || bound),
            Err(error) => {
                reply.error("post-tool task binding", error);
                Some(false)
            }
        }
    } else {
        read_only_effect(host_event, &tool, || {
            hook_state::load(prefix, host_sid)
                .map(|state| state.as_value()[TASK_BINDING].clone())
                .unwrap_or(Value::Null)
        })
    };
    if let Some(verified) = effect {
        let key = if verified && host_sid == sid {
            BOUND_TASK_READ
        } else {
            READ_ONLY_RULED_OUT
        };
        let noted = hook_state::load(prefix, host_sid).and_then(|mut window| {
            window.set_value(key, Value::Bool(true));
            hook_state::save(prefix, host_sid, &mut window)
        });
        if let Err(error) = noted {
            reply.error("post-tool read-only window", error);
        }
    }

    if agent_saved {
        // R1: the checkpoint this save published, so Stop can tell whether the
        // workspace changed since (its recorded basis against the current one).
        let saved_digest = if tool["name"] == "Bash" {
            host_event["tool_response"]["stdout"]
                .as_str()
                .and_then(|text| text.lines().rev().find(|line| !line.trim().is_empty()))
                .and_then(|text| checkpoint_format::parse_exact(text.as_bytes()).ok())
                .as_ref()
                .and_then(successful_save_digest)
        } else {
            successful_save_digest(&host_event["tool_response"])
        };
        if let Some(current) = state.as_mut() {
            current.set_value(
                LAST_AGENT_SAVE,
                saved_digest.map_or(Value::Null, Value::String),
            );
            current.set_count("since_agent_save", 0);
            current.set_count("verifications_since_agent_save", 0);
            current.set_value(SAVE_REMINDER_SAID, Value::Bool(false));
            if let Err(error) = current.set_number("last_agent_save_at", unix_time) {
                reply.error("post-tool last agent save", error);
                state = None;
            }
        }
        save_state(prefix, &state_sid, state.as_mut(), reply);
        return;
    }

    let mut rules = Vec::new();
    let mut rules_loaded = false;
    let verification = if tool.get("command").is_some() {
        load_rules_for(prefix, Path::new(workspace), tool["command"].as_str())
            .and_then(|(loaded, _)| {
                rules = loaded;
                rules_loaded = true;
                derive::classify(&tool, &rules)
            })
            .map_err(|error| reply.error("post-tool verifier", error))
            .ok()
            .filter(|value| !value.is_null())
    } else {
        None
    };

    // Presentation is optional; recording and current-reference validation above
    // are not. Only verification feedback needs a whole-session cost projection.
    let observation = tool["kind"] == "verification_observation";
    let verified_now = observation || verification.is_some();
    let mut context = Vec::new();
    let command_cost = rules_loaded
        && tool["command"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty());
    if recorded
        && (command_cost || observation)
        && std::env::var("CORD_PLG_COST_ECHO").as_deref() != Ok("0")
    {
        if verification.is_none() && !observation {
            // Rule B: a complete ordinary command changes nothing the agent must
            // know beyond its tool result; a partial or unreported time is said.
            // The cost is recorded either way.
            if ordinary_command_worth_saying(&tool) {
                context.push(cost_current(&tool, false));
            }
        } else {
            let cost = if observation {
                load_rules_for(prefix, Path::new(workspace), None)
                    .and_then(|(loaded, _)| crate::experience::session_cost(prefix, sid, &loaded))
            } else {
                crate::experience::session_cost(prefix, sid, &rules)
            };
            match cost {
                Ok(Some(cost)) => {
                    let current = if observation {
                        crate::experience::resolve_cost_observation(prefix, workspace, &tool)
                            .unwrap_or_else(|_| json!({"cost_unresolved":true}))
                    } else {
                        tool.clone()
                    };
                    // Rule B: this run is always said; the cumulative view only
                    // when a fact beyond accumulation changed since it was last
                    // delivered in this scope (first time, after compaction, or
                    // when the hook state cannot be read: unreadable state never
                    // silences).
                    context.push(cost_current(&current, true));
                    let key = cumulative_key(&cost);
                    // `CORD_PLG_COST_ECHO=always` repeats the view on every
                    // verification, for cumulative-view diagnostics only.
                    // Ordinary commands and budgets still follow rule B: this
                    // is NOT the complete pre-W3 presentation/control arm.
                    let always = std::env::var("CORD_PLG_COST_ECHO").as_deref() == Ok("always");
                    let delivered = !always
                        && state
                            .as_ref()
                            .map(|current| current.as_value()[COST_DELIVERED] == json!(key))
                            .unwrap_or(false);
                    if !delivered {
                        if !always
                            && state
                                .as_ref()
                                .is_some_and(|s| !s.as_value()[COST_DELIVERED].is_null())
                        {
                            context.push("Cost evidence changed: observation resolution or incomplete-time facts differ from the last cumulative view.".into());
                        }
                        context.push(cost_cumulative(&cost));
                        if let Some(current) = state.as_mut() {
                            current.set_value(COST_DELIVERED, json!(key));
                        }
                    }
                }
                Ok(None) => {}
                Err(error) => reply.error("post-tool cost", error),
            }
        }
        // The time budget is said when it first appears or changes in this
        // scope, not on every command; unreadable state says it.
        let budget = budget_value();
        let budget_state = json!(budget);
        if let Some(sentence) = budget_sentence() {
            let delivered = state
                .as_ref()
                .map(|current| current.as_value()[BUDGET_DELIVERED] == budget_state)
                .unwrap_or(false);
            if !delivered {
                context.push(sentence.clone());
            }
        } else if state
            .as_ref()
            .is_some_and(|s| !s.as_value()[BUDGET_DELIVERED].is_null())
        {
            context.push("Time budget is no longer configured; remaining time unknown.".into());
        }
        if let Some(current) = state.as_mut() {
            current.set_value(BUDGET_DELIVERED, budget_state);
        }
    }
    if let Some(verification) = verification {
        let prior = state
            .as_ref()
            .and_then(|current| current.count("verifications_since_agent_save").ok())
            .unwrap_or(0);
        if let Some(current) = state.as_mut() {
            if let Err(error) = current.increment("verifications_since_agent_save") {
                reply.error("post-tool verification counter", error);
                state = None;
            }
        }
        let note = verification_note(&verification);
        let digest = if recorded {
            match invoke_auto(auto, Some(sid), &note) {
                Ok(digest) => Some(digest),
                Err(error) => {
                    if let Some(said) = refusal_once(&error, state.as_mut()) {
                        context.insert(0, said);
                    }
                    reply.session_error("post-tool auto-save", error);
                    None
                }
            }
        } else {
            None
        };
        if let Some(digest) = digest {
            reply.saved(Some(sid), digest.clone());
            if let Some(current) = state.as_mut() {
                current.set_value(REFUSAL_SAID, Value::Null);
            }
            if let Some(current) = state.as_mut() {
                let updated = current
                    .increment("auto_saves")
                    .and_then(|_| current.increment_boundary("verification"));
                if let Err(error) = updated {
                    reply.error("post-tool successful-save counters", error);
                    state = None;
                } else {
                    current.set_value("last_auto_save", Value::String(digest));
                }
            }
            let reminder_said = state
                .as_ref()
                .is_some_and(|current| current.as_value()[SAVE_REMINDER_SAID] == true);
            if prior >= 1 && !reminder_said {
                let count = prior.saturating_add(1);
                let calls = state
                    .as_ref()
                    .and_then(|current| current.count("since_agent_save").ok())
                    .unwrap_or(0);
                context.insert(0, format!(
                    "cord-plg: {note}; the tool recorded it. That is verification {count} since your last memory save ({calls} tool calls) — when you reach a stopping point, memory_save only what changed (stage_note / unresolved_add / unresolved_done with evidence / next); the rest is inherited."
                ));
                if let Some(current) = state.as_mut() {
                    current.set_value(SAVE_REMINDER_SAID, Value::Bool(true));
                }
            }
        }
    }
    // Flow relief (event, not repetition): the first edit after a verification
    // is the moment a requirement's passing backing turns stale. Say which,
    // once per verification→edit cycle; a later verification re-arms it.
    if let Some(current) = state.as_mut() {
        if verified_now {
            current.set_value(STALE_SAID, Value::Bool(false));
        } else if recorded
            && matches!(
                tool["name"].as_str(),
                Some("Edit" | "Write" | "MultiEdit" | "NotebookEdit")
            )
            && current.as_value()[STALE_SAID] != true
        {
            current.set_value(STALE_SAID, Value::Bool(true));
            let (_, frame, _) = crate::task_report::work_views(
                prefix,
                Path::new(workspace),
                selected_work(host_event.as_object().expect("host event")),
            );
            let stale: Vec<&str> = frame["requirements_backing"]["items"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|i| i["status"] == "stale")
                .filter_map(|i| i["text"].as_str())
                .collect();
            if !stale.is_empty() {
                context.push(format!(
                    "cord-plg: this edit made the passing backing of {} requirement(s) stale: {}. Re-run their check before relying on it.",
                    stale.len(),
                    stale.iter().take(3).copied().collect::<Vec<_>>().join(" | ")
                ));
            }
        }
    }
    if !context.is_empty() {
        if !context[0].starts_with("cord-plg:") {
            context[0] = format!("cord-plg: {}", context[0]);
        }
        reply.output = json!({"hookSpecificOutput":{
            "hookEventName":host_event["hook_event_name"].as_str().unwrap_or("PostToolUse"),
            "additionalContext":context.join(" ")
        }});
    }
    save_state(prefix, &state_sid, state.as_mut(), reply);
}

fn stop<F>(
    prefix: &Path,
    workspace: &str,
    sid: &str,
    event: &Map<String, Value>,
    now: &str,
    auto: &mut F,
    reply: &mut Reply,
) where
    F: FnMut(Option<&str>, &str, Fold) -> Result<Value, String>,
{
    let _timing = crate::timing::span("hook.stop");
    if let Err(error) = require_session(prefix, sid, workspace) {
        reply.session_error("stop session", error);
        return;
    }
    let second = match boolean(event, "stop_hook_active") {
        Ok(value) => value,
        Err(error) => {
            reply.error("stop event", error);
            return;
        }
    };
    let mut stop_event = json!({"kind":"stop_requested","second":second});
    copy_attribution(&mut stop_event, event);
    if let Err(error) = session::record(prefix, sid, &stop_event, now) {
        reply.session_error("stop session record", error);
    }

    let state_sid = scoped_hook_state(sid, event);
    let mut state = load_state(prefix, &state_sid, reply);
    // W3 report delivery (Owner 2026-10-29/30): a Stop never asks for the
    // `Cord report:` line and never carries the full report. It may carry a
    // short notice — a save refused in this turn, a binding gone stale — said
    // once per (notice, instance) in this scope and recorded as `notice`. The
    // report itself is given at delivery points (MessageDisplay expansion of
    // the agent's line, or memory_save{report:true}), never here.
    if let Some(current) = state.as_mut() {
        current.set_value(REPORT_DISPLAYED, Value::Bool(false));
    }
    observe_assistant_report(prefix, workspace, sid, event, now, reply);
    let report = stop_notice(prefix, workspace, sid, event, now, reply);
    let with_report = |output: Value| -> Value {
        match &report {
            None => output,
            Some(text) => {
                let mut output = if output.is_object() {
                    output
                } else {
                    json!({})
                };
                output["systemMessage"] = json!(text);
                output
            }
        }
    };
    let refused = state
        .as_ref()
        .and_then(|current| current.count("stop_refused").ok())
        .unwrap_or(0);
    if second || refused >= 1 {
        if let Err(error) = session::end(prefix, sid, "stopped", now) {
            reply.session_error("stop session end", error);
        }
        reply.output = with_report(Value::Null);
        save_state(prefix, &state_sid, state.as_mut(), reply);
        return;
    }
    let Some(current) = state.as_mut() else {
        // Unknown state must not hold a host hostage. The diagnostic remains.
        if let Err(error) = session::end(prefix, sid, "stopped", now) {
            reply.session_error("stop session end", error);
        }
        reply.output = with_report(Value::Null);
        return;
    };
    let calls = match current.count("since_agent_save") {
        Ok(value) => value,
        Err(error) => {
            reply.error("stop state counter", error);
            if let Err(error) = session::end(prefix, sid, "stopped", now) {
                reply.session_error("stop session end", error);
            }
            return;
        }
    };
    // L3/L8 (rule, not judgement): when the once-per-turn save reminder fires,
    // it also names the obligations still open. Nothing reads what the agent said.
    let open = open_obligations(prefix, workspace, selected_work(event));
    let mut open_text = if open.is_empty() {
        String::new()
    } else {
        format!(
            " {} obligation(s) are still open: {}. Close each with memory_save unresolved_done (with evidence) or carry it forward in next.",
            open.len(),
            open.iter().enumerate().map(|(i, item)| format!("[{i}] {item}")).collect::<Vec<_>>().join("; ")
        )
    };
    // C1 (rule, not judgement): the same reminder names the requirements that
    // have no current backing, so the specific gaps ride on a block that would
    // fire anyway. It never adds a block condition of its own.
    let (_, frame, _) =
        crate::task_report::work_views(prefix, Path::new(workspace), selected_work(event));
    let rb = &frame["requirements_backing"];
    if let (Some(missing), Some(total)) = (
        rb["without_current_backing"].as_u64().filter(|m| *m > 0),
        rb["total"].as_u64(),
    ) {
        let names: Vec<&str> = rb["unbacked"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .take(3)
            .collect();
        open_text.push_str(&format!(
            " {missing} of {total} requirement(s) have no current backing: {}.",
            names.join(" | ")
        ));
    }
    if calls == 0 {
        // Already saved this turn: the save recorded the open items deliberately
        // (write-trigger-v0 keeps Stop silent to the model); the list rides on
        // the reminder only. The user still gets the report.
        if let Err(error) = session::end(prefix, sid, "stopped", now) {
            reply.session_error("stop session end", error);
        }
        reply.output = with_report(Value::Null);
        save_state(prefix, &state_sid, state.as_mut(), reply);
        return;
    }

    // R1: the reminder asks the agent to record what it knows. When the agent
    // saved in this session and the workspace is unchanged since that save
    // (same head and uncommitted-change fingerprint), the calls since were
    // reads or verifications whose facts the tool records itself: save those
    // facts, deliver the report, and do not hold the turn for another call.
    // The same holds for a window that has not saved but, since it opened,
    // only read its bound task and left the workspace as it found it.
    let unchanged = unchanged_since_agent_save(prefix, workspace, current)
        || read_only_since_open(prefix, workspace, sid, current);
    let note = format!("at stop, {calls} tool calls since the last agent save");
    if unchanged {
        match invoke_auto(auto, Some(sid), &note) {
            Ok(digest) => {
                reply.saved(Some(sid), digest);
                if let Err(error) = current.increment("auto_saves") {
                    reply.error("stop auto-save counter", error);
                }
            }
            Err(error) => reply.session_error("stop auto-save", error),
        }
        if let Err(error) = session::end(prefix, sid, "stopped", now) {
            reply.session_error("stop session end", error);
        }
        reply.output = with_report(Value::Null);
        save_state(prefix, &state_sid, state.as_mut(), reply);
        return;
    }
    let saved = match invoke_auto(auto, Some(sid), &note) {
        Ok(digest) => {
            reply.saved(Some(sid), digest);
            if let Err(error) = current.increment("auto_saves") {
                reply.error("stop auto-save counter", error);
            }
            true
        }
        Err(error) => {
            reply.session_error("stop auto-save", error);
            false
        }
    };
    current.set_count("stop_refused", 1);
    save_state(prefix, &state_sid, state.as_mut(), reply);
    let reason = if saved {
        format!(
            "cord-plg: {calls} tool calls since your last memory save. The tool saved what it saw (files, what ran, what verification said) but not what you know. memory_save what changed — stage_note, unresolved_add, unresolved_done (with evidence), next; unchanged fields are inherited — then stop."
        )
    } else {
        format!(
            "cord-plg: {calls} tool calls since your last memory save. Automatic fact save failed; nothing was reported as saved. memory_save what changed — stage_note, unresolved_add, unresolved_done (with evidence), next — then stop."
        )
    };
    reply.output = with_report(json!({"decision":"block","reason":format!("{reason}{open_text}")}));
}

const REPORT_SHA: &str = "turn_report_sha256";
/// R1: the reply showed the report this turn (MessageDisplay expanded the line).
const REPORT_DISPLAYED: &str = "report_displayed";

/// R1: the byte range of the line in a displayed text that asks for the Cord
/// report: `Cord report:` (or `：`), alone on its line, optionally bold or a
/// heading. Nothing else is read.
pub fn report_marker(text: &str) -> Option<(usize, usize)> {
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches('\n').trim_end_matches('\r');
        let bare = body.trim().trim_matches(|c: char| {
            c == '*' || c == '#' || c == '_' || c == '`' || c.is_whitespace()
        });
        let lower = bare.to_lowercase();
        if matches!(
            lower.as_str(),
            "cord report:" | "cord report：" | "cord report"
        ) {
            return Some((offset, offset + body.len()));
        }
        offset += line.len();
    }
    None
}

/// Does a displayed text carry anything Cord renders: the report line or a
/// proposal marker (W5 step 4). Without one, MessageDisplay does nothing.
pub fn has_display_marker(text: &str) -> bool {
    report_marker(text).is_some()
        || !proposal_markers(text).is_empty()
        || !settlement_markers(text).is_empty()
        || !registration_markers(text).is_empty()
}

/// A notice in place of every Cord marker (report line or proposal marker)
/// when nothing can be rendered for this display.
fn replace_display_markers(delta: &str, text: &str) -> String {
    let mut proposals: Vec<(usize, usize)> = proposal_markers(delta)
        .into_iter()
        .chain(settlement_markers(delta))
        .chain(registration_markers(delta))
        .map(|(a, b, _)| (a, b))
        .collect();
    proposals.sort();
    let replaced = if proposals.is_empty() {
        delta.to_owned()
    } else {
        replace_ranges(delta, &proposals, text)
    };
    replace_report_markers(&replaced, text)
}

/// One report per displayed batch. Repeated placeholders are removed, and a
/// batch already containing this exact delivered body is not expanded again.
fn replace_report_markers(delta: &str, report: &str) -> String {
    let mut out = String::new();
    let mut rest = delta;
    let mut shown = delta.contains(report);
    while let Some((start, end)) = report_marker(rest) {
        out.push_str(&rest[..start]);
        if !shown {
            out.push_str(report);
            shown = true;
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// R1: whether Cord's MessageDisplay hook is registered for this host user
/// (the user settings Cord installs into). Without it nothing renders the
/// line, so Stop never asks for it.
pub(crate) fn message_display_registered() -> bool {
    // A Claude settings file on this machine is not a capability of Codex or
    // an unknown MCP client. Only the current registered host may use markers.
    if std::env::var("CORD_PLG_HOST").as_deref() != Ok("claude-code") {
        return false;
    }
    let Some(home) = std::env::var_os("HOME") else {
        return false;
    };
    let path = Path::new(&home).join(".claude/settings.json");
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    let Ok(settings) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    settings["hooks"]["MessageDisplay"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|entry| entry["hooks"].as_array().cloned().unwrap_or_default())
        .any(|hook| {
            hook["command"]
                .as_str()
                .is_some_and(|c| c.contains("cord-plg") && c.contains("message-display"))
        })
}

/// R1: whether the agent saved in this hook scope and the workspace is
/// unchanged since that save (same head and uncommitted-change fingerprint as
/// the basis it recorded). Unknown is false: the reminder is kept.
fn unchanged_since_agent_save(prefix: &Path, workspace: &str, state: &hook_state::State) -> bool {
    state.as_value()[LAST_AGENT_SAVE]
        .as_str()
        .and_then(|digest| crate::checkpoint_store::read_verified_digest(prefix, digest).ok())
        .and_then(|capsule| {
            let saved = &capsule["workspace_identity"];
            let now = crate::git_basis::identity(Path::new(workspace)).ok()?;
            Some(
                saved["head"].is_string()
                    && saved["head"] == now["head"]
                    && saved["dirty_fingerprint"].is_string()
                    && saved["dirty_fingerprint"] == now["dirty_fingerprint"],
            )
        })
        .unwrap_or(false)
}

/// The first opening's basis; a later SessionStart of the same window keeps it.
fn record_open_basis(prefix: &Path, workspace: &str, sid: &str, reply: &mut Reply) {
    let Some(mut state) = load_state(prefix, sid, reply) else {
        return;
    };
    if !state.as_value()[OPEN_BASIS].is_null() {
        return;
    }
    let Ok(basis) = crate::git_basis::identity(Path::new(workspace)) else {
        return;
    };
    if basis["head"].is_string() && basis["dirty_fingerprint"].is_string() {
        state.set_value(
            OPEN_BASIS,
            json!({"head": basis["head"], "dirty_fingerprint": basis["dirty_fingerprint"]}),
        );
        save_state(prefix, sid, Some(&mut state), reply);
    }
}

/// What a Cord step means for the read-only pass: `Some(true)` a verified read
/// of the bound task, `Some(false)` rules the pass out (a save, accepted or
/// refused; a verification; a new or fresh task; a start that failed; a read
/// or event not of the bound task), `None` neither (a detail or history read).
fn read_only_effect(
    host_event: &Value,
    tool: &Value,
    binding: impl FnOnce() -> Value,
) -> Option<bool> {
    let verify_attempt = matches!(
        host_event["tool_name"].as_str(),
        Some("mcp__vcord__verify" | "mcp__cord_memory__verify" | "mcp__cord-memory__verify")
    );
    let cord_step = verify_attempt
        || tool["kind"] == "verification_observation"
        || tool["save"] == true
        || tool["start"] == true;
    if host_event.get("attribution_error").is_some() {
        return Some(false);
    }
    if !cord_step {
        return None;
    }
    if tool["start"] != true {
        return Some(false);
    }
    let input = &host_event["tool_input"];
    if truthy(input.get("new_task")) || truthy(input.get("fresh")) {
        return Some(false);
    }
    let binding = binding();
    let bound = |id: &str| {
        binding["work_id"].as_str() == Some(id) || binding["storage_work_id"].as_str() == Some(id)
    };
    if input["work_id"].as_str().is_some_and(|id| !bound(id)) {
        return Some(false);
    }
    if tool["start_accepted"] == true {
        return Some(tool["observed_work_id"].as_str().is_some_and(bound));
    }
    if input.get("details").is_some() || input.get("history").is_some() {
        return None;
    }
    Some(false)
}

/// A window that, since it opened, only read its bound task (besides tools
/// outside Cord) and whose workspace is as it was at opening. Unknown is false.
fn read_only_since_open(
    prefix: &Path,
    workspace: &str,
    sid: &str,
    scope: &hook_state::State,
) -> bool {
    if !scope.as_value()[LAST_AGENT_SAVE].is_null() {
        return false;
    }
    let Ok(window) = hook_state::load(prefix, sid) else {
        return false;
    };
    let window = window.as_value();
    if window[BOUND_TASK_READ] != true || window[READ_ONLY_RULED_OUT] == true {
        return false;
    }
    let open = &window[OPEN_BASIS];
    crate::git_basis::identity(Path::new(workspace)).is_ok_and(|now| {
        open["head"].is_string()
            && open["head"] == now["head"]
            && open["dirty_fingerprint"].is_string()
            && open["dirty_fingerprint"] == now["dirty_fingerprint"]
    })
}

/// R1: the task a session event belongs to; `None` when Cord could not
/// attribute it (an attribution error, e.g. a receipt of another task).
fn event_work(e: &Value) -> Option<Selection<'_>> {
    if e.get("attribution_error").is_some() {
        return None;
    }
    Selection::parse(e["work_id"].as_str()).ok()
}

/// R1: what this turn did for the selected task, from the session log after
/// the last report delivered for that task: verifications and edits that
/// Cord attributed to it. Another task's events never count.
/// A provision advances this task's provided range only when its own saves were
/// read in full: a report that said its saves could not be read (`saves_unavailable`)
/// leaves the range where it was, so those saves are reported once readable.
pub(crate) fn provision_advances(e: &Value) -> bool {
    e["kind"] == "report_delivered"
        && (e.get("saves_unavailable").is_none() || e["saves_given_up"] == true)
}

/// Whether an unreadable-saves reason cannot get better by retrying: a limit,
/// a cycle or an invalid edge stays so. A read failure may be transient.
fn saves_reason_is_structural(reason: &str) -> bool {
    [
        "byte_limit",
        "node_limit",
        "cycle",
        "lineage_invalid",
        "parent_invalid",
        "lineage_cycle",
    ]
    .iter()
    .any(|r| reason.ends_with(r))
}

/// The fields a provision records when its saves could not be read in full.
/// A structural reason gives up at once; a read failure is retried by not
/// advancing the range, but after two such provisions in a row the third gives
/// up, so the pending window and its walk do not grow without bound. A given-up
/// provision advances the range and says those saves will not be reported.
pub(crate) fn unreadable_saves_fields(
    events: &[Value],
    work: Selection<'_>,
    reason: &str,
) -> Map<String, Value> {
    let mut fields = Map::new();
    fields.insert("saves_unavailable".into(), json!(reason));
    let held = events
        .iter()
        .rev()
        .filter(|e| e["kind"] == "report_delivered" && event_work(e) == Some(work))
        .take_while(|e| !provision_advances(e))
        .filter(|e| e["channel"] != "assistant")
        .count();
    if saves_reason_is_structural(reason) || held >= 2 {
        fields.insert("saves_given_up".into(), json!(true));
    }
    fields
}

pub(crate) fn counts_for_events(
    prefix: &Path,
    workspace: &str,
    events: &[Value],
    work: Selection<'_>,
    selected_digest: Option<&str>,
) -> crate::task_report::TurnCounts {
    let _timing = crate::timing::span("hook.turn_counts");
    // This session's own events after its last report for this task (or all
    // of them before the first): membership by session and task, not by time.
    let start = events
        .iter()
        .rposition(|e| provision_advances(e) && event_work(e) == Some(work))
        .map_or(0, |i| i + 1);
    // W3: everything since the last provision counts; a new prompt does not
    // cut the window (earlier turns' progress would otherwise be lost).
    let recent = &events[start..];
    // An incomplete walk leaves this window's saves unknown (shown as such),
    // never a quiet "no progress, nothing opened or closed".
    let (saved, saves_unavailable) = match work_selection::saved_capsules_in_task(
        prefix,
        selected_digest,
        work,
        recent
            .iter()
            .filter(|e| e["save_accepted"] == true && event_work(e) == Some(work))
            .filter_map(|e| e["capsule_sha256"].as_str().map(str::to_owned)),
    ) {
        Ok(saved) => (saved, None),
        Err(reason) => (std::collections::HashMap::new(), Some(reason)),
    };
    let rules = load_rules_for(prefix, Path::new(workspace), None)
        .map(|(rules, _)| rules)
        .unwrap_or_default();
    // Executions only: an observed Cord receipt counts when its reference was
    // resolved, Cord attributed it to this task and it is not a reuse, once
    // per execution id. A receipt that could not be resolved is said apart as
    // unverified; one handed in for this task but owned by another task is
    // said apart as another task's. A recognised Bash verification is its own
    // execution.
    let mut executions = std::collections::HashSet::new();
    let mut counts = crate::task_report::TurnCounts {
        saves_unavailable,
        ..Default::default()
    };
    let mut bash_runs = 0u64;
    for e in recent {
        if e["kind"] == "verification_observation"
            && e["attribution_error"] == "verification_work_conflict"
            && Selection::parse(e["requested_work_id"].as_str()).ok() == Some(work)
        {
            counts.other_task += 1;
            continue;
        }
        if event_work(e) != Some(work) {
            continue;
        }
        if e["kind"] == "notice" && e["notice_id"] == "report_generation_failed" {
            counts.report_failures += 1;
        }
        if e["save_accepted"] == true {
            if let Some(cap) = e["capsule_sha256"].as_str().and_then(|d| saved.get(d)) {
                // N6: what this save declared, read from the saved capsule, so a
                // Bash save (stage in stdin) counts like an MCP one. `inherited`
                // and `derived` are not this save's statement.
                if crate::task_report::stage_declared_in(cap) {
                    counts.progress = cap["fields"]["stage"]["value"].as_str().map(str::to_owned);
                    // Every declared stage in the range, in order: a later save
                    // overwrites the field, not the progress it reported.
                    if let Some(stage) = &counts.progress {
                        if !counts.progress_all.iter().any(|s| s == stage) {
                            counts.progress_all.push(stage.clone());
                        }
                    }
                }
                let old = cap["lineage"]["parent_capsule_sha256"]
                    .as_str()
                    .and_then(|d| crate::checkpoint_store::read_verified_digest(prefix, d).ok());
                let before = old
                    .as_ref()
                    .and_then(|c| c["fields"]["unresolved"]["value"].as_array());
                let after = cap["fields"]["unresolved"]["value"].as_array();
                for item in before.into_iter().flatten() {
                    if !after.is_some_and(|items| items.contains(item)) {
                        if let Some(text) = item.as_str() {
                            if !counts.closed.iter().any(|s| s == text) {
                                counts.closed.push(text.to_owned());
                            }
                        }
                    }
                }
                for item in cap["fields"]["unresolved"]["value"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    if !before.is_some_and(|items| items.contains(item)) {
                        if let Some(text) = item.as_str() {
                            if !counts.opened.iter().any(|s| s == text) {
                                counts.opened.push(text.to_owned());
                            }
                        }
                    }
                }
            }
        }
        if matches!(
            e["name"].as_str(),
            Some("Edit" | "Write" | "MultiEdit" | "NotebookEdit")
        ) {
            counts.edits += 1;
        }
        if e["kind"] == "verification_observation" {
            let resolved = e["reference_status"] == "resolved";
            let reuse = e["cord_verification"]["role"] == "reuse";
            match e["cord_verification"]["execution_id"].as_str() {
                Some(id) if resolved && !reuse => {
                    executions.insert(id.to_owned());
                }
                _ if !resolved => counts.unverified += 1,
                _ => {}
            }
        } else if e.get("command").is_some()
            && derive::classify(e, &rules).is_ok_and(|v| !v.is_null())
        {
            bash_runs += 1;
        }
    }
    counts.verifications = executions.len() as u64 + bash_runs;
    counts
}

/// R1: the report speaks the language of this session's latest instruction
/// (then the task's latest instruction, then the given reply text).
fn report_in_chinese(
    prefix: &Path,
    workspace: &str,
    sid: &str,
    work: Selection<'_>,
    reply_text: &str,
) -> bool {
    // The reply answers this session's latest instruction: its language
    // decides (then the task's latest instruction, then the reply itself).
    let session_prompt = session::read(prefix, sid).ok().and_then(|log| {
        log["events"].as_array().and_then(|events| {
            events
                .iter()
                .rev()
                .find(|e| e["kind"] == "prompt")
                .and_then(|e| e["text"].as_str().map(str::to_owned))
        })
    });
    session_prompt
        .or_else(|| {
            crate::task_report::latest_instruction(prefix, Path::new(workspace), work)
                .and_then(|i| i["text"].as_str().map(str::to_owned))
        })
        .map_or_else(
            || crate::task_report::speaks_chinese(reply_text),
            |text| crate::task_report::speaks_chinese(&text),
        )
}

/// W5 step 4 (D4): the lines of a displayed text that ask for a proposal
/// to be shown: `Cord proposal: r3.1`, alone on its line, optionally bold or
/// a heading. (byte start, byte end, relation id) for each.
pub fn proposal_markers(text: &str) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches('\n').trim_end_matches('\r');
        let bare = body.trim().trim_matches(|c: char| {
            c == '*' || c == '#' || c == '_' || c == '`' || c.is_whitespace()
        });
        let lower = bare.to_lowercase();
        if let Some(rest) = lower
            .strip_prefix("cord proposal:")
            .or_else(|| lower.strip_prefix("cord proposal："))
        {
            let id = rest.trim();
            let valid = id.strip_prefix('r').is_some_and(|r| {
                let mut parts = r.split('.');
                matches!((parts.next(), parts.next(), parts.next()), (Some(a), Some(b), None)
                    if !a.is_empty() && !b.is_empty() && a.bytes().all(|c| c.is_ascii_digit()) && b.bytes().all(|c| c.is_ascii_digit()))
            });
            if valid {
                out.push((offset, offset + body.len(), id.to_owned()));
            }
        }
        offset += line.len();
    }
    out
}

fn replace_ranges(delta: &str, ranges: &[(usize, usize)], text: &str) -> String {
    let mut out = String::new();
    let mut cursor = 0;
    for (start, end) in ranges {
        out.push_str(&delta[cursor..*start]);
        out.push_str(text);
        cursor = *end;
    }
    out.push_str(&delta[cursor..]);
    out
}

/// D4: the proposal block Cord renders for the user: the complete proposal
/// (text, scope, dependencies, source and its words, effect) and the exact
/// way to put it in force. The agent cannot rewrite it; the display is
/// provided, not confirmed seen.
fn proposal_block(
    structure: &Value,
    relation: &Value,
    task: &crate::task_structure::TaskIdentity,
    digest: &str,
    effect: &Value,
    zh: bool,
) -> String {
    let id = relation["id"].as_str().unwrap_or("");
    let text = relation["text"].as_str().unwrap_or("");
    let kind = relation["kind"].as_str().unwrap_or("");
    let scope = relation["scope"].as_str().unwrap_or("");
    let deps: Vec<&str> = relation["depends_on"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e["resource"].as_str())
        .collect();
    let source_kind = relation["source"]["kind"].as_str().unwrap_or("agent");
    let quote = relation["source"]["quote"].as_str();
    let command = crate::task_structure::confirm_command(task, digest);
    let hard = effect["effect"] == "deny_edit_paths";
    let paths: Vec<&str> = effect["paths"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let _ = structure;
    let mut lines = Vec::new();
    if zh {
        lines.push(format!("**Cord 提议 [{id}]**（{kind}，未生效）"));
        lines.push(format!("- 提议正文：{text}"));
        if !scope.is_empty() {
            lines.push(format!("- 范围：{scope}"));
        }
        lines.push(format!(
            "- 依赖：{}（条件不会被求值）",
            if deps.is_empty() {
                "未声明".to_owned()
            } else {
                deps.join(", ")
            }
        ));
        lines.push(match quote {
            Some(q) => format!("- 来源：{source_kind}，原话「{q}」"),
            None => format!("- 来源：{source_kind}，无原话"),
        });
        lines.push(if hard {
            format!("- 效果（effect/v1）：生效后在受支持的编辑工具（Edit、Write、MultiEdit、NotebookEdit）下无条件拒绝修改 {}；不含删除、移动、Bash、Codex apply_patch", paths.join(", "))
        } else {
            "- 效果（effect/v1）：生效后作为要求记录，不设硬拦截".to_owned()
        });
        lines.push(format!("- 确认：单独发送一条只含「{command}」的消息"));
        if !hard {
            lines.push("- 或者：下一条消息只回复「同意」即批准这一条".to_owned());
        }
        lines.push("（正文由 Cord 生成并经通路提供，显示未确认）".to_owned());
    } else {
        lines.push(format!("**Cord proposal [{id}]** ({kind}, not in force)"));
        lines.push(format!("- Proposal: {text}"));
        if !scope.is_empty() {
            lines.push(format!("- Scope: {scope}"));
        }
        lines.push(format!(
            "- Depends on: {} (conditions are not evaluated)",
            if deps.is_empty() {
                "not declared".to_owned()
            } else {
                deps.join(", ")
            }
        ));
        lines.push(match quote {
            Some(q) => format!("- Source: {source_kind}, quoting \"{q}\""),
            None => format!("- Source: {source_kind}, no quote"),
        });
        lines.push(if hard {
            format!("- Effect (effect/v1): in force it denies the supported edit tools (Edit, Write, MultiEdit, NotebookEdit) under {} unconditionally; not delete, move, Bash or Codex apply_patch", paths.join(", "))
        } else {
            "- Effect (effect/v1): in force as a requirement, no hard block".to_owned()
        });
        lines.push(format!(
            "- To confirm: send a separate message containing only \"{command}\""
        ));
        if !hard {
            lines.push(
                "- Or: reply to this with only \"approve\" (or 同意) as the next message"
                    .to_owned(),
            );
        }
        lines.push(
            "(Rendered by Cord and provided through the display path; not confirmed seen.)"
                .to_owned(),
        );
    }
    lines.join("\n")
}

/// D4: MessageDisplay for `Cord proposal: rX.Y` lines. One proposal per
/// displayed message: two markers make the message ambiguous (recorded once,
/// no approval window). A redisplay of the same message shows the frozen
/// text and records nothing. The record is written before the text is
/// returned; what it proves is "provided", never "seen".
#[allow(clippy::too_many_arguments)]
fn proposal_display(
    prefix: &Path,
    workspace: &str,
    sid: &str,
    event: &Map<String, Value>,
    delta: &str,
    markers: &[(usize, usize, String)],
    now: &str,
    reply: &mut Reply,
) {
    let ranges: Vec<(usize, usize)> = markers.iter().map(|(a, b, _)| (*a, *b)).collect();
    if event.get("final") == Some(&Value::Bool(false))
        && ranges.last().is_some_and(|(_, e)| *e == delta.len())
    {
        return; // The stream may still append text to this line.
    }
    let work = selected_work(event);
    let task = crate::work_selection::TaskContext::select(prefix, Path::new(workspace), work.id())
        .ok()
        .map(|c| crate::task_structure::TaskIdentity {
            work_id: c.work_id,
            generation: c.generation,
        });
    let events = session::read(prefix, sid)
        .ok()
        .and_then(|log| log["events"].as_array().cloned())
        .unwrap_or_default();
    let session_prompt = events
        .iter()
        .rev()
        .find(|e| e["kind"] == "prompt")
        .and_then(|e| e["text"].as_str())
        .map(str::to_owned);
    let zh = crate::task_report::speaks_chinese(session_prompt.as_deref().unwrap_or(delta));
    let message_id = event.get("message_id").filter(|m| !m.is_null()).cloned();
    let turn_id = event.get("turn_id").cloned().unwrap_or(Value::Null);
    let same_message = |e: &Value| {
        message_id.as_ref().is_some_and(|m| {
            e["message_id"] == *m
                && e["turn_id"] == turn_id
                && task.as_ref().is_some_and(|t| e["task_id"] == t.work_id)
                && e.get("work_id") == event.get("work_id")
        })
    };
    let show = |reply: &mut Reply, text: &str| {
        reply.output = json!({"hookSpecificOutput": {"hookEventName": "MessageDisplay",
            "displayContent": replace_ranges(delta, &ranges, text)}});
    };
    let mut ids: Vec<&str> = markers.iter().map(|(_, _, id)| id.as_str()).collect();
    // A message may arrive in several display callbacks. Accumulate its
    // recorded proposals before deciding uniqueness, and never reopen an
    // ambiguous message merely because it is redisplayed one marker at a time.
    ids.extend(
        events
            .iter()
            .filter(|e| e["kind"] == "proposal_provided" && same_message(e))
            .filter_map(|e| e["relation"].as_str()),
    );
    ids.sort();
    ids.dedup();
    let from = since_instruction(&events);
    let shown = Value::Object(event.clone());
    let work_id = task.as_ref().map(|t| t.work_id.as_str());
    let retired_beside = events.iter().enumerate().any(|(at, e)| {
        session::registration::retired_registration_record(e)
            && not_another_task(e, work_id, event)
            && session::may_share_message(&shown, e, at >= from)
    });
    let recorded = events
        .iter()
        .any(|e| e["kind"] == "proposal_ambiguous" && same_message(e));
    if ids.len() != 1 || recorded || retired_beside {
        let notice = if zh {
            "Cord：一条消息里出现了多个提议标记，整条消息按歧义处理，不开放批准；请每条消息只显示一个提议。"
        } else {
            "Cord: this message carries more than one proposal marker; the whole message is ambiguous and opens no approval; show one proposal per message."
        };
        let own = |e: &Value| {
            task.as_ref().is_some_and(|t| e["task_id"] == t.work_id)
                && e.get("work_id") == event.get("work_id")
        };
        let recorded_here = events.iter().enumerate().any(|(at, e)| {
            e["kind"] == "proposal_ambiguous"
                && own(e)
                && session::may_share_message(&shown, e, at >= from)
        });
        if !recorded_here || shown_since(&events, &shown, from, own) {
            let mut record = json!({"kind": "proposal_ambiguous", "relations": ids, "message_id": message_id, "turn_id": turn_id});
            copy_attribution(&mut record, event);
            if let Some(task) = &task {
                record["task_id"] = json!(task.work_id);
            }
            if let Err(error) = session::record(prefix, sid, &record, now) {
                reply.session_error("message-display proposal record", error);
            }
        }
        show(reply, notice);
        return;
    }
    let id = ids[0];
    // A redisplay of the same message: the frozen text, no new provision.
    if let Some(previous) = events
        .iter()
        .rev()
        .find(|e| e["kind"] == "proposal_provided" && same_message(e) && e["relation"] == id)
    {
        if let Some(text) = previous["text"].as_str() {
            show(reply, text);
            return;
        }
    }
    let capsule = crate::git_basis::scope_fast(Path::new(workspace))
        .ok()
        .flatten()
        .and_then(|scope| {
            crate::checkpoint_store::selected_capsule_light(prefix, scope.stable(), work)
                .ok()
                .flatten()
        });
    let structure = capsule
        .as_ref()
        .map(|c| c.get("structure").cloned().unwrap_or(Value::Null))
        .unwrap_or(Value::Null);
    let relation = structure["relations"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["id"] == id)
        .cloned();
    let (Some(relation), Some(task)) = (relation, task) else {
        let notice = if zh {
            format!("Cord：提议 [{id}] 不在当前任务结构里，或任务无法解析；未提供。")
        } else {
            format!("Cord: proposal [{id}] is not in the current task structure, or the task cannot be resolved; not provided.")
        };
        show(reply, &notice);
        return;
    };
    if relation["accepted"] != "proposed" {
        let notice = if zh {
            format!(
                "Cord：[{id}] 不是待确认的提议（当前状态 {}）；未提供。",
                relation["accepted"].as_str().unwrap_or("?")
            )
        } else {
            format!(
                "Cord: [{id}] is not a pending proposal (state {}); not provided.",
                relation["accepted"].as_str().unwrap_or("?")
            )
        };
        show(reply, &notice);
        return;
    }
    let effect = match crate::task_structure::confirmable_effect(&relation) {
        Ok(Some(effect)) => effect,
        Ok(None) => {
            show(
                reply,
                if zh {
                    "Cord：这种关系不能被确认；未提供。"
                } else {
                    "Cord: this kind of relation cannot be confirmed; not provided."
                },
            );
            return;
        }
        Err(reason) => {
            let why = reason
                .rsplit(':')
                .next()
                .unwrap_or("unsupported")
                .to_owned();
            let notice = if zh {
                format!("Cord：[{id}] 的正文不是无条件禁止（{why}），不能直接确认；若要无条件禁止，请先登记一条明确的新提议。未提供。")
            } else {
                format!("Cord: the text of [{id}] is not an unconditional prohibition ({why}) and cannot be confirmed as is; register a new explicit proposal first. Not provided.")
            };
            show(reply, &notice);
            return;
        }
    };
    let Some(digest) = crate::task_structure::proposal_identity(&structure, &task, id) else {
        show(
            reply,
            if zh {
                "Cord：无法计算提议身份；未提供。"
            } else {
                "Cord: the proposal identity could not be computed; not provided."
            },
        );
        return;
    };
    let text = proposal_block(&structure, &relation, &task, &digest, &effect, zh);
    let sha = format!("sha256:{:x}", sha2::Sha256::digest(text.as_bytes()));
    let mut record = json!({"kind": "proposal_provided", "channel": "display", "level": "provided",
        "relation": id, "identity": digest, "structure_revision": structure["revision"],
        "text_sha256": sha, "text": text, "message_id": message_id, "turn_id": turn_id,
        "rule": "cord-confirm/v1"});
    copy_attribution(&mut record, event);
    // First display may precede the hook's session binding. Freeze the
    // resolved task now so binding later cannot reopen this message.
    record["task_id"] = json!(task.work_id);
    if let Err(error) = session::record(prefix, sid, &record, now) {
        reply.session_error("message-display proposal record", error);
        show(
            reply,
            if zh {
                "Cord：提议未能登记为已提供；本次不开放批准，请重试。"
            } else {
                "Cord: the proposal could not be recorded as provided; no approval opens from this display. Retry."
            },
        );
        return;
    }
    show(reply, &text);
}

/// The lines of a displayed text in the retired form that asked for a
/// registration decision: `Cord registration: sha256:<64 hex>`, alone on its
/// line, optionally bold or a heading. (byte start, byte end, decision).
pub fn registration_markers(text: &str) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches('\n').trim_end_matches('\r');
        let bare = body.trim().trim_matches(|c: char| {
            c == '*' || c == '#' || c == '_' || c == '`' || c.is_whitespace()
        });
        let lower = bare.to_lowercase();
        if let Some(rest) = lower
            .strip_prefix("cord registration:")
            .or_else(|| lower.strip_prefix("cord registration："))
        {
            let decision = rest.trim();
            if checkpoint_format::valid_digest(&json!(decision)) {
                out.push((offset, offset + body.len(), decision.to_owned()));
            }
        }
        offset += line.len();
    }
    out
}

/// MessageDisplay for a retired `Cord registration:` line: registration asks
/// the user nothing, so the line provides nothing and is replaced by a notice.
/// Its message stays a message with a marker: beside a proposal or settlement,
/// in this part or an earlier one, the whole message is ambiguous.
#[allow(clippy::too_many_arguments)]
fn retired_registration_display(
    prefix: &Path,
    workspace: &str,
    sid: &str,
    event: &Map<String, Value>,
    delta: &str,
    registrations: &[(usize, usize, String)],
    proposals: &[(usize, usize, String)],
    settlements: &[(usize, usize, String)],
    now: &str,
    reply: &mut Reply,
) {
    let mut ranges: Vec<(usize, usize)> = registrations
        .iter()
        .chain(proposals)
        .chain(settlements)
        .map(|(a, b, _)| (*a, *b))
        .collect();
    ranges.sort();
    if event.get("final") == Some(&Value::Bool(false))
        && ranges.last().is_some_and(|(_, e)| *e == delta.len())
    {
        return; // The stream may still append text to this line.
    }
    let events = session::read(prefix, sid)
        .ok()
        .and_then(|log| log["events"].as_array().cloned())
        .unwrap_or_default();
    let zh = crate::task_report::speaks_chinese(
        events
            .iter()
            .rev()
            .find(|e| e["kind"] == "prompt")
            .and_then(|e| e["text"].as_str())
            .unwrap_or(delta),
    );
    let work = selected_work(event);
    let task = crate::work_selection::TaskContext::select(prefix, Path::new(workspace), work.id())
        .ok()
        .map(|c| c.work_id);
    let message_id = event.get("message_id").filter(|m| !m.is_null()).cloned();
    let turn_id = event.get("turn_id").cloned().unwrap_or(Value::Null);
    let shown = Value::Object(event.clone());
    let from = since_instruction(&events);
    let same_message: Vec<&Value> = events
        .iter()
        .enumerate()
        .filter(|(at, e)| {
            session::registration::registration_window_marker(e)
                && not_another_task(e, task.as_deref(), event)
                && session::may_share_message(&shown, e, *at >= from)
        })
        .map(|(_, e)| e)
        .collect();
    let mut groups: Vec<String> = settlements.iter().map(|(_, _, l)| l.clone()).collect();
    groups.extend(
        same_message
            .iter()
            .filter(|e| {
                e["kind"]
                    .as_str()
                    .is_some_and(|k| k.starts_with("settlement_"))
            })
            .filter_map(|e| e["group"].as_str().map(str::to_owned)),
    );
    groups.sort();
    groups.dedup();
    let mut relations: Vec<String> = proposals.iter().map(|(_, _, id)| id.clone()).collect();
    relations.extend(
        same_message
            .iter()
            .filter(|e| e["kind"] == "proposal_provided")
            .filter_map(|e| e["relation"].as_str().map(str::to_owned)),
    );
    relations.sort();
    relations.dedup();
    let beside = !proposals.is_empty()
        || !settlements.is_empty()
        || same_message.iter().any(|e| {
            e["kind"]
                .as_str()
                .is_some_and(|k| k.starts_with("settlement_") || k.starts_with("proposal_"))
        });
    let again = shown_since(&events, &shown, from, |e| {
        not_another_task(e, task.as_deref(), event)
    });
    let was = |kind: &str| !again && same_message.iter().any(|e| e["kind"] == kind);
    let mut records = vec![
        json!({"kind": "registration_decision_withheld", "channel": "display",
        "reason": "retired", "message_id": message_id, "turn_id": turn_id}),
    ];
    if beside && !groups.is_empty() && !was("settlement_ambiguous") {
        records.push(json!({"kind": "settlement_ambiguous", "groups": groups,
            "relations": relations, "message_id": message_id, "turn_id": turn_id}));
    }
    if beside && !relations.is_empty() && !was("proposal_ambiguous") {
        records.push(json!({"kind": "proposal_ambiguous", "relations": relations,
            "message_id": message_id, "turn_id": turn_id}));
    }
    for mut record in records {
        copy_attribution(&mut record, event);
        record["task_id"] = json!(task);
        if let Err(error) = session::record(prefix, sid, &record, now) {
            reply.session_error("message-display registration record", error);
        }
    }
    let notice = match (beside, zh) {
        (false, true) => "Cord：登记不再需要你的决定，这一行没有作用。",
        (false, false) => "Cord: registration no longer needs your decision; this line has no effect.",
        (true, true) => "Cord：登记不再需要你的决定，这一行没有作用；它和别的标记出现在同一条消息里，整条消息按歧义处理，不提供，也不开放批准。",
        (true, false) => "Cord: registration no longer needs your decision; this line has no effect. It is in one message with another marker, so the whole message is ambiguous: nothing is provided and no approval opens.",
    };
    reply.output = json!({"hookSpecificOutput": {"hookEventName": "MessageDisplay",
        "displayContent": replace_ranges(delta, &ranges, notice)}});
}

/// SR-6b-2a: the lines of a displayed text that ask for the pending
/// settlement proposal to be shown: `Cord settlement: s12.0`, alone on its
/// line, optionally bold or a heading. (byte start, byte end, group label).
pub fn settlement_markers(text: &str) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches('\n').trim_end_matches('\r');
        let bare = body.trim().trim_matches(|c: char| {
            c == '*' || c == '#' || c == '_' || c == '`' || c.is_whitespace()
        });
        let lower = bare.to_lowercase();
        if let Some(rest) = lower
            .strip_prefix("cord settlement:")
            .or_else(|| lower.strip_prefix("cord settlement："))
        {
            let label = rest.trim();
            let valid = label.strip_prefix('s').is_some_and(|r| {
                let mut parts = r.split('.');
                matches!((parts.next(), parts.next(), parts.next()), (Some(a), Some(b), None)
                    if !a.is_empty() && !b.is_empty() && a.bytes().all(|c| c.is_ascii_digit()) && b.bytes().all(|c| c.is_ascii_digit()))
            });
            if valid {
                out.push((offset, offset + body.len(), label.to_owned()));
            }
        }
        offset += line.len();
    }
    out
}

/// A settlement block larger than this is not shown cut: it is recorded as
/// incomplete and nothing is provided.
const SETTLEMENT_BLOCK_MAX: usize = 8000;

fn is_settlement_record(event: &Value) -> bool {
    matches!(
        event["kind"].as_str(),
        Some(
            "settlement_provided"
                | "settlement_ambiguous"
                | "settlement_incomplete"
                | "settlement_not_provided"
        )
    )
}

/// Where the records since the session's last instruction or host
/// notification begin: the stretch a display callback is in.
fn since_instruction(events: &[Value]) -> usize {
    events
        .iter()
        .rposition(session::display_boundary)
        .map_or(0, |n| n + 1)
}

/// A record that names another task is not of this message; one that names
/// no task is not known to be another's.
fn not_another_task(e: &Value, work_id: Option<&str>, event: &Map<String, Value>) -> bool {
    work_id.is_none_or(|t| e["task_id"].as_str().is_none_or(|id| id == t))
        && e.get("work_id") == event.get("work_id")
}

/// SR-6b-2b: an ambiguous message shown again after something else was
/// displayed leaves its ambiguity again; otherwise a group or proposal shown
/// in between would keep its window open although the user last saw this
/// message. Nothing was shown since when the task's latest display record is
/// this message's own ambiguity (`may_share_message`): a plain redisplay.
fn shown_since(
    events: &[Value],
    shown: &Value,
    from: usize,
    in_task: impl Fn(&Value) -> bool,
) -> bool {
    events
        .iter()
        .enumerate()
        .rev()
        .find(|(_, e)| {
            in_task(e)
                && e["kind"]
                    .as_str()
                    .is_some_and(|k| k.starts_with("settlement_") || k.starts_with("proposal_"))
        })
        .is_some_and(|(at, last)| {
            !(matches!(
                last["kind"].as_str(),
                Some("settlement_ambiguous" | "proposal_ambiguous")
            ) && session::may_share_message(shown, last, at >= from))
        })
}

/// Does the session hold a settlement record of this task that may be of
/// this message? A record known to be another task's is not this one's
/// message; one that names no task is not known to be another's.
fn settlement_in_message(
    prefix: &Path,
    workspace: &str,
    sid: &str,
    event: &Map<String, Value>,
) -> bool {
    let work = selected_work(event);
    let task = crate::work_selection::TaskContext::select(prefix, Path::new(workspace), work.id())
        .ok()
        .map(|c| c.work_id);
    let shown = Value::Object(event.clone());
    let events = session::read(prefix, sid)
        .ok()
        .and_then(|log| log["events"].as_array().cloned())
        .unwrap_or_default();
    let from = since_instruction(&events);
    events.iter().enumerate().any(|(at, e)| {
        is_settlement_record(e)
            && !task
                .as_ref()
                .is_some_and(|t| e["task_id"].as_str().is_some_and(|id| id != t))
            // The task a callback selected explicitly is known as well,
            // also when it could not be resolved.
            && e.get("work_id") == event.get("work_id")
            && session::may_share_message(&shown, e, at >= from)
    })
}

/// SR-6b-2a: the settlement block Cord renders: every member's whole text,
/// which matter the agent says is done (its statement, never checked), what
/// can be looked up behind it and that basis' state now, and what consent
/// would mean. This version only previews: it shows no command and says so.
/// SR-6b-2a: which recorded check stands behind a requirement and its state
/// now, as the current report has it: the check, run or path condition named
/// (never the report's volatile detail) and the status. A report that holds
/// no item for the relation is `unverifiable`; a relation with no check on
/// record is `none`. Either is said so and is never a basis to look up.
fn backing_words(basis: &Value, zh: bool) -> String {
    let state = basis["state"].as_str().unwrap_or("unverifiable");
    let named = if let Some(check) = basis["check"].as_str() {
        Some(format!("check {check}"))
    } else if let Some(run) = basis["run"].as_str() {
        Some(format!("run {run}"))
    } else {
        basis["paths"].as_array().map(|globs| {
            let globs: Vec<&str> = globs.iter().filter_map(Value::as_str).collect();
            format!("unchanged {}", globs.join(", "))
        })
    };
    match (named, zh) {
        (Some(n), true) => format!("可回查的依据：这条要求的检查记录（{n}），当前状态 {state}"),
        (Some(n), false) => format!(
            "Basis that can be looked up: this requirement's recorded check ({n}), state now {state}"
        ),
        (None, true) => {
            format!("无可回查的依据：提议说有检查记录，现在读不到（{state}）")
        }
        (None, false) => format!(
            "No basis that can be looked up: the proposal names a recorded check and none can be read now ({state})"
        ),
    }
}

fn settlement_member_intro(r: &Value, zh: bool) -> String {
    let id = r["id"].as_str().unwrap_or("?");
    let text = r["text"].as_str().unwrap_or("");
    let item = r["settle_proposed"]["item"].as_str().unwrap_or("");
    let caption = if zh {
        "已完成的事项（agent 的说明，未核）："
    } else {
        "The matter that is done (the agent's statement, not checked): "
    };
    format!("- [{id}] {text}\n  - {caption}{item}\n  - ")
}

fn settlement_basis_words(mark: &Value, state: &Value, zh: bool) -> String {
    match (mark["basis"]["kind"].as_str(), zh) {
            (Some("backing"), _) => backing_words(state, zh),
            (Some("instruction"), true) => format!(
                "可回查的依据：用户的一条指令（会话 {} 第 {} 行），原话含“{}”",
                mark["basis"]["session"].as_str().unwrap_or("?"),
                mark["basis"]["line"],
                mark["basis"]["quote"].as_str().unwrap_or("")
            ),
            (Some("instruction"), false) => format!(
                "Basis that can be looked up: an instruction of the user (session {}, line {}) holding \"{}\"",
                mark["basis"]["session"].as_str().unwrap_or("?"),
                mark["basis"]["line"],
                mark["basis"]["quote"].as_str().unwrap_or("")
            ),
            (_, true) => "无可回查的依据".to_owned(),
            (_, false) => "No basis that can be looked up".to_owned(),
        }
}

/// The layout a consent block is written in now. A display record names the
/// layout its text was written in (`layout`; a record without one is layout
/// 1), and registration replays a record in its own layout, so a change of
/// layout never makes an earlier display unreadable.
pub(crate) const SETTLEMENT_LAYOUT: u64 = 2;

/// The consent block of a group. Layout 1 put every line directly under the
/// one before, so a Markdown host drew the closing sentence inside the last
/// list item. Layout 2 says the same words with the title, the effect, the
/// members, the ways to agree and the closing sentence as separate blocks.
/// `None` for a layout this version does not know.
pub(crate) fn settlement_block(
    group: &crate::task_structure::SettleGroup,
    task: &str,
    digest: &str,
    states: &dyn Fn(&str) -> Value,
    zh: bool,
    layout: u64,
) -> Option<String> {
    let gap = match layout {
        1 => None,
        2 => Some(String::new()),
        _ => return None,
    };
    let n = group.members.len();
    let mut lines = Vec::new();
    if zh {
        lines.push(format!("**Cord 结清提议 [{}]**", group.label));
        lines.extend(gap.clone());
        lines.push(format!("同意后，下列 {n} 条将不再作为现行要求，整组一起；之后要恢复，只能重新说一遍。Cord 没有判断这些事项是否办完。"));
    } else {
        lines.push(format!("**Cord settlement proposal [{}]**", group.label));
        lines.extend(gap.clone());
        lines.push(format!("Once you agree, the {n} requirement(s) below stop being in force, all together; to bring one back, it has to be said again. Cord has not judged whether these matters are done."));
    }
    lines.extend(gap.clone());
    for r in &group.members {
        let state = states(r["id"].as_str().unwrap_or("?"));
        lines.push(format!(
            "{}{}",
            settlement_member_intro(r, zh),
            settlement_basis_words(&r["settle_proposed"], &state, zh)
        ));
    }
    lines.extend(gap.clone());
    if zh {
        lines.push("同意整组的两种方式：".to_owned());
        lines.extend(gap.clone());
        lines.push("- 下一条消息只回复「同意」".to_owned());
        lines.push(format!("- 或随时整条发送：`确认结清 {task} {digest}`"));
        lines.extend(gap.clone());
        lines.push("不同意就不必回复；其它任何回复都不会结清。".to_owned());
    } else {
        lines.push("Two ways to agree to the whole group:".to_owned());
        lines.extend(gap.clone());
        lines.push("- Reply with only \"approve\" (or 同意) as the next message".to_owned());
        lines.push(format!(
            "- Or send at any time, as a whole message: `confirm settlement {task} {digest}`"
        ));
        lines.extend(gap.clone());
        lines.push("To decline, say nothing; no other reply settles anything.".to_owned());
    }
    Some(lines.join("\n"))
}

/// SR-6b-2a: MessageDisplay for a `Cord settlement: s<rev>.<index>` line. One
/// group per message and nothing else Cord confirms beside it; anything else
/// is ambiguous. What is provided here is a preview: it is recorded with
/// `stage: preview` under the preview digest domain and opens no window.
#[allow(clippy::too_many_arguments)]
fn settlement_display(
    prefix: &Path,
    workspace: &str,
    sid: &str,
    event: &Map<String, Value>,
    delta: &str,
    proposals: &[(usize, usize, String)],
    settlements: &[(usize, usize, String)],
    now: &str,
    reply: &mut Reply,
) {
    let mut ranges: Vec<(usize, usize)> = proposals
        .iter()
        .chain(settlements)
        .map(|(a, b, _)| (*a, *b))
        .collect();
    ranges.sort();
    if event.get("final") == Some(&Value::Bool(false))
        && ranges.last().is_some_and(|(_, e)| *e == delta.len())
    {
        return; // The stream may still append text to this line.
    }
    let work = selected_work(event);
    let task = crate::work_selection::TaskContext::select(prefix, Path::new(workspace), work.id())
        .ok()
        .map(|c| crate::task_structure::TaskIdentity {
            work_id: c.work_id,
            generation: c.generation,
        });
    let events = session::read(prefix, sid)
        .ok()
        .and_then(|log| log["events"].as_array().cloned())
        .unwrap_or_default();
    let session_prompt = events
        .iter()
        .rev()
        .find(|e| e["kind"] == "prompt")
        .and_then(|e| e["text"].as_str())
        .map(str::to_owned);
    let zh = crate::task_report::speaks_chinese(session_prompt.as_deref().unwrap_or(delta));
    let message_id = event.get("message_id").filter(|m| !m.is_null()).cloned();
    let turn_id = event.get("turn_id").cloned().unwrap_or(Value::Null);
    let same_task = |e: &Value| {
        task.as_ref().is_some_and(|t| e["task_id"] == t.work_id)
            && e.get("work_id") == event.get("work_id")
    };
    let from = since_instruction(&events);
    let shown = Value::Object(event.clone());
    let possible_fragments = || {
        events.iter().enumerate().filter_map(|(at, e)| {
            (same_task(e) && session::may_share_message(&shown, e, at >= from)).then_some(e)
        })
    };
    // Reusing a frozen preview requires a positively identified message.
    let same_message = |e: &Value| {
        same_task(e)
            && message_id
                .as_ref()
                .is_some_and(|m| e["message_id"] == *m && e["turn_id"] == turn_id)
    };
    let show = |reply: &mut Reply, text: &str| {
        reply.output = json!({"hookSpecificOutput": {"hookEventName": "MessageDisplay",
            "displayContent": replace_ranges(delta, &ranges, text)}});
    };
    let write = |reply: &mut Reply, mut record: Value| -> bool {
        copy_attribution(&mut record, event);
        if let Some(task) = &task {
            record["task_id"] = json!(task.work_id);
        }
        match session::record(prefix, sid, &record, now) {
            Ok(_) => true,
            Err(error) => {
                reply.session_error("message-display settlement record", error);
                false
            }
        }
    };
    // A message may arrive in several callbacks: what it already recorded
    // counts, of either kind.
    let mut labels: Vec<String> = settlements.iter().map(|(_, _, l)| l.clone()).collect();
    labels.extend(
        possible_fragments()
            .filter(|e| {
                // A marker that could not be provided was still shown in
                // this message: it counts as much as one that was.
                matches!(
                    e["kind"].as_str(),
                    Some(
                        "settlement_provided" | "settlement_incomplete" | "settlement_not_provided"
                    )
                )
            })
            .filter_map(|e| e["group"].as_str().map(str::to_owned)),
    );
    labels.sort();
    labels.dedup();
    let mut relations: Vec<String> = proposals.iter().map(|(_, _, id)| id.clone()).collect();
    relations.extend(
        possible_fragments()
            .filter(|e| e["kind"] == "proposal_provided")
            .filter_map(|e| e["relation"].as_str().map(str::to_owned)),
    );
    relations.sort();
    relations.dedup();
    let was = |kind: &str| possible_fragments().any(|e| e["kind"] == kind);
    if labels.len() != 1
        || !relations.is_empty()
        || was("settlement_ambiguous")
        || was("proposal_ambiguous")
        || possible_fragments().any(session::registration::retired_registration_record)
    {
        // SR-6b-2b: an ambiguous message shown again after something else
        // was displayed leaves a record again. Without it, a group or a
        // proposal shown in between would keep its window open although the
        // last thing the user saw is this message.
        let shown_since = events
            .iter()
            .enumerate()
            .rev()
            .find(|(_, e)| {
                same_task(e)
                    && e["kind"]
                        .as_str()
                        .is_some_and(|k| k.starts_with("settlement_") || k.starts_with("proposal_"))
            })
            // The last thing displayed is this message's own ambiguity record
            // (by the rule that says which records may be of one message):
            // a plain redisplay, nothing was shown since.
            .is_some_and(|(at, last)| {
                !(last["kind"] == "settlement_ambiguous"
                    && session::may_share_message(&shown, last, at >= from))
            });
        if !was("settlement_ambiguous") || shown_since {
            write(
                reply,
                json!({"kind": "settlement_ambiguous", "groups": labels, "relations": relations,
                    "message_id": message_id, "turn_id": turn_id}),
            );
        }
        // The proposal path must not reopen this message one marker at a time.
        if !relations.is_empty() && !was("proposal_ambiguous") {
            write(
                reply,
                json!({"kind": "proposal_ambiguous", "relations": relations,
                    "message_id": message_id, "turn_id": turn_id}),
            );
        }
        show(
            reply,
            if zh {
                "Cord：一条消息里出现了多个提议或结清标记，整条消息按歧义处理，不提供；请每条消息只显示一个。"
            } else {
                "Cord: this message carries more than one proposal or settlement marker; the whole message is ambiguous and nothing is provided; show one per message."
            },
        );
        return;
    }
    let label = labels[0].as_str();
    let too_large = if zh {
        "Cord：这组结清提议超出展示预算，未提供；请整组撤回后分成更小的组。"
    } else {
        "Cord: this settlement group exceeds the display budget and is not provided; withdraw it and propose smaller groups."
    };
    // A redisplay of the same message: what was decided then, no new record.
    // A preview an earlier version recorded is not reused: the group is
    // shown whole again, for consent, before any consent can count.
    if let Some(previous) = events.iter().rev().find(|e| {
        matches!(
            e["kind"].as_str(),
            Some("settlement_provided" | "settlement_incomplete" | "settlement_not_provided")
        ) && same_message(e)
            && e["group"] == label
            && (e["kind"] != "settlement_provided"
                || (e["stage"] == "consent" && e["rule"] == crate::task_structure::SETTLE_RULE))
    }) {
        match previous["text"].as_str() {
            Some(text) => show(reply, text),
            None => show(reply, too_large),
        }
        return;
    }
    let structure = crate::git_basis::scope_fast(Path::new(workspace))
        .ok()
        .flatten()
        .and_then(|scope| {
            crate::checkpoint_store::selected_capsule_light(prefix, scope.stable(), work)
                .ok()
                .flatten()
        })
        .map(|c| c.get("structure").cloned().unwrap_or(Value::Null))
        .unwrap_or(Value::Null);
    let group = task
        .as_ref()
        .and_then(|t| crate::task_structure::settle_group(&structure, t))
        .filter(|g| g.label == label);
    // A marker that cannot be provided was still shown: it is recorded, so
    // the message counts it (a proposal beside it is ambiguous) and no earlier
    // proposal's window reaches across it. It is never a provision.
    let refuse = |reply: &mut Reply, reason: &str, notice: &str| {
        write(
            reply,
            json!({"kind": "settlement_not_provided", "group": label, "reason": reason,
                "text": notice, "message_id": message_id, "turn_id": turn_id}),
        );
        show(reply, notice);
    };
    let (Some(group), Some(task)) = (group, task.as_ref()) else {
        let notice = if zh {
            format!("Cord：[{label}] 不是当前任务待确认的结清提议，或任务无法解析；未提供。")
        } else {
            format!("Cord: [{label}] is not the settlement proposal pending in the current task, or the task cannot be resolved; not provided.")
        };
        refuse(reply, "not_pending", &notice);
        return;
    };
    if !group.whole {
        let notice = if zh {
            format!("Cord：结清提议 [{label}] 已不完整（成员的状态变了或标记缺失），只能整组撤回；未提供。")
        } else {
            format!("Cord: settlement proposal [{label}] is no longer whole (a member changed or a mark is missing); it can only be withdrawn. Not provided.")
        };
        refuse(reply, "not_whole", &notice);
        return;
    }
    // The state of a recorded check is read from current facts now, and a
    // state that cannot be read is said so, never taken as "no basis".
    let backed = group
        .members
        .iter()
        .any(|r| r["settle_proposed"]["basis"]["kind"] == "backing");
    let frame = if backed {
        crate::task_report::work_views(prefix, Path::new(workspace), work).1
    } else {
        Value::Null
    };
    let mut backing_at_display = Map::new();
    for member in &group.members {
        if member["settle_proposed"]["basis"]["kind"] == "backing" {
            let id = member["id"].as_str().expect("validated relation id");
            let item = frame["requirements_backing"]["items"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|i| i["relation"] == id);
            backing_at_display.insert(id.to_owned(), crate::task_structure::backing_basis(item));
        }
    }
    let states = |id: &str| backing_at_display.get(id).cloned().unwrap_or_default();
    let Some(digest) = crate::task_structure::settlement_identity(
        &structure,
        task,
        &group,
        crate::task_structure::SETTLE_RULE,
        &states,
    ) else {
        refuse(
            reply,
            "identity_unavailable",
            if zh {
                "Cord：无法计算结清提议的身份；未提供。"
            } else {
                "Cord: the settlement identity could not be computed; not provided."
            },
        );
        return;
    };
    let members: Vec<&str> = group
        .members
        .iter()
        .filter_map(|r| r["id"].as_str())
        .collect();
    let text = settlement_block(
        &group,
        &task.work_id,
        &digest,
        &states,
        zh,
        SETTLEMENT_LAYOUT,
    )
    .expect("the layout this version writes");
    if text.len() > SETTLEMENT_BLOCK_MAX {
        write(
            reply,
            json!({"kind": "settlement_incomplete", "group": label, "instance": group.instance,
                "members": members, "reason": "display_budget",
                "message_id": message_id, "turn_id": turn_id}),
        );
        show(reply, too_large);
        return;
    }
    let sha = format!("sha256:{:x}", sha2::Sha256::digest(text.as_bytes()));
    let mut record = json!({"kind": "settlement_provided", "channel": "display", "level": "provided",
            "stage": "consent", "group": label, "instance": group.instance,
            "identity": digest, "members": members,
            "structure_revision": structure["revision"], "text_sha256": sha, "text": text,
            "message_id": message_id, "turn_id": turn_id,
            "rule": crate::task_structure::SETTLE_RULE, "layout": SETTLEMENT_LAYOUT});
    if backed {
        record["backing_at_display"] = Value::Object(backing_at_display);
    }
    if !write(reply, record) {
        show(
            reply,
            if zh {
                "Cord：结清提议未能登记为已提供，同意不会生效；请重试。"
            } else {
                "Cord: the settlement proposal could not be recorded as provided, so consent would not count. Retry."
            },
        );
        return;
    }
    show(reply, &text);
}

/// R1: MessageDisplay. When a displayed batch has the `Cord report:` line,
/// replace it with the report Cord renders now (display only: the transcript
/// and the model keep the line), and record what the user was shown.
fn message_display(
    prefix: &Path,
    workspace: &str,
    sid: &str,
    event: &Map<String, Value>,
    now: &str,
    reply: &mut Reply,
) {
    let Some(delta) = event.get("delta").and_then(Value::as_str) else {
        return;
    };
    // W5 step 4 (D4): proposal markers are rendered by their own path.
    let markers = proposal_markers(delta);
    // SR-6b-2a: a settlement marker, or a message that already carries a
    // settlement record, is decided by the settlement path, so a proposal in
    // the same message can never open a window beside it.
    let settlements = settlement_markers(delta);
    let registrations = registration_markers(delta);
    if !registrations.is_empty() {
        retired_registration_display(
            prefix,
            workspace,
            sid,
            event,
            delta,
            &registrations,
            &markers,
            &settlements,
            now,
            reply,
        );
        return;
    }
    // Records that cannot be read cannot say what this message already
    // showed: nothing is provided from it and no window opens.
    if (!markers.is_empty() || !settlements.is_empty()) && session::read(prefix, sid).is_err() {
        let ranges: Vec<(usize, usize)> = {
            let mut r: Vec<(usize, usize)> = markers
                .iter()
                .chain(&settlements)
                .map(|(a, b, _)| (*a, *b))
                .collect();
            r.sort();
            r
        };
        if event.get("final") == Some(&Value::Bool(false))
            && ranges.last().is_some_and(|(_, e)| *e == delta.len())
        {
            return;
        }
        reply.output = json!({"hookSpecificOutput": {"hookEventName": "MessageDisplay",
        // Nothing can be recorded either, so this display closes no
        // window: say only what is true of this message.
        "displayContent": replace_ranges(delta, &ranges,
            if crate::task_report::speaks_chinese(delta) {
                "Cord：这个会话的记录读不出来，这条消息已经显示过什么无从得知，所以这里不提供、也不由此开放批准。这次显示也没能记下来：此前显示过的提议仍在原来的窗口里，批准前请让它重新显示。"
            } else {
                "Cord: this session's records cannot be read, so what this message already showed is unknown; nothing is provided from it and it opens no approval. This display could not be recorded either: a proposal shown earlier is still in its own window, so have it shown again before approving."
            })}});
        return;
    }
    if !settlements.is_empty()
        || (!markers.is_empty() && settlement_in_message(prefix, workspace, sid, event))
    {
        settlement_display(
            prefix,
            workspace,
            sid,
            event,
            delta,
            &markers,
            &settlements,
            now,
            reply,
        );
        return;
    }
    if !markers.is_empty() {
        proposal_display(prefix, workspace, sid, event, delta, &markers, now, reply);
        return;
    }
    let Some((_, end)) = report_marker(delta) else {
        return;
    };
    if event.get("final") == Some(&Value::Bool(false)) && end == delta.len() {
        return; // The stream may still append text to this line.
    }
    let work = selected_work(event);

    // Reuse never crosses a task: a redisplay of a message shows the report
    // delivered for that message (same task, turn and message id), wherever
    // it is in the session. Without a message identity the conservative rule
    // holds: the last report delivered for this task is shown again only when
    // nothing was recorded since. Reuse is display: it never moves the
    // counting window or records another delivery.
    let events = session::read(prefix, sid)
        .ok()
        .and_then(|log| log["events"].as_array().cloned())
        .unwrap_or_default();
    let session_prompt = events
        .iter()
        .rev()
        .find(|e| e["kind"] == "prompt")
        .and_then(|e| e["text"].as_str())
        .map(str::to_owned);
    let zh = crate::task_report::report_in_chinese(
        prefix,
        None,
        session_prompt.as_deref().unwrap_or(delta),
    );
    let delivered_here = |e: &Value| {
        e["kind"] == "report_delivered" && e["channel"] == "display" && event_work(e) == Some(work)
    };
    let message = event
        .get("message_id")
        .filter(|m| !m.is_null())
        .map(|m| (m, event.get("turn_id").unwrap_or(&Value::Null)));
    let reused = match message {
        Some((message_id, turn_id)) => events.iter().rev().find(|e| {
            delivered_here(e) && e["message_id"] == *message_id && e["turn_id"] == *turn_id
        }),
        None => events.iter().rposition(delivered_here).and_then(|i| {
            events[i + 1..]
                .iter()
                .all(|e| {
                    matches!(
                        e["kind"].as_str(),
                        Some(
                            "report_delivered"
                                | "registration_display_plain"
                                | "registration_display_other"
                        )
                    )
                })
                .then_some(&events[i])
        }),
    }
    .and_then(|previous| {
        let text = previous["text"].as_str()?;
        Some(match previous["retrieve"].as_str() {
            Some(retrieve) if text.contains("**Cord report：任务进展**") => {
                format!("{text}\n\n重取这份报告：`{retrieve}`")
            }
            Some(retrieve) => format!("{text}\n\nRetrieve this report: `{retrieve}`"),
            None => text.to_owned(),
        })
    });
    if let Some(text) = reused {
        reply.output = json!({"hookSpecificOutput": {"hookEventName": "MessageDisplay",
            "displayContent": replace_report_markers(delta, &text)}});
        return;
    }
    // W3: freeze the range before rendering; the digest covers the range
    // paragraph and the body; the retrieval line follows the digested text.
    let (report, zh) = match crate::task_report::display_report(
        prefix,
        Path::new(workspace),
        work,
        session_prompt,
        delta.to_owned(),
    ) {
        Ok(result) => result,
        Err(reason) => {
            // Reporting failure must not itself turn the hook into an error.
            // Record after the bounded read, without changing provision state.
            let recorded = record_report_failure(prefix, sid, event, &events, &reason, now);
            let query = match work.id() {
                Some(id) => format!("cord-plg --work-id {id} memory report"),
                None => "cord-plg memory report".to_owned(),
            };
            let text = if zh {
                format!("Cord：报告暂不可用（{reason}）；未推进提供范围。可稍后在绑定工作区用 `{query}` 查询；本次没有可重取的报告编号。")
            } else {
                format!("Cord: report unavailable ({reason}); the provided range was not advanced. Query later in the bound workspace with `{query}`; no report id was created.")
            };
            let text = if recorded {
                text
            } else if zh {
                format!("{text} 失败记录暂不可用。")
            } else {
                format!("{text} Failure recording is unavailable.")
            };
            reply.output = json!({"hookSpecificOutput": {"hookEventName": "MessageDisplay",
                "displayContent": replace_report_markers(delta, &text)}});
            return;
        }
    };
    let capsule = report["work"]["capsule_sha256"].clone();
    let mut scope = provision_scope(&events, work, &capsule);
    scope["session"] = json!(sid);
    scope["task_id"] = event
        .get("task_id")
        .cloned()
        .unwrap_or_else(|| json!(work.id()));
    // P1: the project version this text was written with (versions only).
    scope["project"] =
        crate::checkpoint_store::project::version_of(&report["result_part"]["project"]);
    let mut turn = counts_for_events(prefix, workspace, &events, work, capsule.as_str());
    let unreadable = turn
        .saves_unavailable
        .as_deref()
        .map(|reason| unreadable_saves_fields(&events, work, reason));
    turn.saves_given_up = unreadable
        .as_ref()
        .is_some_and(|f| f.contains_key("saves_given_up"));
    let body = crate::task_report::user_report_text(&report, zh, Some(turn));
    let text = format!("{}\n\n{body}", scope_paragraph(&scope, zh));
    let sha = format!("sha256:{:x}", sha2::Sha256::digest(text.as_bytes()));
    let retrieve = crate::task_report::retrieve_command(work, &sha, sid);
    let shown = if zh {
        format!("{text}\n\n重取这份报告：`{retrieve}`")
    } else {
        format!("{text}\n\nRetrieve this report: `{retrieve}`")
    };
    let mut delivered = json!({"kind": "report_delivered", "channel": "display", "level": "provided",
        "sha256": sha, "report_sha256": sha, "scope": scope, "retrieve": retrieve,
        "bytes": text.len(), "text": text, "turn_id": event.get("turn_id"), "message_id": event.get("message_id")});
    for (k, v) in unreadable.into_iter().flatten() {
        delivered[k] = v;
    }
    copy_attribution(&mut delivered, event);
    if let Err(error) = session::record(prefix, sid, &delivered, now) {
        reply.session_error("message-display report record", error);
        reply.output = json!({"hookSpecificOutput": {"hookEventName": "MessageDisplay",
        "displayContent": replace_report_markers(delta, if zh {
            "Cord：报告未能登记为已提供；本次未推进范围，请重试。"
        } else {
            "Cord: the report could not be recorded as provided; its range was not advanced. Retry."
        })}});
        return;
    }
    let state_sid = scoped_hook_state(sid, event);
    let mut state = load_state(prefix, &state_sid, reply);
    if let Some(current) = state.as_mut() {
        current.set_value(REPORT_DISPLAYED, Value::Bool(true));
        current.set_value(REPORT_SHA, Value::String(sha.clone()));
    }
    save_state(prefix, &state_sid, state.as_mut(), reply);
    reply.output = json!({"hookSpecificOutput": {"hookEventName": "MessageDisplay",
        "displayContent": replace_report_markers(delta, &shown)}});
}
/// One failed report-generation notice per task/turn/message, not per retry
/// or error class. The log is authoritative; hook-state is not a dedup store.
fn record_report_failure(
    prefix: &Path,
    sid: &str,
    event: &Map<String, Value>,
    events: &[Value],
    reason: &str,
    now: &str,
) -> bool {
    let work = selected_work(event);
    let identified = event.get("message_id").is_some_and(|v| !v.is_null());
    let identity = json!([
        event.get("task_id"),
        work.id(),
        event.get("turn_id"),
        event.get("message_id"),
        if identified {
            Value::Null
        } else {
            json!([event.get("index"), event.get("delta")])
        }
    ]);
    let instance = format!(
        "sha256:{:x}",
        sha2::Sha256::digest(identity.to_string().as_bytes())
    );
    if events.iter().any(|e| {
        e["kind"] == "notice"
            && e["notice_id"] == "report_generation_failed"
            && event_work(e) == Some(work)
            && e["instance"] == instance
    }) {
        return true;
    }
    let mut record = json!({"kind":"notice", "notice_id":"report_generation_failed",
        "instance":instance, "status":"raised", "channel":"display", "reason":reason,
        "turn_id":event.get("turn_id"), "message_id":event.get("message_id"),
        "identity_scope":if identified { "message" } else { "event_content" },
        // Session locking also deduplicates simultaneous retries of this identity.
        "request_id":format!("report-failure:{instance}"), "request_sha256":instance});
    copy_attribution(&mut record, event);
    matches!(
        session::record(prefix, sid, &record, now),
        Ok(Value::Bool(true))
    )
}

/// R1: digest of the checkpoint the agent's latest save in this hook scope published.
const LAST_AGENT_SAVE: &str = "last_agent_save_digest";
/// Read-only window (window scope): the workspace basis at the first opening,
/// whether the window read its bound task, and whether any Cord step ruled the
/// read-only pass out. Both flags are only ever set, so concurrent saves merge.
const OPEN_BASIS: &str = "open_workspace_basis";
const BOUND_TASK_READ: &str = "bound_task_read";
const READ_ONLY_RULED_OUT: &str = "read_only_ruled_out";

/// W3: the short notice a Stop carries to the user, or None. Sources: a save
/// refused in this turn (ledger refusal rows for this workspace since the
/// latest prompt) and a session binding gone stale. Each (notice_id, instance)
/// is said once per scope; a recurrence after recovery is a new instance.
/// Recorded as `notice` in the session; never a report, never moves a range.
fn stop_notice(
    prefix: &Path,
    workspace: &str,
    sid: &str,
    event: &Map<String, Value>,
    now: &str,
    reply: &mut Reply,
) -> Option<String> {
    let zh = report_in_chinese(
        prefix,
        workspace,
        sid,
        selected_work(event),
        event
            .get("last_assistant_message")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    let mut candidates: Vec<(String, String, String)> = Vec::new();
    if let Some(since) = latest_prompt_ts(prefix, sid) {
        for (reason, instance) in refused_saves_since(prefix, sid, &since, selected_work(event)) {
            let text = if zh {
                format!("Cord：本轮有一次保存被拒绝（{reason}）；工作尚未保存。")
            } else {
                format!("Cord: a save was refused this turn ({reason}); the work is not saved.")
            };
            candidates.push((format!("save_refused:{reason}"), instance, text));
        }
    }
    if let Some(BoundTask::Stale {
        task_id,
        reason,
        workspace,
    }) = session_task_binding(prefix, &Value::Object(event.clone()))
    {
        let text = if reason == BINDING_REGISTERED {
            registered_binding_text(zh, &workspace.to_string_lossy(), &task_id)
        } else if zh {
            "Cord：这个会话绑定的任务已结束或被替换，这里的保存不会记入它；请显式重新选择任务。"
                .to_owned()
        } else {
            "Cord: the task this session was bound to has ended or been replaced; saves here do not reach it. Select a task explicitly.".to_owned()
        };
        candidates.push((reason.to_owned(), task_id, text));
    }
    if candidates.is_empty() {
        return None;
    }
    // The journal owns delivery history; a latest-instance map forgets A
    // after B and repeats A forever. This also survives hook-state loss.
    let events = session::read(prefix, sid)
        .ok()
        .and_then(|log| log["events"].as_array().cloned())
        .unwrap_or_default();
    let mut lines = Vec::new();
    for (notice_id, instance, text) in candidates {
        if events.iter().any(|e| {
            e["kind"] == "notice"
                && event_work(e) == Some(selected_work(event))
                && e["notice_id"] == notice_id
                && e["instance"] == instance
        }) {
            continue;
        }
        let mut record = json!({"kind": "notice", "notice_id": notice_id, "instance": instance,
            "status": "raised", "channel": "stop_system_message"});
        copy_attribution(&mut record, event);
        if let Err(error) = session::record(prefix, sid, &record, now) {
            reply.session_error("stop notice record", error);
        }
        lines.push(text);
    }
    if lines.is_empty() {
        return None;
    }
    Some(lines.join("\n"))
}

/// W3: when the final reply contains, whole, the text of a report this task
/// provided (any session of the task), record that observation here as channel
/// `assistant` with the provision's scope and id. Still not a display
/// confirmation. Only replies that carry the report heading are searched.
fn observe_assistant_report(
    prefix: &Path,
    workspace: &str,
    sid: &str,
    event: &Map<String, Value>,
    now: &str,
    reply: &mut Reply,
) {
    let Some(last) = event.get("last_assistant_message").and_then(Value::as_str) else {
        return;
    };
    if !last.contains("**Cord report") {
        return;
    }
    let work = selected_work(event);
    let Ok(metas) = session::sessions_for(prefix, workspace) else {
        return;
    };
    let mut sids: Vec<String> = metas
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["session_id"].as_str().map(str::to_owned))
        .collect();
    if !sids.iter().any(|s| s == sid) {
        sids.push(sid.to_owned());
    }
    for source in sids {
        let Ok(log) = session::read(prefix, &source) else {
            continue;
        };
        let Some(found) = log["events"]
            .as_array()
            .into_iter()
            .flatten()
            .rev()
            .find(|e| {
                e["kind"] == "report_delivered"
                    && e["channel"] != "assistant"
                    && event_work(e) == Some(work)
                    && e["text"]
                        .as_str()
                        .is_some_and(|t| !t.is_empty() && last.contains(t))
            })
        else {
            continue;
        };
        let id = found["report_sha256"].as_str().or(found["sha256"].as_str());
        let mut delivered = json!({"kind": "report_delivered", "channel": "assistant", "level": "provided",
            "sha256": id, "report_sha256": id,
            "scope": found.get("scope").cloned().unwrap_or(Value::Null),
            "observed_from": {"session": source, "channel": found["channel"]},
            "bytes": found["bytes"], "text": found["text"]});
        echo_unreadable_saves(&mut delivered, found);
        copy_attribution(&mut delivered, event);
        if let Err(error) = session::record(prefix, sid, &delivered, now) {
            reply.session_error("stop assistant report record", error);
        }
        return;
    }
}

/// An assistant echo of a provision is the same provision: it carries the
/// original's unreadable-saves fields, so it advances the range exactly when
/// the original did.
fn echo_unreadable_saves(delivered: &mut Value, found: &Value) {
    for key in ["saves_unavailable", "saves_given_up"] {
        if let Some(v) = found.get(key) {
            delivered[key] = v.clone();
        }
    }
}

/// The start of this turn for notices: the latest prompt, else the previous
/// turn's end (`stop_requested`), else the session's start; None when the
/// session cannot be read (then nothing is noticed).
fn latest_prompt_ts(prefix: &Path, sid: &str) -> Option<String> {
    let log = session::read(prefix, sid).ok()?;
    let events = log["events"].as_array()?;
    let mark = |kind: &str| {
        events
            .iter()
            .rev()
            .find(|e| e["kind"] == kind)
            .and_then(|e| e["ts"].as_str().map(str::to_owned))
    };
    mark("prompt")
        .or_else(|| {
            // The current stop has already been recorded; take the one before it.
            let last = events.iter().rfind(|e| e["kind"] == "stop_requested")?;
            let previous = events
                .iter()
                .rfind(|e| e["kind"] == "stop_requested" && !std::ptr::eq(*e, last))?;
            previous["ts"].as_str().map(str::to_owned)
        })
        .or_else(|| log["meta"]["started"].as_str().map(str::to_owned))
        .or_else(|| {
            events
                .first()
                .and_then(|e| e["ts"].as_str().map(str::to_owned))
        })
}

/// Saves this session observed refused (PostToolUse `save` without
/// `save_accepted`) with `ts >= since`: (reason, instance). The instance is the
/// event's time and tool call, so the same refusal is never said twice and a
/// new one with the same reason is.
fn refused_saves_since(
    prefix: &Path,
    sid: &str,
    since: &str,
    work: Selection<'_>,
) -> Vec<(String, String)> {
    let Ok(log) = session::read(prefix, sid) else {
        return Vec::new();
    };
    let Some(events) = log["events"].as_array() else {
        return Vec::new();
    };
    // A subsequent successful save in this task resolves earlier save failures.
    let after_recovery = events
        .iter()
        .rposition(|e| event_work(e) == Some(work) && e["save_accepted"] == true)
        .map_or(0, |i| i + 1);
    events
        .iter()
        .enumerate()
        .skip(after_recovery)
        .filter(|(_, e)| {
            event_work(e) == Some(work)
                && e["kind"] == "tool"
                && e["save"] == true
                && e["save_accepted"] == false
        })
        .filter(|(_, e)| e["ts"].as_str().is_some_and(|ts| ts >= since))
        .map(|(i, e)| {
            let reason = e["save_refusal_reason"]
                .as_str()
                .unwrap_or("unknown")
                .to_owned();
            // PostToolUse journals request_id, not tool_use_id. Positions are
            // stable and distinguish legacy observations in the same second.
            let instance = e["request_id"]
                .as_str()
                .map(|id| format!("request:{id}"))
                .unwrap_or_else(|| format!("event:{i}"));
            (reason, instance)
        })
        .collect()
}

/// The refusal class a failed save receipt names (`reason_class`, else `reason`),
/// wherever the host put it: a Bash stdout line (not necessarily the last:
/// agents append `echo "exit=$?"`), an MCP result object or content blocks, or
/// a failure string such as Claude Code's `Error: {...}` in `tool_response` or
/// the PostToolUseFailure `error`. `unknown` when none names one. Display only:
/// whether the save was accepted is decided elsewhere.
fn save_refusal_reason(host: &Value, tool: &Value) -> String {
    fn class(value: &Value) -> Option<String> {
        match value {
            Value::Object(object) => {
                for key in ["reason_class", "reason"] {
                    if let Some(found) = object.get(key).and_then(Value::as_str) {
                        return Some(found.split(':').next().unwrap_or(found).to_owned());
                    }
                }
                ["structuredContent", "result", "content", "text"]
                    .iter()
                    .filter_map(|key| object.get(*key))
                    .find_map(class)
            }
            Value::Array(items) => items.iter().find_map(class),
            Value::String(text) => text_class(text),
            _ => None,
        }
    }
    fn text_class(text: &str) -> Option<String> {
        let parse = |candidate: &str| serde_json::from_str::<Value>(candidate.trim()).ok();
        let whole = parse(text).or_else(|| text.find('{').and_then(|i| parse(&text[i..])));
        if let Some(found) = whole.as_ref().filter(|v| !v.is_string()).and_then(class) {
            return Some(found);
        }
        text.lines()
            .rev()
            .filter_map(|line| line.find('{').and_then(|i| parse(&line[i..])))
            .find_map(|parsed| class(&parsed))
    }
    let response = &host["tool_response"];
    let primary = if tool["name"] == "Bash" {
        response["stdout"].as_str().and_then(text_class)
    } else {
        class(response)
    };
    primary
        .or_else(|| host["error"].as_str().and_then(text_class))
        .or_else(|| response["stderr"].as_str().and_then(text_class))
        .unwrap_or_else(|| "unknown".to_owned())
}

#[cfg(test)]
mod refusal_reason_tests {
    use super::save_refusal_reason;
    use serde_json::json;

    const RECEIPT: &str =
        r#"{"reason_class":"installation_upgraded","result":"failed","next":"reconnect_mcp"}"#;

    #[test]
    fn reason_is_found_in_every_host_shape() {
        let mcp = json!({"name": "mcp__cord-memory__memory_save"});
        let bash = json!({"name": "Bash"});
        let cases = [
            (json!({"tool_response": format!("Error: {RECEIPT}")}), &mcp),
            (
                json!({"tool_response": null, "error": format!("Error: {RECEIPT}")}),
                &mcp,
            ),
            (
                json!({"tool_response": [{"type": "text", "text": RECEIPT}]}),
                &mcp,
            ),
            (
                json!({"tool_response": {"content": [{"type": "text", "text": RECEIPT}], "isError": true}}),
                &mcp,
            ),
            (
                json!({"tool_response": {"structuredContent": serde_json::from_str::<serde_json::Value>(RECEIPT).unwrap()}}),
                &mcp,
            ),
            (
                json!({"tool_response": {"stdout": format!("{RECEIPT}\nexit=1\n"), "stderr": ""}}),
                &bash,
            ),
            (
                json!({"tool_response": {"stdout": "", "stderr": ""}, "error": format!("Exit code 1\n{RECEIPT}")}),
                &bash,
            ),
        ];
        for (host, tool) in cases {
            assert_eq!(
                save_refusal_reason(&host, tool),
                "installation_upgraded",
                "{host}"
            );
        }
        assert_eq!(
            save_refusal_reason(&json!({"tool_response": "Error: timeout"}), &mcp),
            "unknown"
        );
    }
}

/// W3: the range a report provided now covers — this session's events after
/// the last provision for this task (any `report_delivered` of the task; a
/// legacy record without `scope` gives an imprecise start), up to now.
fn provision_scope(events: &[Value], work: Selection<'_>, capsule_sha256: &Value) -> Value {
    let last = events
        .iter()
        .rposition(|e| provision_advances(e) && event_work(e) == Some(work));
    let (start, imprecise, previous) = match last {
        Some(i) => (
            i + 1,
            events[i].get("scope").is_none(),
            json!({"report_sha256": events[i]["report_sha256"].as_str().or(events[i]["sha256"].as_str()),
                "at": events[i]["ts"], "channel": events[i]["channel"]}),
        ),
        None => (0, false, Value::Null),
    };
    json!({"start": start, "end": events.len(), "start_imprecise": imprecise,
        "previous": previous, "capsule_sha256": capsule_sha256})
}

/// The report's first paragraph: range, unconfirmed display. The retrieval
/// command needs the report id (the digest of the text that precedes it), so
/// the caller appends it after the digested text.
fn scope_paragraph(scope: &Value, zh: bool) -> String {
    let start = scope["start"].as_u64().unwrap_or(0);
    let end = scope["end"].as_u64().unwrap_or(0);
    let since = match &scope["previous"] {
        Value::Null if zh => "本会话首次提供".to_owned(),
        Value::Null => "first provision in this session".to_owned(),
        prev => {
            let at = prev["at"].as_str().unwrap_or("?");
            let channel = prev["channel"].as_str().unwrap_or("?");
            if zh {
                format!("自上次提供（{at}，{channel}）以来")
            } else {
                format!("since the last provision ({at}, {channel})")
            }
        }
    };
    let imprecise = match (scope["start_imprecise"] == true, zh) {
        (true, true) => "；起点不精确（上次为旧格式记录）",
        (true, false) => "; start imprecise (the previous record is legacy)",
        _ => "",
    };
    if zh {
        format!("范围：本会话事件 {start}–{end}，{since}{imprecise}；其他窗口的进展未纳入；显示未确认。")
    } else {
        format!("Range: this session's events {start}–{end}, {since}{imprecise}; other windows' progress not included; display unconfirmed.")
    }
}

/// F4: each user prompt, verbatim, into the session log (local only; the
/// experience export carries it only in environment mode). Long prompts keep
/// their first 16 KB and say so. Prints nothing: what the user typed is not
/// repeated back as context.
const PROMPT_MAX_BYTES: usize = 16 * 1024;

fn user_prompt(
    prefix: &Path,
    workspace: &str,
    sid: &str,
    event: &Map<String, Value>,
    now: &str,
    reply: &mut Reply,
) {
    let _timing = crate::timing::span("hook.user_prompt");
    if let Err(error) = require_session(prefix, sid, workspace) {
        reply.session_error("user-prompt session", error);
        return;
    }
    let Some(text) = event.get("prompt").and_then(Value::as_str) else {
        reply.error("user-prompt", "host event has no prompt text");
        return;
    };
    let mut end = text.len().min(PROMPT_MAX_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    // A background-task notification the host submits as a prompt is not
    // the user's instruction: it is kept, as its own kind, so it neither
    // asks for another report line nor decides the report's language.
    let kind = if is_host_notification(text) {
        "host_notification"
    } else {
        "prompt"
    };
    let mut record = json!({
        "kind": kind,
        "chars": text.chars().count(),
        "sha256": format!("sha256:{:x}", Sha256::digest(text.as_bytes())),
        "text": &text[..end],
    });
    copy_attribution(&mut record, event);
    if end < text.len() {
        record["truncated"] = json!(true);
    }
    if let Err(error) = session::record(prefix, sid, &record, now) {
        reply.session_error("user-prompt session record", error);
    }
    if kind == "prompt" {
        structure_delivery(prefix, workspace, sid, event, text, now, reply);
    }
}

/// S1: asked once per session while the task has no structure yet.
const STRUCTURE_ASKED: &str = "structure_first_asked";
/// The structure state (revision plus the recorded checks' applicability)
/// this session last received; cleared before a compaction, so the context
/// that lost it gets it again.
const STRUCTURE_DELIVERED: &str = "structure_delivered_revision";
// A project revision is independent of structure/experience changes. This is
// only a session delivery cursor, never project authority or adoption.
const PROJECT_DELIVERED: &str = "project_delivered_version";
/// W7-c: fingerprints of the unknown groups this context last received;
/// cleared before a compaction like the structure cursor.
const UNKNOWN_DELIVERED: &str = "unknown_groups_delivered";

/// W7-c: group-level unknown delivery is enabled only for a host whose
/// compaction signal is observed (Claude Code PreCompact). Elsewhere the
/// earlier rule stays: any unknown change re-delivers the whole view, so a
/// context that lost it is never treated as having it.
fn unknown_dedupe_enabled() -> bool {
    std::env::var("CORD_PLG_HOST").as_deref() == Ok("claude-code")
}

/// The selected task's structure. `Ok(None)`: not a Git workspace, or no
/// task here; a read that failed is an error, never "no structure".
fn current_structure(
    prefix: &Path,
    workspace: &str,
    work: Selection<'_>,
) -> Result<Option<Value>, String> {
    let Some(scope) = crate::git_basis::scope_fast(Path::new(workspace))? else {
        return Ok(None);
    };
    crate::checkpoint_store::selected_structure(prefix, scope.stable(), work)
}

/// Where an edit target lies relative to the workspace top.
enum EditTarget {
    Inside(String),
    Outside,
    /// The path cannot be resolved reliably (a `..` below a missing
    /// directory, a name that is not text): it may or may not be inside.
    Unresolvable,
}

/// The supported edit tool and the target it names, or None for any other
/// call. Only these tools are guarded before they run.
fn edit_call(event: &Map<String, Value>) -> Option<(&str, Value, String)> {
    let name = event.get("tool_name").and_then(Value::as_str)?;
    if !matches!(name, "Edit" | "Write" | "MultiEdit" | "NotebookEdit") {
        return None;
    }
    let input = event.get("tool_input").cloned().unwrap_or(Value::Null);
    let target = input["file_path"]
        .as_str()
        .or(input["notebook_path"].as_str())?
        .to_owned();
    Some((name, input, target))
}

fn edit_target(workspace: &str, target: &str) -> EditTarget {
    let top = Path::new(workspace);
    let path = Path::new(target);
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        top.join(path)
    };
    // The file, and directories above it, may not exist yet: resolve the
    // nearest existing ancestor and keep the rest (no `..` in the rest).
    let resolved = absolute.canonicalize().ok().or_else(|| {
        let mut rest = Vec::new();
        let mut base = absolute.as_path();
        loop {
            if let Ok(real) = base.canonicalize() {
                let tail: PathBuf = rest.iter().rev().collect();
                return Some(real.join(tail));
            }
            let name = base.file_name()?;
            if name == ".." {
                return None;
            }
            rest.push(name.to_owned());
            base = base.parent()?;
        }
    });
    let Some(resolved) = resolved else {
        return EditTarget::Unresolvable;
    };
    let top = top.canonicalize().unwrap_or_else(|_| top.to_path_buf());
    match resolved.strip_prefix(&top) {
        Ok(relative) => match relative.to_str() {
            Some(relative) => EditTarget::Inside(relative.to_owned()),
            None => EditTarget::Unresolvable,
        },
        Err(_) => EditTarget::Outside,
    }
}

/// The boundaries that apply to an edit cannot be verified: pause this edit.
/// It is not a user boundary and names no relation; the cause is reported
/// as a hook error, and nothing about the task or its relations changes.
fn policy_unavailable(reply: &mut Reply, code: &str, detail: &str) {
    let remedy = if code.starts_with("work_id_") {
        "The requested task could not be selected; check its id and select a valid task explicitly, then retry."
    } else if code.starts_with("task_binding_") {
        "The task this session was bound to has ended, been replaced or cannot be read; select a task explicitly, then retry."
    } else {
        "Check Cord read-only with `cord-plg doctor`; once the task data is readable again, retry."
    };
    policy_paused(reply, code, detail, remedy);
}

fn policy_paused(reply: &mut Reply, code: &str, detail: &str, remedy: &str) {
    reply.error("pre-tool policy", format!("{code}: {detail}"));
    reply.output = json!({"hookSpecificOutput": {"hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": format!(
            "Cord could not verify the task boundaries that apply to this edit (pre_tool_policy_unavailable:{code}), so this edit was paused. This is not a boundary set by the user. {remedy}")}});
}

/// Same output/error protocol for an edit rejected before workspace routing.
pub fn unavailable_edit_reply(prefix: &Path, code: &str, now: &str) -> Value {
    let mut reply = Reply::new();
    policy_unavailable(
        &mut reply,
        code,
        "edit routing could not verify the applicable task",
    );
    finish(prefix, "pre-tool", now, reply)
}

/// PF08/PF05: the session's task binding is stale or unreadable. Pause a
/// supported edit inside this workspace; another task's boundaries are never
/// borrowed for it, and an edit outside the workspace is not this task's.
fn pre_tool_binding_unusable(
    prefix: &Path,
    workspace: &str,
    event: &Map<String, Value>,
    reason: &str,
    reply: &mut Reply,
) {
    let Some((_, _, target)) = edit_call(event) else {
        return;
    };
    if !matches!(edit_target(workspace, &target), EditTarget::Outside) {
        let registered = event
            .get("session_id")
            .and_then(Value::as_str)
            .filter(|_| reason == BINDING_REGISTERED)
            .and_then(|sid| hook_state::load(prefix, sid).ok())
            .and_then(|state| {
                state.as_value()[TASK_BINDING]["work_id"].as_str().map(|id| {
                    format!("The default task this session was bound to is now the registered repository task {id}. {} Then retry.", reselect_step(false, workspace, id))
                })
            });
        let detail = "task binding is not usable";
        match registered {
            Some(remedy) => policy_paused(reply, reason, detail, &remedy),
            None => policy_unavailable(reply, reason, detail),
        }
    }
}

/// S1 (system contract v0.3 §12): with the user's new instruction, before the
/// model decides (read in this same request), Cord delivers the structure in
/// force and asks for a change set only if the instruction changes it. While
/// the task has none, it asks once per session to register what the
/// instruction states. Every delivery is recorded, with its revision.
fn structure_delivery(
    prefix: &Path,
    workspace: &str,
    sid: &str,
    event: &Map<String, Value>,
    text: &str,
    now: &str,
    reply: &mut Reply,
) {
    let _timing = crate::timing::span("hook.structure_delivery");
    let work = selected_work(event);
    let zh = crate::task_report::speaks_chinese(text);
    let t = |a: &str, b: &str| if zh { a.to_owned() } else { b.to_owned() };
    // One light read of the selected capsule supplies its structure, recorded
    // checks and project reference (a selected task without a structure is
    // `Some(null)`; no task is `None`).
    let Ok(Some(scope)) = crate::git_basis::scope_fast(Path::new(workspace)) else {
        return;
    };
    let read = || -> Result<Option<Value>, String> {
        let capsule =
            crate::checkpoint_store::selected_capsule_light(prefix, scope.stable(), work)?;
        if capsule.is_none() && matches!(work, Selection::Default) {
            let fence = crate::checkpoint_store::repo_task::resolver::default_fence;
            if fence(prefix, scope.stable())?.is_some() {
                return Err("task_registered".to_owned());
            }
        }
        Ok(capsule)
    };
    // A failed read or a registered default is not a task without structure.
    let Ok(capsule) = read() else {
        return;
    };
    let structure = capsule
        .as_ref()
        .map(|c| c.get("structure").cloned().unwrap_or(Value::Null));
    // P1: the shared project goal and this task's adoption, delivered with the
    // structure and again when the project version or adoption changes.
    let project = capsule
        .as_ref()
        .map(|c| crate::checkpoint_store::project::resolve(prefix, c))
        .filter(|p| p["status"] != "unlinked");
    let project_text = project.as_ref().map(|p| project_delivery_text(p, zh));
    let project_key = project.as_ref().map_or(String::new(), |p| {
        format!(
            "|project:{}:{}:{}",
            p["status"].as_str().unwrap_or(""),
            p["digest"].as_str().unwrap_or(""),
            p["adopted_digest"].as_str().unwrap_or("")
        )
    });
    // An instruction that belongs to no task (an explicit task id that does
    // not exist) gets nothing: there is no task to register a structure for,
    // and the prompt stays the only unassigned fact.
    if event.get("attribution").and_then(Value::as_str) == Some("unassigned")
        || (structure.is_none() && matches!(work, Selection::Work(_)))
    {
        return;
    }
    // D2: the resources the relations hold on, compared now; read once per
    // delivery, part of the delivered state (a resource that changes again
    // is a change worth delivering although the revision did not move).
    let review = structure.as_ref().map(|s| {
        crate::task_structure::review(
            s,
            &crate::resource_basis::Observer::new(Path::new(workspace)),
        )
    });
    let now_identity = crate::git_basis::identity(Path::new(workspace)).ok();
    let confirm_task =
        crate::work_selection::TaskContext::select(prefix, Path::new(workspace), work.id())
            .ok()
            .map(|c| crate::task_structure::TaskIdentity {
                work_id: c.work_id,
                generation: c.generation,
            });
    let (view, selected) = match structure.as_ref().and_then(|s| {
        crate::task_structure::decision_view_selected(
            s,
            review.as_ref(),
            now_identity.as_ref(),
            false,
            zh,
            1500,
            work.id(),
            confirm_task.as_ref(),
        )
    }) {
        Some((text, ids)) => (Some(text), ids),
        None => (None, Vec::new()),
    };
    // D2 (codex §33.7): why this delivery said what it said travels with it.
    let undeclared = structure
        .as_ref()
        .map(|s| crate::task_structure::undeclared_moved(s, now_identity.as_ref(), false))
        .unwrap_or_default();
    let dedupe = unknown_dedupe_enabled();
    let groups = structure
        .as_ref()
        .map(|s| {
            crate::task_structure::unknown_groups(
                s,
                review.as_ref(),
                &undeclared,
                confirm_task
                    .as_ref()
                    .map_or(work.id().unwrap_or("default"), |t| t.work_id.as_str()),
                confirm_task.as_ref().and_then(|t| t.generation.as_deref()),
            )
        })
        .unwrap_or_default();
    let mut incremental: Option<String> = None;
    let mut incremental_groups: Vec<Value> = Vec::new();
    let mut recovered_relations: Vec<String> = Vec::new();
    let state_sid = scoped_hook_state(sid, event);
    let Some(mut state) = load_state(prefix, &state_sid, reply) else {
        return;
    };
    let project_new =
        project_text.is_some() && state.as_value()[PROJECT_DELIVERED] != json!(project_key);
    let mut structure_sent = false;
    let (structure_text, revision) = match (view, structure.as_ref()) {
        (Some(view), Some(s)) => {
            // Step 4d: recorded checks travel with the structure, each judged
            // against the code now (read only when a delivery happens).
            let now_basis = crate::git_basis::identity(Path::new(workspace)).ok();
            let experience = capsule
                .as_ref()
                .and_then(|c| c.get("experience").cloned())
                .filter(|e| !e.is_null());
            let experience_text = experience
                .as_ref()
                .and_then(|e| crate::task_structure::experience_view(e, now_basis.as_ref(), zh))
                .map(|e| format!("\n{e}"))
                .unwrap_or_default();
            let view = format!("{view}{experience_text}");
            let revision = s["revision"].as_u64().unwrap_or(0);
            // Delivered once per state per context. The state is the structure
            // revision plus what the recorded checks say against the code now
            // (codex #342 F2): an edit that turns a check stale, or a new
            // result, is a change worth delivering although the revision did
            // not move. No change and no lost context means no repeated text.
            let mut key = Sha256::new();
            key.update(revision.to_string());
            for item in experience
                .as_ref()
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                key.update(format!(
                    "|{}|{}|{}",
                    item["command"].as_str().unwrap_or(""),
                    item["result"].as_str().unwrap_or(""),
                    crate::task_structure::applicability(item, now_basis.as_ref())
                ));
            }
            // W7-c: where group delivery is enabled, unknowns travel as
            // groups (below) and no longer re-send the whole view; every
            // other change (revision, recorded checks, project) still does.
            if !dedupe {
                if let Some(review) = review.as_ref() {
                    key.update(crate::task_structure::review_key(review));
                }
                // codex §35.3: a relation turning unknown (or ceasing to be) is a
                // state change worth one delivery.
                key.update(format!("|undeclared:{}", undeclared.join(",")));
            }
            let key = format!("{revision}:{:x}", key.finalize());
            let structure_new = state.as_value()[STRUCTURE_DELIVERED] != json!(key);
            // W7-c: what this context holds, per member: (group fingerprint,
            // relation) sent as text. An older cursor (bare fingerprints or
            // whole groups) is read member by member where it can be.
            let mut held: Vec<(String, String)> = Vec::new();
            for v in state.as_value()[UNKNOWN_DELIVERED]
                .as_array()
                .into_iter()
                .flatten()
            {
                let Some(f) = v["fingerprint"].as_str() else {
                    continue;
                };
                if let Some(r) = v["relation"].as_str() {
                    held.push((f.to_owned(), r.to_owned()));
                }
                for r in v["relations"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    held.push((f.to_owned(), r.to_owned()));
                }
            }
            let current: Vec<(String, String)> = groups
                .iter()
                .flat_map(|g| {
                    let f = g["fingerprint"].as_str().unwrap_or("").to_owned();
                    g["relations"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .filter_map(move |r| r.as_str().map(|r| (f.clone(), r.to_owned())))
                })
                .collect();
            let member = |f: &str, r: &str| json!({"fingerprint": f, "relation": r});
            let mut next_held: Vec<Value> = Vec::new();
            if dedupe && !structure_new {
                let fresh: Vec<(&Value, String)> = groups
                    .iter()
                    .flat_map(|g| {
                        g["relations"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .filter(|r| {
                                !held
                                    .iter()
                                    .any(|(f, h)| g["fingerprint"] == json!(f) && h == r)
                            })
                            .map(move |r| (g, r.to_owned()))
                            .collect::<Vec<_>>()
                    })
                    .collect();
                // A reason that went away: relations held under a group that
                // is gone and that no current group holds.
                let mut recovered: Vec<String> = held
                    .iter()
                    .filter(|(f, _)| !current.iter().any(|(c, _)| c == f))
                    .map(|(_, r)| r.clone())
                    .filter(|r| !current.iter().any(|(_, c)| c == r))
                    .collect();
                recovered.sort();
                recovered.dedup();
                // Still held: current members already sent.
                next_held.extend(
                    held.iter()
                        .filter(|m| current.contains(m))
                        .map(|(f, r)| member(f, r)),
                );
                if !fresh.is_empty() || !recovered.is_empty() {
                    let lines = crate::task_structure::relation_lines(
                        s,
                        review.as_ref(),
                        now_identity.as_ref(),
                        zh,
                        confirm_task.as_ref(),
                    );
                    let (text, sent) = crate::task_structure::unknown_notice(
                        &lines,
                        &fresh,
                        &recovered,
                        revision,
                        1500,
                        work.id(),
                        zh,
                    );
                    for (f, r) in &sent.members {
                        next_held.push(member(f, r));
                    }
                    // A recovery not said stays held under its gone group, so
                    // the next instruction says it.
                    for (f, r) in held.iter().filter(|(f, r)| {
                        !current.iter().any(|(c, _)| c == f)
                            && recovered.contains(r)
                            && !sent.recovered.contains(r)
                    }) {
                        next_held.push(member(f, r));
                    }
                    incremental_groups = groups
                        .iter()
                        .filter_map(|g| {
                            let ids: Vec<&String> = sent
                                .members
                                .iter()
                                .filter(|(f, _)| g["fingerprint"] == json!(f))
                                .map(|(_, r)| r)
                                .collect();
                            (!ids.is_empty()).then(|| {
                                json!({"fingerprint": g["fingerprint"], "cause": g["cause"], "relations": ids})
                            })
                        })
                        .collect();
                    if !text.is_empty() {
                        incremental = Some(text);
                        recovered_relations = sent.recovered.clone();
                    }
                }
            } else if dedupe {
                // The whole view: a member is held only when the renderer
                // selected that relation's own line (an id merely mentioned in
                // another line, or a line the budget dropped, is not held).
                next_held.extend(
                    current
                        .iter()
                        .filter(|(_, r)| selected.contains(r))
                        .map(|(f, r)| member(f, r)),
                );
            }
            if dedupe {
                state.set_value(UNKNOWN_DELIVERED, json!(next_held));
            }
            if !structure_new && !project_new && incremental.is_none() {
                if dedupe {
                    save_state(prefix, &state_sid, Some(&mut state), reply);
                }
                return;
            }
            if structure_new {
                state.set_value(STRUCTURE_DELIVERED, json!(key));
                structure_sent = true;
            }
            let ask = if zh {
                format!("如果这条指令新增、收窄或撤销了上面某一条，就在下一次 memory_save 里带上 structure_delta（read_revision {revision}），并引用用户原话作为 quote；替换某一条就在同一组里 revoke 它的 id 再 add 新的；FYI 或建议记为 kind suggestion，不覆盖上面的要求和边界。没有改变就什么都不用交。")
            } else {
                format!("If this instruction adds, narrows or revokes any of these, send structure_delta (read_revision {revision}) in your next memory_save, quoting the user's exact words; to replace one, revoke its id and add the new one in the same set; an FYI or suggestion is kind suggestion and does not override the above. If it changes nothing here, send nothing.")
            };
            (
                if structure_new {
                    format!("{view}\n{ask}")
                } else {
                    incremental.clone().unwrap_or_default()
                },
                revision,
            )
        }
        _ => {
            // The registration ask is once per session; project changes do
            // not re-ask and adding a structure does not repeat the project.
            let ask_new = state.as_value()[STRUCTURE_ASKED] != true;
            if !project_new && !ask_new {
                return;
            }
            state.set_value(STRUCTURE_ASKED, Value::Bool(true));
            let ask = if ask_new {
                t(
                    "Cord：这个任务还没有结构。如果这条指令写明了要求或边界（例如某些文件不能改），在下一次 memory_save 里用 structure_delta（read_revision 0）登记一次，每条都引用用户原话作为 quote；关于文件的边界，用 kind boundary 并写相对路径 paths。若已核实某条要求依赖工作区文件，在该要求的 depends_on 里填入相对路径；不确定就省略这个字段。",
                    "Cord: this task has no structure yet. If this instruction states requirements or boundaries (e.g. files that must stay unchanged), register them once in your next memory_save as structure_delta (read_revision 0), each quoting the user's exact words; a boundary on files is kind boundary with relative paths. If you verified that a requirement depends on a workspace file, include its relative path in that requirement's depends_on. Omit the field if unsure.",
                )
            } else {
                String::new()
            };
            (ask, 0)
        }
    };
    let mut parts = Vec::new();
    if project_new {
        if let Some(text) = project_text {
            parts.push(text);
        }
        state.set_value(PROJECT_DELIVERED, json!(project_key));
    }
    if !structure_text.is_empty() {
        parts.push(structure_text);
    }
    let context = parts.join("\n");
    let mut delivered = json!({"kind": "structure_delivered", "channel": "user_prompt",
        "revision": revision, "bytes": context.len()});
    if let Some(review) = review.as_ref().filter(|r| {
        (structure_sent || !incremental_groups.is_empty())
            && r["relations"].as_object().is_some_and(|m| !m.is_empty())
    }) {
        delivered["review"] = review["relations"].clone();
    }
    if (structure_sent || !incremental_groups.is_empty()) && !undeclared.is_empty() {
        delivered["dependencies_undeclared"] = json!(undeclared);
    }
    if dedupe && (structure_sent || incremental.is_some()) {
        // W7-c: which unknown groups this delivery carried (no text): for a
        // whole view the members it shows, for a notice those it sent.
        let shown: Vec<Value> = groups
            .iter()
            .filter_map(|g| {
                let ids: Vec<Value> = state.as_value()[UNKNOWN_DELIVERED]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|e| e["fingerprint"] == g["fingerprint"])
                    .map(|e| e["relation"].clone())
                    .collect();
                (!ids.is_empty()).then(|| json!({"fingerprint": g["fingerprint"], "cause": g["cause"], "relations": ids}))
            })
            .collect();
        let carried = if structure_sent {
            &shown
        } else {
            &incremental_groups
        };
        delivered["unknown_groups"] = json!({
            "rule": crate::task_structure::UNKNOWN_GROUP_RULE,
            "mode": if structure_sent { "full" } else { "incremental" },
            "recovered": recovered_relations,
            "groups": carried.iter().map(|g| json!({"fingerprint": g["fingerprint"],
                "cause": g["cause"], "relations": g["relations"]})).collect::<Vec<_>>(),
        });
    }
    // P1: which project version and adoption this delivery carried (no text).
    if let Some(p) = project.as_ref().filter(|_| project_new) {
        delivered["project"] = crate::checkpoint_store::project::version_of(p);
    }
    copy_attribution(&mut delivered, event);
    // W7-c (S1): the cursor moves only after the delivery is recorded; a
    // failed record keeps this context eligible to receive it again.
    match session::record(prefix, sid, &delivered, now) {
        Ok(_) => save_state(prefix, &state_sid, Some(&mut state), reply),
        Err(error) => reply.session_error("structure delivery record", error),
    }
    reply.output = json!({"hookSpecificOutput": {"hookEventName": "UserPromptSubmit",
        "additionalContext": context}});
}

/// P1: the project goal for a decision, with its version and this task's
/// adoption; the task objective is not restated as the project goal.
fn project_delivery_text(p: &Value, zh: bool) -> String {
    let id = p["project_id"].as_str().unwrap_or("");
    let goal = p["goal_text"].as_str().unwrap_or("");
    match (p["status"].as_str().unwrap_or(""), zh) {
        ("current", true) => format!(
            "Cord 项目总目标（用户确认，{id} 第 {} 版；本任务已采用）：\n- {goal}\n任务自己的目标只是其中一部分，不等于项目总目标。",
            p["revision"]
        ),
        ("current", false) => format!(
            "Cord project goal (confirmed by the user, {id} r{}; this task adopted it):\n- {goal}\nThe task's own objective is a part of it, not the project goal.",
            p["revision"]
        ),
        ("needs_review", true) => format!(
            "Cord 项目总目标已改版（{id}：现为第 {} 版，本任务采用的是第 {} 版，待核对）：\n- {goal}\n先核对新目标。要采用，就在 memory_save 里带 project_ref {{\"project_id\":\"{id}\",\"adopted_revision\":{},\"adopted_digest\":\"{}\"}}；不带则沿用旧采用，状态仍是待核对。Cord 不会替你采用。",
            p["revision"], p["adopted_revision"], p["revision"], p["digest"].as_str().unwrap_or("")
        ),
        ("needs_review", false) => format!(
            "Cord project goal changed ({id}: now r{}, this task adopted r{}; needs review):\n- {goal}\nReview it first. To adopt it, memory_save project_ref {{\"project_id\":\"{id}\",\"adopted_revision\":{},\"adopted_digest\":\"{}\"}}; without it the old adoption stays, still needs review. Cord does not adopt it for you.",
            p["revision"], p["adopted_revision"], p["revision"], p["digest"].as_str().unwrap_or("")
        ),
        (_, true) => format!(
            "Cord：本任务引用的项目目标现在读不到（{}）；任务目标不能当作项目总目标。",
            p["reason"].as_str().unwrap_or("unknown")
        ),
        (_, false) => format!(
            "Cord: this task's project goal cannot be read now ({}); the task objective is not the project goal.",
            p["reason"].as_str().unwrap_or("unknown")
        ),
    }
}

/// S1: before an edit tool runs, an edit under a boundary the user set in
/// their own words is refused (the tool call does not run; the model plans
/// again with the reason). Only that: no context is added for later reading,
/// and no other tool is held.
fn pre_tool(
    prefix: &Path,
    workspace: &str,
    sid: Option<&str>,
    event: &Map<String, Value>,
    now: &str,
    reply: &mut Reply,
) {
    // `sid` is None when this session's log could not be admitted: the
    // decision is still made from the task's own state, never recorded into
    // a log that failed admission (PF03/PF07).
    let record = |reply: &mut Reply, context: &str, value: &Value| match sid {
        Some(sid) => {
            if let Err(error) = session::record(prefix, sid, value, now) {
                reply.session_error(context, error);
            }
        }
        None => reply.error(context, "not recorded: session log admission failed"),
    };
    let Some((name, input, target)) = edit_call(event) else {
        return;
    };
    let relative = match edit_target(workspace, &target) {
        EditTarget::Outside => return,
        EditTarget::Inside(relative) => Some(relative),
        EditTarget::Unresolvable => None,
    };
    let structure = match current_structure(prefix, workspace, selected_work(event)) {
        Ok(Some(structure)) => structure,
        Ok(None) => return,
        Err(error) => return policy_unavailable(reply, "structure_unreadable", &error),
    };
    let Some(relative) = relative else {
        // PF14: a target that cannot be placed is not "outside"; it matters
        // only when this task has a path boundary it could fall under.
        if !crate::task_structure::boundaries(&structure).is_empty()
            || !crate::task_structure::proposed_path_boundaries(&structure).is_empty()
        {
            policy_unavailable(reply, "target_unresolvable", &target);
        }
        return;
    };
    let relative = relative.as_str();
    for (id, paths, text, quote) in crate::task_structure::boundaries(&structure) {
        if paths
            .iter()
            .any(|b| crate::task_structure::path_under(relative, b))
        {
            // New mappings explain the verified action and its exact range.
            // Legacy accepted relations have no mapping: do not invent one.
            let mapping = structure["relations"]
                .as_array()
                .and_then(|relations| relations.iter().find(|r| r["id"] == id))
                .and_then(|r| r.get("mapping"))
                .filter(|m| m["status"] == "verified");
            let mapped = mapping.map(|m| {
                let registered: Vec<&str> = m["paths"].as_array().into_iter().flatten()
                    .filter_map(Value::as_str).collect();
                let omitted: Vec<&str> = m["clause_paths"].as_array().into_iter().flatten()
                    .filter_map(Value::as_str).filter(|p| !registered.contains(p)).collect();
                let partial = if m["partial"] == true {
                    format!(" Partial mapping: paths in the user's clause not registered by this relation: {}.", omitted.join(", "))
                } else { String::new() };
                format!(" Verified action: {}; registered paths: {}.{}",
                    m["action"].as_str().unwrap_or("unknown"), registered.join(", "), partial)
            }).unwrap_or_default();
            let reason = format!(
                "Cord: {relative} is under boundary [{id}] {text}{}.{mapped} The edit was not made. To lift it, the user must send a separate message containing only \"lift {id}\" (no conditions or other text); record it with structure_delta revoke.",
                quote.map(|q| format!(" (user: \"{q}\")")).unwrap_or_default()
            );
            let mut blocked = json!({"kind": "boundary_blocked", "relation": id,
                "path": relative, "tool": name});
            copy_attribution(&mut blocked, event);
            record(reply, "boundary record", &blocked);
            reply.output = json!({"hookSpecificOutput": {"hookEventName": "PreToolUse",
                "permissionDecision": "deny", "permissionDecisionReason": reason}});
            return;
        }
    }
    // W5 step 3: an edit under boundaries that are only proposed is asked
    // about before it runs. Only where the host was declared, explicitly, as
    // one that supports asking (Claude Code); never inferred from a default,
    // the payload or the tool name. Allowing once changes no relation.
    if std::env::var("CORD_PLG_HOST").ok().as_deref() != Some("claude-code") {
        return;
    }
    let hits: Vec<_> = crate::task_structure::proposed_path_boundaries(&structure)
        .into_iter()
        .filter(|(_, paths, ..)| {
            paths
                .iter()
                .any(|b| crate::task_structure::path_under(relative, b))
        })
        .collect();
    if hits.is_empty() {
        return;
    }
    // W5 step 4: the exact confirm command, from the same snapshot, where the
    // proposal's own text states an unconditional prohibition on its paths.
    let task = crate::work_selection::TaskContext::select(
        prefix,
        Path::new(workspace),
        selected_work(event).id(),
    )
    .ok()
    .map(|c| crate::task_structure::TaskIdentity {
        work_id: c.work_id,
        generation: c.generation,
    });
    let listed: Vec<String> = hits
        .iter()
        .map(|(id, _, text, quote, source, reason)| {
            let origin = if source == "user" {
                format!(
                    "the user's words, mapping not verified ({})",
                    reason.as_deref().unwrap_or("unknown")
                )
            } else {
                "agent proposal, source not verified".to_owned()
            };
            let how = crate::task_structure::confirm_line(&structure, task.as_ref(), id, false);
            // W5 §70: each proposal names its own way out. What the user's
            // words set only the user removes; the agent's own reading the
            // agent may withdraw. One sentence for a mixed set would tell
            // the agent that all of them are its to withdraw.
            let way_out = if source == "user" {
                let requested = structure["relations"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|r| r["id"] == id.as_str())
                    .is_some_and(|r| r["revoke_proposed"].is_object());
                format!(
                    "Only the user removes it: a separate message containing only \"lift {id}\".{}",
                    if requested {
                        " The agent asked to withdraw it; it was not withdrawn."
                    } else {
                        ""
                    }
                )
            } else {
                "The agent may withdraw this proposal of its own with structure_delta retract."
                    .to_owned()
            };
            format!(
                "[{id}] {text} ({origin}{}){how}. {way_out}",
                quote
                    .as_ref()
                    .map(|q| format!("; quoted: \"{q}\""))
                    .unwrap_or_default()
            )
        })
        .collect();
    // The edit waits for the user's answer: nothing here says it was allowed.
    let reason = format!(
        "Cord: {relative} is under proposed boundar{} not in force: {} The edit has not been made. If the user allows it, that allows this one edit only: no proposal is confirmed or changed, and the next related edit asks again.",
        if hits.len() == 1 { "y" } else { "ies" },
        listed.join(" ")
    );
    let ids: Vec<&str> = hits.iter().map(|h| h.0.as_str()).collect();
    let mut prompted = json!({"kind": "boundary_prompted", "route": "pre_ask",
        "relations": ids, "path": relative, "tool": name,
        "structure_revision": structure["revision"],
        "sources": hits.iter().map(|h| h.4.clone()).collect::<Vec<_>>(),
        "mapping_reasons": hits.iter().map(|h| h.5.clone()).collect::<Vec<_>>(),
        "rule": crate::boundary_map::RULE});
    // The log already scopes by session. Namespace the instance by task,
    // including the default generation, and compare the complete tool input.
    // A changed payload is a record conflict, never an idempotent replay;
    // it must not suppress the freshly evaluated permission decision.
    let task = event
        .get("task_id")
        .or_else(|| event.get("work_id"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty());
    match (
        event
            .get("tool_use_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty()),
        task,
    ) {
        (Some(id), Some(task)) => {
            prompted["tool_use_id"] = json!(id);
            prompted["request_id"] = json!(format!(
                "boundary-prompt:{:x}",
                sha2::Sha256::digest(json!([workspace, task, id]).to_string().as_bytes())
            ));
            prompted["request_sha256"] = json!(format!(
                "sha256:{:x}",
                sha2::Sha256::digest(
                    json!([task, ids, relative, name, input, structure["revision"]])
                        .to_string()
                        .as_bytes()
                )
            ));
        }
        _ => prompted["dedupe"] = json!("unavailable"),
    }
    copy_attribution(&mut prompted, event);
    record(reply, "boundary prompt record", &prompted);
    reply.output = json!({"hookSpecificOutput": {"hookEventName": "PreToolUse",
        "permissionDecision": "ask", "permissionDecisionReason": reason}});
}

/// Claude Code submits a background-task event as a prompt that starts with
/// `<task-notification>`; the user did not write it.
fn is_host_notification(text: &str) -> bool {
    crate::prompt_source::classify("prompt", text, false).class
        == crate::prompt_source::Class::HostNotification
}

fn pre_compact<F>(
    prefix: &Path,
    workspace: &str,
    sid: &str,
    event: &Map<String, Value>,
    now: &str,
    auto: &mut F,
    reply: &mut Reply,
) where
    F: FnMut(Option<&str>, &str, Fold) -> Result<Value, String>,
{
    let _timing = crate::timing::span("hook.pre_compact");
    if let Err(error) = require_session(prefix, sid, workspace) {
        reply.session_error("pre-compact session", error);
        return;
    }
    let trigger = event.get("trigger").cloned().unwrap_or(Value::Null);
    let mut record = json!({"kind":"compact","trigger":trigger});
    copy_attribution(&mut record, event);
    if let Err(error) = session::record(prefix, sid, &record, now) {
        reply.session_error("pre-compact session record", error);
    }
    let state_sid = scoped_hook_state(sid, event);
    let mut state = load_state(prefix, &state_sid, reply);
    // The compacted context loses the delivered structure, cumulative cost
    // view and budget: deliver them again.
    if let Some(current) = state.as_mut() {
        current.set_value(STRUCTURE_DELIVERED, Value::Null);
        current.set_value(PROJECT_DELIVERED, Value::Null);
        current.set_value(UNKNOWN_DELIVERED, Value::Null);
        current.set_value(COST_DELIVERED, Value::Null);
        current.set_value(BUDGET_DELIVERED, Value::Null);
    }
    let calls = state
        .as_ref()
        .and_then(|current| current.count("since_agent_save").ok());
    let note = calls.map_or_else(
        || "before compaction, hook state unavailable".into(),
        |value| format!("before compaction, {value} tool calls since the last agent save"),
    );
    match invoke_auto(auto, Some(sid), &note) {
        Ok(digest) => {
            reply.saved(Some(sid), digest);
            if let Some(current) = state.as_mut() {
                if let Err(error) = current.increment("auto_saves") {
                    reply.error("pre-compact auto-save counter", error);
                    state = None;
                }
            }
            reply.output = json!("cord-plg: the transcript is being compacted; the tool auto-saved facts. After compaction, memory_start returns the continuation — call memory_save with what changed before you rely on the summary.");
        }
        Err(error) => {
            reply.session_error("pre-compact auto-save", error);
            reply.output = json!("cord-plg: the transcript is being compacted, but automatic fact saving failed. After compaction, call memory_start and memory_save before relying on the summary.");
        }
    }
    save_state(prefix, &state_sid, state.as_mut(), reply);
}

#[allow(clippy::too_many_arguments)]
fn session_start<F>(
    prefix: &Path,
    workspace: &str,
    sid: &str,
    event: &Map<String, Value>,
    now: &str,
    host: &str,
    auto: &mut F,
    reply: &mut Reply,
) where
    F: FnMut(Option<&str>, &str, Fold) -> Result<Value, String>,
{
    let _timing = crate::timing::span("hook.session_start");
    let started = std::time::Instant::now();
    match session::read_admission(prefix, sid) {
        Ok(Some(existing)) => {
            if let Err(error) = validate_session_parts(
                &existing.meta,
                existing.first_event.as_ref(),
                sid,
                workspace,
            ) {
                reply.session_error("session-start existing session", error);
                return;
            }
        }
        Ok(_) => {}
        Err(error) => {
            reply.session_error("session-start existing session", error);
            return;
        }
    }
    let source = match optional_string(event, "source") {
        Ok(value) => value,
        Err(error) => {
            reply.error("session-start event", error);
            return;
        }
    };
    let created = match session::open_with_creation(prefix, sid, workspace, host, source, now) {
        Ok((_, created)) => created,
        Err(error) => {
            reply.session_error("session-start open", error);
            return;
        }
    };
    if let Err(error) = require_session(prefix, sid, workspace) {
        reply.session_error("session-start opened session", error);
        return;
    }
    // The workspace as this window opened it, before recovering other
    // sessions: a host that cancels a slow start then still has it.
    if created && matches!(source, None | Some("startup") | Some("clear")) {
        record_open_basis(prefix, workspace, sid, reply);
    }

    if event.contains_key("work_id") || event.contains_key("attribution_error") {
        let mut selected = json!({"kind":"work_selected"});
        copy_attribution(&mut selected, event);
        if let Err(error) = session::record(prefix, sid, &selected, now) {
            reply.session_error("task selection observation", error);
        }
    }
    let budget = session::RecoveryBudget::new(started, RECOVERY_BUDGET, sid);
    let sweep = if event.contains_key("attribution_error") {
        Ok(session::Swept {
            marked: Vec::new(),
            busy: Vec::new(),
            cut: false,
        })
    } else {
        session::sweep_within(prefix, workspace, sid, now, selected_work(event), &budget)
    };
    // Another workspace's busy session is not this window's to report.
    let left_unchecked = |busy: &[String], cut: bool| {
        cut || busy
            .iter()
            .any(|name| session::in_workspace(prefix, workspace, name))
    };
    let marked = match sweep {
        Ok(swept) => {
            reply.recovery_left.unchecked = left_unchecked(&swept.busy, swept.cut);
            swept.marked
        }
        Err(error) => {
            reply.recovery_left.unchecked = left_unchecked(&error.busy, error.cut);
            reply.session_error("session-start sweep", error.message);
            error.marked
        }
    };

    let mut killed_noticed = Vec::new();
    let mut ended_pending = Vec::new();
    let rules = if marked.is_empty() {
        Some((Vec::new(), String::new()))
    } else {
        match load_rules_for(prefix, Path::new(workspace), None) {
            Ok(rules) => Some(rules),
            Err(error) => {
                reply.error("session-start verifier", error);
                None
            }
        }
    };
    for (index, killed) in marked.iter().enumerate() {
        if budget.spent() {
            reply.recovery_left.unchecked = true;
            break;
        }
        let Some((rules, digest)) = rules.as_ref() else {
            reply.fold_failure(killed, "verifier grammar unavailable");
            continue;
        };
        let killed_session = match session::read_admission_now(prefix, killed) {
            Ok(Some(value)) => value,
            Ok(None) => {
                reply.fold_failure(killed, "session missing");
                continue;
            }
            Err(error) if session::is_lock_busy(&error) => {
                reply.recovery_left.unchecked = true;
                continue;
            }
            Err(error) => {
                reply.mark_session_timeout("session-start fold", &error);
                reply.fold_failure(killed, error);
                continue;
            }
        };
        if let Err(error) = validate_session_parts(
            &killed_session.meta,
            killed_session.first_event.as_ref(),
            killed,
            workspace,
        ) {
            reply.fold_failure(killed, error);
            continue;
        }
        let was_killed =
            killed_session.meta.get("end_kind").and_then(Value::as_str) == Some("killed");
        if was_killed {
            killed_noticed.push(Value::String(killed.clone()));
        }
        let tool_count = match session::file_tool_count_for_work(
            prefix,
            killed,
            workspace,
            rules,
            digest,
            selected_work(event),
        ) {
            Ok(value) => value,
            Err(error) if session::is_lock_busy(&error) => {
                reply.recovery_left.unchecked = true;
                continue;
            }
            Err(error) => {
                reply.mark_session_timeout("session-start fold", &error);
                reply.fold_failure(killed, error);
                continue;
            }
        };
        if tool_count == 0 {
            continue;
        }
        if !was_killed {
            ended_pending.push(Value::String(killed.clone()));
        }
        if budget.spent() {
            // Checked, with facts, but the limit passed while checking: no new
            // fold begins.
            reply.recovery_left.pending += 1;
            reply.recovery_left.unchecked |= index + 1 < marked.len();
            break;
        }
        let note = if was_killed {
            format!("session {killed} was killed; facts folded at the next start")
        } else {
            format!("ended session {killed} had unpublished facts; folded at the next start")
        };
        match invoke(auto, Some(killed), &note, Fold::IfPending) {
            Ok(digest) => reply.saved(Some(killed), digest),
            Err(error) if error == session::FOLD_ALREADY_PUBLISHED => {}
            Err(error) if session::is_lock_busy(&error) => reply.recovery_left.pending += 1,
            Err(error) => reply.fold_failure(killed, error),
        }
    }

    let state_sid = scoped_hook_state(sid, event);
    let mut state = load_state(prefix, &state_sid, reply);
    if let Some(current) = state.as_mut() {
        current.set_value("killed_noticed", Value::Array(killed_noticed));
        current.set_value("ended_pending", Value::Array(ended_pending));
        current.set_value(
            "unresolved_folds",
            Value::Array(reply.fold_failures.clone()),
        );
        current.set_value("folds_deferred", Value::from(reply.recovery_left.pending));
        current.set_value(
            "recovery_unchecked",
            Value::Bool(reply.recovery_left.unchecked),
        );
    }
    save_state(prefix, &state_sid, state.as_mut(), reply);
}

/// What a session start spends recovering other sessions before it returns.
/// Hosts cancel a start hook at 30 s (Claude Code and Codex alike); one fold
/// takes about 2 s on a large repository, so the start stops beginning new
/// recovery well inside that and leaves the rest to a later start.
const RECOVERY_BUDGET: std::time::Duration = std::time::Duration::from_secs(8);

fn event_identity(
    workspace: &Path,
    event: &Map<String, Value>,
) -> Result<(String, String), String> {
    let canonical = fs::canonicalize(workspace)
        .map_err(|error| format!("cannot canonicalize caller workspace: {error}"))?;
    if !canonical.is_dir() {
        return Err("caller workspace is not a directory".into());
    }
    let canonical_text = canonical
        .to_str()
        .ok_or_else(|| "caller workspace path is not UTF-8".to_string())?
        .to_owned();
    let cwd = event
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "host event cwd must be a non-empty string".to_string())?;
    let event_cwd = fs::canonicalize(cwd)
        .map_err(|error| format!("cannot canonicalize host event cwd: {error}"))?;
    if event_cwd != canonical {
        return Err("host event cwd does not match caller workspace".into());
    }
    let sid = event
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "host event session_id must be a non-empty string".to_string())?;
    let safe = hook_state::safe_id(sid)?;
    if safe != sid {
        return Err("host event session_id is not collision-free canonical form".into());
    }
    Ok((canonical_text, sid.to_owned()))
}

fn require_session(prefix: &Path, sid: &str, workspace: &str) -> Result<(), String> {
    let value =
        session::read_admission(prefix, sid)?.ok_or_else(|| "session is missing".to_string())?;
    validate_session_parts(&value.meta, value.first_event.as_ref(), sid, workspace)
}

fn require_or_recover_session(
    prefix: &Path,
    sid: &str,
    workspace: &str,
    host: &str,
    origin: &str,
    now: &str,
) -> Result<(), String> {
    let mut existing = session::read_admission(prefix, sid)?;
    if existing.is_none() {
        // Refuse a malformed existing counter object before creating session
        // history. A valid existing counter object is preserved as-is.
        hook_state::load(prefix, sid)?;
        session::recover(prefix, sid, workspace, host, origin, now)?;
        existing = session::read_admission(prefix, sid)?;
    }
    let existing = existing.ok_or_else(|| "session is missing".to_string())?;
    let meta = &existing.meta;
    validate_session_parts(meta, existing.first_event.as_ref(), sid, workspace)?;
    session::ensure_file_store(prefix)?;
    if meta.get("ended").is_some_and(truthy_value) {
        // A new event proves the host session is alive: reopen and record it.
        // Never drop a real event because an earlier Stop (end of a turn) or a
        // sibling session's start inferred that this one had ended.
        session::reopen(prefix, sid, now)?;
    }
    Ok(())
}

fn validate_session_parts(
    meta: &Map<String, Value>,
    first: Option<&Value>,
    sid: &str,
    workspace: &str,
) -> Result<(), String> {
    if meta.get("session_id").and_then(Value::as_str) != Some(sid) {
        return Err("session metadata id does not match host event".into());
    }
    if meta.get("workspace").and_then(Value::as_str) != Some(workspace) {
        return Err("session metadata workspace does not match caller workspace".into());
    }
    let source = meta.get("source").and_then(Value::as_str).unwrap_or("");
    let recovered_origin = meta.get("recovered_origin");
    let recovered_at = meta.get("recovered_at");
    if source.starts_with("recovered:") || recovered_origin.is_some() || recovered_at.is_some() {
        let origin = recovered_origin
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| "recovered session origin is missing".to_string())?;
        let recovered_at = recovered_at
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| "recovered session timestamp is missing".to_string())?;
        if source != format!("recovered:{origin}") {
            return Err("recovered session source does not match its origin".into());
        }
        let first = first
            .and_then(Value::as_object)
            .ok_or_else(|| "recovered session event is missing".to_string())?;
        if first.get("kind").and_then(Value::as_str) != Some("recovered")
            || first.get("origin").and_then(Value::as_str) != Some(origin)
            || first.get("workspace").and_then(Value::as_str) != Some(workspace)
            || first.get("ts").and_then(Value::as_str) != Some(recovered_at)
        {
            return Err("recovered session event does not match metadata".into());
        }
    }
    Ok(())
}

fn observed_agent_save(host: &Value, tool: &Value) -> bool {
    if tool.get("save") != Some(&Value::Bool(true)) {
        return false;
    }
    let Some(host) = host.as_object() else {
        return false;
    };
    if host.get("hook_event_name").and_then(Value::as_str) == Some("PostToolUseFailure")
        || reported_failure(host)
    {
        return false;
    }
    if tool.get("name").and_then(Value::as_str) == Some("Bash") {
        return observed_bash_save(host, tool);
    }
    host.get("tool_response")
        .is_some_and(successful_save_receipt)
}

fn successful_save_receipt(value: &Value) -> bool {
    if let Some(raw) = value.as_str() {
        return checkpoint_format::parse_exact(raw.as_bytes())
            .ok()
            .as_ref()
            .is_some_and(successful_save_receipt);
    }
    let Some(object) = value.as_object() else {
        return false;
    };
    if reported_failure(object) || object.contains_key("task_operation") {
        return false;
    }
    if object.get("result").and_then(Value::as_str) == Some("pass")
        && checkpoint_format::valid_digest(&object["capsule_sha256"])
    {
        return true;
    }
    ["structuredContent", "result"]
        .iter()
        .filter_map(|key| object.get(*key))
        .any(successful_save_receipt)
}

// Only a standalone save can be covered by its own pre-save capture. A compound
// shell command may do more work after saving, despite returning a valid receipt.
fn coverage_only_save(tool: &Value, command: &str) -> bool {
    let name = tool["name"].as_str().unwrap_or_default();
    if name != "Bash" {
        return name == "memory_save" || name.ends_with("__memory_save");
    }
    if command.contains([
        '\n', '\r', ';', '&', '|', '`', '$', '<', '>', '(', ')', '\\',
    ]) {
        return false;
    }
    let mut words = command.split_whitespace();
    let executable = words.next().unwrap_or_default();
    let executable = ['"', '\'']
        .into_iter()
        .find_map(|quote| executable.strip_prefix(quote)?.strip_suffix(quote))
        .unwrap_or(executable);
    if !matches!(executable.rsplit('/').next(), Some("cord-plg" | "vcord")) {
        return false;
    }
    // Options that change how the result reads, not which task it is for.
    let mut sub = words.next();
    loop {
        sub = match sub {
            Some("--json" | "--verbose" | "--user") => words.next(),
            Some("--lang") => words.nth(1),
            _ => break,
        };
    }
    matches!(
        (sub, words.next()),
        (Some("memory"), Some("save")) | (Some("checkpoint"), Some("create"))
    )
}

fn successful_save_digest(value: &Value) -> Option<String> {
    if let Some(raw) = value.as_str() {
        return checkpoint_format::parse_exact(raw.as_bytes())
            .ok()
            .as_ref()
            .and_then(successful_save_digest);
    }
    if !successful_save_receipt(value) {
        return None;
    }
    if value["result"] == "pass" && checkpoint_format::valid_digest(&value["capsule_sha256"]) {
        return value["capsule_sha256"].as_str().map(str::to_owned);
    }
    ["structuredContent", "result"]
        .iter()
        .find_map(|key| successful_save_digest(&value[*key]))
}

/// W5 step 4 (T2): did this start succeed in selecting a published capsule.
/// Only a verified success is an anchor: no host error or interruption, the
/// native result `ready`, one valid digest (two digests must agree), and the
/// task id read from the receipt, never from the call's input. A Bash start
/// is read from its last stdout line, as a Bash save is.
fn observe_start(host_event: &Value, tool: &mut Value) {
    let Some(host) = host_event.as_object() else {
        tool["start_accepted"] = json!(false);
        return;
    };
    if tool["name"] == "Bash" && tool.get("observed_capsule_sha256").is_none() {
        if tool.get("exit_code").and_then(Value::as_i64) == Some(0)
            && !truthy(tool.get("interrupted"))
        {
            if let Some(value) = host["tool_response"]["stdout"]
                .as_str()
                .filter(|s| s.len() <= MAX_BASH_SAVE_STDOUT)
                .and_then(|text| text.lines().rev().map(python_strip).find(|l| !l.is_empty()))
                .and_then(|line| checkpoint_format::parse_exact(line.as_bytes()).ok())
            {
                tool["observed_result"] = value["result"].clone();
                if let Some(d) = value["continuation"]["capsule_sha256"].as_str() {
                    tool["observed_capsule_sha256"] = json!(d);
                }
                if let Some(id) = value["work_id"].as_str() {
                    tool["observed_work_id"] = json!(id);
                }
            }
        }
    }
    if tool["name"] != "Bash" {
        if let Some(receipt) = host.get("tool_response").and_then(event::start_receipt) {
            tool["observed_result"] = receipt["result"].clone();
            tool["observed_capsule_sha256"] = receipt["task"]["capsule_sha256"].clone();
            tool["observed_work_id"] = receipt["task"]["work_id"].clone();
        }
    }
    let failed = host.get("hook_event_name").and_then(Value::as_str) == Some("PostToolUseFailure")
        || reported_failure(host)
        || host
            .get("exit_code")
            .is_some_and(|code| !code.is_null() && code.as_i64() != Some(0))
        || host
            .get("tool_response")
            .and_then(Value::as_object)
            .is_some_and(|response| {
                reported_failure(response)
                    || response
                        .get("exit_code")
                        .is_some_and(|code| !code.is_null() && code.as_i64() != Some(0))
            });
    tool["start_accepted"] = json!(
        !failed
            && tool["observed_result"] == "ready"
            && checkpoint_format::valid_digest(&tool["observed_capsule_sha256"])
            && (tool["name"] == "Bash"
                || tool["observed_work_id"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty()))
    );
}

fn binding_after_start(
    prefix: &Path,
    workspace: &str,
    sid: &str,
    host: &Value,
    tool: &Value,
    now: &str,
    host_name: &str,
) -> Result<Value, String> {
    let selected = registered_start_binding(prefix, workspace, sid, host, tool)?;
    if let Some(selected) = selected {
        let _turn = hook_state::serialize(prefix, sid).ok_or(TURN_UNAVAILABLE)?;
        let mut state = hook_state::load(prefix, sid)?;
        let previous = state.as_value()[TASK_BINDING].clone();
        state.set_value(TASK_BINDING, selected.clone());
        state.set_value(BINDING_STALE_ASKED, json!(false));
        hook_state::save(prefix, sid, &mut state)?;
        return Ok(if previous.is_null() {
            selected
        } else {
            previous
        });
    }
    let bound = hook_state::load(prefix, sid)?.as_value()[TASK_BINDING].clone();
    if bound.is_object()
        && host.get("attribution_error").is_none()
        && tool["observed_work_id"] == bound["work_id"]
    {
        let context = work_selection::TaskContext::select_readonly(
            prefix,
            Path::new(workspace),
            bound["storage_work_id"].as_str(),
        )?;
        verify_start_capsule(prefix, &context, host, tool)?;
        return Ok(bound);
    }
    let input = &host["tool_input"];
    if bound.is_null()
        && host_name == "codex"
        && host["session_id"] == sid
        && host.get("attribution_error").is_none()
        && host.get("work_id").is_none()
        && matches!(
            host["tool_name"].as_str(),
            Some(
                "mcp__vcord__memory_start"
                    | "mcp__cord_memory__memory_start"
                    | "mcp__cord-memory__memory_start"
                    | "memory_start"
            )
        )
        && input.is_object()
        && input.get("work_id").is_none()
        && !truthy(input.get("fresh"))
        && !truthy(input.get("new_task"))
        && input.get("details").is_none()
        && input.get("history").is_none()
    {
        return bind_default_read(prefix, workspace, sid, host, tool, now);
    }
    Ok(Value::Null)
}

/// Outcomes that only mean this read does not name the current default task.
/// The window stays unbound; they are not hook failures.
const DEFAULT_READ_NOT_BINDING: &[&str] = &[
    "task_binding_receipt_not_current",
    "task_context_no_saved_task",
    "task_context_no_active_task",
    "task_context_resource_mismatch",
    "task_context_resource_unavailable",
    "task_context_selection_missing",
];

/// A delegated turn can receive its instruction as tool output. A verified
/// read may bind the session without recording that output as user speech.
fn bind_default_read(
    prefix: &Path,
    workspace: &str,
    sid: &str,
    host: &Value,
    tool: &Value,
    now: &str,
) -> Result<Value, String> {
    match bind_current_default(prefix, workspace, sid, host, tool, now) {
        Err(error) if DEFAULT_READ_NOT_BINDING.contains(&error.as_str()) => Ok(Value::Null),
        outcome => outcome,
    }
}

fn bind_current_default(
    prefix: &Path,
    workspace: &str,
    sid: &str,
    host: &Value,
    tool: &Value,
    now: &str,
) -> Result<Value, String> {
    let context = work_selection::TaskContext::select_readonly(prefix, Path::new(workspace), None)?;
    if tool["observed_work_id"] != context.work_id
        || tool["observed_capsule_sha256"] != context.anchor_digest()
    {
        return Err("task_binding_receipt_not_current".into());
    }
    if let Some(requested) = host["tool_input"].get("workspace") {
        context.require_resource(Path::new(
            requested.as_str().ok_or("task_context_resource_mismatch")?,
        ))?;
    }
    let _turn = hook_state::serialize(prefix, sid).ok_or(TURN_UNAVAILABLE)?;
    let mut state = hook_state::load(prefix, sid)?;
    if state.as_value().get(TASK_BINDING).is_some()
        || state.as_value()[READ_ONLY_RULED_OUT] == true
        || session::has_binding_or_prompt(prefix, sid)?
    {
        return Ok(Value::Null);
    }
    // The session turn excludes a competing first instruction. The store
    // lock pins the exact active head until we publish the session binding.
    let _selection = context.lock_current_default(prefix)?;
    let binding = json!({"work_id":context.work_id, "workspace":workspace,
        "storage_work_id":null, "generation":context.generation, "anchor_digest":context.anchor_digest()});
    let record = |kind: &str| -> Result<(), String> {
        if session::record(
            prefix,
            sid,
            &json!({"kind":kind,"task_id":context.work_id,
            "workspace":workspace,"source":"start_receipt"}),
            now,
        )? != true
        {
            return Err("task_binding_record_unavailable".into());
        }
        Ok(())
    };
    record("task_bind_attempted")?;
    state.set_value(TASK_BINDING, binding.clone());
    hook_state::save(prefix, sid, &mut state)?;
    record("task_bound")?;
    Ok(binding)
}

fn registered_start_binding(
    prefix: &Path,
    workspace: &str,
    sid: &str,
    host: &Value,
    tool: &Value,
) -> Result<Option<Value>, String> {
    if host["session_id"] != sid || host.get("attribution_error").is_some() {
        return Ok(None);
    }
    let requested = host["tool_input"]["work_id"].as_str().or_else(|| {
        (tool["name"] == "Bash")
            .then(|| tool["work_id"].as_str())
            .flatten()
    });
    let Some(id) = requested.filter(|id| tool["observed_work_id"] == *id) else {
        return Ok(None);
    };
    let context =
        work_selection::TaskContext::select_readonly(prefix, Path::new(workspace), Some(id))?;
    let snapshot = context.snapshot(prefix)?;
    if snapshot["capsule"].get("task_address").is_none() {
        return Ok(None);
    }
    verify_start_capsule(prefix, &context, host, tool)?;
    Ok(Some(
        json!({"work_id":context.work_id,"storage_work_id":context.storage_work_id,
        "workspace":workspace,"generation":context.generation,"anchor_digest":context.anchor_digest()}),
    ))
}

fn verify_start_capsule(
    prefix: &Path,
    context: &work_selection::TaskContext,
    host: &Value,
    tool: &Value,
) -> Result<(), String> {
    context.require_active(prefix)?;
    let digest = tool["observed_capsule_sha256"]
        .as_str()
        .ok_or("task_binding_receipt_invalid")?;
    if context.observed_capsule(prefix, digest)?.is_none() {
        return Err("task_binding_receipt_not_in_task".into());
    }
    // The receipt must be for this actual attachment, not another worktree's
    // successful start with a matching task label.
    if let Some(ws) = host["tool_input"]["workspace"].as_str() {
        context.require_resource(Path::new(ws))?;
    }
    Ok(())
}

fn observed_bash_save(host: &Map<String, Value>, tool: &Value) -> bool {
    if tool.get("name").and_then(Value::as_str) != Some("Bash")
        || tool.get("exit_code").and_then(Value::as_i64) != Some(0)
        || truthy(tool.get("interrupted"))
    {
        return false;
    }
    let Some(stdout) = host
        .get("tool_response")
        .and_then(Value::as_object)
        .and_then(|response| response.get("stdout"))
        .and_then(Value::as_str)
    else {
        return false;
    };
    if stdout.len() > MAX_BASH_SAVE_STDOUT {
        return false;
    }
    let Some(line) = stdout
        .lines()
        .rev()
        .map(python_strip)
        .find(|line| !line.is_empty())
    else {
        return false;
    };
    let Ok(value) = checkpoint_format::parse_exact(line.as_bytes()) else {
        return false;
    };
    successful_save_receipt(&value)
}

fn invoke_auto<F>(auto: &mut F, sid: Option<&str>, note: &str) -> Result<String, String>
where
    F: FnMut(Option<&str>, &str, Fold) -> Result<Value, String>,
{
    invoke(auto, sid, note, Fold::Always)
}

fn invoke<F>(auto: &mut F, sid: Option<&str>, note: &str, fold: Fold) -> Result<String, String>
where
    F: FnMut(Option<&str>, &str, Fold) -> Result<Value, String>,
{
    let result = auto(sid, note, fold)?;
    let object = result
        .as_object()
        .ok_or_else(|| "auto-save callback result must be an object".to_string())?;
    if object.get("result").is_some_and(|value| value != "pass")
        || object.get("ok") == Some(&Value::Bool(false))
        || object.get("error").is_some_and(|value| !value.is_null())
    {
        // Keep the runtime's own reason and next step: the agent is told them
        // (once per reason) instead of a bare failure.
        return Err(match object.get("reason_class").and_then(Value::as_str) {
            Some(reason) => match object.get("next").and_then(Value::as_str) {
                Some(next) if !next.is_empty() => format!("{reason}{NEXT}{next}"),
                _ => reason.to_owned(),
            },
            None => "auto-save callback reported failure".into(),
        });
    }
    let digest = object
        .get("capsule_sha256")
        .ok_or_else(|| "auto-save callback omitted capsule_sha256".to_string())?;
    if !checkpoint_format::valid_digest(digest) {
        return Err("auto-save callback returned an invalid capsule_sha256".into());
    }
    Ok(digest
        .as_str()
        .expect("valid_digest requires a string")
        .to_owned())
}

const NEXT: &str = " — next: ";
const STALE_SAID: &str = "stale_backing_said";
const REFUSAL_SAID: &str = "auto_save_refusal_said";

/// A failed auto-save is said to the agent once per reason (session-v1
/// rule 3: never silent): until it is resolved nothing is saved
/// automatically, and the agent must know. A later success clears it. The
/// next step is the runtime's own when it gave one, else the same guidance
/// `start` gives for that reason.
fn refusal_once(error: &str, state: Option<&mut hook_state::State>) -> Option<String> {
    let (reason, next) = error.split_once(NEXT).unwrap_or((error, ""));
    // Without state there is no memory of having said it: say it again
    // rather than never.
    if let Some(state) = state {
        if state.as_value()[REFUSAL_SAID] == reason {
            return None;
        }
        state.set_value(REFUSAL_SAID, Value::String(reason.to_owned()));
    }
    let next = if next.is_empty() {
        crate::start_projection::diagnostic_next(reason.rsplit(':').next().unwrap_or(reason))
    } else {
        next
    };
    Some(format!(
        "cord-plg: your work state was NOT saved — the automatic save failed ({reason}). Nothing is saved automatically until this is resolved. Next: {next}."
    ))
}

const BUDGET_VAR: &str = "CORD_PLG_TIME_BUDGET_S";
/// Hook-state key: the cumulative cost view last delivered in this scope
/// (W3 step 1, rule B). The view is said again only when a fact beyond pure
/// accumulation changed; `pre_compact` clears it so the recovered context gets
/// it once more.
const COST_DELIVERED: &str = "cost_delivered_key";
/// Hook-state key: the time budget sentence last delivered in this scope; the
/// budget is said when it first appears or changes, not on every command.
const BUDGET_DELIVERED: &str = "cost_budget_delivered";

/// W3 step 1 (rule B): an ordinary (unclassified) command is said only when
/// its time is not a complete execution — partial return or unreported — since
/// a complete command's duration and result are already in the tool result.
/// Whether it was quick or slow, passed or failed, it is recorded, not said.
fn ordinary_command_worth_saying(tool: &Value) -> bool {
    crate::event::duration_status(tool) != "complete"
}

/// The budget sentence when the environment sets one.
fn budget_value() -> Option<f64> {
    std::env::var(BUDGET_VAR)
        .ok()
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|b| b.is_finite() && *b > 0.0)
}

fn budget_sentence() -> Option<String> {
    let budget = budget_value()?;
    Some(format!(
        "Time budget {}; remaining time unknown.",
        span(budget)
    ))
}

/// Facts of the cumulative view beyond pure accumulation (rule B). Runs and
/// known subtotals only grow; the view is repeated when one of these changes:
/// runs with unknown time, unresolved observations, partial returns, commands
/// with unknown time. Counts do not identify the underlying facts: references
/// are re-resolved and classification uses current rules on each read.
fn cumulative_key(cost: &Value) -> String {
    let n = |k: &str| cost[k].as_u64().unwrap_or(0);
    format!(
        "u{}|r{}|p{}|cu{}|cp{}|facts:{}",
        n("verification_unknown_time_runs"),
        n("unresolved_verification_observations"),
        n("verification_partial_calls"),
        n("unclassified_command_unknown_time_calls"),
        n("unclassified_command_partial_calls"),
        cost["exceptional_facts_sha256"]
            .as_str()
            .unwrap_or("unknown")
    )
}

fn span(seconds: f64) -> String {
    let s = seconds.max(0.0);
    if s < 60.0 {
        format!("{s:.1} s")
    } else {
        format!("{} min {:02} s", (s / 60.0) as u64, (s as u64) % 60)
    }
}

/// Observed command cost is not verification qualification. Unknown command
/// semantics and missing durations remain explicit, never a complete test total.
fn cost_echo(tool: &Value, cost: Option<&Value>) -> String {
    let mut text = cost_current(tool, cost.is_some());
    if let Some(cost) = cost {
        text.push(' ');
        text.push_str(&cost_cumulative(cost));
    }
    append_budget(&mut text);
    text
}

/// This run's own cost sentence: its measured time and completeness, a reuse
/// or an unresolved cost said as such; an ordinary command adds that its test
/// status is unclassified. Said on every verification (rule B).
fn cost_current(tool: &Value, is_test: bool) -> String {
    let label = if is_test { "test run" } else { "command" };
    let this = if tool["cost_unresolved"] == true {
        "This verification's cost could not be resolved.".to_owned()
    } else if tool["cord_verification"]["role"] == "reuse" {
        "Reused verification; no new test execution.".to_owned()
    } else {
        let measured = tool["duration_ms"]
            .as_u64()
            .map(|ms| span(ms as f64 / 1000.0));
        match (crate::event::duration_status(tool), measured) {
            ("complete", Some(time)) => format!("This {label} took {time} (complete execution)."),
            ("partial", Some(time)) => format!("This {label}'s tool return took {time} (partial); complete execution time unknown."),
            (_, Some(time)) => format!("This {label}'s recorded return time is {time}; complete execution time unknown."),
            _ => format!("This {label}'s time was not reported by the host."),
        }
    };
    if !is_test {
        return format!("{this} Test status unclassified.");
    }
    this
}

/// The session's cumulative cost view. Said with the first verification of a
/// scope and again whenever `cumulative_key` changes or after compaction;
/// pure accumulation is not repeated (rule B). The `always` diagnostic can
/// repeat this view on the next verification observation. `memory stats` and
/// task reports have different scopes; neither is this full session view.
fn cost_cumulative(cost: &Value) -> String {
    let runs = cost["verification_runs"].as_u64().unwrap_or(0);
    let tested = cost["verification_time_s"].as_f64().unwrap_or(0.0);
    let unknown = cost["verification_unknown_time_runs"].as_u64().unwrap_or(0);
    let unresolved = cost["unresolved_verification_observations"]
        .as_u64()
        .unwrap_or(0);
    // R1: zero counts carry nothing; non-zero unknown or unresolved counts are
    // always said (unknown is not zero).
    let mut text = format!(
        "Recognized verifications this session: {runs} run(s), {} complete known subtotal",
        span(tested)
    );
    match (unknown, unresolved) {
        (0, 0) => {}
        (u, 0) => text.push_str(&format!("; {u} run(s) with incomplete or unknown time")),
        (0, r) => text.push_str(&format!("; {r} unresolved verification observation(s)")),
        (u, r) => text.push_str(&format!(
            "; {u} run(s) with incomplete or unknown time, {r} unresolved verification observation(s)"
        )),
    }
    text.push('.');
    let commands = cost["unclassified_command_calls"].as_u64().unwrap_or(0);
    if commands > 0 {
        let ms = cost["unclassified_command_time_ms"].as_u64().unwrap_or(0);
        let unknown = cost["unclassified_command_unknown_time_calls"]
            .as_u64()
            .unwrap_or(0);
        let unknown = if unknown > 0 {
            format!("; {unknown} call(s) with incomplete or unknown time")
        } else {
            String::new()
        };
        text.push_str(&format!(
            " Other commands (test status unclassified): {commands} call(s), {} complete known subtotal{unknown}. This is not a complete testing total.",
            span(ms as f64 / 1000.0)
        ));
    }
    let partial = cost["verification_partial_time_ms"].as_u64().unwrap_or(0)
        + cost["unclassified_command_partial_time_ms"]
            .as_u64()
            .unwrap_or(0);
    let calls = cost["verification_partial_calls"].as_u64().unwrap_or(0)
        + cost["unclassified_command_partial_calls"]
            .as_u64()
            .unwrap_or(0);
    if calls > 0 {
        text.push_str(&format!(
            " Partial tool returns: {calls} call(s), {}; excluded from complete subtotals.",
            span(partial as f64 / 1000.0)
        ));
    }
    text
}

fn append_budget(text: &mut String) {
    if let Some(sentence) = budget_sentence() {
        text.push(' ');
        text.push_str(&sentence);
    }
}

fn verification_note(verification: &Value) -> String {
    let outcome = verification["outcome"].as_str().unwrap_or("unknown");
    match verification["summary"]
        .as_str()
        .filter(|value| !value.is_empty())
    {
        Some(summary) => format!("verification ran: {outcome} ({summary})"),
        None => format!("verification ran: {outcome}"),
    }
}

fn load_state(prefix: &Path, sid: &str, reply: &mut Reply) -> Option<hook_state::State> {
    match hook_state::load(prefix, sid) {
        Ok(state) => Some(state),
        Err(error) => {
            reply.error("hook state load", error);
            None
        }
    }
}

fn save_state(prefix: &Path, sid: &str, state: Option<&mut hook_state::State>, reply: &mut Reply) {
    if let Some(state) = state {
        if let Err(error) = hook_state::save(prefix, sid, state) {
            reply.error("hook state save", error);
        }
    }
}

fn optional_string<'a>(
    object: &'a Map<String, Value>,
    key: &str,
) -> Result<Option<&'a str>, String> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if value.is_empty() => Ok(None),
        Some(Value::String(value)) => Ok(Some(value)),
        Some(_) => Err(format!("host event field {key:?} must be a string")),
    }
}

fn boolean(object: &Map<String, Value>, key: &str) -> Result<bool, String> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(format!("host event field {key:?} must be a boolean")),
    }
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(value)) => value.as_f64() != Some(0.0),
        Some(Value::String(value)) => !value.is_empty(),
        Some(Value::Array(value)) => !value.is_empty(),
        Some(Value::Object(value)) => !value.is_empty(),
    }
}

fn truthy_value(value: &Value) -> bool {
    truthy(Some(value))
}

fn python_strip(value: &str) -> &str {
    value.trim_matches(|ch: char| ch.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&ch))
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_assistant_echo_keeps_the_unreadable_saves_fields() {
        let work = Selection::Default;
        let save = |d: &str| json!({"kind":"tool","save_accepted":true,"capsule_sha256":d});
        let degraded = json!({"kind":"report_delivered","channel":"display","report_sha256":"sha256:a",
            "scope":{},"saves_unavailable":"task_history_unavailable:parent_unreadable"});
        let mut echo = json!({"kind":"report_delivered","channel":"assistant","report_sha256":"sha256:a","scope":{}});
        echo_unreadable_saves(&mut echo, &degraded);
        let events = vec![save("s1"), degraded, echo, save("s2")];
        assert_eq!(provision_scope(&events, work, &json!(null))["start"], 0);
    }

    #[test]
    fn unreadable_saves_give_up_on_structural_reasons_and_after_two_retries() {
        let work = Selection::Default;
        let held = |reason: &str| {
            let mut e = json!({"kind":"report_delivered","channel":"display","scope":{}});
            for (k, v) in unreadable_saves_fields(&[], work, reason) {
                e[k] = v;
            }
            e
        };
        // A limit cannot get better: give up at once, advance, say so.
        let limit = held("task_history_unavailable:byte_limit");
        assert!(limit["saves_given_up"] == true && provision_advances(&limit));
        let nested = held("task_history_unavailable:members:task_history_incomplete:node_limit");
        assert!(nested["saves_given_up"] == true);
        // A read failure is retried: not advanced, twice; the third gives up.
        let first = held("task_history_unavailable:parent_unreadable");
        assert!(first.get("saves_given_up").is_none() && !provision_advances(&first));
        let echo = json!({"kind":"report_delivered","channel":"assistant","scope":{},
            "saves_unavailable":"task_history_unavailable:parent_unreadable"});
        let events = vec![first.clone(), echo];
        let second =
            unreadable_saves_fields(&events, work, "task_history_unavailable:parent_unreadable");
        assert!(
            second.get("saves_given_up").is_none(),
            "an echo is not another retry"
        );
        let mut second_event = json!({"kind":"report_delivered","channel":"display","scope":{}});
        for (k, v) in second {
            second_event[k] = v;
        }
        let events = vec![first, second_event];
        let third =
            unreadable_saves_fields(&events, work, "task_history_unavailable:parent_unreadable");
        assert_eq!(third.get("saves_given_up"), Some(&json!(true)));
    }

    #[test]
    fn a_report_whose_saves_were_unreadable_does_not_advance_the_range() {
        let work = Selection::Default;
        let save = |d: &str| json!({"kind":"tool","save_accepted":true,"capsule_sha256":d});
        let degraded = json!({"kind":"report_delivered","channel":"display","report_sha256":"sha256:a",
            "scope":{},"saves_unavailable":"task_history_unavailable:byte_limit"});
        let normal = json!({"kind":"report_delivered","channel":"display","report_sha256":"sha256:b","scope":{}});
        let events = vec![save("s1"), degraded.clone(), save("s2")];
        assert_eq!(provision_scope(&events, work, &json!(null))["start"], 0);
        assert!(!provision_advances(&degraded) && provision_advances(&normal));
        let events = vec![save("s1"), normal, save("s2")];
        assert_eq!(provision_scope(&events, work, &json!(null))["start"], 2);
    }

    #[test]
    fn coverage_receipt_excludes_compound_commands() {
        assert!(super::coverage_only_save(
            &serde_json::json!({"name":"Bash"}),
            "cord-plg --json memory save --merge"
        ));
        for command in [
            "vcord --json memory save --merge",
            "/opt/tools/bin/vcord memory save",
            "vcord checkpoint create",
            "\"vcord\" --json memory save --merge",
            "'cord-plg' memory save",
            "vcord --lang en --json memory save --merge",
            "cord-plg --json --lang zh memory save",
        ] {
            assert!(
                super::coverage_only_save(&serde_json::json!({"name":"Bash"}), command),
                "{command}"
            );
        }
        for command in [
            "vcord memory save && edit file",
            "echo vcord memory save",
            "demo-vcord memory save",
            "\"demo-vcord\" memory save",
            "\"vcord memory save",
            "vcord --work-id work-1 memory save",
            "vcord --lang memory save",
            "notvcord memory save",
            "vcordx memory save",
            "cord-plg memory save && edit file",
            "cord-plg memory save; edit file",
            "echo cord-plg memory save",
            "cord-plg memory save\nedit file",
            "cord-plg memory save $(edit file)",
        ] {
            assert!(
                !super::coverage_only_save(&serde_json::json!({"name":"Bash"}), command),
                "{command}"
            );
        }
        for separator in [";", "&&", "\n"] {
            let command = format!(
                "cord-plg --json memory save {}{separator} edit file",
                " ".repeat(600)
            );
            assert!(!super::coverage_only_save(
                &serde_json::json!({"name":"Bash"}),
                &command
            ));
        }
        assert!(!super::coverage_only_save(
            &serde_json::json!({"name":"other_tool", "save":true}),
            ""
        ));
    }

    use super::*;
    use crate::rules::{load_report_rules, load_rules_with_digest};
    use std::path::PathBuf;

    #[test]
    fn task_operation_receipts_do_not_discharge_agent_save() {
        let tool = json!({"name":"mcp__cord-memory__memory_save", "save":true});
        for operation in [None, Some("fork"), Some("join")] {
            let mut receipt = json!({"result":"pass",
                "capsule_sha256":format!("sha256:{}", "a".repeat(64))});
            if let Some(kind) = operation {
                receipt["task_operation"] = json!(kind);
            }
            for response in [
                receipt.clone(),
                json!({"structuredContent":receipt}),
                json!({"result":receipt}),
                json!(receipt.to_string()),
            ] {
                let host = json!({"hook_event_name":"PostToolUse", "tool_response":response});
                assert_eq!(
                    observed_agent_save(&host, &tool),
                    operation.is_none(),
                    "operation={operation:?}; response={response}"
                );
            }
        }
    }

    #[test]
    fn a_failed_auto_save_is_said_once_per_reason_and_again_after_a_success() {
        let mut state = hook_state::State::default();
        let refused = format!("inheritance_basis_lost:workspace_head_drift{NEXT}ask the Owner");
        let said = refusal_once(&refused, Some(&mut state)).unwrap();
        assert!(
            said.contains("NOT saved")
                && said.contains("workspace_head_drift")
                && said.contains("Next: ask the Owner."),
            "{said}"
        );
        assert_eq!(refusal_once(&refused, Some(&mut state)), None);
        // No next from the runtime: the same guidance start gives for the reason.
        let other = "inheritance_basis_lost:workspace_identity_drift";
        assert!(refusal_once(other, Some(&mut state))
            .unwrap()
            .contains("recorded Git workspace identity"));
        state.set_value(REFUSAL_SAID, Value::Null);
        assert!(refusal_once(other, Some(&mut state)).is_some());
        assert!(refusal_once(&refused, None).is_some());
    }
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn fold_rule_binding_covers_exact_grammar_bytes_and_absence() {
        let (prefix, _) = fixture("fold-rule-binding");
        let path = prefix.join("bin/verifiers/v1.json");
        let (rules, digest) = load_rules_with_digest(&prefix).unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(load_rules_with_digest(&prefix).unwrap().1, digest);
        let raw = fs::read(&path).unwrap();
        let (report_rules, report_digest) = load_report_rules(&prefix).unwrap();
        assert_eq!(report_rules.len(), rules.len());
        assert_eq!(
            report_digest,
            Some(format!("sha256:{:x}", Sha256::digest(&raw)))
        );
        assert_ne!(report_digest.as_deref(), Some(digest.as_str()));
        fs::write(&path, [&raw, b"\n".as_slice()].concat()).unwrap();
        let (same_rules, changed_digest) = load_rules_with_digest(&prefix).unwrap();
        assert_eq!(same_rules.len(), 1);
        assert_ne!(changed_digest, digest); // Conservative explicit invalidation.
        fs::remove_file(&path).unwrap();
        let (empty, missing_digest) = load_rules_with_digest(&prefix).unwrap();
        assert!(empty.is_empty());
        assert_ne!(missing_digest, digest);
        assert_eq!(load_report_rules(&prefix).unwrap().1, None);
        fs::write(&path, b"{broken").unwrap();
        assert!(load_rules_with_digest(&prefix).is_err());
        assert!(load_report_rules(&prefix).is_err());
        fs::remove_dir_all(prefix.parent().unwrap()).unwrap();
    }

    #[test]
    fn rule_b_ordinary_complete_is_silent_and_cumulative_key_ignores_accumulation() {
        // A complete ordinary command is recorded, not said, quick or slow,
        // passed or failed; a partial or unreported time is said.
        let quick =
            json!({"name":"Bash", "duration_ms":10, "duration_status":"complete", "exit_code":0});
        let slow_failed = json!({"name":"Bash", "duration_ms":120_000, "duration_status":"complete", "exit_code":7});
        let partial = json!({"name":"Bash", "duration_ms":100, "duration_status":"partial"});
        let unreported = json!({"name":"Bash", "duration_status":"unknown"});
        assert!(!ordinary_command_worth_saying(&quick));
        assert!(!ordinary_command_worth_saying(&slow_failed));
        assert!(ordinary_command_worth_saying(&partial));
        assert!(ordinary_command_worth_saying(&unreported));
        // Runs and known subtotals only accumulate: not a reason to repeat the
        // view. Unknown-time runs, unresolved observations, partial returns and
        // unknown-time commands are.
        let mut cost = json!({"verification_runs":2, "verification_time_s":7.2,
            "unclassified_command_calls":4, "unclassified_command_time_ms":9_000});
        let key = cumulative_key(&cost);
        cost["verification_runs"] = json!(9);
        cost["verification_time_s"] = json!(99.0);
        cost["unclassified_command_calls"] = json!(40);
        assert_eq!(cumulative_key(&cost), key);
        for field in [
            "verification_unknown_time_runs",
            "unresolved_verification_observations",
            "verification_partial_calls",
            "unclassified_command_unknown_time_calls",
            "unclassified_command_partial_calls",
        ] {
            let mut changed = cost.clone();
            changed[field] = json!(1);
            assert_ne!(cumulative_key(&changed), key, "{field}");
        }
        // The current sentence never carries the cumulative view; the view
        // never carries the current run.
        let current = cost_current(&quick, true);
        assert!(current.starts_with("This test run took") && !current.contains("Recognized"));
        let view = cost_cumulative(&cost);
        assert!(
            view.starts_with("Recognized verifications this session: 9 run(s)")
                && !view.contains("This test run")
        );
    }

    #[test]
    fn cost_echo_does_not_derive_elapsed_or_remaining_from_utc() {
        let tool = json!({"name":"Bash", "duration_ms":2000, "duration_status":"complete"});
        let mut cost = json!({"verification_runs": 2, "verification_time_s": 5.0});
        let expected = cost_echo(&tool, Some(&cost));
        assert!(expected.contains(
            "Recognized verifications this session: 2 run(s), 5.0 s complete known subtotal"
        ));
        assert!(!expected.contains("elapsed") && !expected.contains('%'));
        for start in [
            json!(0),
            json!(4_000_000_000i64),
            json!("invalid"),
            Value::Null,
        ] {
            cost["started"] = start;
            assert_eq!(cost_echo(&tool, Some(&cost)), expected);
        }
    }

    #[test]
    fn cost_echo_does_not_promote_partial_or_legacy_return_time() {
        let cost = json!({"verification_runs":1, "verification_time_s":0.0,
            "verification_unknown_time_runs":1, "verification_partial_time_ms":110,
            "verification_partial_calls":1});
        let mut tool = json!({"name":"Bash", "duration_ms":110,
            "duration_status":"partial", "background_task_id":"bg1"});
        let text = cost_echo(&tool, Some(&cost));
        assert!(text.contains("(partial); complete execution time unknown"));
        assert!(text.contains("0.0 s complete known subtotal"));
        assert!(text.contains("excluded from complete subtotals"));
        tool.as_object_mut().unwrap().remove("duration_status");
        let legacy = cost_echo(&tool, Some(&cost));
        assert!(legacy.contains("recorded return time"));
        assert!(legacy.contains("complete execution time unknown"));
        assert!(!legacy.contains("(complete execution)"));
    }

    fn fixture(name: &str) -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "cord-plg-hook-runtime-{name}-{}-{}",
            std::process::id(),
            TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let prefix = root.join("prefix");
        let workspace = root.join("workspace");
        fs::create_dir_all(prefix.join("bin/verifiers")).unwrap();
        fs::create_dir(&workspace).unwrap();
        fs::write(
            prefix.join("bin/verifiers/v1.json"),
            br#"{"kind":"cord-plg-verifiers","id":"v1","rules":[{"id":"unit","report":"^Ran \\d+ tests?\\b","summary":"^(Ran \\d+ tests?[^\\n]*)"}]}"#,
        )
        .unwrap();
        (prefix, workspace)
    }

    #[test]
    fn only_the_current_default_receipt_can_establish_an_unbound_window() {
        let (prefix, workspace) = fixture("default-start-receipt");
        let prefix = fs::canonicalize(prefix).unwrap();
        let workspace = fs::canonicalize(workspace).unwrap();
        let cwd = workspace.to_str().unwrap();
        let now = "2026-01-01T00:00:00Z";
        for args in [
            vec!["init", "-q"],
            vec![
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-qm",
                "base",
            ],
        ] {
            assert!(std::process::Command::new("git")
                .args(args)
                .current_dir(&workspace)
                .status()
                .unwrap()
                .success());
        }
        fs::write(
            prefix.join("owner"),
            "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\n",
        )
        .unwrap();
        let save = |stage: &str| {
            let fields = json!({"objective":"Read the task","stage":stage,"constraints":[],
                "unresolved":[],"evidenceRefs":[],"next":"Review"});
            crate::checkpoint_prepare::save_declared(
                &prefix,
                &workspace,
                &serde_json::to_vec(&fields).unwrap(),
                now,
                "agent",
            )
            .unwrap();
            work_selection::TaskContext::select_readonly(&prefix, &workspace, None).unwrap()
        };
        let first = save("first");
        let receipt = |c: &work_selection::TaskContext| {
            json!({
            "observed_work_id":c.work_id, "observed_capsule_sha256":c.anchor_digest()})
        };
        let current = save("second");
        let host = json!({"session_id":"read","tool_input":{"workspace":cwd}});
        start(&prefix, &workspace, "read");
        assert!(
            bind_default_read(&prefix, cwd, "read", &host, &receipt(&first), now)
                .unwrap()
                .is_null()
        );
        assert!(session_is_unbound_at_start(&prefix, "read").unwrap());
        let foreign =
            json!({"session_id":"read","tool_input":{"workspace":"/nonexistent/elsewhere"}});
        assert!(
            bind_default_read(&prefix, cwd, "read", &foreign, &receipt(&current), now)
                .unwrap()
                .is_null()
        );
        assert!(session_is_unbound_at_start(&prefix, "read").unwrap());
        let bound =
            bind_default_read(&prefix, cwd, "read", &host, &receipt(&current), now).unwrap();
        assert_eq!(bound["anchor_digest"], current.anchor_digest());
        assert_eq!(bound["work_id"], current.work_id);
        assert!(
            bind_default_read(&prefix, cwd, "read", &host, &receipt(&current), now)
                .unwrap()
                .is_null()
        );
        let journal = fs::read_to_string(prefix.join("sessions/read/events.jsonl")).unwrap();
        let bound_rows: Vec<Value> = journal
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|row| row["kind"] == "task_bound")
            .collect();
        assert_eq!(bound_rows.len(), 1);
        assert_eq!(bound_rows[0]["source"], "start_receipt");
        fs::remove_dir_all(prefix.parent().unwrap()).unwrap();
    }

    #[test]
    fn start_distinguishes_a_null_binding_from_an_absent_key() {
        let (prefix, _) = fixture("null-binding");
        assert_eq!(session_is_unbound_at_start(&prefix, "s"), Ok(true));
        let mut state = hook_state::load(&prefix, "s").unwrap();
        state.set_value(TASK_BINDING, Value::Null);
        hook_state::save(&prefix, "s", &mut state).unwrap();
        assert_eq!(session_is_unbound_at_start(&prefix, "s"), Ok(false));
        fs::remove_dir_all(prefix.parent().unwrap()).unwrap();
    }

    #[test]
    fn start_checks_its_own_session_for_binding_evidence_when_state_is_missing() {
        let (prefix, workspace) = fixture("lost-binding");
        let now = "2026-09-20T00:00:01Z";
        let receipt =
            json!({"kind":"tool", "start_accepted":true, "work_id":"A", "observed_work_id":"A"});
        for (sid, binding) in [
            ("bound", json!({"kind":"task_bound","task_id":"A"})),
            ("selected", receipt),
        ] {
            start(&prefix, &workspace, sid);
            assert_eq!(
                session::record(
                    &prefix,
                    sid,
                    &json!({"kind":"work_selected","work_id":"A"}),
                    now
                ),
                Ok(json!(true))
            );
            assert_eq!(session_is_unbound_at_start(&prefix, sid), Ok(true));
            assert_eq!(
                session::record(&prefix, sid, &binding, now),
                Ok(json!(true))
            );
            assert_eq!(session_is_unbound_at_start(&prefix, sid), Ok(false));
        }
        assert_eq!(session_is_unbound_at_start(&prefix, "fresh"), Ok(true));
        fs::remove_dir_all(prefix.parent().unwrap()).unwrap();
    }

    fn start(prefix: &Path, workspace: &Path, sid: &str) {
        let canonical = fs::canonicalize(workspace).unwrap();
        session::open(
            prefix,
            sid,
            canonical.to_str().unwrap(),
            "test",
            Some("startup"),
            "2026-09-20T00:00:00Z",
        )
        .unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn hook_session_lock_timeout_identifies_the_failed_stage_once() {
        use std::os::fd::AsRawFd;
        let (prefix, workspace) = fixture("lock-reason");
        let prefix = fs::canonicalize(prefix).unwrap();
        fs::write(
            prefix.join("owner"),
            "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\n",
        )
        .unwrap();
        start(&prefix, &workspace, "s");
        let lock = fs::File::open(prefix.join("sessions/s/.session-v1.lock")).unwrap();
        assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
        let event = json!({"cwd": workspace, "session_id":"s", "prompt":"private input"});
        let prompt = || {
            run(
                &prefix,
                &workspace,
                "user-prompt",
                &event,
                "now",
                1.0,
                "test",
                |_, _| unreachable!(),
            )
            .unwrap()
        };
        let ledger = prefix.join("ledger/projections.jsonl");
        let errors = || {
            fs::read_to_string(&ledger)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .filter(|row| row["kind"] == "hook_error")
                .collect::<Vec<_>>()
        };
        assert!(prompt()["errors"][0]
            .as_str()
            .unwrap()
            .contains("cannot lock session"));
        let rows = errors();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0]["reasons"],
            json!({"session_lock_timeout":["user-prompt session"]})
        );
        assert!(!rows[0].to_string().contains("private input"));
        drop(lock);
        assert_eq!(prompt()["errors"], json!([]));
        assert_eq!(errors(), rows);
        fs::remove_dir_all(prefix.parent().unwrap()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn precompact_records_a_session_timeout_inside_auto_save() {
        use std::os::fd::AsRawFd;
        let (prefix, workspace) = fixture("auto-save-session-lock");
        let prefix = fs::canonicalize(prefix).unwrap();
        let workspace = fs::canonicalize(workspace).unwrap();
        fs::write(
            prefix.join("owner"),
            "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\n",
        )
        .unwrap();
        fs::write(
            workspace.join("cord-basis.json"),
            serde_json::to_vec(&json!({
                "kind":"cord-dataset-manifest", "dataset_id":"fixture", "version":"1",
                "schema_version":"1", "files":[]
            }))
            .unwrap(),
        )
        .unwrap();
        start(&prefix, &workspace, "s");
        let now = "2026-09-20T00:00:01Z";
        let out = run(
            &prefix,
            &workspace,
            "pre-compact",
            &json!({"session_id":"s","cwd":workspace}),
            now,
            1.0,
            "test",
            |sid, note| {
                let lock = fs::File::open(prefix.join("sessions/s/.session-v1.lock")).unwrap();
                assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
                crate::memory_save::auto_for_work(
                    &prefix,
                    &workspace,
                    sid,
                    Some(note),
                    now,
                    "hook_auto_save",
                    Selection::Default,
                )
            },
        )
        .unwrap();
        assert!(out.get("saved").is_none());
        let ledger = fs::read_to_string(prefix.join("ledger/projections.jsonl")).unwrap();
        let errors: Vec<Value> = ledger
            .lines()
            .map(|s| serde_json::from_str::<Value>(s).unwrap())
            .filter(|r| r["kind"] == "hook_error")
            .collect();
        assert_eq!(errors.len(), 1, "{out}");
        assert_eq!(
            errors[0]["reasons"]["session_lock_timeout"],
            json!(["pre-compact auto-save"]),
            "{out}"
        );
        fs::remove_dir_all(prefix.parent().unwrap()).unwrap();
    }

    #[test]
    fn precompact_plain_text_preserves_save_success_and_failure() {
        for fail in [false, true] {
            let (prefix, workspace) = fixture("precompact-output");
            let prefix = fs::canonicalize(prefix).unwrap();
            fs::write(
                prefix.join("owner"),
                "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\n",
            )
            .unwrap();
            start(&prefix, &workspace, "s");
            let cwd = fs::canonicalize(&workspace).unwrap();
            let event = json!({"session_id":"s","cwd":cwd,"trigger":"manual"});
            let mut calls = 0;
            let digest = format!("sha256:{}", "c".repeat(64));
            let out = run(
                &prefix,
                &workspace,
                "pre-compact",
                &event,
                "2026-09-20T00:00:01Z",
                1.0,
                "test",
                |sid, note| {
                    calls += 1;
                    assert_eq!(sid, Some("s"));
                    assert!(note.starts_with("before compaction,"));
                    if fail {
                        Err("synthetic save failure".into())
                    } else {
                        Ok(json!({"capsule_sha256":digest}))
                    }
                },
            )
            .unwrap();
            assert_eq!(calls, 1);
            let text = out["output"]
                .as_str()
                .expect("PreCompact uses plain stdout");
            assert!(
                text.starts_with("cord-plg:")
                    && text.contains("memory_start")
                    && text.contains("memory_save")
            );
            assert!(out["output"].get("decision").is_none());
            if fail {
                assert!(text.contains("automatic fact saving failed"));
                assert!(!text.contains("the tool auto-saved facts"));
                assert!(out.get("saved").is_none());
                assert_eq!(
                    out["errors"],
                    json!(["pre-compact auto-save: synthetic save failure"])
                );
                let ledger = fs::read_to_string(prefix.join("ledger/projections.jsonl")).unwrap();
                let error: Value = serde_json::from_str(ledger.lines().last().unwrap()).unwrap();
                assert_eq!(error["kind"], "hook_error");
                assert!(error.get("reasons").is_none());
                assert_eq!(error["stages"], json!(["pre-compact auto-save"]));
            } else {
                assert!(text.contains("the tool auto-saved facts"));
                assert_eq!(out["saved"][0]["capsule_sha256"], digest);
                assert_eq!(out["errors"], json!([]));
            }
            let events = fs::read_to_string(prefix.join("sessions/s/events.jsonl")).unwrap();
            assert_eq!(events.lines().filter(|line| serde_json::from_str::<Value>(line).unwrap()["kind"] == "compact").count(), 1);
            fs::remove_dir_all(prefix.parent().unwrap()).unwrap();
        }
    }

    #[test]
    fn admission_reopens_and_refuses_late_corruption_before_effects() {
        let (prefix, workspace) = fixture("admission-reopen");
        let cwd = fs::canonicalize(&workspace).unwrap();
        let ws = cwd.to_str().unwrap();
        session::recover(&prefix, "s", ws, "test", "post-tool", "now").unwrap();
        require_or_recover_session(&prefix, "s", ws, "test", "post-tool", "now").unwrap();
        let path = prefix.join("sessions/s/events.jsonl");
        let valid = fs::read(&path).unwrap();
        // A second check must reread, not reuse admission cached above.
        fs::write(&path, [b"null\n".as_slice(), &valid].concat()).unwrap();
        assert!(require_session(&prefix, "s", ws)
            .unwrap_err()
            .contains("origin must be the first"));
        fs::write(&path, [b"bad JSON\n".as_slice(), &valid].concat()).unwrap();
        assert!(require_session(&prefix, "s", ws)
            .unwrap_err()
            .contains("origin must be the first"));
        // Malformed legacy payload lines remain tolerated after the origin;
        // they cannot move or replace the source identity record.
        fs::write(&path, [&valid, b"bad JSON\n".as_slice()].concat()).unwrap();
        require_session(&prefix, "s", ws).unwrap();
        fs::write(&path, [&valid, b"{}\n\xff\n".as_slice()].concat()).unwrap();
        assert!(require_session(&prefix, "s", ws)
            .unwrap_err()
            .contains("cannot read session events"));
        let before_events = fs::read(&path).unwrap();
        let meta_path = prefix.join("sessions/s/meta.json");
        let before_meta = fs::read(&meta_path).unwrap();
        let event = json!({"session_id":"s", "cwd":cwd, "tool_name":"Read"});
        let out = run(
            &prefix,
            &workspace,
            "post-tool",
            &event,
            "later",
            1.0,
            "test",
            |_, _| panic!("corrupt history must not auto-save"),
        )
        .unwrap();
        assert!(!out["errors"].as_array().unwrap().is_empty());
        assert_eq!(fs::read(&path).unwrap(), before_events);
        assert_eq!(fs::read(&meta_path).unwrap(), before_meta);
        assert!(!prefix.join("hook-state/s.json").exists());
        fs::write(&path, &valid).unwrap();
        let mut meta: Value = serde_json::from_slice(&before_meta).unwrap();
        meta["workspace"] = json!("foreign");
        fs::write(&meta_path, serde_json::to_vec(&meta).unwrap()).unwrap();
        assert!(require_session(&prefix, "s", ws)
            .unwrap_err()
            .contains("workspace"));
        fs::remove_dir_all(prefix.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_start_has_its_opening_basis_before_it_folds_another_session() {
        let (prefix, workspace) = fixture("basis-before-fold");
        fs::write(workspace.join("a.txt"), "a\n").unwrap();
        for args in [
            &["init", "-q"][..],
            &["add", "."],
            &[
                "-c",
                "user.email=x@y",
                "-c",
                "user.name=x",
                "commit",
                "-q",
                "-m",
                "a",
            ],
        ] {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(&workspace)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        }
        let cwd = fs::canonicalize(&workspace).unwrap();
        start(&prefix, &workspace, "old");
        let edit = json!({"session_id":"old","cwd":cwd,"tool_name":"Edit",
            "tool_input":{"file_path":workspace.join("a.txt")}});
        run(
            &prefix,
            &workspace,
            "post-tool",
            &edit,
            "2026-12-03T00:00:01Z",
            1.0,
            "test",
            |_, _| unreachable!(),
        )
        .unwrap();
        let mut basis_at_fold = Vec::new();
        let out = run(
            &prefix,
            &workspace,
            "session-start",
            &json!({"session_id":"new","cwd":cwd,"source":"startup"}),
            "2026-12-03T00:00:02Z",
            2.0,
            "test",
            |sid, _| {
                assert_eq!(sid, Some("old"));
                basis_at_fold
                    .push(hook_state::load(&prefix, "new").unwrap().as_value()[OPEN_BASIS].clone());
                Ok(json!({"capsule_sha256":format!("sha256:{}", "a".repeat(64))}))
            },
        )
        .unwrap();
        assert!(out["errors"].as_array().unwrap().is_empty(), "{out}");
        assert_eq!(basis_at_fold.len(), 1, "{out}");
        assert!(basis_at_fold[0]["head"].is_string(), "{basis_at_fold:?}");
        assert!(out.get("folds_deferred").is_none(), "{out}");
        assert!(out.get("recovery_unchecked").is_none(), "{out}");
        fs::remove_dir_all(prefix.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_start_counts_only_sessions_it_found_with_facts_to_fold() {
        let (prefix, workspace) = fixture("pending-counted");
        let cwd = fs::canonicalize(&workspace).unwrap();
        start(&prefix, &workspace, "old");
        let edit = json!({"session_id":"old","cwd":cwd,"tool_name":"Edit",
            "tool_input":{"file_path":workspace.join("a.txt")}});
        run(
            &prefix,
            &workspace,
            "post-tool",
            &edit,
            "2026-12-03T00:00:01Z",
            1.0,
            "test",
            |_, _| unreachable!(),
        )
        .unwrap();
        // Another window holds the session when this start goes to fold it.
        let out = run(
            &prefix,
            &workspace,
            "session-start",
            &json!({"session_id":"new","cwd":cwd,"source":"startup"}),
            "2026-12-03T00:00:02Z",
            2.0,
            "test",
            |_, _| Err(format!("{}: held", session::SESSION_LOCK_BUSY)),
        )
        .unwrap();
        assert_eq!(out["folds_deferred"], 1, "{out}");
        assert!(out.get("recovery_unchecked").is_none(), "{out}");
        assert!(out.get("fold_failures").is_none(), "{out}");
        let state = hook_state::load(&prefix, "new").unwrap();
        assert_eq!(state.as_value()["folds_deferred"], 1);
        assert_eq!(state.as_value()["recovery_unchecked"], false);
        fs::remove_dir_all(prefix.parent().unwrap()).unwrap();
    }

    #[test]
    fn edits_do_not_save_and_only_verified_digest_resets_counters() {
        let (prefix, workspace) = fixture("counters");
        start(&prefix, &workspace, "s");
        let cwd = fs::canonicalize(&workspace).unwrap();
        let mut auto_calls = 0;
        let edit = json!({"session_id":"s","cwd":cwd,"tool_name":"Edit",
            "tool_input":{"file_path":workspace.join("a")}});
        let out = run(
            &prefix,
            &workspace,
            "post-tool",
            &edit,
            "2026-09-20T00:00:01Z",
            1.0,
            "test",
            |_, _| {
                auto_calls += 1;
                Ok(json!({"capsule_sha256":format!("sha256:{}", "a".repeat(64))}))
            },
        )
        .unwrap();
        assert_eq!(out["errors"], json!([]));
        assert_eq!(auto_calls, 0);
        assert_eq!(
            hook_state::load(&prefix, "s")
                .unwrap()
                .count("since_agent_save")
                .unwrap(),
            1
        );

        let invalid = json!({"session_id":"s","cwd":cwd,
            "tool_name":"mcp__cord-memory__memory_save","tool_response":{"capsule_sha256":"bad"}});
        run(
            &prefix,
            &workspace,
            "post-tool",
            &invalid,
            "2026-09-20T00:00:02Z",
            2.0,
            "test",
            |_, _| unreachable!(),
        )
        .unwrap();
        assert_eq!(
            hook_state::load(&prefix, "s")
                .unwrap()
                .count("since_agent_save")
                .unwrap(),
            2
        );

        let nested_failed = json!({"session_id":"s","cwd":cwd,
        "tool_name":"mcp__cord-memory__memory_save",
        "tool_response":{"structuredContent":{
            "result":"failed",
            "capsule_sha256":format!("sha256:{}", "d".repeat(64))
        }}});
        run(
            &prefix,
            &workspace,
            "post-tool",
            &nested_failed,
            "2026-09-20T00:00:03Z",
            3.0,
            "test",
            |_, _| unreachable!(),
        )
        .unwrap();
        assert_eq!(
            hook_state::load(&prefix, "s")
                .unwrap()
                .count("since_agent_save")
                .unwrap(),
            3
        );

        let digest_only = json!({"session_id":"s","cwd":cwd,
            "tool_name":"mcp__cord-memory__memory_save",
            "tool_response":{"capsule_sha256":format!("sha256:{}", "b".repeat(64))}});
        run(
            &prefix,
            &workspace,
            "post-tool",
            &digest_only,
            "2026-09-20T00:00:04Z",
            4.0,
            "test",
            |_, _| unreachable!(),
        )
        .unwrap();
        assert_eq!(
            hook_state::load(&prefix, "s")
                .unwrap()
                .count("since_agent_save")
                .unwrap(),
            4
        );

        let successful_mcp = json!({"session_id":"s","cwd":cwd,
        "tool_name":"mcp__cord-memory__memory_save",
        "tool_response":{"structuredContent":{
            "result":"pass",
            "capsule_sha256":format!("sha256:{}", "b".repeat(64))
        }}});
        run(
            &prefix,
            &workspace,
            "post-tool",
            &successful_mcp,
            "2026-09-20T00:00:05Z",
            5.0,
            "test",
            |_, _| unreachable!(),
        )
        .unwrap();
        assert_eq!(
            hook_state::load(&prefix, "s")
                .unwrap()
                .count("since_agent_save")
                .unwrap(),
            0
        );

        let edit_again = json!({"session_id":"s","cwd":cwd,"tool_name":"Edit",
            "tool_input":{"file_path":workspace.join("b")}});
        run(
            &prefix,
            &workspace,
            "post-tool",
            &edit_again,
            "2026-09-20T00:00:06Z",
            6.0,
            "test",
            |_, _| unreachable!(),
        )
        .unwrap();
        let textual_digest = json!({"session_id":"s","cwd":cwd,"tool_name":"Bash",
            "tool_input":{"command":"cord-plg --json memory save"},
            "tool_response":{"stdout":format!("saved sha256:{}\n", "e".repeat(64)),"stderr":""}});
        run(
            &prefix,
            &workspace,
            "post-tool",
            &textual_digest,
            "2026-09-20T00:00:07Z",
            7.0,
            "test",
            |_, _| unreachable!(),
        )
        .unwrap();
        assert_eq!(
            hook_state::load(&prefix, "s")
                .unwrap()
                .count("since_agent_save")
                .unwrap(),
            2
        );
        let empty_bash = json!({"session_id":"s","cwd":cwd,"tool_name":"Bash",
            "tool_input":{"command":"cord-plg --json memory save"},
            "tool_response":{"stdout":"{}\n","stderr":"","exit_code":0}});
        run(
            &prefix,
            &workspace,
            "post-tool",
            &empty_bash,
            "2026-09-20T00:00:08Z",
            8.0,
            "test",
            |_, _| unreachable!(),
        )
        .unwrap();
        assert_eq!(
            hook_state::load(&prefix, "s")
                .unwrap()
                .count("since_agent_save")
                .unwrap(),
            3
        );
        let failed_bash = json!({"session_id":"s","cwd":cwd,"tool_name":"Bash",
            "tool_input":{"command":"cord-plg --json memory save"},
            "tool_response":{"stdout":format!(
                "{{\"result\":\"failed\",\"capsule_sha256\":\"sha256:{}\"}}\n",
                "e".repeat(64)),"stderr":"","exit_code":0}});
        run(
            &prefix,
            &workspace,
            "post-tool",
            &failed_bash,
            "2026-09-20T00:00:09Z",
            9.0,
            "test",
            |_, _| unreachable!(),
        )
        .unwrap();
        assert_eq!(
            hook_state::load(&prefix, "s")
                .unwrap()
                .count("since_agent_save")
                .unwrap(),
            4
        );
        for (offset, receipt) in [
            json!({"result":"pass","capsule_sha256":format!("sha256:{}", "e".repeat(64)),"isError":true}),
            json!({"result":"pass","capsule_sha256":format!("sha256:{}", "e".repeat(64)),"ok":false}),
            json!({"result":"pass","capsule_sha256":format!("sha256:{}", "e".repeat(64)),"error":"save failed"}),
        ]
        .into_iter()
        .enumerate()
        {
            let flagged = json!({"session_id":"s","cwd":cwd,"tool_name":"Bash",
                "tool_input":{"command":"cord-plg --json memory save"},
                "tool_response":{"stdout":format!("{receipt}\n"),"stderr":"","exit_code":0}});
            run(
                &prefix,
                &workspace,
                "post-tool",
                &flagged,
                "2026-09-20T00:00:09Z",
                9.0,
                "test",
                |_, _| unreachable!(),
            )
            .unwrap();
            assert_eq!(
                hook_state::load(&prefix, "s")
                    .unwrap()
                    .count("since_agent_save")
                    .unwrap(),
                5 + offset as u64
            );
        }
        let bash_success = json!({"session_id":"s","cwd":cwd,"tool_name":"Bash",
            "tool_input":{"command":"cord-plg --json memory save"},
            "tool_response":{"stdout":format!(
                "diagnostic\n{{\"result\":\"pass\",\"capsule_sha256\":\"sha256:{}\"}}\n",
                "f".repeat(64)),"stderr":""}});
        run(
            &prefix,
            &workspace,
            "post-tool",
            &bash_success,
            "2026-09-20T00:00:10Z",
            10.0,
            "test",
            |_, _| unreachable!(),
        )
        .unwrap();
        assert_eq!(
            hook_state::load(&prefix, "s")
                .unwrap()
                .count("since_agent_save")
                .unwrap(),
            0
        );

        let (partial_prefix, partial_workspace) = fixture("missed-start-partial");
        session::recover(
            &partial_prefix,
            "s",
            fs::canonicalize(&partial_workspace)
                .unwrap()
                .to_str()
                .unwrap(),
            "claude-code",
            "post-tool",
            "2026-09-20T00:00:01Z",
        )
        .unwrap();
        fs::write(partial_prefix.join("sessions/s/events.jsonl"), b"").unwrap();
        let partial_meta = fs::read(partial_prefix.join("sessions/s/meta.json")).unwrap();
        let partial_event = json!({"session_id":"s","cwd":fs::canonicalize(&partial_workspace).unwrap(),
            "tool_name":"Edit","tool_input":{"file_path":partial_workspace.join("a")}});
        let partial = run(
            &partial_prefix,
            &partial_workspace,
            "post-tool",
            &partial_event,
            "2026-09-20T00:00:02Z",
            2.0,
            "claude-code",
            |_, _| unreachable!(),
        )
        .unwrap();
        assert!(!partial["errors"].as_array().unwrap().is_empty());
        assert_eq!(
            fs::read(partial_prefix.join("sessions/s/meta.json")).unwrap(),
            partial_meta
        );
        assert_eq!(
            fs::read(partial_prefix.join("sessions/s/events.jsonl")).unwrap(),
            b""
        );
        assert!(!partial_prefix.join("hook-state/s.json").exists());
        fs::remove_dir_all(partial_prefix.parent().unwrap()).unwrap();
        fs::remove_dir_all(prefix.parent().unwrap()).unwrap();
    }

    #[test]
    fn reminder_waits_for_a_successful_auto_save_and_survives_write_failure() {
        let (prefix, workspace) = fixture("reminder");
        start(&prefix, &workspace, "s");
        let cwd = fs::canonicalize(&workspace).unwrap();
        let event = json!({"session_id":"s","cwd":cwd,"tool_name":"Bash",
            "tool_input":{"command":"python -m unittest"},
            "tool_response":{"stdout":"Ran 2 tests\n\nOK\n","stderr":""}});
        let mut reminders = 0;
        for number in 1..=5 {
            let out = run(
                &prefix,
                &workspace,
                "post-tool",
                &event,
                "2026-09-20T00:00:01Z",
                number as f64,
                "test",
                |_, _| {
                    if number == 2 {
                        Err("synthetic save failure".into())
                    } else {
                        Ok(json!({"capsule_sha256":format!("sha256:{number:064x}")}))
                    }
                },
            )
            .unwrap();
            let text = out["output"]["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .unwrap_or_default();
            let nudged = text.contains("memory_save only what changed");
            assert_eq!(nudged, number == 3, "{out}");
            reminders += usize::from(nudged);
            if number == 2 {
                assert!(text.contains("NOT saved"));
                assert!(out.get("saved").is_none());
                assert_ne!(
                    hook_state::load(&prefix, "s").unwrap().as_value()[SAVE_REMINDER_SAID],
                    true
                );
            }
        }
        assert_eq!(reminders, 1);
        let state = hook_state::load(&prefix, "s").unwrap();
        assert_eq!(state.count("auto_saves").unwrap(), 4);
        assert_eq!(state.count("verifications_since_agent_save").unwrap(), 5);
        // A field absent in an older state means not yet said. Fail the write
        // after loading that state: the reminder must not masquerade as saved.
        let path = prefix.join("hook-state/s.json");
        let mut old = state.as_value();
        old.as_object_mut().unwrap().remove(SAVE_REMINDER_SAID);
        fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
        let out = run(
            &prefix,
            &workspace,
            "post-tool",
            &event,
            "2026-09-20T00:00:02Z",
            6.0,
            "test",
            |_, _| {
                fs::remove_file(&path).unwrap();
                fs::create_dir(&path).unwrap();
                Ok(json!({"capsule_sha256":format!("sha256:{}", "e".repeat(64))}))
            },
        )
        .unwrap();
        assert!(out["output"]["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("memory_save only what changed"));
        assert!(out["errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e.as_str().unwrap().contains("hook state save")));
        // Broken advisory state cannot disable fact saving or hold Stop forever.
        let out = run(
            &prefix,
            &workspace,
            "post-tool",
            &event,
            "2026-09-20T00:00:03Z",
            7.0,
            "test",
            |_, _| Ok(json!({"capsule_sha256":format!("sha256:{}", "f".repeat(64))})),
        )
        .unwrap();
        assert_eq!(out["saved"].as_array().unwrap().len(), 1);
        assert!(!out["errors"].as_array().unwrap().is_empty());
        let out = run(
            &prefix,
            &workspace,
            "stop",
            &json!({"session_id":"s","cwd":cwd}),
            "2026-09-20T00:00:04Z",
            8.0,
            "test",
            |_, _| unreachable!(),
        )
        .unwrap();
        assert!(out["output"].is_null());
        assert!(!out["errors"].as_array().unwrap().is_empty());
        fs::remove_dir_all(prefix.parent().unwrap()).unwrap();
    }

    #[test]
    fn read_only_effect_reads_only_the_bound_task_and_rules_out_everything_else() {
        let bound = || json!({"work_id":"work-a","storage_work_id":"work-a"});
        let start = |input: Value, accepted: bool, observed: &str| {
            (
                json!({"tool_name":"mcp__vcord__memory_start","tool_input":input}),
                json!({"start":true,"start_accepted":accepted,"observed_work_id":observed}),
            )
        };
        let effect = |(host, tool): (Value, Value)| read_only_effect(&host, &tool, bound);
        // (a) a verified read of the bound task; detail reads and other tools are neither.
        assert_eq!(
            effect(start(json!({"work_id":"work-a"}), true, "work-a")),
            Some(true)
        );
        assert_eq!(effect(start(json!({}), true, "work-a")), Some(true));
        assert_eq!(
            effect(start(
                json!({"work_id":"work-a","details":{"field":"stage"}}),
                false,
                ""
            )),
            None
        );
        assert_eq!(
            effect(start(json!({"history":{"kind":"prompt"}}), false, "")),
            None
        );
        assert_eq!(
            effect((json!({"tool_name":"ToolSearch"}), json!({"kind":"tool"}))),
            None
        );
        // (b) saves (either outcome), verification, a new or fresh task, a
        // failed start, a read of another task or with a conflict rule it out.
        for tool in [
            json!({"save":true,"save_accepted":true}),
            json!({"save":true,"save_accepted":false}),
            json!({"kind":"verification_observation"}),
        ] {
            assert_eq!(effect((json!({}), tool)), Some(false));
        }
        // A refused Cord verify leaves no observation and still counts; a tool
        // of another service that happens to be called verify does not.
        assert_eq!(
            effect((
                json!({"tool_name":"mcp__vcord__verify"}),
                json!({"kind":"tool"})
            )),
            Some(false)
        );
        for name in ["mcp__artifact_checker__verify", "artifact__verify"] {
            assert_eq!(
                effect((json!({"tool_name":name}), json!({"kind":"tool"}))),
                None
            );
        }
        assert_eq!(
            effect(start(json!({"new_task":true}), true, "work-b")),
            Some(false)
        );
        assert_eq!(
            effect(start(json!({"fresh":true}), true, "work-c")),
            Some(false)
        );
        assert_eq!(
            effect(start(json!({"work_id":"work-a"}), false, "")),
            Some(false)
        );
        assert_eq!(
            effect(start(json!({"work_id":"work-b"}), true, "work-b")),
            Some(false)
        );
        assert_eq!(effect(start(json!({}), true, "work-b")), Some(false));
        assert_eq!(
            effect(start(
                json!({"work_id":"work-b","details":{"field":"stage"}}),
                false,
                ""
            )),
            Some(false)
        );
        let (mut host, tool) = start(json!({"work_id":"work-a"}), true, "work-a");
        host["attribution_error"] = json!("work_id_conflict");
        assert_eq!(read_only_effect(&host, &tool, bound), Some(false));
        assert_eq!(
            read_only_effect(
                &json!({"attribution_error":"task_binding_stale"}),
                &json!({}),
                bound
            ),
            Some(false)
        );
        // No binding: the read cannot be shown to be of the bound task.
        assert_eq!(
            read_only_effect(
                &json!({"tool_input":{}}),
                &json!({"start":true,"start_accepted":true,"observed_work_id":"work-a"}),
                || Value::Null
            ),
            Some(false)
        );
    }

    #[test]
    fn a_window_that_only_read_its_bound_task_stops_without_a_reminder() {
        let git = |dir: &Path, args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(args)
                .current_dir(dir)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        let case = |name: &str| {
            let (prefix, workspace) = fixture(name);
            fs::write(workspace.join("a.txt"), "a\n").unwrap();
            git(&workspace, &["init", "-q"]);
            git(&workspace, &["add", "."]);
            git(&workspace, &["commit", "-q", "-m", "a"]);
            let cwd = fs::canonicalize(&workspace).unwrap();
            (prefix, workspace, cwd)
        };
        let hook = |prefix: &Path,
                    workspace: &Path,
                    sub: &str,
                    event: Value,
                    calls: &mut Vec<(Option<String>, String)>| {
            run(
                prefix,
                workspace,
                sub,
                &event,
                "2026-12-02T00:00:01Z",
                1.0,
                "test",
                |sid, note| {
                    calls.push((sid.map(str::to_owned), note.to_owned()));
                    Ok(json!({"capsule_sha256":format!("sha256:{}", "a".repeat(64))}))
                },
            )
            .unwrap()
        };
        let open = |prefix: &Path, workspace: &Path, cwd: &Path, source: &str| {
            let out = run(
                prefix,
                workspace,
                "session-start",
                &json!({"session_id":"s","cwd":cwd,"source":source}),
                "2026-12-02T00:00:00Z",
                0.0,
                "test",
                |_, _| unreachable!(),
            )
            .unwrap();
            assert!(out["errors"].as_array().unwrap().is_empty(), "{out}");
        };
        let mark = |prefix: &Path, key: &str| {
            let mut window = hook_state::load(prefix, "s").unwrap();
            window.set_value(key, Value::Bool(true));
            hook_state::save(prefix, "s", &mut window).unwrap();
        };
        let read =
            json!({"session_id":"s","tool_name":"ToolSearch","tool_input":{},"tool_response":{}});
        let stop = |cwd: &Path| json!({"session_id":"s","cwd":cwd,"stop_hook_active":false});

        // (a) Read the bound task, then only reads: Stop ends with the facts saved
        // to this window's selection, no block and no obligations list.
        let (prefix, workspace, cwd) = case("read-only-window");
        open(&prefix, &workspace, &cwd, "startup");
        let opened = hook_state::load(&prefix, "s").unwrap().as_value()[OPEN_BASIS].clone();
        assert!(opened["head"].is_string() && opened["dirty_fingerprint"].is_string());
        // A later SessionStart of the same window keeps the first basis.
        fs::write(workspace.join("b.txt"), "b\n").unwrap();
        open(&prefix, &workspace, &cwd, "startup");
        open(&prefix, &workspace, &cwd, "compact");
        assert_eq!(
            hook_state::load(&prefix, "s").unwrap().as_value()[OPEN_BASIS],
            opened
        );
        fs::remove_file(workspace.join("b.txt")).unwrap();
        mark(&prefix, BOUND_TASK_READ);
        let mut calls = Vec::new();
        let mut event = read.clone();
        event["cwd"] = json!(cwd);
        hook(&prefix, &workspace, "post-tool", event.clone(), &mut calls);
        let out = hook(&prefix, &workspace, "stop", stop(&cwd), &mut calls);
        assert!(out["output"].get("decision").is_none(), "{out}");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0.as_deref(), Some("s"));
        assert!(calls[0].1.starts_with("at stop, 1 tool calls"), "{calls:?}");
        assert_eq!(out["saved"].as_array().unwrap().len(), 1, "{out}");

        // (c) The workspace changed since opening and the change is still there:
        // the reminder holds the turn once.
        hook(&prefix, &workspace, "post-tool", event.clone(), &mut calls);
        fs::write(workspace.join("a.txt"), "changed\n").unwrap();
        let out = hook(&prefix, &workspace, "stop", stop(&cwd), &mut calls);
        assert_eq!(out["output"]["decision"], "block", "{out}");
        fs::remove_dir_all(prefix.parent().unwrap()).unwrap();

        // (b) Each rule-out keeps the reminder; so does a missing read or opening basis.
        for (name, verified, ruled_out, opened) in [
            ("ruled-out", true, true, true),
            ("never-read", false, false, true),
            ("no-opening", true, false, false),
        ] {
            let (prefix, workspace, cwd) = case(name);
            if opened {
                open(&prefix, &workspace, &cwd, "startup");
            } else {
                open(&prefix, &workspace, &cwd, "resume");
                assert!(hook_state::load(&prefix, "s").unwrap().as_value()[OPEN_BASIS].is_null());
            }
            if verified {
                mark(&prefix, BOUND_TASK_READ);
            }
            if ruled_out {
                mark(&prefix, READ_ONLY_RULED_OUT);
            }
            let mut calls = Vec::new();
            let mut event = read.clone();
            event["cwd"] = json!(cwd);
            hook(&prefix, &workspace, "post-tool", event, &mut calls);
            let out = hook(&prefix, &workspace, "stop", stop(&cwd), &mut calls);
            assert_eq!(out["output"]["decision"], "block", "{name}: {out}");
            fs::remove_dir_all(prefix.parent().unwrap()).unwrap();
        }

        // (c) An agent save exists: R1 alone decides, the read flag does not.
        let (prefix, workspace, cwd) = case("saved-then-edited");
        open(&prefix, &workspace, &cwd, "startup");
        mark(&prefix, BOUND_TASK_READ);
        let mut window = hook_state::load(&prefix, "s").unwrap();
        window.set_value(LAST_AGENT_SAVE, json!(format!("sha256:{}", "b".repeat(64))));
        hook_state::save(&prefix, "s", &mut window).unwrap();
        let mut calls = Vec::new();
        let mut event = read.clone();
        event["cwd"] = json!(cwd);
        hook(&prefix, &workspace, "post-tool", event, &mut calls);
        let out = hook(&prefix, &workspace, "stop", stop(&cwd), &mut calls);
        assert_eq!(out["output"]["decision"], "block", "{out}");
        fs::remove_dir_all(prefix.parent().unwrap()).unwrap();
    }

    #[test]
    fn verification_is_the_only_post_tool_auto_save_boundary() {
        let (prefix, workspace) = fixture("verification");
        start(&prefix, &workspace, "s");
        let cwd = fs::canonicalize(&workspace).unwrap();
        let event = json!({"session_id":"s","cwd":cwd,"tool_name":"Bash",
            "tool_input":{"command":"python -m unittest"},
            "tool_response":{"stdout":"Ran 2 tests\n\nOK\n","stderr":""}});
        let mut calls = 0;
        let out = run(
            &prefix,
            &workspace,
            "post-tool",
            &event,
            "2026-09-20T00:00:01Z",
            1.0,
            "test",
            |sid, note| {
                calls += 1;
                assert_eq!(sid, Some("s"));
                assert!(note.contains("verification ran: pass"));
                Ok(json!({"capsule_sha256":format!("sha256:{}", "c".repeat(64))}))
            },
        )
        .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(
            out["saved"][0]["capsule_sha256"],
            format!("sha256:{}", "c".repeat(64))
        );
        // The first verification carries its cost, not a save nudge.
        let context = out["output"]["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(context.contains("Recognized verifications this session: 1 run(s)"));
        assert!(!context.contains("memory_save"));
        fs::remove_dir_all(prefix.parent().unwrap()).unwrap();
    }

    #[test]
    fn unreadable_prompt_state_keeps_inferred_words_unassigned() {
        let (prefix, workspace) = fixture("unreadable-prompt");
        let cwd = fs::canonicalize(&workspace).unwrap();
        let workspace = cwd.to_str().unwrap();
        start(&prefix, &cwd, "s");
        hook_state::save(&prefix, "s", &mut hook_state::State::default()).unwrap();
        let path = prefix.join("hook-state/s.json");
        let original = fs::read(&path).unwrap();
        fs::write(&path, b"{").unwrap();
        let now = "2026-09-20T00:00:01Z";
        let event = json!({"session_id":"s", "cwd":workspace, "prompt":"Keep the report brief."});
        assert!(matches!(
            resolve_binding(&prefix, &cwd, "user-prompt", &event),
            Binding::UnreadablePrompt
        ));
        run(
            &prefix,
            &cwd,
            "user-prompt",
            &event,
            now,
            1.0,
            "test",
            |_, _| unreachable!(),
        )
        .unwrap();
        let session = session::read(&prefix, "s").unwrap();
        let row = session["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["text"] == event["prompt"])
            .unwrap();
        assert_eq!(row["attribution"], "unassigned");
        assert!(row.get("task_id").is_none() && row.get("work_id").is_none());

        let bind = |event: &Value| {
            bind_task(
                &prefix,
                workspace,
                "s",
                "s",
                event.as_object().unwrap(),
                now,
                true,
            )
        };
        assert_eq!(bind(&event)["attribution"], "unassigned");
        let named = json!({"work_id":"work-1234567890abcdef1234567890abcdef", "prompt":"Named instruction"});
        assert_eq!(Value::Object(bind(&named)), named);
        fs::write(&path, original).unwrap();
        let mut recovered = hook_state::load(&prefix, "s").unwrap();
        recovered.set_value(
            TASK_BINDING,
            json!({"workspace":workspace,"work_id":named["work_id"]}),
        );
        hook_state::save(&prefix, "s", &mut recovered).unwrap();
        assert_eq!(Value::Object(bind(row)), *row);
        fs::remove_dir_all(prefix.parent().unwrap()).unwrap();
    }

    #[test]
    fn missing_session_start_recovers_with_explicit_origin_and_no_start_history() {
        let (prefix, workspace) = fixture("missed-start");
        let cwd = fs::canonicalize(&workspace).unwrap();
        let event = json!({"session_id":"s","cwd":cwd,"tool_name":"Edit",
            "tool_input":{"file_path":workspace.join("a")}});
        let out = run(
            &prefix,
            &workspace,
            "post-tool",
            &event,
            "2026-09-20T00:00:01Z",
            1.0,
            "claude-code",
            |_, _| unreachable!(),
        )
        .unwrap();
        assert_eq!(out["errors"], json!([]));
        let recovered = session::read(&prefix, "s").unwrap();
        assert_eq!(recovered["meta"]["source"], "recovered:post-tool");
        assert_eq!(recovered["meta"]["recovered_origin"], "post-tool");
        assert!(recovered["meta"].get("started").is_none());
        let kinds = recovered["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event["kind"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(kinds, vec!["recovered", "tool"]);
        assert_eq!(
            hook_state::load(&prefix, "s")
                .unwrap()
                .count("since_agent_save")
                .unwrap(),
            1
        );
        fs::remove_dir_all(prefix.parent().unwrap()).unwrap();
    }

    #[test]
    fn corrupt_sessions_refuse_foreign_workspaces_record_and_closed_sessions_reopen() {
        fn state_with_counter(prefix: &Path) -> Vec<u8> {
            let mut state = hook_state::State::default();
            state.set_count("calls", 7);
            state.set_count("since_agent_save", 5);
            hook_state::save(prefix, "s", &mut state).unwrap();
            fs::read(prefix.join("hook-state/s.json")).unwrap()
        }

        fn assert_rejected_without_changes(
            prefix: &Path,
            workspace: &Path,
            now: &str,
            before_meta: &[u8],
            before_events: &[u8],
            before_state: &[u8],
        ) {
            let event = json!({"session_id":"s","cwd":fs::canonicalize(workspace).unwrap(),
                "tool_name":"Edit","tool_input":{"file_path":workspace.join("a")}});
            let out = run(
                prefix,
                workspace,
                "post-tool",
                &event,
                now,
                1.0,
                "test",
                |_, _| unreachable!(),
            )
            .unwrap();
            assert!(!out["errors"].as_array().unwrap().is_empty());
            assert_eq!(
                fs::read(prefix.join("sessions/s/meta.json")).unwrap(),
                before_meta
            );
            assert_eq!(
                fs::read(prefix.join("sessions/s/events.jsonl")).unwrap(),
                before_events
            );
            assert_eq!(
                fs::read(prefix.join("hook-state/s.json")).unwrap(),
                before_state
            );
        }

        let (corrupt_prefix, corrupt_workspace) = fixture("recover-corrupt");
        start(&corrupt_prefix, &corrupt_workspace, "s");
        let corrupt_state = state_with_counter(&corrupt_prefix);
        let corrupt_meta_path = corrupt_prefix.join("sessions/s/meta.json");
        fs::write(&corrupt_meta_path, b"{").unwrap();
        let corrupt_meta = fs::read(&corrupt_meta_path).unwrap();
        let corrupt_events = fs::read(corrupt_prefix.join("sessions/s/events.jsonl")).unwrap();
        assert_rejected_without_changes(
            &corrupt_prefix,
            &corrupt_workspace,
            "2026-09-20T00:00:02Z",
            &corrupt_meta,
            &corrupt_events,
            &corrupt_state,
        );
        fs::remove_dir_all(corrupt_prefix.parent().unwrap()).unwrap();

        let (foreign_prefix, foreign_workspace) = fixture("recover-foreign");
        let other = foreign_prefix.parent().unwrap().join("foreign-workspace");
        fs::create_dir(&other).unwrap();
        let other = fs::canonicalize(other).unwrap();
        session::open(
            &foreign_prefix,
            "s",
            other.to_str().unwrap(),
            "test",
            Some("startup"),
            "2026-09-20T00:00:00Z",
        )
        .unwrap();
        let foreign_state = state_with_counter(&foreign_prefix);
        let foreign_meta = fs::read(foreign_prefix.join("sessions/s/meta.json")).unwrap();
        let foreign_events = fs::read(foreign_prefix.join("sessions/s/events.jsonl")).unwrap();
        // Record first: the same host session working in another workspace is
        // recorded in that workspace's own log; the original is untouched.
        let here = fs::canonicalize(&foreign_workspace).unwrap();
        let event = json!({"session_id":"s","cwd":here,
            "tool_name":"Edit","tool_input":{"file_path":foreign_workspace.join("a")}});
        let out = run(
            &foreign_prefix,
            &foreign_workspace,
            "post-tool",
            &event,
            "2026-09-20T00:00:03Z",
            1.0,
            "test",
            |_, _| unreachable!(),
        )
        .unwrap();
        assert!(out["errors"].as_array().unwrap().is_empty(), "{out}");
        assert_eq!(
            fs::read(foreign_prefix.join("sessions/s/meta.json")).unwrap(),
            foreign_meta
        );
        assert_eq!(
            fs::read(foreign_prefix.join("sessions/s/events.jsonl")).unwrap(),
            foreign_events
        );
        assert_eq!(
            fs::read(foreign_prefix.join("hook-state/s.json")).unwrap(),
            foreign_state
        );
        let derived = world_session(&foreign_prefix, "s", here.to_str().unwrap()).unwrap();
        assert!(
            derived.starts_with("s.w") && derived.len() == "s.w".len() + 12,
            "{derived}"
        );
        let moved = fs::read_to_string(
            foreign_prefix
                .join("sessions")
                .join(&derived)
                .join("events.jsonl"),
        )
        .unwrap();
        assert!(moved.contains("\"files\":[\"a\"]"), "{moved}");
        assert_eq!(
            world_session(&foreign_prefix, &derived, here.to_str().unwrap()).unwrap(),
            derived
        );
        fs::remove_dir_all(foreign_prefix.parent().unwrap()).unwrap();

        let (closed_prefix, closed_workspace) = fixture("recover-closed");
        start(&closed_prefix, &closed_workspace, "s");
        session::end(&closed_prefix, "s", "stopped", "2026-09-20T00:00:01Z").unwrap();
        // An ended session is a folding hint (Stop ends every turn in Claude
        // Code; a sibling start may infer a kill). A new event proves it alive:
        // reopen and record it, never drop it.
        let event = json!({"session_id":"s","cwd":fs::canonicalize(&closed_workspace).unwrap(),
            "tool_name":"Edit","tool_input":{"file_path":closed_workspace.join("a")}});
        let out = run(
            &closed_prefix,
            &closed_workspace,
            "post-tool",
            &event,
            "2026-09-20T00:00:04Z",
            1.0,
            "test",
            |_, _| unreachable!(),
        )
        .unwrap();
        assert!(
            out["errors"].as_array().map_or(true, |e| e.is_empty()),
            "{out}"
        );
        let meta: Value =
            serde_json::from_slice(&fs::read(closed_prefix.join("sessions/s/meta.json")).unwrap())
                .unwrap();
        assert!(meta.get("ended").is_none(), "{meta}");
        let kinds: Vec<String> = fs::read_to_string(closed_prefix.join("sessions/s/events.jsonl"))
            .unwrap()
            .lines()
            .map(|l| {
                serde_json::from_str::<Value>(l).unwrap()["kind"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(
            kinds[kinds.len() - 2..],
            ["reopened".to_owned(), "tool".to_owned()],
            "{kinds:?}"
        );
        fs::remove_dir_all(closed_prefix.parent().unwrap()).unwrap();
    }

    #[test]
    fn missing_sid_and_foreign_workspace_create_no_state() {
        let (prefix, workspace) = fixture("identity");
        let other = prefix.parent().unwrap().join("other");
        fs::create_dir(&other).unwrap();
        let missing = json!({"cwd":fs::canonicalize(&workspace).unwrap(),"tool_name":"Edit"});
        let out = run(
            &prefix,
            &workspace,
            "post-tool",
            &missing,
            "2026-09-20T00:00:00Z",
            0.0,
            "test",
            |_, _| unreachable!(),
        )
        .unwrap();
        assert!(!out["errors"].as_array().unwrap().is_empty());
        assert!(!prefix.join("hook-state/default.json").exists());
        let foreign =
            json!({"session_id":"s","cwd":fs::canonicalize(&other).unwrap(),"tool_name":"Edit"});
        let out = run(
            &prefix,
            &workspace,
            "post-tool",
            &foreign,
            "2026-09-20T00:00:00Z",
            0.0,
            "test",
            |_, _| unreachable!(),
        )
        .unwrap();
        assert!(!out["errors"].as_array().unwrap().is_empty());
        assert!(!prefix.join("hook-state/s.json").exists());
        fs::remove_dir_all(prefix.parent().unwrap()).unwrap();
    }

    #[test]
    fn compact_mcp_save_result_is_still_a_save_receipt_for_hooks() {
        // C2a: hosts registered with CORD_PLG_MCP_DETAIL=compact pass the compact
        // projection as tool_response, either as the result object or its text.
        let full = json!({"content":[{"type":"text","text":"full"}],"structuredContent":{
            "result":"pass","capsule_sha256":format!("sha256:{}", "e".repeat(64)),"work_id":"work-1",
            "capsule_locator":"file:///x","checkpoint_kind":"workspace_continuation","binding":"not_run"}});
        let compact = crate::mcp_compact::project("memory_save", &full);
        assert!(successful_save_receipt(&compact));
        assert_eq!(
            successful_save_digest(&compact),
            Some(format!("sha256:{}", "e".repeat(64)))
        );
        let text = compact["content"][0]["text"].clone();
        assert!(successful_save_receipt(&text));
        let refused = crate::mcp_compact::project(
            "memory_save",
            &json!({"isError":true,
            "structuredContent":{"result":"failed","capsule_sha256":format!("sha256:{}", "e".repeat(64))}}),
        );
        assert!(!successful_save_receipt(&refused));
    }

    #[test]
    fn an_ambiguous_message_shown_again_after_another_display_is_recorded_again() {
        let all = |_: &Value| true;
        let a = json!({"message_id":"a","turn_id":"t"});
        let own = json!({"kind":"settlement_ambiguous","message_id":"a","turn_id":"t"});
        let b =
            json!({"kind":"settlement_provided","stage":"consent","message_id":"b","turn_id":"t"});
        // A, B, A: the window B opened must not outlive the last display.
        assert!(shown_since(&[own.clone(), b.clone()], &a, 0, all));
        // A, A: a plain redisplay records nothing new.
        assert!(!shown_since(&[own.clone()], &a, 0, all));
        let own_proposal = json!({"kind":"proposal_ambiguous","message_id":"a","turn_id":"t"});
        assert!(!shown_since(&[own.clone(), own_proposal], &a, 0, all));
        // Unnamed: only the same stretch can be this message.
        let unnamed = json!({"turn_id":"t"});
        let own_unnamed = json!({"kind":"proposal_ambiguous","turn_id":"t"});
        assert!(!shown_since(&[own_unnamed.clone()], &unnamed, 0, all));
        assert!(shown_since(
            &[own_unnamed, json!({"kind":"prompt"})],
            &unnamed,
            2,
            all
        ));
        // Another task's display is not what this task's user last saw here.
        assert!(!shown_since(&[own, b], &a, 0, |e: &Value| e["message_id"] == "a"));
    }

    #[test]
    fn a_retired_registration_marker_is_still_a_whole_line_marker() {
        let d = format!("sha256:{}", "a".repeat(64));
        let text = format!(
            "before\n**Cord registration: {d}**\nsee Cord registration: {d} here\nCord registration: s1.0\nCord registration: sha256:abc\n"
        );
        let found = registration_markers(&text);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].2, d);
        assert!(has_display_marker(&format!("Cord registration: {d}")));
        assert!(settlement_markers(&text).is_empty() && proposal_markers(&text).is_empty());
    }

    #[test]
    fn settlement_markers_are_whole_lines_with_a_group_label() {
        let text = "before\n**Cord settlement: s12.0**\nCord settlement： S3.1\nsee Cord settlement: s1.0 here\nCord settlement: r1.1\nCord settlement: s1\n";
        let found: Vec<String> = settlement_markers(text).into_iter().map(|m| m.2).collect();
        assert_eq!(found, ["s12.0", "s3.1"]);
        assert!(has_display_marker("Cord settlement: s1.0"));
        assert!(proposal_markers(text).is_empty());
    }

    #[test]
    fn the_settlement_block_says_what_consent_would_mean_and_that_this_is_a_preview() {
        let structure = json!({"revision": 2, "relations": [
            {"id":"r1.1","kind":"requirement","text":"check CI before every merge","accepted":"accepted","applicable":true,
             "settle_proposed":{"instance":{"task":{"work_id":"w","generation":null},"parent":"sha256:p","revision":2,"index":0},
                "of":2,"reason":"done","item":"CI passed on #431","basis":{"kind":"backing"}}},
            {"id":"r1.2","kind":"requirement","text":"install once","accepted":"accepted","applicable":true,
             "settle_proposed":{"instance":{"task":{"work_id":"w","generation":null},"parent":"sha256:p","revision":2,"index":0},
                "of":2,"reason":"done","item":"installed on 11-17","basis":null}}]});
        let task = crate::task_structure::TaskIdentity {
            work_id: "w".into(),
            generation: None,
        };
        let group = crate::task_structure::settle_group(&structure, &task).unwrap();
        assert!(group.whole);
        let states = |id: &str| {
            if id == "r1.1" {
                json!({"state": "stale", "check": "ci"})
            } else {
                json!({"state": "none"})
            }
        };
        assert!(settlement_block(&group, "work-1", "sha256:d", &states, true, 3).is_none());
        for (zh, layout) in [(true, 1), (false, 1), (true, 2), (false, 2)] {
            let text = settlement_block(&group, "work-1", "sha256:d", &states, zh, layout).unwrap();
            // Layout 2 says what layout 1 said, and only adds empty lines.
            let first = settlement_block(&group, "work-1", "sha256:d", &states, zh, 1).unwrap();
            assert_eq!(
                text.lines().filter(|l| !l.is_empty()).collect::<Vec<_>>(),
                first.lines().collect::<Vec<_>>()
            );
            if layout == 2 {
                // No line of prose directly under a list item: a Markdown
                // host would draw it as part of that item.
                let lines: Vec<&str> = text.lines().collect();
                for pair in lines.windows(2) {
                    let item = pair[0].trim_start().starts_with("- ");
                    let prose = !pair[1].is_empty() && !pair[1].trim_start().starts_with("- ");
                    assert!(!(item && prose), "{:?}", pair);
                }
                assert!(lines[1].is_empty() && lines.last().is_some_and(|l| !l.is_empty()));
                assert_eq!(lines[lines.len() - 2], "");
            }
            for needed in [
                "[s2.0]",
                "[r1.1] check CI before every merge",
                "[r1.2] install once",
                "CI passed on #431",
                "installed on 11-17",
                "stale",
                "sha256:d",
            ] {
                assert!(text.contains(needed), "{needed}: {text}");
            }
            let (command, effect, unchecked, none) = if zh {
                (
                    "`确认结清 work-1 sha256:d`",
                    "下列 2 条将不再作为现行要求，整组一起",
                    "agent 的说明，未核",
                    "无可回查的依据",
                )
            } else {
                (
                    "`confirm settlement work-1 sha256:d`",
                    "the 2 requirement(s) below stop being in force, all together",
                    "the agent's statement, not checked",
                    "No basis that can be looked up",
                )
            };
            for needed in [command, effect, unchecked, none] {
                assert!(text.contains(needed), "{needed}: {text}");
            }
        }
    }
}
