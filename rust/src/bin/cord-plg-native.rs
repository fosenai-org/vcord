//! Installed Unix hot-path frontend: hook, start, save and close. There is no
//! compatibility route behind it.
use cord_plg_kernel::{
    checkpoint_format, checkpoint_ledger, checkpoint_prepare, git_basis, input, memory_save,
    session, start_projection,
    work_selection::{self, Selection},
};
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{self, BufRead, Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn hook_output_text(output: &Value) -> Option<String> {
    match output {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        value => Some(value.to_string()),
    }
}

#[derive(Default)]
struct Options {
    prefix: PathBuf,
    mode: String,
    op: String,
    sub: String,
    policy: Option<PathBuf>,
    session: Option<String>,
    session_repeated: bool,
    phase: Option<String>,
    carry: bool,
    // start only: the refusal outside a workspace names `start --fresh`.
    fresh: bool,
    new_task: bool,
    work_id: Option<String>,
    // mcp only: the installed CLI entry, for management reads.
    cli: Option<PathBuf>,
    // export-experience only.
    out: Option<PathBuf>,
    with_text: bool,
    // verify only: no installed prefix, managed route or event recording.
    stateless: bool,
    // history only.
    kind: Option<String>,
    grep: Option<String>,
    last: Option<usize>,
    max_bytes: Option<usize>,
    cursor: Option<String>,
    relation: Option<String>,
    // history only (W3 3a): prompts with no source link.
    unlinked: bool,
    // migrate-identity only: apply instead of preview.
    apply: bool,
    source_workspace: Option<PathBuf>,
    migration_plan: Option<String>,
    // report only: retrieve a provided report verbatim by id.
    report_id: Option<String>,
    // details only (W3 N3): the CLI form of memory_start(details).
    field: Option<String>,
    capsule: Option<String>,
    from: Option<u64>,
    offset: Option<u64>,
    observation: Option<String>,
    registration_workspace: Option<PathBuf>,
    expected_capsule: Option<String>,
    apply_plan: Option<String>,
    dry_run: bool,
}

fn parse() -> Result<Options, String> {
    let mut o = Options {
        mode: "text".into(),
        ..Options::default()
    };
    let mut args = env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--workspace" => {
                if o.registration_workspace.is_some() {
                    return Err("repeated workspace".into());
                }
                o.registration_workspace = Some(args.next().ok_or("missing workspace")?.into());
            }
            "--migration-plan" => {
                if o.migration_plan.is_some() {
                    return Err("repeated migration plan".into());
                }
                o.migration_plan = Some(args.next().ok_or("missing migration plan")?);
            }
            "--source-workspace" => {
                if o.source_workspace.is_some() {
                    return Err("repeated migration source".into());
                }
                let path = PathBuf::from(args.next().ok_or("missing source workspace")?);
                if !path.is_absolute() {
                    return Err("migration source must be an absolute path".into());
                }
                o.source_workspace = Some(path);
            }
            "--expected-capsule" => {
                if o.expected_capsule.is_some() {
                    return Err("repeated expected capsule".into());
                }
                o.expected_capsule = Some(args.next().ok_or("missing expected capsule")?);
            }
            "--apply-plan" => {
                if o.apply_plan.is_some() {
                    return Err("repeated apply plan".into());
                }
                o.apply_plan = Some(args.next().ok_or("missing apply plan")?);
            }
            "--dry-run" => {
                if o.dry_run {
                    return Err("repeated dry run".into());
                }
                o.dry_run = true;
            }
            "--prefix" => o.prefix = args.next().ok_or("missing prefix")?.into(),
            // Accepted from older shell entries; the compatibility route is gone.
            "--legacy-cli" => {
                args.next().ok_or("missing legacy CLI")?;
            }
            "--mode" => o.mode = args.next().ok_or("missing mode")?,
            "--policy" => o.policy = Some(args.next().ok_or("missing policy")?.into()),
            "--session" => {
                if o.session.is_some() {
                    o.session_repeated = true;
                }
                o.session = Some(args.next().ok_or("missing session")?);
            }
            "--phase" => o.phase = Some(args.next().ok_or("missing phase")?),
            "--carry-over" => o.carry = true,
            "--fresh" => o.fresh = true,
            "--apply" => o.apply = true,
            "--new-task" => {
                if o.new_task {
                    return Err("repeated argument: --new-task".into());
                }
                o.new_task = true;
            }
            "--work-id" => {
                if o.work_id.is_some() {
                    return Err("repeated argument: --work-id".into());
                }
                o.work_id = Some(args.next().ok_or("missing work id")?);
            }
            "--cli" => o.cli = Some(args.next().ok_or("missing cli")?.into()),
            "--out" => o.out = Some(args.next().ok_or("missing output path")?.into()),
            "--with-text" => o.with_text = true,
            "--stateless" => o.stateless = true,
            "--kind" => o.kind = Some(args.next().ok_or("missing kind")?),
            "--grep" => o.grep = Some(args.next().ok_or("missing text")?),
            "--cursor" => o.cursor = Some(args.next().ok_or("missing history cursor")?),
            "--relation" => o.relation = Some(args.next().ok_or("missing relation id")?),
            "--unlinked" => o.unlinked = true,
            "--report-id" => o.report_id = Some(args.next().ok_or("missing report id")?),
            "--field" => o.field = Some(args.next().ok_or("missing field")?),
            "--capsule" => o.capsule = Some(args.next().ok_or("missing capsule digest")?),
            "--observation" => {
                o.observation = Some(args.next().ok_or("missing observation digest")?)
            }
            "--from" | "--offset" => {
                let n = args
                    .next()
                    .ok_or("missing position")?
                    .parse()
                    .map_err(|_| format!("{a} needs a number"))?;
                if a == "--from" {
                    o.from = Some(n);
                } else {
                    o.offset = Some(n);
                }
            }
            "--max-bytes" => {
                o.max_bytes = Some(
                    args.next()
                        .ok_or("missing byte budget")?
                        .parse()
                        .map_err(|_| "--max-bytes needs a number")?,
                )
            }
            "--last" => {
                o.last = Some(
                    args.next()
                        .ok_or("missing count")?
                        .parse()
                        .map_err(|_| "--last needs a number")?,
                )
            }
            "start"
            | "save"
            | "auto"
            | "merge"
            | "fork"
            | "join"
            | "close"
            | "hook"
            | "session-audit"
            | "ledger-audit"
            | "generation-audit"
            | "structure-audit"
            | "mcp"
            | "mcp-call"
            | "export-experience"
            | "report"
            | "history"
            | "workflow"
            | "verification-worker"
            | "verify"
            | "verification-plan"
            | "classify-reports"
            | "store-query"
            | "state-transfer"
            | "work-context"
            | "host-status"
            | "register-task"
            | "migrate-identity"
            | "details"
            | "project"
                if o.op.is_empty() =>
            {
                o.op = a;
                if o.op == "hook" {
                    o.sub = args.next().ok_or("missing hook event")?;
                }
            }
            _ => return Err(format!("unsupported native argument: {a}")),
        }
    }
    if (o.prefix.as_os_str().is_empty() && !o.stateless && o.op != "verification-plan")
        || o.op.is_empty()
        || !matches!(o.mode.as_str(), "json" | "text" | "agent" | "hook")
    {
        return Err("invalid native invocation".into());
    }
    if o.op == "register-task" {
        if o.mode != "json"
            || o.registration_workspace.is_none()
            || o.expected_capsule.is_none()
            || o.work_id.is_none()
            || o.dry_run == o.apply_plan.is_some()
            || o.apply
            || o.new_task
            || o.fresh
            || o.phase.is_some()
            || o.session.is_some()
            || o.policy.is_some()
            || o.carry
            || o.kind.is_some()
            || o.grep.is_some()
            || o.last.is_some()
            || o.max_bytes.is_some()
            || o.cursor.is_some()
            || o.relation.is_some()
            || o.unlinked
            || o.out.is_some()
            || o.with_text
            || o.cli.is_some()
            || o.stateless
            || o.report_id.is_some()
            || o.field.is_some()
            || o.capsule.is_some()
            || o.from.is_some()
            || o.offset.is_some()
            || o.observation.is_some()
        {
            return Err("register-task requires JSON, workspace, work-id, expected-capsule and exactly one of dry-run/apply-plan".into());
        }
    } else if o.registration_workspace.is_some()
        || o.expected_capsule.is_some()
        || o.apply_plan.is_some()
        || o.dry_run
    {
        return Err("registration_argument_unsupported".into());
    }
    if o.stateless && (o.op != "verify" || !o.prefix.as_os_str().is_empty() || o.work_id.is_some())
    {
        return Err("--stateless is only valid for verify without prefix or work_id".into());
    }
    if o.op == "verification-plan" && !o.prefix.as_os_str().is_empty() {
        return Err("verification-plan does not use an installed prefix".into());
    }
    if matches!(
        o.op.as_str(),
        "verify"
            | "verification-plan"
            | "classify-reports"
            | "store-query"
            | "state-transfer"
            | "work-context"
            | "host-status"
            | "project"
    ) && (o.mode != "json"
        || o.phase.is_some()
        || o.session.is_some()
        || o.policy.is_some()
        || o.carry
        || o.kind.is_some()
        || o.grep.is_some()
        || o.last.is_some())
    {
        return Err(format!(
            "{} requires --mode json and its parameters on stdin",
            o.op
        ));
    }
    if o.fresh && o.op != "start" {
        return Err("unsupported native argument: --fresh".into());
    }
    if o.op == "project" && o.work_id.is_some() {
        return Err("project task selection must be specified in JSON work_id".into());
    }
    Selection::parse(o.work_id.as_deref())?;
    // MCP resolves each tool request through this same selector. Do not turn
    // the server itself (or world-wide management reads) into a task operation.
    if matches!(
        o.op.as_str(),
        "start"
            | "save"
            | "auto"
            | "merge"
            | "fork"
            | "join"
            | "close"
            | "hook"
            | "report"
            | "history"
            | "workflow"
            | "state-transfer"
            | "details"
    ) || (o.op == "export-experience" && o.work_id.is_some())
    {
        o.work_id = work_selection::process_work_id(o.work_id.as_deref())?;
    }
    if o.new_task
        && (o.op != "start"
            || o.fresh
            || o.work_id.is_some()
            || o.mode == "hook"
            || o.mode == "agent")
    {
        return Err("new_task_conflict".into());
    }
    if o.fresh && o.work_id.is_some() {
        return Err("fresh_work_id_conflict".into());
    }
    if o.work_id.is_some()
        && !matches!(
            o.op.as_str(),
            "start"
                | "save"
                | "auto"
                | "merge"
                | "fork"
                | "join"
                | "close"
                | "hook"
                | "report"
                | "history"
                | "workflow"
                | "verify"
                | "export-experience"
                | "state-transfer"
                | "register-task"
                | "details"
        )
    {
        return Err("work_id_unsupported_operation".into());
    }
    if o.migration_plan.is_some() && (!o.apply || o.op != "migrate-identity") {
        return Err("migration plan requires migrate-identity --apply".into());
    }
    if o.source_workspace.is_some() && o.op != "migrate-identity" {
        return Err("source workspace is only valid for identity migration".into());
    }
    let details_args = o.field.is_some()
        || o.capsule.is_some()
        || o.from.is_some()
        || o.offset.is_some()
        || o.observation.is_some();
    if details_args != (o.op == "details")
        || (o.op == "details" && (o.field.is_none() || o.capsule.is_none()))
    {
        return Err("--field / --capsule / --from / --offset / --observation are only valid with details, which needs --field and --capsule".into());
    }
    if (o.out.is_some() || o.with_text) != (o.op == "export-experience")
        || (o.op == "export-experience" && o.out.is_none())
    {
        return Err("--out / --with-text are only valid with export-experience".into());
    }
    if o.unlinked && o.op != "history" {
        return Err("--unlinked is only valid with history".into());
    }
    if o.cli.is_some() != matches!(o.op.as_str(), "mcp" | "mcp-call") {
        return Err("--cli is only valid with mcp".into());
    }
    if o.op == "close" && (o.phase.is_some() || o.session.is_some() || o.policy.is_some()) {
        return Err("invalid close invocation".into());
    }
    Ok(o)
}

