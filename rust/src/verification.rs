//! Verification use case shared by MCP and the native CLI. Transport adapters
//! own JSON/tool presentation; this module owns admission, execution, receipts,
//! managed routing, cache reuse and native observation recording.
use crate::work_selection::{self, Selection};
use crate::{checkpoint_ledger, verification_process, verify_record};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub use crate::verification_process::{signal, Signals};
const VERIFY_TIMEOUT_DEFAULT: i64 = 900;
const VERIFY_TIMEOUT_MAX: i64 = 3600;
const VERIFY_TAIL_CHARS: usize = 4000;

pub struct Context<'a> {
    /// None is the stateless CI policy: no route, cache or task/event writes.
    pub prefix: Option<&'a Path>,
    pub workspace: &'a Path,
    pub now: fn() -> String,
}

pub struct Outcome {
    pub receipt: Value,
    pub summary: String,
    pub refusal: Option<RouteRefusal>,
}

pub struct RouteRefusal {
    pub message: String,
    pub next_call: Option<Value>,
    pub workspace: PathBuf,
    pub work_id: Option<String>,
}

impl Outcome {
    fn executed(receipt: Value, summary: String) -> Self {
        Self {
            receipt,
            summary,
            refusal: None,
        }
    }
    pub fn exit_code(&self) -> i32 {
        if self.refusal.is_some() {
            return 2;
        }
        if self.receipt["continuation"].is_object() && self.receipt["exit_code"].is_null() {
            return 0; // a successful control request, never a verification pass
        }
        self.receipt["exit_code"]
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .unwrap_or(2)
    }
}

fn invalid<T>(message: impl Into<String>) -> Result<T, String> {
    Err(message.into())
}

/// The CLI has no MCP recovery projection, but retains the same conflict in
/// the bound task's ledger before returning a refusal. It never uses the
/// conflicting request identity as an attribution target.
pub fn record_binding_refusal(
    context: &Context<'_>,
    args: &Map<String, Value>,
    duration_ms: u64,
) -> Result<Value, String> {
    let prefix = context
        .prefix
        .ok_or("stateless verification has no task binding")?;
    let ws = crate::input::workspace_of(context.workspace, args)?;
    let bound = work_selection::process_work_id(None)?;
    let work = Selection::parse(bound.as_deref())?;
    Ok(checkpoint_ledger::record_unexecuted_refusal(
        prefix,
        &ws,
        work,
        "verify",
        "work_id_binding_conflict",
        &(context.now)(),
        duration_ms,
    ))
}

/// A declared command counts only from a committed, unmodified
/// .cord/verify.json: the project, not the agent in this session, chose it.
fn declared_command(ws: &Path, ident: &str) -> Result<(PathBuf, String), String> {
    let (root, declared) = verify_record::committed(ws)?;
    match declared.into_iter().find(|d| d.id == ident) {
        Some(d) => Ok((root, d.run)),
        None => invalid(format!(
            "no declared command '{ident}' in {}",
            verify_record::DECLARED
        )),
    }
}

fn last_chars(text: &str, n: usize) -> String {
    let count = text.chars().count();
    text.chars().skip(count.saturating_sub(n)).collect()
}

pub fn execute(context: &Context<'_>, args: &Map<String, Value>) -> Result<Outcome, String> {
    execute_with_task(context, args, None)
}