fn now() -> Result<(String, f64), String> {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?;
    let seconds: libc::time_t = d.as_secs().try_into().map_err(|_| "clock out of range")?;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: two valid, independent pointers, gmtime_r initializes tm on success.
    if unsafe { libc::gmtime_r(&seconds, &mut tm) }.is_null() {
        return Err("clock unavailable".into());
    }
    Ok((
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        ),
        d.as_secs_f64(),
    ))
}

const PLAIN_SAVE_RETIRED: &str = "fields_json_invalid: plain-text and empty saves are retired; \
pipe JSON fields (for example {\"stage_note\":\"...\"} with --merge, or the five fields), \
or use --auto to save what the tool saw";

fn is_git(workspace: &Path) -> Result<bool, String> {
    git_basis::is_workspace(workspace)
}

fn verify_cli(o: &Options) -> Result<i32, String> {
    let _signals = cord_plg_kernel::verification::Signals::install()
        .map_err(|e| format!("verification signal setup failed: {e}"))?;
    let admitted = std::time::Instant::now();
    let (raw, eof) = input::read_bytes(
        0,
        Duration::from_secs(120),
        1 << 20,
        Some(|| cord_plg_kernel::verification::signal() != 0),
    )?;
    if !eof {
        return Err("verify input did not reach EOF before its deadline".into());
    }
    let mut args = checkpoint_format::parse_exact(&raw)?
        .as_object()
        .cloned()
        .ok_or("verify expects a JSON object")?;
    if let Some(work) = &o.work_id {
        if args
            .get("work_id")
            .is_some_and(|value| value.as_str() != Some(work))
        {
            return Err("work_id_argument_conflict".into());
        }
        args.insert("work_id".into(), json!(work));
    }
    let workspace = env::current_dir().map_err(|e| e.to_string())?;
    let context = cord_plg_kernel::verification::Context {
        prefix: if o.stateless { None } else { Some(&o.prefix) },
        workspace: &workspace,
        now: || now().map(|(ts, _)| ts).unwrap_or_default(),
    };
    match cord_plg_kernel::verification::execute(&context, &args) {
        Ok(outcome) => {
            let status = outcome.exit_code();
            println!("{}", outcome.receipt);
            Ok(status)
        }
        Err(reason) if reason == "work_id_binding_conflict" && !o.stateless => {
            let receipt = cord_plg_kernel::verification::record_binding_refusal(
                &context,
                &args,
                admitted.elapsed().as_millis() as u64,
            )?;
            println!("{receipt}");
            Ok(2)
        }
        Err(reason) => Err(reason),
    }
}

// Private read-only transport for management stats. No workspace selection,
// execution receipt or task mutation: this reuses the production classifier.
fn classify_reports(prefix: &Path) -> Result<i32, String> {
    let (rules, digest) = cord_plg_kernel::rules::load_report_rules(prefix)?;
    let mut output = io::stdout().lock();
    let mut emit = |value: Value| -> Result<(), String> {
        writeln!(output, "{value}").map_err(|e| e.to_string())?;
        output.flush().map_err(|e| e.to_string())
    };
    emit(json!({"rules_available":!rules.is_empty(),"rules_sha256":digest}))?;
    let mut input = io::stdin().lock();
    loop {
        // Same 4 MiB event envelope as hook input; bound a line, not history.
        let mut line = Vec::new();
        input
            .by_ref()
            .take(4 * 1024 * 1024 + 1)
            .read_until(b'\n', &mut line)
            .map_err(|e| e.to_string())?;
        if line.is_empty() {
            break;
        }
        if line.len() > 4 * 1024 * 1024 {
            return Err("report_event_too_large".into());
        }
        let result = checkpoint_format::parse_exact(&line)
            .and_then(|event| cord_plg_kernel::derive::classify(&event, &rules));
        emit(match result {
            Ok(value) => json!({"recognized":!value.is_null()}),
            Err(error) => json!({"recognized":false,"error":error}),
        })?;
    }
    Ok(0)
}

fn execute(o: &mut Options) -> Result<i32, String> {
    if o.op == "verification-plan" {
        // Private transport for plg-gate.py; no execution, prefix or task state.
        let (raw, eof) = input::read_bytes(0, Duration::from_secs(30), 1 << 20, None)?;
        if !eof {
            return Err("verification plan input deadline".into());
        }
        let request = checkpoint_format::parse_exact(&raw)?;
        println!("{}", cord_plg_kernel::verify_record::gate_plan(&request)?);
        return Ok(0);
    }
    if o.op == "verify" && o.stateless {
        // A stateless check does not inspect any installed prefix or configure
        // the persistent Git/verification caches, even when env bindings exist.
        return verify_cli(o);
    }
    let bundle_report = env::var("CORD_PLG_MCP_START_BUNDLE")
        .ok()
        .and_then(|wanted| match wanted.as_str() {
            "1" => Some(start_projection::TaskReport::ByTrigger),
            start_projection::BUNDLE_WITHOUT_REPORT => Some(start_projection::TaskReport::Skipped),
            start_projection::BUNDLE_WITH_OPEN_SOURCES => {
                Some(start_projection::TaskReport::OpenSources)
            }
            _ => None,
        })
        .filter(|_| o.op == "start" && o.mode == "json");
    let mcp_bundle = bundle_report.is_some();
    if fs::symlink_metadata(&o.prefix)
        .map_err(|_| "prefix_unavailable")?
        .file_type()
        .is_symlink()
    {
        return Err("prefix_not_canonical".into());
    }
    o.prefix = fs::canonicalize(&o.prefix).map_err(|_| "prefix_unavailable")?;
    if o.op == "mcp" || o.op == "mcp-call" {
        // D1: one request as a process. The forwarder (D2) and the acceptance
        // suite send one envelope on stdin; the reply is one JSON line. The
        // envelope is read first so its workspace can be the server's.
        let envelope = if o.op == "mcp-call" {
            let limit = cord_plg_kernel::mcp::call::REQUEST_MAX_BYTES + 1;
            match input::read_bytes(0, Duration::from_secs(30), limit, None) {
                Ok((raw, true)) => Some(raw),
                Ok((_, false)) => return Err("mcp_call_input_deadline".into()),
                // Over the bound: refused in-band as an oversized envelope.
                Err(_) => Some(vec![b' '; limit]),
            }
        } else {
            None
        };
        let workspace = envelope
            .as_deref()
            .and_then(|raw| cord_plg_kernel::mcp::call::Envelope::parse(raw).ok())
            .and_then(|e| e.workspace);
        // The MCP server: this verified binary answers every tool call.
        let server = cord_plg_kernel::mcp::Server {
            prefix: o.prefix.clone(),
            // Tool calls run this binary again; an instrumented wrapper may
            // stand in for it (as CORD_PLG_MCP_CLI did for the CLI).
            native: match env::var_os("CORD_PLG_MCP_NATIVE") {
                Some(path) if !path.is_empty() => PathBuf::from(path),
                _ => env::current_exe().map_err(|e| e.to_string())?,
            },
            cli: o.cli.clone().ok_or("missing cli")?,
            workspace: match workspace {
                Some(workspace) => workspace,
                None => env::var_os("CORD_PLG_MCP_WORKSPACE")
                    .map(PathBuf::from)
                    .map_or_else(env::current_dir, Ok)
                    .map_err(|e| e.to_string())?,
            },
            version: env::var("CORD_PLG_MCP_VERSION").unwrap_or_else(|_| "0".into()),
            now: || now().map(|(ts, _)| ts).unwrap_or_default(),
            delivered: Default::default(),
            task_context: Default::default(),
            installation: Default::default(),
            client_info: Default::default(),
        };
        // W1: bind to the generation this process is (the bootstrap's
        // verified digest, else this executable's bytes) before serving, and
        // keep the handoff out of the environment of what the server spawns.
        server.bind_installation();
        env::remove_var(cord_plg_kernel::mcp::STARTUP_DIGEST_ENV);
        if let Some(raw) = envelope {
            // The host's TERM/INT reaches this process through the forwarder:
            // the same handlers as the one-process server, so a running
            // verification is cancelled and recorded, never killed silently.
            let reply = cord_plg_kernel::mcp::call::serve_once_guarded(&server, &raw)?;
            println!("{reply}");
            return Ok(0);
        }
        return Ok(cord_plg_kernel::mcp::serve(&server));
    }
    // Core execution is retired. Detect legacy material before session writes,
    // Git probing or ordinary Python compatibility; never interpret or adopt it.
    for name in ["bin/cord", "pin.json", "pins/cord-core.json", "handoffs"] {
        match fs::symlink_metadata(o.prefix.join(name)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err("legacy_core_state_requires_explicit_migration".into()),
        }
    }
    // A prefix holding a (retired) SQLite session store is refused, never
    // read as file sessions.
    session::ensure_file_store(&o.prefix)?;
    if o.op == "project" {
        let (raw, eof) = input::read_bytes(0, Duration::from_secs(30), 64 * 1024, None)?;
        if !eof {
            return Err("project_input_deadline".into());
        }
        let v = checkpoint_format::parse_exact(&raw)?;
        let args = v.as_object().ok_or("project_object_required")?;
        println!(
            "{}",
            cord_plg_kernel::checkpoint_store::project::execute(&o.prefix, args)?
        );
        return Ok(0);
    }
    if o.op == "work-context" {
        let (raw, eof) = input::read_bytes(0, Duration::from_secs(30), 1 << 20, None)?;
        if !eof {
            return Err("work_context_input_deadline".into());
        }
        let value = checkpoint_format::parse_exact(&raw)?;
        let args = value.as_object().ok_or("work_context_invalid")?;
        let reply = cord_plg_kernel::work_context::observe(&o.prefix, args)?;
        println!("{reply}");
        return Ok(0);
    }
    if o.op == "details" {
        // W3 N3: the same reader as memory_start(details), for hook/CLI hosts.
        let server = cord_plg_kernel::mcp::Server {
            prefix: o.prefix.clone(),
            native: env::current_exe().map_err(|e| e.to_string())?,
            cli: PathBuf::new(),
            workspace: env::current_dir().map_err(|e| e.to_string())?,
            version: "cli".into(),
            now: || now().map(|(ts, _)| ts).unwrap_or_default(),
            delivered: Default::default(),
            task_context: Default::default(),
            installation: Default::default(),
            client_info: Default::default(),
        };
        let field = o.field.clone().unwrap_or_default();
        let items = cord_plg_kernel::checkpoint_items::ITEM_FIELDS.contains(&field.as_str());
        let mut query = serde_json::Map::new();
        query.insert("field".into(), json!(field));
        query.insert("capsule_sha256".into(), json!(o.capsule));
        // Items are read by position (`--from`) and a chunked item continues
        // by `--offset`; a byte field (stage, summary, evidenceRefs) by offset.
        if let Some(n) = o.from {
            query.insert(if items { "from" } else { "offset" }.into(), json!(n));
        }
        if let Some(n) = o.offset {
            if !items {
                return Err(
                    "--offset continues a chunked item; a byte field is read with --from".into(),
                );
            }
            query.insert("offset".into(), json!(n));
        }
        if let Some(n) = o.max_bytes {
            query.insert("max_bytes".into(), json!(n));
        }
        if let Some(sha) = &o.observation {
            query.insert("observation_sha256".into(), json!(sha));
        }
        let workspace = server.workspace.clone();
        let reply =
            cord_plg_kernel::mcp::details_cli(&server, &workspace, o.work_id.as_deref(), &query)?;
        println!("{reply}");
        return Ok(0);
    }
    if o.op == "host-status" {
        // Internal management transport for install/doctor, not an agent tool.
        let (raw, eof) = input::read_bytes(0, Duration::from_secs(10), 1 << 20, None)?;
        if !eof {
            return Err("host_status_input_deadline".into());
        }
        let state = checkpoint_format::parse_exact(&raw)?;
        let reply = cord_plg_kernel::host_status::query(
            &o.prefix,
            &env::current_dir().map_err(|e| e.to_string())?,
            &state,
        );
        println!("{reply}");
        return Ok(0);
    }
    if o.op == "store-query" {
        let (raw, eof) = input::read_bytes(0, Duration::from_secs(120), 1 << 20, None)?;
        if !eof {
            return Err("store query input deadline".into());
        }
        let value = checkpoint_format::parse_exact(&raw)?;
        let args = value
            .as_object()
            .ok_or("store query expects a JSON object")?;
        let reply = cord_plg_kernel::checkpoint_store::management_query(&o.prefix, args)?;
        println!("{reply}");
        return Ok(0);
    }
    if o.op == "register-task" {
        let reply = cord_plg_kernel::checkpoint_store::repo_task::source::register(
            &o.prefix,
            o.registration_workspace
                .as_deref()
                .ok_or("workspace_required")?,
            o.work_id.as_deref().ok_or("work_id_required")?,
            o.expected_capsule
                .as_deref()
                .ok_or("expected_capsule_required")?,
            o.dry_run,
            o.apply_plan.as_deref(),
        )?;
        println!("{reply}");
        return Ok(0);
    }
    git_basis::set_cache_dir(&o.prefix);
    cord_plg_kernel::checkpoint_store::install_identity_resolver(&o.prefix);
    if o.apply && o.op != "migrate-identity" {
        return Err("apply_unsupported_operation".into());
    }
    if o.op == "migrate-identity" {
        let workspace = env::current_dir().map_err(|e| e.to_string())?;
        let reply = if let Some(plan) = &o.migration_plan {
            cord_plg_kernel::checkpoint_store::apply_relocation(
                &o.prefix,
                &workspace,
                o.source_workspace.as_deref(),
                plan,
            )?
        } else {
            match &o.source_workspace {
                Some(source) => {
                    if o.apply {
                        return Err("relocation_requires_reviewed_plan".into());
                    }
                    cord_plg_kernel::checkpoint_store::preview_relocation(
                        &o.prefix, &workspace, source,
                    )?
                }
                None => cord_plg_kernel::checkpoint_store::migrate_identity(
                    &o.prefix, &workspace, o.apply,
                )?,
            }
        };
        println!("{reply}");
        return Ok(i32::from(
            reply["result"] == "failed" || reply["result"] == "partial",
        ));
    }
    if o.op == "state-transfer" {
        let (raw, eof) = input::read_bytes(0, Duration::from_secs(120), 1 << 20, None)?;
        if !eof {
            return Err("transfer_input_deadline".into());
        }
        let request = checkpoint_format::parse_exact(&raw)?;
        let reply = cord_plg_kernel::state_transport::apply(
            &o.prefix,
            &env::current_dir().map_err(|e| e.to_string())?,
            &request,
            &now()?.0,
            Selection::parse(o.work_id.as_deref())?,
        )?;
        println!("{reply}");
        return Ok(0);
    }
    if o.op == "classify-reports" {
        return classify_reports(&o.prefix);
    }
    if o.op == "verification-worker" {
        let _signals =
            cord_plg_kernel::verification::Signals::install().map_err(|e| e.to_string())?;
        cord_plg_kernel::verification_continuation::worker(
            &o.prefix,
            o.session.as_deref().ok_or("missing session")?,
            || now().map(|(ts, _)| ts).unwrap_or_default(),
        )?;
        return Ok(0);
    }
    if o.op == "verify" {
        return verify_cli(o);
    }
    if o.op == "export-experience" {
        let out = o.out.as_deref().ok_or("missing output path")?;
        let (timestamp, _) = now()?;
        let reply = if o.work_id.is_some() {
            cord_plg_kernel::experience::export_for_work(
                &o.prefix,
                &env::current_dir().map_err(|e| e.to_string())?,
                Selection::parse(o.work_id.as_deref())?,
                out,
                o.with_text,
                &timestamp,
            )?
        } else {
            cord_plg_kernel::experience::export(&o.prefix, out, o.with_text, &timestamp)?
        };
        if o.mode == "json" {
            println!("{reply}");
        } else {
            println!(
                "memory export --experience: {} ({} trajectories, redaction {})",
                out.display(),
                reply["trajectories"],
                reply["redaction"].as_str().unwrap_or("")
            );
        }
        return Ok(0);
    }
    if o.op == "generation-audit" {
        if o.session.is_some()
            || o.phase.is_some()
            || o.carry
            || o.policy.is_some()
            || o.work_id.is_some()
        {
            return Err("generation audit takes no task arguments".into());
        }
        println!(
            "{}",
            cord_plg_kernel::checkpoint_store::generation::audit(&o.prefix)?
        );
        return Ok(0);
    }
    if o.op == "structure-audit" {
        // W5 step 6: read-only; the task is selected as start selects it,
        // the audit runs over the selected capsule's structure, and the
        // original records are read cold. Nothing is published or marked.
        if o.session.is_some() || o.phase.is_some() || o.carry || o.policy.is_some() {
            return Err("unexpected argument for structure audit".into());
        }
        let workspace = env::current_dir().map_err(|e| e.to_string())?;
        println!(
            "{}",
            cord_plg_kernel::structure_audit::read(
                &o.prefix,
                &workspace,
                o.work_id.as_deref(),
                None
            )?
        );
        return Ok(0);
    }
    if o.op == "ledger-audit" {
        if o.session.is_some() || o.phase.is_some() || o.carry || o.policy.is_some() {
            return Err("unexpected argument for ledger audit".into());
        }
        println!("{}", cord_plg_kernel::ledger_projection::audit(&o.prefix)?);
        return Ok(0);
    }
    if o.op == "session-audit" {
        if o.session_repeated || o.phase.is_some() || o.carry || o.policy.is_some() {
            return Err("unexpected argument for session audit".into());
        }
        let sid = o
            .session
            .as_deref()
            .filter(|id| !id.is_empty())
            .ok_or("session audit requires --session")?;
        println!("{}", session::audit_file(&o.prefix, sid)?);
        return Ok(0);
    }
    if let Some(path) = &o.policy {
        o.policy = Some(match fs::canonicalize(path) {
            Ok(path) => path,
            // MCP keeps a verified raw start if presentation is unavailable.
            // Let the shared renderer report this after source verification.
            Err(_) if mcp_bundle => path.clone(),
            Err(_) => return Err("policy_invalid:unavailable".into()),
        });
    }
    let current = env::current_dir().map_err(|e| e.to_string())?;
    let hooking = o.op == "hook" || o.mode == "hook";
    let mut event = if hooking {
        let wait = env::var("CORD_PLG_HOOK_STDIN_WAIT")
            .ok()
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(0.5)
            .min(5.0);
        input::read_event(0, Duration::from_secs_f64(wait))
    } else {
        Value::Null
    };
    if hooking && !event.is_object() {
        event = json!({});
    }
    // The shell's logical path keeps symlinks the process path has resolved:
    // work reached through a symlink is refused, as on the compatibility route.
    if !hooking && entered_through_symlink(&current) {
        return Err(if o.op == "start" {
            "workspace_path_untrusted".into()
        } else {
            "directory_untrusted".into()
        });
    }
    let mut workspace = if hooking {
        event["cwd"].as_str().map(PathBuf::from).unwrap_or(current)
    } else {
        current
    };
    // R1: MessageDisplay runs for every displayed batch of assistant text.
    // Without the `Cord report:` line there is nothing to do: return before
    // any Git, session or state work, so display is not held up.
    if o.op == "hook"
        && o.sub == "message-display"
        && !event["delta"]
            .as_str()
            .is_some_and(cord_plg_kernel::hook_runtime::has_display_marker)
    {
        return Ok(0);
    }
    // Fast post-tool path: no Git child for an ordinary (non-verification)
    // tool call. Anything it cannot decide (a dataset manifest included)
    // falls through to the full path.
    if o.op == "hook" && o.sub == "post-tool" && o.work_id.is_none() {
        if let Some(top) = git_basis::find_top(&workspace).filter(|top| {
            !top.join("cord-basis.json").exists() && !workspace.join("cord-basis.json").exists()
        }) {
            if event["session_id"].as_str().is_some_and(|s| !s.is_empty()) {
                let (timestamp, unix) = now()?;
                let mut fast_event = event.clone();
                fast_event["cwd"] = json!(workspace);
                let host = env::var("CORD_PLG_HOST").unwrap_or_else(|_| "claude-code".into());
                if let Some(reply) = memory_save::post_tool_fast(
                    &o.prefix,
                    &top,
                    &fast_event,
                    &timestamp,
                    unix,
                    &host,
                )? {
                    if let Some(errors) = reply["errors"].as_array() {
                        for error in errors {
                            eprintln!("cord-plg native hook: {error}");
                        }
                    }
                    if let Some(output) = hook_output_text(&reply["output"]) {
                        println!("{output}");
                    }
                    return Ok(0);
                }
            } else {
                return Ok(0);
            }
        }
    }
    // A host-session start consumes its binding before classifying the cwd.
    // Moving back into Git must not bypass a stale default generation.
    if o.op == "start" && o.mode == "hook" && o.work_id.is_none() && event.get("work_id").is_none()
    {
        use cord_plg_kernel::hook_runtime::{session_task_binding, BoundTask};
        match session_task_binding(&o.prefix, &event) {
            Some(BoundTask::Bound {
                workspace: bound,
                storage_work_id,
                ..
            }) => {
                event["host_cwd"] = json!(workspace);
                event["cwd"] = json!(bound);
                workspace = bound;
                o.work_id = storage_work_id;
            }
            Some(BoundTask::Stale {
                workspace: bound,
                task_id,
                reason,
            }) => {
                return stale_binding(o, &workspace, &bound, &task_id, reason);
            }
            None => {
                o.work_id = cord_plg_kernel::hook_runtime::unbound_start_task(
                    &o.prefix, &workspace, &event,
                );
            }
        }
    }
    // Save retains its permission-preflight precedence. Hook/start can combine
    // classification and scope without changing that diagnostic contract.
    let combined = matches!(o.op.as_str(), "hook" | "start");
    let mut probed = if combined {
        match git_basis::scope_fast(&workspace) {
            Err(e)
                if o.op == "start"
                    && matches!(e.as_str(), "git_unavailable" | "workspace_git_unverifiable") =>
            {
                return outside_git(o, &workspace, &e);
            }
            probed => probed?,
        }
    } else {
        None
    };
    let mut in_git = if combined {
        probed.is_some()
    } else {
        is_git(&workspace)?
    };
    if !in_git && o.op == "hook" {
        // C package: a cwd outside any workspace does not end a bound session's
        // task; an unbound session is told once, and never shown an empty line.
        use cord_plg_kernel::hook_runtime::{outside_workspace, Outside};
        match outside_workspace(&o.prefix, &o.sub, &event) {
            Outside::Rebound {
                workspace: bound,
                event: rebound,
            } => {
                probed = git_basis::scope_fast(&bound)?;
                if probed.is_none() {
                    return Ok(0);
                }
                workspace = bound;
                event = rebound;
                in_git = true;
            }
            Outside::Notice(output) => {
                println!("{output}");
                return Ok(0);
            }
            Outside::PolicyUnavailable(reason) => {
                let reply = cord_plg_kernel::hook_runtime::unavailable_edit_reply(
                    &o.prefix,
                    reason,
                    &now()?.0,
                );
                if let Some(errors) = reply["errors"].as_array() {
                    for error in errors {
                        eprintln!("cord-plg native hook: {error}");
                    }
                }
                if let Some(output) = hook_output_text(&reply["output"]) {
                    println!("{output}");
                }
                return Ok(0);
            }
            Outside::Silent => return Ok(0),
        }
    }
    if !in_git && o.op == "start" {
        // A process-bound explicit task keeps its locator outside Git too.
        let bound = o
            .work_id
            .as_deref()
            .and_then(|id| cord_plg_kernel::checkpoint_store::find_work(&o.prefix, id));
        if let Some(bound) = bound {
            if let Some(scope) = git_basis::scope_fast(&bound)? {
                probed = Some(scope);
                workspace = bound;
                in_git = true;
            }
        }
    }
    if !in_git {
        return match o.op.as_str() {
            "start" => outside_git(o, &workspace, "workspace_not_git"),
            _ => Err("workspace_not_git".into()),
        };
    }
    if matches!(o.op.as_str(), "save" | "close") {
        checkpoint_store_local_mode_preflight(&o.prefix)?;
    }
    let scope = match probed {
        Some(scope) => scope,
        None => git_basis::observe_scope(&workspace)?,
    };
    let (timestamp, unix) = now()?;
    if o.new_task {
        let created = checkpoint_prepare::new_task(&o.prefix, &workspace, &timestamp)?;
        o.work_id = Some(
            created["work_id"]
                .as_str()
                .ok_or("new_task_id_missing")?
                .to_owned(),
        );
    }
    let work = Selection::parse(o.work_id.as_deref())?;
    let report_selects_its_snapshot = o.op == "report" && o.report_id.is_none();
    if !hooking && !report_selects_its_snapshot {
        work_selection::require_registered(&o.prefix, &workspace, work)?;
    }
    let mut hook_event_failed = false;
    let mut folds_deferred = 0;
    let mut recovery_unchecked = false;
    if hooking {
        event["cwd"] = json!(workspace);
        if event["session_id"].as_str().is_some_and(|s| !s.is_empty()) {
            let sub = if o.op == "start" {
                "session-start"
            } else {
                &o.sub
            };
            let host = env::var("CORD_PLG_HOST").unwrap_or_else(|_| "claude-code".into());
            let reply = memory_save::hook_in_scope_for_work(
                &o.prefix, &scope, sub, &event, &timestamp, unix, &host, work,
            )
            .map_err(|error| {
                if matches!(sub, "stop" | "pre-compact" | "session-start") {
                    cord_plg_kernel::host_status::record(
                        &o.prefix,
                        &workspace,
                        match sub {
                            "stop" => "stop_save",
                            "pre-compact" => "compaction_save",
                            _ => "automatic_restore",
                        },
                        "failed",
                        &error,
                        None,
                        &timestamp,
                    );
                }
                error
            })?;
            hook_event_failed = reply["errors"].as_array().is_some_and(|e| !e.is_empty());
            folds_deferred = reply["folds_deferred"].as_u64().unwrap_or(0);
            recovery_unchecked = reply["recovery_unchecked"] == json!(true);
            if let Some(errors) = reply["errors"].as_array() {
                for error in errors {
                    eprintln!("cord-plg native hook: {error}");
                }
            }
            if o.op == "hook" {
                if matches!(sub, "stop" | "pre-compact") {
                    let capsule = reply["saved"]
                        .as_array()
                        .and_then(|v| v.last())
                        .and_then(|v| v["capsule_sha256"].as_str());
                    let failed = reply["errors"].as_array().is_some_and(|v| !v.is_empty());
                    let errors = reply["errors"].to_string();
                    cord_plg_kernel::host_status::record(
                        &o.prefix,
                        &workspace,
                        if sub == "stop" {
                            "stop_save"
                        } else {
                            "compaction_save"
                        },
                        if failed {
                            "failed"
                        } else if capsule.is_some() {
                            "pass"
                        } else {
                            "not_run"
                        },
                        if failed {
                            &errors
                        } else if capsule.is_some() {
                            "facts_saved"
                        } else {
                            "event_received_without_new_save"
                        },
                        capsule,
                        &timestamp,
                    );
                }
                // Codex requires JSON for these events. Its PreCompact stdout
                // cannot inject context; SessionStart after compact restores it.
                let output = if host == "codex" && sub == "pre-compact" {
                    json!({"systemMessage":reply["output"].as_str().unwrap_or("")})
                } else if host == "codex" && sub == "stop" && reply["output"].is_null() {
                    json!({})
                } else {
                    reply["output"].clone()
                };
                if let Some(output) = hook_output_text(&output) {
                    println!("{output}");
                }
                return Ok(0);
            }
        } else if o.op == "hook" {
            return Ok(0);
        }
    }
    if o.op == "history" {
        if let Some(id) = &o.relation {
            if o.kind.is_some() || o.grep.is_some() || o.cursor.is_some() || o.unlinked {
                return Err(
                    "--relation cannot combine with --kind, --grep, --cursor or --unlinked".into(),
                );
            }
            let reply = cord_plg_kernel::task_report::relation_history_for_work(
                &o.prefix, &workspace, id, work,
            )?;
            if o.mode == "json" {
                println!("{reply}");
            } else {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&reply).map_err(|e| e.to_string())?
                );
            }
            return Ok(0);
        }
        if let Some(kind) = &o.kind {
            if !matches!(
                kind.as_str(),
                "prompt" | "verification" | "save" | "refusal"
            ) {
                return Err("--kind must be prompt, verification, save or refusal".into());
            }
        }
        use cord_plg_kernel::task_report::history_page::{self, Query};
        let reply = history_page::read(
            &o.prefix,
            &workspace,
            work,
            Query {
                kind: o.kind.as_deref(),
                grep: o.grep.as_deref(),
                last: o.last.unwrap_or(20),
                max_bytes: o.max_bytes.unwrap_or(history_page::DEFAULT_BYTES),
                cursor: o.cursor.as_deref(),
                unlinked: o.unlinked,
            },
        )?;
        if o.mode == "json" {
            println!("{reply}");
        } else {
            print!("{}", cord_plg_kernel::task_report::render_history(&reply));
        }
        return Ok(0);
    }
    if o.op == "report" {
        if let Some(id) = &o.report_id {
            // W3: retrieval by id is read-only and renders nothing.
            let reply = cord_plg_kernel::task_report::retrieve_report(
                &o.prefix,
                &workspace,
                work,
                id,
                o.session.as_deref(),
            )?;
            println!("{reply}");
            return Ok(0);
        }
        let reply = cord_plg_kernel::task_report::report_for_work(&o.prefix, &workspace, work)?;
        if o.mode == "json" {
            println!("{reply}");
        } else {
            let once = std::env::var("CORD_PLG_REPORT_LANG_ONCE").ok();
            let zh =
                cord_plg_kernel::task_report::report_in_chinese(&o.prefix, once.as_deref(), "");
            print!(
                "{}",
                cord_plg_kernel::task_report::render_localized(&reply, zh)
            );
        }
        return Ok(0);
    }
    if o.op == "workflow" {
        let reply = start_projection::run_mcp_for_work(
            &o.prefix,
            &workspace,
            None,
            &timestamp,
            work,
            start_projection::TaskReport::Skipped,
        )?;
        let workflow = &reply["workflow"];
        if o.mode == "json" {
            println!(
                "{}",
                json!({"command":"workflow_show", "result":"pass",
                "workspace":workspace, "workflow":workflow})
            );
        } else {
            print_workflow(workflow);
        }
        return Ok(0);
    }
    if o.op == "start" {
        // Private adapter request, not a new public CLI mode. Old installs and
        // explicit cold compatibility still return the ordinary start object.
        let reply = if let Some(report) = bundle_report {
            start_projection::run_mcp_for_work(
                &o.prefix,
                &workspace,
                o.policy.as_deref(),
                &timestamp,
                work,
                report,
            )?
        } else if matches!(o.mode.as_str(), "json" | "text") {
            if o.fresh {
                start_projection::run_fresh(&o.prefix, &workspace, &timestamp)?
            } else {
                start_projection::run_raw_for_work(&o.prefix, &workspace, &timestamp, work)?
            }
        } else {
            start_projection::run_for_work(
                &o.prefix,
                &workspace,
                o.policy.as_deref(),
                &timestamp,
                o.mode == "hook",
                work,
            )
            .map_err(|error| {
                if o.mode == "hook" {
                    cord_plg_kernel::host_status::record(
                        &o.prefix,
                        &workspace,
                        "automatic_restore",
                        "failed",
                        &error,
                        None,
                        &timestamp,
                    );
                }
                error
            })?
        };
        if o.mode == "hook" && event["session_id"].as_str().is_some_and(|s| !s.is_empty()) {
            let capsule = reply["start"]["continuation"]["capsule_sha256"].as_str();
            let ready = !hook_event_failed
                && reply["start"]["result"] == "ready"
                && reply["start"]["mode"] == "resume"
                && capsule.is_some()
                && reply["text"].as_str().is_some_and(|s| !s.is_empty());
            cord_plg_kernel::host_status::record(
                &o.prefix,
                &workspace,
                "automatic_restore",
                if ready { "pass" } else { "inconclusive" },
                if ready {
                    "continuation_emitted"
                } else {
                    "continuation_not_available"
                },
                capsule,
                &timestamp,
            );
        }
        if mcp_bundle {
            println!(
                "{}",
                json!({"cord_plg_start_bundle":1,
                "start":reply["start"],"text":reply["text"],"record":reply["record"],
                "projection_error":reply["projection_error"],"workflow":reply["workflow"],
                "context":reply["context"],
                // W3 N1a: what item reads attach (relation review, obligation
                // sources) comes from this same start, not a second derivation.
                "inputs":{"structure_review":reply["inputs"]["structure_review"],
                          "structure_undeclared":reply["inputs"]["structure_undeclared"],
                          "now_identity":reply["inputs"]["now_identity"],
                          "obligation_sources":reply["inputs"]["obligation_sources"]}})
            );
            if let Some(error) = reply["projection_error"].as_str() {
                eprintln!("cord-plg native projection: {error}");
            }
        } else if o.mode == "json" {
            println!("{}", reply["start"]);
        } else if o.mode == "text" {
            human_start(&reply["start"]);
        } else {
            print!(
                "{}",
                reply["text"].as_str().ok_or("projection_text_invalid")?
            );
            print!(
                "{}",
                recovery_left_lines(folds_deferred, recovery_unchecked)
            );
        }
        // Existing diagnostic ledger, not another state owner. A diagnostics
        // failure never turns a verified read into a successful write claim.
        if !reply["record"].is_null() {
            let mut record = reply["record"].clone();
            // The old shell ledger appender timestamps renderer records.
            // Preserve ordering/window/QC semantics at the same boundary.
            record["ts"] = json!(timestamp);
            // The renderer's inputs make the row replayable. They are an
            // addition: when they cannot be encoded the row is still written,
            // marked, and the reason is said (never silent).
            if !reply["inputs"].is_null() {
                record["inputs"] = reply["inputs"].clone();
            }
            let written = checkpoint_ledger::append(&o.prefix, &record).or_else(|e| {
                if record.get("inputs").is_none() {
                    return Err(e);
                }
                eprintln!("cord-plg native diagnostic: render inputs not recorded: {e}");
                record["inputs"] = json!("unencodable");
                checkpoint_ledger::append(&o.prefix, &record)
            });
            if let Err(e) = written {
                eprintln!("cord-plg native diagnostic: {e}");
            }
        }
        return Ok(if reply["start"]["result"] == "ready" {
            0
        } else {
            1
        });
    }
    if matches!(o.op.as_str(), "fork" | "join") {
        if o.phase.is_some() || o.carry || o.session.is_some() {
            return Err("task_operation_conflict".into());
        }
        let mut raw = Vec::new();
        io::stdin()
            .take(8193)
            .read_to_end(&mut raw)
            .map_err(|e| e.to_string())?;
        if raw.len() > 8192 {
            return Err("summary_too_large".into());
        }
        let op = checkpoint_format::parse_exact(&raw)?;
        if op["kind"] != o.op {
            return Err("task_operation_invalid".into());
        }
        let saved =
            cord_plg_kernel::task_fork_join::apply(&o.prefix, &workspace, &op, &timestamp, work)?;
        let reply = public_save_reply(saved)?;
        println!("{reply}");
        return Ok(0);
    }
    if o.op == "close" {
        let origin = env::var("CORD_PLG_LEDGER_ORIGIN").unwrap_or_else(|_| "memory_close".into());
        // The task report of the work being closed, taken before it closes. A
        // report failure never blocks the close; the close decides.
        let report =
            cord_plg_kernel::task_report::report_for_work(&o.prefix, &workspace, work).ok();
        let mut reply = public_save_reply(memory_save::close_for_work(
            &o.prefix, &workspace, o.carry, &timestamp, &origin, work,
        )?)?;
        if reply["close_refused"] == true {
            // A durable checkpoint does not mean the requested close succeeded.
            reply["result"] = json!("failed");
            reply["saved"] = json!(true);
            reply["reason"] = json!("workflow_close_requires_terminal");
            let selection = work
                .id()
                .map(|id| format!(" --work-id {id}"))
                .unwrap_or_default();
            reply["next"] = json!(format!("use memory save{selection} --phase <next phase> to satisfy the selected workflow; use --carry-over only for an explicit handoff, not a success claim"));
        }
        if reply["result"] == "pass" {
            if let Some(report) = report.as_ref().filter(|r| r["result"] == "pass") {
                // Never silent (session-v1 rule 3): a ledger failure is said.
                if let Err(e) = cord_plg_kernel::checkpoint_ledger::append(
                    &o.prefix,
                    &cord_plg_kernel::task_report::ledger_row(report, &timestamp),
                ) {
                    eprintln!("cord-plg: task report not recorded in the ledger: {e}");
                }
                reply["task_report"] = cord_plg_kernel::task_report::summary(report);
            }
        }
        if o.mode == "json" {
            println!("{reply}");
        } else if reply["result"] == "pass" {
            let sha: String = reply["capsule_sha256"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(19)
                .collect();
            if o.carry {
                if let Some(id) = work.id() {
                    println!("memory close: task {id} retained with carry-over; {sha}; no claim of objective success. Use start --new-task for another task.");
                } else {
                    println!("memory close: retained with carry-over; {sha}; no claim of objective success, the next session here starts fresh");
                }
            } else if let Some(id) = work.id() {
                println!("memory close: task {id} finished; {sha} is retained. Use start --new-task for another task.");
            } else {
                println!(
                    "memory close: finished; {sha} is retained, the next session here starts fresh"
                );
            }
            if let Some(report) = report.as_ref().filter(|r| r["result"] == "pass") {
                print!("\n{}", cord_plg_kernel::task_report::render(report));
            }
        } else if reply["saved"] == true {
            println!(
                "memory close: {}; checkpoint saved, work remains open\n  next: {}",
                reply["reason"].as_str().unwrap_or("failed"),
                reply["next"].as_str().unwrap_or("inspect the saved state")
            );
        } else {
            println!(
                "memory close: {}",
                reply["reason"].as_str().unwrap_or("failed")
            );
        }
        return Ok(if reply["result"] == "pass" { 0 } else { 1 });
    }
    let reply = if o.op == "auto" {
        let sid = env::var("CORD_PLG_SESSION_ID")
            .ok()
            .filter(|s| !s.is_empty())
            .or(o.session.clone());
        let note = env::var("CORD_PLG_AUTO_SAVE_NOTE").ok();
        memory_save::auto_for_work(
            &o.prefix,
            &workspace,
            sid.as_deref(),
            note.as_deref(),
            &timestamp,
            &env::var("CORD_PLG_LEDGER_ORIGIN").unwrap_or_else(|_| "auto_save".into()),
            work,
        )?
    } else {
        // Agent input is held to the request limit. Cord's own composed saves
        // (merge, close, auto-save through the CLI) carry the inherited state.
        let limit = if env::var("CORD_PLG_COMPOSED_SAVE").as_deref() == Ok("1") {
            cord_plg_kernel::checkpoint_fields::COMPOSED_LIMIT
        } else {
            cord_plg_kernel::checkpoint_fields::REQUEST_LIMIT
        };
        let mut raw = Vec::new();
        io::stdin()
            .take(limit as u64 + 1)
            .read_to_end(&mut raw)
            .map_err(|e| e.to_string())?;
        if raw.len() > limit {
            return Err("summary_too_large".into());
        }
        // Plain-text and empty summaries wrote the retired v2 capsule through
        // the compatibility route (C8 step 3); a save is JSON fields only.
        if o.op == "save"
            && raw
                .iter()
                .copied()
                .find(|b| !b.is_ascii_whitespace())
                .is_none_or(|b| b != b'{')
        {
            // A phase move needs the fields it is judged on (as before).
            if o.phase.is_some() || o.carry {
                return Err("workflow_phase_needs_fields".into());
            }
            return Err(PLAIN_SAVE_RETIRED.into());
        }
        if o.phase.is_some() || o.carry {
            let mut value = parse_flagged_fields(&raw)?;
            let obj = value.as_object_mut().ok_or("fields_json_invalid")?;
            if let Some(phase) = &o.phase {
                obj.insert("phase".into(), json!(phase));
            }
            if o.carry {
                obj.insert("carry_over".into(), json!(true));
            }
            raw = checkpoint_format::python_json(&value, false, false)?;
        }
        if o.op == "merge" {
            memory_save::merge_with_origin_for_work(
                &o.prefix,
                &workspace,
                &raw,
                &timestamp,
                &env::var("CORD_PLG_LEDGER_ORIGIN").unwrap_or_else(|_| "memory_save_merge".into()),
                work,
            )?
        } else {
            let origin = env::var("CORD_PLG_LEDGER_ORIGIN").unwrap_or_else(|_| "agent".into());
            checkpoint_prepare::save_declared_for_work(
                &o.prefix, &workspace, &raw, &timestamp, &origin, work,
            )?
        }
    };
    let reply = public_save_reply(reply)?;
    if o.mode == "json" {
        println!("{reply}");
    } else {
        println!(
            "memory save: {} {}",
            reply["result"].as_str().unwrap_or("failed"),
            reply["capsule_sha256"].as_str().unwrap_or("")
        );
        if let Some(notice) = reply["proposal_notice"].as_str() {
            println!("{notice}");
        }
    }
    Ok(if reply["result"] == "pass" { 0 } else { 1 })
}