pub fn execute_with_task(
    context: &Context<'_>,
    args: &Map<String, Value>,
    task: Option<&work_selection::TaskContext>,
) -> Result<Outcome, String> {
    execute_impl(context, args, task, None)
}
pub(crate) fn execute_worker(
    context: &Context<'_>,
    args: &Map<String, Value>,
    task: &work_selection::TaskContext,
    sid: &str,
) -> Result<Outcome, String> {
    execute_impl(context, args, Some(task), Some(sid))
}
fn execute_impl(
    context: &Context<'_>,
    args: &Map<String, Value>,
    task: Option<&work_selection::TaskContext>,
    worker: Option<&str>,
) -> Result<Outcome, String> {
    if crate::verification_continuation::is_control(args) {
        return Ok(Outcome::executed(
            crate::verification_continuation::query(context, args, task)?,
            "verify: existing execution observation; query does not run a command\n".into(),
        ));
    }
    if args.contains_key("execution_id") {
        return invalid("execution_id is only valid with query or cancel");
    }
    let admitted = Instant::now();
    let mut ws = crate::input::workspace_of(context.workspace, args)?;
    let work_id = if context.prefix.is_some() {
        work_selection::request_work_id(args)?
    } else {
        if args.contains_key("work_id") || args.contains_key("request_id") {
            return invalid("stateless verification does not accept work_id or request_id");
        }
        None
    };
    let work = Selection::parse(work_id.as_deref())?;
    if let Some(prefix) = context.prefix {
        work_selection::require_registered(prefix, &ws, work)?;
    }
    if let (Some(prefix), Some(task)) = (context.prefix, task) {
        task.require_active(prefix)?;
        task.require_resource(&ws)?;
    }
    let attributed = task
        .map(|t| Selection::Work(t.work_id.as_str()))
        .unwrap_or(work);
    let command = args.get("command").filter(|v| !v.is_null());
    let ident = args.get("id").filter(|v| !v.is_null());
    if command.is_none() && ident.is_none() {
        return invalid("give command or id");
    }
    let timeout = match args.get("timeout_s") {
        None => VERIFY_TIMEOUT_DEFAULT,
        Some(Value::Number(n))
            if n.is_i64() && (1..=VERIFY_TIMEOUT_MAX).contains(&n.as_i64().unwrap_or(0)) =>
        {
            n.as_i64().unwrap_or(0)
        }
        Some(_) => {
            return invalid(format!(
                "timeout_s must be an integer from 1 to {VERIFY_TIMEOUT_MAX}"
            ))
        }
    };
    let deadline = admitted + Duration::from_secs(timeout as u64);
    let text = match command {
        None => None,
        Some(value) => match value.as_str().filter(|s| !s.trim().is_empty()) {
            Some(text) => Some(text),
            None => return invalid("command must be a non-empty string"),
        },
    };
    // A command that is a declared one (the same text up to surrounding
    // whitespace) is that declared command: agents pass the text as often as
    // the id. Given both, they must name the same command.
    let (command, tier, ident) = if let Some(ident) = ident {
        let Some(ident) = ident.as_str().filter(|s| !s.is_empty()) else {
            return invalid("id must be a non-empty string");
        };
        let (root, declared) = declared_command(&ws, ident)?;
        if text.is_some_and(|text| text.trim() != declared.trim()) {
            return invalid(format!(
                "command differs from the declared command '{ident}'; give one of them"
            ));
        }
        ws = root;
        (declared, "declared", Some(ident.to_owned()))
    } else {
        let text = text.unwrap_or_default();
        match verify_record::committed(&ws)
            .ok()
            .and_then(|(root, declared)| {
                let d = declared.into_iter().find(|d| d.run.trim() == text.trim())?;
                Some((root, d))
            }) {
            Some((root, d)) => {
                ws = root;
                (d.run, "declared", Some(d.id))
            }
            None => (text.to_owned(), "agent", None),
        }
    };
    let fresh = match args.get("fresh") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return invalid("fresh must be a boolean"),
    };
    let request_id = match args.get("request_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) if crate::public_verification::valid_request_id(id) => Some(id.as_str()),
        _ => return invalid("request_id must be 1..128 letters, digits, dots, underscores or hyphens, excluding ., .. and the reserved .cancel suffix"),
    };
    let expected_basis = match args.get("expected_basis") {
        None => None,
        Some(value) if value.is_object() => Some(value),
        _ => return invalid("expected_basis must be an object"),
    };
    let operation = match args.get("operation") {
        None => "wait",
        Some(Value::String(s)) if matches!(s.as_str(), "wait" | "submit" | "query" | "cancel") => s,
        _ => return invalid("unsupported managed verification operation"),
    };
    let cache = context.prefix.and_then(|prefix| {
        verify_record::Record::new(prefix, &ws, tier, ident.as_deref(), &command)
    });
    let before = if context.prefix.is_none() || cache.is_some() {
        crate::git_basis::identity(&ws).ok()
    } else {
        None
    };
    if expected_basis.is_some() && expected_basis != before.as_ref() {
        return invalid(
            "verification expected_basis differs from the current native basis; no command ran",
        );
    }
    let conditions = context
        .prefix
        .map(|prefix| crate::work_context::verification_context(prefix, &ws, work))
        .transpose()?
        .flatten();
    let condition_hash = conditions.as_ref().map(|c| &c["conditions_sha256"]);
    if args
        .get("expected_conditions")
        .is_some_and(|v| !crate::checkpoint_format::valid_digest(v) || Some(v) != condition_hash)
    {
        return invalid("verification expected_conditions differs; no command ran");
    }
    if let Some(prefix) = context.prefix {
        if let Some(route) = crate::public_verification::Route::load()? {
            let applies = match route.applies(ident.as_deref()) {
                Ok(applies) => applies,
                Err(message) => {
                    return Ok(Outcome {
                        receipt: checkpoint_ledger::record_unexecuted_refusal(
                            prefix,
                            &ws,
                            work,
                            "verify",
                            "managed_verification_unavailable",
                            &(context.now)(),
                            admitted.elapsed().as_millis() as u64,
                        ),
                        summary: String::new(),
                        refusal: Some(RouteRefusal {
                            message,
                            next_call: route.available_call(&ws, work),
                            workspace: ws,
                            work_id,
                        }),
                    });
                }
            };
            if applies && task.is_some_and(|t| t.storage_work_id.is_none()) {
                return invalid("task_context_managed_default_unsupported: use an explicit task for managed verification");
            }
            if applies && worker.is_some() {
                return invalid("verification_worker_route_changed");
            }
            if applies {
                let receipt = route.execute(
                    prefix,
                    &ws,
                    work,
                    ident.as_deref(),
                    &command,
                    before.as_ref(),
                    conditions.as_ref(),
                    request_id,
                    fresh,
                    admitted,
                    timeout as u64,
                    operation,
                )?;
                return Ok(Outcome::executed(
                    receipt,
                    "verify: isolated public result; native execution retained once\n".into(),
                ));
            }
        }
    }
    if operation == "submit" {
        return Ok(Outcome::executed(
            crate::verification_continuation::submit(
                context,
                args,
                task,
                before.as_ref(),
                conditions.as_ref(),
            )?,
            "verify: local continuation; accepted is not a command result\n".into(),
        ));
    }
    if operation != "wait" {
        return invalid(
            "local query/cancel require the returned execution_id, workspace and work_id",
        );
    }
    if let (Some(cache), Some(basis), false) = (
        &cache,
        &before,
        (fresh || context.prefix.is_none())
            || request_id.is_some()
            || verification_process::signal() != 0
            || Instant::now() >= deadline,
    ) {
        if let Some(mut receipt) = cache.load(basis).filter(|r| {
            (task.is_none_or(|t| t.generation.is_none())
                || r["recording"]["work_id"].as_str() == attributed.id())
                && (condition_hash.is_none()
                    || (Some(&r["conditions_sha256"]) == condition_hash
                        && r["conditions_window"] == "pass"))
        }) {
            receipt["reused"] = json!(true);
            let head = format!(
                "verify {}: exit {} ({tier}, reused: the code and the command are unchanged since {}; pass fresh: true to run again)\n",
                receipt["result"].as_str().unwrap_or(""),
                receipt["exit_code"],
                receipt["ran_at"].as_str().unwrap_or("the last run"),
            );
            if let Some(prefix) = context.prefix {
                crate::verification_events::record_for_work(
                    prefix,
                    &ws,
                    &mut receipt,
                    &(context.now)(),
                    attributed,
                );
            }
            return Ok(Outcome::executed(receipt, head));
        }
    }
    let ran_at = (context.now)();
    let collect =
        crate::public_verification::collect_intervals(work, &command, before.as_ref(), request_id)?;
    let mut attempt = if let Some(sid) = worker {
        Some(crate::execution_interval::Attempt::resume(
            context.prefix.unwrap(),
            sid,
            json!({"command":command,"basis":before,"verification_request_id":request_id,
                "work_id":attributed.id(),"execution_id":sid,"kind":"verification_lifecycle",
                "schema":"cord-execution-lifecycle/v1","ts":ran_at,"local_continuation":true}),
        )?)
    } else if collect {
        context
            .prefix
            .map(|prefix| {
                crate::execution_interval::Attempt::begin(
                    prefix,
                    &ws,
                    attributed,
                    json!({"command":command,"basis":before,"verification_request_id":request_id}),
                    &ran_at,
                )
            })
            .transpose()?
    } else {
        None
    };
    let run =
        verification_process::run_observed(&ws, &command, admitted, deadline, attempt.as_mut())
            .map_err(|e| format!("verification could not run: {e}"))?;
    let tail = last_chars(&run.tail, VERIFY_TAIL_CHARS);
    let mut receipt = json!({"result": if run.code == 0 { "pass" } else { "fail" }, "kind": verify_record::KIND,
        "tier": tier, "command": command, "exit_code": run.code, "output_sha256": run.digest,
        "output_tail": tail, "duration_ms": run.duration_ms as u64, "timed_out": run.timed_out,
        "pipefail": run.pipefail, "ran_at": ran_at, "cancelled": run.signal != 0,
        "signal": if run.signal == 0 { Value::Null } else { json!(run.signal) }});
    receipt["execution_interval"] = run.interval;
    if let Some(attempt) = attempt {
        receipt["_execution_id"] = json!(attempt.sid);
    }
    if let Some(ident) = &ident {
        receipt["id"] = json!(ident);
    }
    if let Some(request_id) = request_id {
        receipt["verification_request_id"] = json!(request_id);
    }
    // Bind the execution's stable world into its native observation, not only
    // the rebuildable cache. A saved cache basis cannot rebase an old pass.
    let after = crate::git_basis::identity(&ws).ok();
    if before.is_some() && before == after {
        receipt["basis"] = before.clone().unwrap();
    }
    if let (Some(prefix), Some(conditions)) = (context.prefix, &conditions) {
        receipt["conditions_sha256"] = conditions["conditions_sha256"].clone();
        receipt["conditions_window"] = json!(match crate::work_context::verification_window(
            prefix, &ws, work, conditions
        ) {
            Ok(true) => "pass",
            Ok(false) => "failed",
            Err(_) => "inconclusive",
        });
    }
    if let Some(prefix) = context.prefix {
        crate::verification_events::record_for_work(
            prefix,
            &ws,
            &mut receipt,
            &(context.now)(),
            attributed,
        );
    } else {
        receipt["recording"] = json!({"status":"not_applicable", "reason":"stateless"});
    }
    if task.is_none() && work.id().is_none() && context.prefix.is_some() {
        receipt["recording"]["attribution_reason"] = json!("no_task_selected_at_launch");
    }
    // Kept only when the run left the code as it found it: the receipt then
    // speaks for exactly that basis. A timeout is the environment, not a result.
    if let (Some(cache), Some(basis), false) = (&cache, &before, run.timed_out || run.signal != 0) {
        if after.as_ref() == Some(basis) {
            cache.store(basis, &receipt);
        }
    }
    let head = format!(
        "verify {}: exit {}{} ({tier}, {} ms)\n",
        receipt["result"].as_str().unwrap_or(""),
        run.code,
        if run.timed_out { " — timed out" } else { "" },
        run.duration_ms
    );
    Ok(Outcome::executed(receipt, head))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn wall_clock_jump_during_real_native_execution_keeps_monotonic_interval() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        fn jumping() -> String {
            if CALLS.fetch_add(1, Ordering::SeqCst) == 0 {
                "2030-01-01T00:00:00Z".into()
            } else {
                "2020-01-01T00:00:00Z".into()
            }
        }
        let root = std::env::temp_dir().join(format!("cord-clock-jump-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let prefix = root.join("prefix");
        let context = Context {
            prefix: Some(&prefix),
            workspace: &root,
            now: jumping,
        };
        let args = json!({"command":"sleep 0.05; printf actual-native-clock-control","fresh":true});
        let result = execute(&context, args.as_object().unwrap()).unwrap();
        assert_eq!(result.receipt["recording"]["status"], "recorded");
        let interval = &result.receipt["execution_interval"];
        let elapsed = interval["end_ns"].as_u64().unwrap() - interval["start_ns"].as_u64().unwrap();
        assert!((50_000_000..2_000_000_000).contains(&elapsed));
        let sid = result.receipt["recording"]["execution_id"]
            .as_str()
            .unwrap();
        let events = crate::session::read(context.prefix.unwrap(), sid).unwrap();
        let facts = events["events"].as_array().unwrap();
        for ts in ["2030-01-01T00:00:00Z", "2020-01-01T00:00:00Z"] {
            assert!(facts.iter().any(|e| e["ts"] == ts));
        }
        if interval["clock_domain"].is_string() {
            assert_eq!(
                crate::execution_interval::project(facts.iter()).unwrap()["complete"],
                true
            );
        }
        for (field, bad) in [
            ("clock_domain", json!("other-boot")),
            ("cleanup_confirmed", json!(false)),
        ] {
            let mut changed = facts.clone();
            changed
                .iter_mut()
                .find(|v| crate::verification_events::is_execution(v))
                .unwrap()["execution_interval"][field] = bad;
            assert_eq!(
                crate::execution_interval::project(changed.iter()).unwrap()["unknown_attempts"],
                1
            );
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stateless_runs_each_time_and_emits_no_managed_evidence() {
        let root =
            std::env::temp_dir().join(format!("cord-stateless-repeat-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir(&root).unwrap();
        let context = Context {
            prefix: None,
            workspace: &root,
            now: || "fixed".into(),
        };
        let args =
            json!({"command":"printf 'run\\n' >> runs; printf evidence; exit 7", "fresh":false});
        for _ in 0..2 {
            let result = execute(&context, args.as_object().unwrap()).unwrap();
            assert_eq!(result.exit_code(), 7);
            assert_eq!(result.receipt["result"], "fail");
            assert_eq!(result.receipt["output_tail"], "evidence");
            assert_eq!(result.receipt["recording"]["status"], "not_applicable");
            assert!(result.receipt.get("event_ref").is_none());
            assert!(result.receipt.get("reused").is_none());
            assert!(result.refusal.is_none());
        }
        assert_eq!(
            fs::read_to_string(root.join("runs"))
                .unwrap()
                .lines()
                .count(),
            2
        );
        assert_eq!(
            fs::read_dir(&root).unwrap().count(),
            1,
            "no cache, ledger or task store"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stateless_refuses_identity_and_stale_preconditions_before_execution() {
        let root =
            std::env::temp_dir().join(format!("cord-stateless-refusal-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir(&root).unwrap();
        let context = Context {
            prefix: None,
            workspace: &root,
            now: || "fixed".into(),
        };
        for extra in [
            json!({"work_id":"work-00000000000000000000000000000000"}),
            json!({"request_id":"retained"}),
            json!({"expected_basis":{}}),
            json!({"timeout_s":0}),
            json!({"fresh":"yes"}),
            json!({"id":"undeclared"}),
        ] {
            let mut args = json!({"command":"touch forbidden"})
                .as_object()
                .unwrap()
                .clone();
            args.extend(extra.as_object().unwrap().clone());
            assert!(execute(&context, &args).is_err());
            assert!(!root.join("forbidden").exists());
        }
        fs::remove_dir_all(root).unwrap();
    }
}