/// Present the existing workflow view; all phase decisions remain in the
/// shared native adjudicator used by save and start.
fn print_workflow(workflow: &Value) {
    if workflow.is_null() {
        println!("workflow: none for this workspace (save with --phase <name> to start one; default spec coding/v0)");
        return;
    }
    let phase = workflow["phase"].as_str().unwrap_or("");
    println!(
        "workflow: {} · phase {phase}{}",
        workflow["spec"].as_str().unwrap_or(""),
        if workflow["terminal"] == true && workflow["carry_over"] == true {
            " · handoff recorded; no claim of objective success"
        } else if workflow["terminal"] == true {
            " · finished"
        } else {
            ""
        }
    );
    let history: Vec<&str> = workflow["history"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !history.is_empty() {
        println!(
            "  history: {}",
            history
                .into_iter()
                .chain([phase])
                .collect::<Vec<_>>()
                .join(" → ")
        );
    }
    let blocking: Vec<&str> = workflow["blocking"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if let Some(next) = workflow["next_phase"].as_str() {
        println!(
            "  next: {next}{}",
            if blocking.is_empty() {
                String::new()
            } else {
                format!("  (blocked: {})", blocking.join(", "))
            }
        );
    } else if !blocking.is_empty() {
        println!("  blocked: {}", blocking.join(", "));
    }
    if workflow["carry_over"] == true {
        println!("  carry_over: true");
    }
}

/// Preserve the frozen HS0 distinction that can be proven from local Unix
/// metadata alone. Ambiguous access errors and malformed store shapes continue
/// into the strict store validator; they must not be relabelled as local mode.
fn checkpoint_store_local_mode_preflight(prefix: &Path) -> Result<(), String> {
    let store = prefix.join("workspace-checkpoints");
    let metadata = match fs::symlink_metadata(&store) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Ok(()),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Ok(());
    }
    let mode = metadata.permissions().mode() & 0o7777;
    if metadata.uid() == unsafe { libc::geteuid() } && mode & 0o300 != 0o300 {
        return Err("checkpoint_store_unix_permission_denied".into());
    }
    Ok(())
}

fn checkpoint_store_local_mode_reply(prefix: &Path) -> Value {
    let scope = prefix.join("workspace-checkpoints");
    let scope = scope.to_string_lossy();
    let reason = "checkpoint_store_unix_permission_denied";
    json!({
        "command":"checkpoint_create", "result":"failed",
        "checkpoint_kind":"workspace_continuation",
        "capsule_locator":"", "capsule_sha256":"",
        "reason":reason,
        "checkpoint_store_probe_reason":reason,
        "checkpoint_store_scope":scope,
        "host_sandbox_permission_required":"not_available",
        "next":format!("restore owner write/search access to {scope}, then retry cord-plg --json checkpoint create"),
        "human_action_required":true,
        "binding":"not_run", "call_id":"not_run", "receipt":"not_run",
        "native_effect":"not_run"
    })
}

fn parse_flagged_fields(raw: &[u8]) -> Result<Value, String> {
    let value = checkpoint_format::parse_exact(raw).map_err(|reason| {
        if reason == "duplicate_json_key" {
            reason
        } else {
            "fields_json_invalid".into()
        }
    })?;
    if !value.is_object() {
        return Err("fields_json_invalid".into());
    }
    Ok(value)
}

fn public_save_reply(saved: Value) -> Result<Value, String> {
    let path = saved["capsule_path"]
        .as_str()
        .ok_or("save_receipt_path_missing")?;
    let mut locator = String::from("file://");
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            locator.push(byte as char);
        } else {
            locator.push_str(&format!("%{byte:02X}"));
        }
    }
    let mut reply = json!({"command":"checkpoint_create","result":"pass","checkpoint_kind":"workspace_continuation",
        "capsule_locator":locator,"capsule_sha256":saved["capsule_sha256"],"workspace":saved["workspace"],
        "binding":"not_run","call_id":"not_run","receipt":"not_run","native_effect":"not_run",
        "next":"cord-plg --json start","human_action_required":false});
    if let Some(id) = saved["work_id"].as_str() {
        reply["work_id"] = json!(id);
        reply["next"] = json!(format!("cord-plg --json start --work-id {id}"));
    }
    for key in ["task_operation", "already_joined", "parent_work_id"] {
        if let Some(value) = saved.get(key) {
            reply[key] = value.clone();
        }
    }
    if let Some(workflow) = saved.get("workflow") {
        reply["workflow"] = workflow.clone();
    }
    if saved["close_refused"] == true {
        reply["close_refused"] = json!(true);
    }
    if let Some(publication) = saved.get("publication") {
        reply["publication"] = publication.clone();
    }
    if let Some(coverage) = saved.get("session_coverage") {
        reply["session_coverage"] = coverage.clone();
    }
    for key in [
        "obligation_sources_recorded",
        "requirement_backings_recorded",
        "requirement_interpretations_recorded",
        "requirement_claims_unbound",
        "next_claims",
        "claims_rejected",
        "structure_revision",
        "capacity",
        // SR-1: present only when this save registered a requirement
        // without depends_on; it carries the change set that declares it.
        "dependencies_undeclared",
        "proposal_notice",
    ] {
        if let Some(recorded) = saved.get(key) {
            reply[key] = recorded.clone();
        }
    }
    if let Some(trimmed) = saved.get("evidence_trimmed") {
        reply["evidence_trimmed"] = trimmed.clone();
    }
    Ok(reply)
}

/// Start outside any workspace it can verify. A host hook stays silent unless
/// work is saved in workspaces below (a project container); an unusable Git is
/// still reported, as on the compatibility route.
/// A host session's binding that does not apply (W2; review of #350 F1): the
/// text reaches the model (hook exit 0, like a notice), the JSON names the
/// binding and the ways out; nothing is loaded, nothing is rebound.
fn stale_binding(
    o: &Options,
    cwd: &Path,
    bound_workspace: &Path,
    task_id: &str,
    reason: &str,
) -> Result<i32, String> {
    let render = match o.mode.as_str() {
        "agent" => Some((o.policy.as_deref(), "agent")),
        "hook" => Some((o.policy.as_deref(), "hook")),
        _ => None,
    };
    let reply =
        start_projection::stale_binding(&o.prefix, cwd, bound_workspace, task_id, reason, render)?;
    match o.mode.as_str() {
        "json" => println!("{}", reply["start"]),
        "text" => human_start(&reply["start"]),
        _ => {
            print!(
                "{}",
                reply["text"].as_str().ok_or("projection_text_invalid")?
            );
            let mut record = reply["record"].clone();
            record["ts"] = json!(now()?.0);
            if let Err(e) = checkpoint_ledger::append(&o.prefix, &record) {
                eprintln!("cord-plg native diagnostic: {e}");
            }
        }
    }
    Ok(if o.mode == "hook" { 0 } else { 1 })
}

fn outside_git(o: &Options, workspace: &Path, reason: &str) -> Result<i32, String> {
    if o.mode == "hook" && reason != "workspace_git_unverifiable" {
        print!(
            "{}",
            start_projection::container_notice(&o.prefix, workspace)
        );
        return Ok(0);
    }
    let render = match o.mode.as_str() {
        "agent" => Some((o.policy.as_deref(), "agent")),
        "hook" => Some((o.policy.as_deref(), "hook")),
        _ => None,
    };
    let reply = start_projection::outside_git(&o.prefix, workspace, reason, o.fresh, render)?;
    match o.mode.as_str() {
        "json" => println!("{}", reply["start"]),
        "text" => human_start(&reply["start"]),
        _ => {
            print!(
                "{}",
                reply["text"].as_str().ok_or("projection_text_invalid")?
            );
            let mut record = reply["record"].clone();
            record["ts"] = json!(now()?.0);
            if let Err(e) = checkpoint_ledger::append(&o.prefix, &record) {
                eprintln!("cord-plg native diagnostic: {e}");
            }
        }
    }
    Ok(1)
}

fn close_next(reason: &str) -> &'static str {
    match reason {
        "close_needs_carry_over" => "memory close --carry-over to take open obligations with you",
        "no_continuation_for_this_directory" => "nothing to close here",
        "checkpoint_format_retired" => "the saved work here is in a retired format and is kept unchanged; to start new work here run cord-plg --json start --fresh",
        "workspace_not_git" => "change to a canonical Git workspace and close there",
        _ => "Inspect the recorded state; do not silently start fresh.",
    }
}

fn human_command() -> &'static str {
    if env::var("CORD_PLG_HUMAN_COMMAND").as_deref() == Ok("vcord") {
        "vcord"
    } else {
        "cord-plg"
    }
}

fn human_start_next(start: &Value, reason: &str, next: &str, zh: bool) -> String {
    // Dynamic paths and task text are data. Substitute names only in generated guidance.
    if let Some(binding) = start.get("binding").filter(|b| b.is_object()) {
        let id = binding["work_id"].as_str().unwrap_or("");
        let workspace = binding["workspace"].as_str().unwrap_or("");
        if zh {
            if reason == cord_plg_kernel::hook_runtime::BINDING_REGISTERED {
                return format!("任务 {id} 已登记。请用 memory_start 选择工作区 {workspace} 和原 work_id {id}。");
            }
            return format!("无法在 {workspace} 继续原任务 {id}。请在该目录另开会话，运行 vcord --json start 并核对任务身份。原绑定未变。");
        }
        return next.replacen(
            "and run `cord-plg --json start`; check its task identity",
            "and run `vcord --json start`; check its task identity",
            1,
        );
    }
    if matches!(reason, "workspace_not_git" | "git_unavailable") {
        let command = if next.ends_with(" --fresh") {
            "vcord --json start --fresh"
        } else {
            "vcord --json start"
        };
        if zh {
            return if reason == "workspace_not_git" {
                format!("请切换到 Git 工作区后重新运行 {command}")
            } else {
                format!("请安装或修复 Git，再运行 {command}")
            };
        }
        return next.replace("cord-plg --json start", "vcord --json start");
    }
    if next == start_projection::diagnostic_next(reason) {
        if zh {
            return match reason {
                "workspace_head_drift" => "请保留保存点，在运行 vcord --json checkpoint create 之前确认代码基准。",
                "workspace_head_unrelated" => "两个提交没有共同历史。请保留保存点，与用户确认工作身份后再考虑 vcord --json start --fresh。",
                "workspace_head_unverifiable" => "请保留保存点，恢复或获取原提交后重试 vcord --json start。",
                "workspace_identity_rotated" => "仓库身份已更改。请用 vcord memory migrate-identity 预览，核对后再加 --apply。",
                "workspace_identity_ambiguous" => "有多个可能的旧身份。请保留记录并确认要继续的工作。",
                "checkpoint_workspace_missing" => "请恢复原工作区，或请用户检查保留的保存点。",
                "checkpoint_workspace_mismatch" => "请保留保存点，回原工作区运行 vcord --json start，或确认是独立工作后运行 vcord --json start --fresh。",
                "workspace_path_untrusted" => "请返回非符号链接的规范工作区路径，再运行 vcord --json start。",
                "checkpoint_format_retired" => "旧格式的保存点已保留。开始独立工作请运行 vcord --json start --fresh。",
                _ => "请保留保存点，与用户核对保存的工作区身份后再继续。",
            }.to_owned();
        }
        return next.replace("cord-plg ", "vcord ");
    }
    next.to_owned()
}

fn human_start(start: &Value) {
    let zh = env::var("CORD_PLG_LANG").as_deref() == Ok("zh");
    let command = human_command();
    let product = if command == "vcord" {
        "vcord"
    } else {
        "Cord PLG"
    };
    if let Some(id) = start["work_id"].as_str() {
        println!("work_id: {id}\n{command} --json start --work-id {id}");
    }
    if start["result"] != "ready" {
        let reason = start["reason_class"].as_str().unwrap_or("failed");
        let next = start["next"].as_str().unwrap_or("inspect the saved state");
        let next = if command == "vcord" {
            human_start_next(start, reason, next, zh)
        } else {
            next.to_owned()
        };
        if zh {
            println!("状态：需要处理\n原因：{reason}\n下一步：{next}");
        } else {
            println!("Status: blocked\nReason: {reason}\nNext: {next}");
        }
        return;
    }
    let resume = start["mode"] == "resume";
    let closed = start["mode"] == "closed";
    let workspace = start["workspace"].as_str().unwrap_or("");
    if zh {
        println!(
            "✓ {product} 已就绪\n模式：{}\n工作区：{}",
            if closed {
                "已结束"
            } else if resume {
                "继续"
            } else {
                "新工作"
            },
            workspace
        );
    } else {
        println!(
            "✓ {product} is ready\nMode: {}\nWorkspace: {}",
            if closed {
                "closed"
            } else if resume {
                "resume"
            } else {
                "fresh"
            },
            workspace
        );
    }
    if let Some(summary) = start["continuation"]["summary"].as_str() {
        println!(
            "{}{}",
            if zh {
                "续做摘要："
            } else {
                "Continuation summary: "
            },
            summary
        );
    } else if let Some(previous) = start["previous"].as_object() {
        // The previous work here was closed: say so, and what it carried over.
        let head: String = previous
            .get("closed_head")
            .and_then(Value::as_str)
            .unwrap_or("")
            .chars()
            .take(7)
            .collect();
        let objective = previous
            .get("objective")
            .and_then(Value::as_str)
            .unwrap_or("");
        if zh {
            println!("✓ 这里的上一件工作已完结（{head}）：{objective}");
        } else {
            println!("✓ The previous work here is finished ({head}): {objective}");
        }
        let carried: Vec<&str> = previous
            .get("carried_over")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if !carried.is_empty() {
            println!(
                "{}{}",
                if zh {
                    "  带走的义务："
                } else {
                    "  carried over: "
                },
                carried.join("; ")
            );
        }
        if closed && command == "vcord" && zh {
            println!(
                "此任务已结束。独立工作请运行 vcord start --new-task；也可明确重新规划原任务流程。"
            );
        } else if closed {
            println!(
                "{}",
                start["next"]
                    .as_str()
                    .unwrap_or("Use start --new-task for independent work.")
            );
        } else if zh {
            println!("下一步：{command} memory save");
        } else {
            println!("Next: start the new work; {command} memory save when you stop");
        }
    } else if zh {
        println!("下一步：在当前 Agent 中开始编码任务");
    } else {
        println!("Next: start the coding task in this Agent");
    }
    if let Some(moved) = start["continuation"]["basis_moved"].as_object() {
        let text = |key: &str| moved.get(key).and_then(Value::as_str).unwrap_or("");
        // A different line (branch) is named, as on the compatibility route.
        let line = if moved.contains_key("current_line") {
            if zh {
                format!("（线 {} → {}）", text("saved_line"), text("current_line"))
            } else {
                format!(" (line {} → {})", text("saved_line"), text("current_line"))
            }
        } else {
            String::new()
        };
        // Combined plan G: a rewind or another line is said as such, never
        // as a step forward.
        let label = match (text("relation"), zh) {
            ("rewind", true) => "依据已回退到更早的提交（旧结论不按原样适用）：",
            ("rewind", false) => "Basis rewound to an earlier commit (earlier conclusions do not apply as is): ",
            ("diverged", true) => "依据换到了另一条线（切分支或 rebase，旧结论不按原样适用）：",
            ("diverged", false) => "Basis moved to another line (branch switch or rebase; earlier conclusions do not apply as is): ",
            (_, true) => "依据已前进：",
            (_, false) => "Basis moved forward: ",
        };
        println!(
            "{label}{} → {}{line}",
            text("saved_head"),
            text("current_head")
        );
    }
}

/// A save or start that could not reach the checkpoint store: the category,
/// the store, and the exact command to retry.
fn save_store_failure(o: &Options, raw: &str) -> Option<(String, String, PathBuf)> {
    let store = o.prefix.join("workspace-checkpoints");
    // The store directory unavailable, a file in it (e.g. the selection
    // pointer), or its selection lock. A store that is not a real directory
    // (`directory_untrusted`) keeps that strict reason.
    let about_store = [
        "directory_unavailable",
        "file_unavailable",
        "file_untrusted",
    ]
    .iter()
    .any(|kind| raw.starts_with(&format!("{kind}: {}", store.display())))
        || raw.starts_with("checkpoint_lock_unavailable: ");
    if !about_store
        || !matches!(
            o.op.as_str(),
            "save" | "merge" | "fork" | "join" | "auto" | "close" | "start"
        )
    {
        return None;
    }
    // A save names the full store and retry, never shortened; a start's
    // machine next stays within 240 bytes (the store is then named in
    // checkpoint_store_scope).
    let retry = match (o.op.as_str(), o.fresh) {
        ("start", true) => "cord-plg --json start --fresh",
        ("start", false) => "cord-plg --json start",
        _ => "cord-plg --json checkpoint create",
    };
    let (reason, next) = if raw.contains("Permission denied") {
        (
            "checkpoint_storage_permission_denied",
            format!(
                "grant this host access only to the installer-owned Cord PLG checkpoint store {}, then retry {retry}",
                store.display()
            ),
        )
    } else {
        (
            "checkpoint_storage_unavailable",
            format!(
                "restore access to the installer-owned Cord PLG checkpoint store {}, then retry {retry}",
                store.display()
            ),
        )
    };
    if o.op == "start" && o.mode == "json" && next.len() > 240 {
        let short = if reason == "checkpoint_storage_permission_denied" {
            format!("grant this host access only to checkpoint_store_scope, then retry {retry}")
        } else {
            format!("restore access only to checkpoint_store_scope, then retry {retry}")
        };
        return Some((reason.into(), short, store));
    }
    Some((reason.into(), next, store))
}

/// True when $PWD names this directory through a symlinked component.
fn entered_through_symlink(current: &Path) -> bool {
    let Some(logical) = env::var_os("PWD").map(PathBuf::from) else {
        return false;
    };
    if !logical.is_absolute() || fs::canonicalize(&logical).ok().as_deref() != Some(current) {
        return false;
    }
    let mut probe = PathBuf::from("/");
    for component in logical.components().skip(1) {
        probe.push(component);
        if fs::symlink_metadata(&probe).is_ok_and(|m| m.file_type().is_symlink()) {
            return true;
        }
    }
    false
}

fn start_store_error_scope(prefix: &Path, reason: &str) -> Option<PathBuf> {
    let store = prefix.join("workspace-checkpoints");
    if reason == format!("directory_untrusted: {}", store.display())
        || reason.starts_with(&format!("directory_unavailable: {}: ", store.display()))
    {
        Some(store)
    } else {
        None
    }
}

fn main() {
    if env::args().nth(1).as_deref() == Some("--product-profile") {
        println!("standalone-v1");
        return;
    }
    if env::args().nth(1).as_deref() == Some("--version") {
        println!("cord-plg-native {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    cord_plg_kernel::timing::init();
    let mut o = match parse() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    let requested_prefix = o.prefix.clone();
    // W4 diagnostic: one stderr line per invocation when CORD_PLG_TIMING=1,
    // nothing otherwise. The context names the command and mode, never
    // arguments or paths. The MCP server emits per tool call instead.
    // mcp-call too: the per-tool-call line is the child's own, and the
    // forwarding parent emits nothing, so one MCP call stays one line.
    let serving_mcp = o.op == "mcp" || o.op == "mcp-call";
    let executed = {
        let _timing = (!serving_mcp).then(|| cord_plg_kernel::timing::span("native.execute"));
        execute(&mut o)
    };
    if !serving_mcp {
        cord_plg_kernel::timing::emit(
            || format!("native {} {}", o.op, o.mode),
            matches!(executed, Ok(0)),
        );
    }
    let status = match executed {
        Ok(s) => s,
        Err(e) => {
            if o.op == "state-transfer" {
                println!(
                    "{}",
                    json!({"command":"memory_transfer", "result":"failed", "reason":e})
                );
                std::process::exit(1);
            }
            if o.op == "migrate-identity" && e == "repository_history_unverifiable" {
                let next = "Check that Git can read the local commit history, then retry the migration preview.";
                if o.mode == "json" {
                    println!(
                        "{}",
                        json!({"command":"migrate_identity","result":"failed",
                        "reason":e,"retryable":true,"next":next})
                    );
                } else {
                    println!("{e}. {next}");
                }
                std::process::exit(1);
            }
            if o.op == "migrate-identity" && o.mode == "json" {
                println!(
                    "{}",
                    json!({"command":"migrate_identity","result":"failed","reason":e})
                );
                std::process::exit(1);
            }
            if o.op == "work-context" {
                println!(
                    "{}",
                    json!({"result":"failed", "reason":e, "read_only":true,
                    "native_effect":"not_run"})
                );
                std::process::exit(1);
            }
            if o.op == "register-task" {
                let mut reply = json!({"command":"memory_register_task", "result":"failed", "reason":e,
                    "outcome":if e.contains("unconfirmed") {"unknown"} else {"refused"}});
                // Not keyed on the reason's name: a read that ran out of its
                // allowance is refused under another one.
                if let Some(at) = cord_plg_kernel::session::registration_refusal_diagnosis() {
                    reply["diagnosis"] = at;
                }
                if let Some(next) = cord_plg_kernel::session::registration_refusal_next(&e) {
                    reply["next"] = json!(next);
                }
                println!("{reply}");
                std::process::exit(1);
            }
            if o.op == "store-query" {
                println!(
                    "{}",
                    json!({"command":"memory_store", "result":"failed", "reason":e, "read_only":true})
                );
                std::process::exit(1);
            }
            if o.op == "verify" {
                println!(
                    "{}",
                    json!({"command":"verify", "result":"failed",
                    "reason":e})
                );
                std::process::exit(2);
            }
            if o.op == "start" && o.fresh {
                if let Some(mut reply) = e
                    .strip_prefix("relocation_publication_unverifiable:")
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    .filter(Value::is_object)
                {
                    reply["command"] = json!("start");
                    reply["result"] = json!("failed");
                    reply["reason"] = json!("relocation_publication_unverifiable");
                    reply["reason_class"] = reply["reason"].clone();
                    reply["human_action_required"] = json!(true);
                    if o.mode == "json" {
                        println!("{reply}");
                    } else {
                        eprintln!("{}", reply["next"].as_str().unwrap_or_default());
                    }
                    std::process::exit(1);
                }
            }
            let (destination, moved_id) =
                match cord_plg_kernel::checkpoint_store::relocated_registered_task(&e) {
                    Some((place, id)) => (Some(place), Some(id)),
                    None => (e.strip_prefix("task_relocated:").map(str::to_owned), None),
                };
            let e = if destination.is_some() {
                "task_relocated".to_owned()
            } else {
                e
            };
            // Legacy Core stores are outside this product's write authority,
            // including refusal telemetry. Refusing adoption must leave them intact.
            if matches!(
                o.op.as_str(),
                "save" | "merge" | "fork" | "join" | "auto" | "close"
            ) && e != "legacy_core_state_requires_explicit_migration"
            {
                if let Ok((timestamp, _)) = now() {
                    let fallback = match o.op.as_str() {
                        "merge" => "memory_save_merge",
                        "auto" => "auto_save",
                        "close" => "memory_close",
                        _ => "agent",
                    };
                    let origin =
                        env::var("CORD_PLG_LEDGER_ORIGIN").unwrap_or_else(|_| fallback.into());
                    if let (Ok(workspace), Ok(work)) =
                        (env::current_dir(), Selection::parse(o.work_id.as_deref()))
                    {
                        checkpoint_ledger::record_refusal_for_work(
                            &requested_prefix,
                            &origin,
                            &e,
                            &timestamp,
                            &workspace,
                            work,
                        );
                    } else {
                        checkpoint_ledger::record_refusal(
                            &requested_prefix,
                            &origin,
                            &e,
                            &timestamp,
                        );
                    }
                }
            }
            if let Some(destination) = destination {
                let next = match &moved_id {
                    Some(id)=>format!("Open {destination} and select the registered task with memory_start using work_id {id}."),
                    None=>format!("Inspect the migration in the destination workspace {destination}. Once published, select the task there."),
                };
                if o.mode == "json" {
                    let mut reply = json!({"command":if o.op == "start" {"start"} else {"checkpoint_create"},
                        "result":"failed","reason":e,"reason_class":e,"destination":destination,"human_action_required":true,"next":next});
                    if let Some(id) = moved_id.as_ref().or(o.work_id.as_ref()) {
                        reply["work_id"] = json!(id);
                    }
                    println!("{reply}");
                } else {
                    eprintln!("{e}. {next}");
                }
            } else if o.op == "start" && e == "projection_snapshot_changed" {
                // The snapshot guard remains a failure. A hook consumer must
                // receive a way out instead of an empty first screen. No
                // automatic retry can silently select a new default generation.
                let retry = match o.work_id.as_deref() {
                    Some(id) => format!("cord-plg --json start --work-id {id}"),
                    None => "cord-plg --json start".to_owned(),
                };
                let next = format!("The task or its code changed while reading. Retry `{retry}` in the same workspace (MCP: repeat memory_start with the same workspace and task). Check the returned task before acting; do not use --fresh or --new-task.");
                if o.mode == "hook" {
                    println!(
                        "{}",
                        json!({"hookSpecificOutput":{
                        "hookEventName":"SessionStart", "additionalContext":format!("Cord continuation unavailable: {e}. {next}")}})
                    );
                } else if o.mode == "json" {
                    let mut reply = json!({"command":"start", "result":"failed",
                        "reason_class":e, "reason":e, "retryable":true,
                        "human_action_required":false, "next":next});
                    if let Some(id) = o.work_id.as_deref() {
                        reply["work_id"] = json!(id);
                        if o.new_task {
                            reply["task_created"] = json!(true);
                        }
                    }
                    println!("{reply}");
                } else if o.mode == "text" && human_command() == "vcord" {
                    let retry = retry.replacen("cord-plg", "vcord", 1);
                    if env::var("CORD_PLG_LANG").as_deref() == Ok("zh") {
                        println!("vcord：{e}。读取时任务或代码发生变化。请在同一工作区重试 `{retry}`，核对返回的任务。请勿使用 --fresh 或 --new-task。");
                    } else {
                        println!(
                            "vcord: {e}. {}",
                            next.replace("cord-plg --json start", "vcord --json start")
                        );
                    }
                } else {
                    println!("Cord continuation unavailable: {e}. {next}");
                }
            } else if o.mode == "json" {
                let mut reply = if o.op == "save" && e == "checkpoint_store_unix_permission_denied"
                {
                    checkpoint_store_local_mode_reply(&o.prefix)
                } else if let Some((reason, next, store)) = save_store_failure(&o, &e) {
                    json!({"command":if o.op == "start" {"start"} else {"checkpoint_create"},
                        "result":"failed","reason":reason,"reason_class":reason,
                        "human_action_required":true,"next":next,"checkpoint_store_scope":store,
                        "binding":"not_run","call_id":"not_run","receipt":"not_run","native_effect":"not_run"})
                } else {
                    // The same words the compatibility path uses for this refusal.
                    let reason = if e == "legacy_core_state_requires_explicit_migration" {
                        "legacy Core or protected handoff state is present; migration is not supported"
                    } else {
                        e.as_str()
                    };
                    json!({"command":if o.op == "start" {"start"} else {"checkpoint_create"},"result":"failed","reason":reason,"reason_class":e,"human_action_required":true,"next":if e == PLAIN_SAVE_RETIRED {
                        "pipe JSON fields, or use --auto"
                    } else if matches!(e.as_str(), "workspace_identity_rotated" | "workspace_identity_ambiguous") {
                        cord_plg_kernel::start_projection::diagnostic_next(&e)
                    } else if o.op == "close" {
                        close_next(&e)
                    } else if let Some(next) = cord_plg_kernel::task_structure::settle_refusal_next(&e) {
                        next
                    } else if o.op != "start" && e == "workspace_not_git" {
                        "change to a canonical Git workspace and save there"
                    } else if o.op != "start" && e == "git_unavailable" {
                        "install or restore git and save again"
                    } else if o.op == "start" && matches!(e.as_str(), "checkpoint_workspace_mismatch" | "workspace_path_untrusted"
                        | "workspace_identity_drift" | "workspace_head_drift" | "checkpoint_workspace_missing"
                        | "checkpoint_format_retired") {
                        cord_plg_kernel::start_projection::diagnostic_next(&e)
                    } else {
                        "Inspect the recorded state; do not silently start fresh."
                    }})
                };
                if o.op == "start" {
                    if let Some(scope) = start_store_error_scope(&o.prefix, &e) {
                        reply["checkpoint_store_scope"] = json!(scope);
                    }
                }
                if let Some(id) = o.work_id.as_deref() {
                    reply["work_id"] = json!(id);
                    if o.new_task {
                        reply["task_created"] = json!(true);
                        reply["next"] = json!(format!("Task was created; retry cord-plg --json start --work-id {id} after resolving the read failure. Do not repeat --new-task."));
                    }
                }
                println!("{reply}");
            } else if o.op == "close" {
                // The compatibility route's human wording.
                println!("memory close: {e}\n  next: {}", close_next(&e));
            } else {
                let command = if o.mode == "text" && o.op == "start" {
                    human_command()
                } else {
                    "cord-plg"
                };
                eprintln!("{command} native: {e}");
                if o.new_task {
                    if let Some(id) = o.work_id.as_deref() {
                        eprintln!("Task was created: {id}. Retry {command} --json start --work-id {id}; do not repeat --new-task.");
                    }
                }
            }
            // Host hooks must not hold the host hostage; no success claim emitted.
            if o.op == "hook"
                || (o.op == "start" && o.mode == "hook" && e == "projection_snapshot_changed")
            {
                // Handled hook transport, not a successful continuation. Hosts
                // can consume the recovery context instead of dropping stdout.
                0
            } else if e.starts_with("policy_invalid") {
                // As the compatibility renderer: its own failure, rendered.
                2
            } else {
                1
            }
        }
    };
    std::process::exit(status);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_output_keeps_text_unquoted_and_json_unchanged() {
        assert_eq!(hook_output_text(&Value::Null), None);
        assert_eq!(
            hook_output_text(&json!("cord-plg: saved\ncontinue")),
            Some("cord-plg: saved\ncontinue".into())
        );
        let object = json!({"decision":"block","reason":"existing stop feedback"});
        assert_eq!(hook_output_text(&object), Some(object.to_string()));
    }

    #[test]
    fn start_scope_diagnostic_is_bound_to_exact_checkpoint_root() {
        let prefix = Path::new("/tmp/界-prefix");
        let store = prefix.join("workspace-checkpoints");
        for reason in [
            format!("directory_untrusted: {}", store.display()),
            format!("directory_unavailable: {}: access denied", store.display()),
        ] {
            assert_eq!(
                start_store_error_scope(prefix, &reason),
                Some(store.clone())
            );
        }
        for reason in [
            "directory_untrusted: /other/store",
            "directory_untrusted: /tmp/界-prefix/workspace-checkpoints-other",
            "directory_unavailable: /tmp/界-prefix/workspace-checkpoints-other: denied",
            "legacy_core_state_requires_explicit_migration",
        ] {
            assert_eq!(start_store_error_scope(prefix, reason), None);
        }
    }

    #[test]
    fn successful_public_save_is_not_a_raw_publisher_result() {
        let response = public_save_reply(json!({"capsule_path":"/tmp/界 x/capsule.json", "capsule_sha256":"sha256:test", "workspace":"/tmp/repo", "workflow":{"phase":"test","refused":"evidence_missing"}, "publication":{"state":"already_published","has_pending":true}})).unwrap();
        assert_eq!(response["command"], "checkpoint_create");
        assert_eq!(response["result"], "pass");
        assert_eq!(
            response["capsule_locator"],
            "file:///tmp/%E7%95%8C%20x/capsule.json"
        );
        assert_eq!(response["workflow"]["refused"], "evidence_missing");
        assert_eq!(response["publication"]["state"], "already_published");
        assert_eq!(response["publication"]["has_pending"], true);
        assert_eq!(response["native_effect"], "not_run");
        assert!(response.get("capsule_path").is_none());
        let warning = json!({"result":"inconclusive","reason":"session changed"});
        let response = public_save_reply(json!({"capsule_path":"/tmp/capsule.json", "capsule_sha256":"sha256:test", "session_coverage":warning})).unwrap();
        assert_eq!(response["result"], "pass");
        assert_eq!(response["session_coverage"], warning);
    }

    #[test]
    fn flagged_merge_preserves_public_json_errors() {
        for raw in [b"not json".as_slice(), b"[]", b"null"] {
            assert_eq!(
                parse_flagged_fields(raw).unwrap_err(),
                "fields_json_invalid"
            );
        }
        assert_eq!(
            parse_flagged_fields(br#"{"stage":"a","stage":"b"}"#).unwrap_err(),
            "duplicate_json_key"
        );
        assert!(parse_flagged_fields(br#"{"stage":"ok"}"#).is_ok());
    }

    #[test]
    fn checkpoint_store_local_mode_reason_is_narrow_and_compatible() {
        let root = env::temp_dir().join(format!(
            "cord-plg-native-hs0-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let store = root.join("workspace-checkpoints");
        fs::create_dir_all(&store).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&store, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(checkpoint_store_local_mode_preflight(&root).is_ok());

        fs::set_permissions(&store, fs::Permissions::from_mode(0o500)).unwrap();
        assert_eq!(
            checkpoint_store_local_mode_preflight(&root).unwrap_err(),
            "checkpoint_store_unix_permission_denied"
        );
        let reply = checkpoint_store_local_mode_reply(&root);
        assert_eq!(reply["reason"], "checkpoint_store_unix_permission_denied");
        assert_eq!(
            reply["checkpoint_store_probe_reason"],
            "checkpoint_store_unix_permission_denied"
        );
        assert_eq!(
            reply["checkpoint_store_scope"].as_str(),
            Some(store.to_string_lossy().as_ref())
        );
        assert_eq!(reply["host_sandbox_permission_required"], "not_available");
        for field in ["binding", "call_id", "receipt", "native_effect"] {
            assert_eq!(reply[field], "not_run");
        }

        // Wrong node types remain the strict store validator's responsibility.
        fs::set_permissions(&store, fs::Permissions::from_mode(0o700)).unwrap();
        fs::remove_dir(&store).unwrap();
        fs::write(&store, b"not a directory").unwrap();
        assert!(checkpoint_store_local_mode_preflight(&root).is_ok());
        fs::remove_file(&store).unwrap();
        std::os::unix::fs::symlink(&root, &store).unwrap();
        assert!(checkpoint_store_local_mode_preflight(&root).is_ok());

        fs::remove_file(&store).unwrap();
        fs::remove_dir_all(&root).unwrap();
    }
}

/// Said after the first screen, outside the rendered projection: this start
/// left earlier sessions unfolded or unchecked, so the screen may lack their
/// facts. A count is given only for sessions it found with facts to fold.
fn recovery_left_lines(pending: u64, unchecked: bool) -> String {
    if pending == 0 && !unchecked {
        return String::new();
    }
    let mut text = String::from("\n## Not folded yet\n\n");
    if pending > 0 {
        text += &format!(
            "- {pending} ended session(s) in this workspace have facts this start did not fold; those facts are missing above and a later start folds them.\n"
        );
    }
    if unchecked {
        text += "- Some earlier sessions in this workspace were not checked by this start (its time limit ran out, or another window held them); facts from them may be missing above. A later start checks them.\n";
    }
    text
}
