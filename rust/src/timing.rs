//! Diagnostic timing (W4): where a call spends its time, by named spans.
//!
//! Default off. Enabled only when `CORD_PLG_TIMING=1` is in the environment at
//! process start. While off, `span` does not read the clock, allocate or
//! format: one atomic load decides. While on, each span records its name,
//! parent, start offset and duration; `emit` writes one bounded, versioned
//! JSON line to stderr and clears the trace. Span names are static strings;
//! no prompt, command, path or evidence text is recorded. Nothing here changes
//! stdout, the MCP reply, the exit code or any record: a trace that cannot be
//! completed is marked so, never guessed.
use std::cell::RefCell;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// Environment variable that turns the diagnostic on (`1`).
pub const ENV: &str = "CORD_PLG_TIMING";
/// Schema of the emitted line.
pub const SCHEMA: &str = "cord-plg-timing/v1";
/// At most this many spans are kept per trace; further spans are counted,
/// not stored, and the line says `truncated`.
pub const MAX_SPANS: usize = 1024;

const MAX_CHILD_BYTES: usize = 256 * 1024;
const MAX_CHILDREN: usize = 16;

static ENABLED: AtomicBool = AtomicBool::new(false);

struct Record {
    name: &'static str,
    parent: Option<usize>,
    start_us: u128,
    dur_us: Option<u128>,
    children_us: u128,
}

#[derive(Default)]
struct Trace {
    origin: Option<Instant>,
    spans: Vec<Record>,
    counters: std::collections::BTreeMap<&'static str, u64>,
    open: Vec<usize>,
    dropped: usize,
    generation: u64,
    children: Vec<serde_json::Value>,
    child_bytes: usize,
    children_dropped: usize,
}

thread_local! {
    static TRACE: RefCell<Trace> = RefCell::new(Trace::default());
    #[cfg(test)]
    static TEST_ENABLED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Read the environment once, at process start.
pub fn init() {
    let on = std::env::var(ENV).as_deref() == Ok("1");
    ENABLED.store(on, Ordering::Relaxed);
}

pub fn enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_ENABLED.with(|v| v.get()) {
        return on;
    }
    ENABLED.load(Ordering::Relaxed)
}

// Fixed diagnostic names only. Counts measure work, not successful validation.
const COUNTERS: &[&str] = &[
    "selection.entries_enumerated",
    "selection.repo_exact_lookups",
    "selection.repo_peer_entries",
    "session.cache_read_calls",
    "session.cache_bytes",
    "session.cache_decodes",
    "session.coverage_restamps",
    "session.coverage_restamp_failures",
    "session.coverage_settled",
    "session.report_input_calls",
    "session.catalog_load_calls",
    "session.catalog_scan_calls",
    "session.catalog_query_calls",
    "session.validation_calls",
    "session.validation_hits",
    "session.validation_publish_failures",
    "session.contribution_read_calls",
    "session.query_reserved_bytes",
    "session.query_entries",
    "session.query_budget_failures",
    "session.catalog_hits",
    "session.catalog_rows",
    "session.catalog_stage_rows",
    "session.catalog_stage_bucket_writes",
    "session.catalog_stage_scope_writes",
    "session.validation_bytes",
    "session.contribution_bytes",
    "session.summary_hits",
    "session.catalog_source_stats",
    "session.catalog_rebuilds",
    "session.catalog_build_acquired",
    "session.catalog_build_busy",
    "session.catalog_build_unavailable",
    "session.catalog_publish_failures",
    "session.catalog_buckets",
    "session.dirs_enumerated",
    "session.meta_reads",
    "session.events_bytes",
    "session.events_classified",
    "session.contribution_hits",
    "session.contribution_chunks",
    "session.contribution_publish_failures",
    "session.contribution_rebuilds",
    "ledger.source_bytes",
    "ledger.source_rows",
    "ledger.view_buckets",
    "ledger.view_bucket_writes",
    "ledger.view_publish_failures",
    "ledger.view_publish_skipped",
    "ledger.coverage_skipped",
    "ledger.view_busy_fallbacks",
    "capsule.query_reads",
    "capsule.query_bytes",
    "capsule.query_parses",
    "capsule.query_hashes",
    "capsule.edge_checks",
    "capsule.query_hits",
    "capsule.query_rotation_hashes",
    "generation.hits",
    "generation.rebuilds",
    "generation.source_reads",
    "generation.source_bytes",
    "generation.publication_failures",
    "generation.publication_skips",
    "generation.warm_failures",
    "generation.warm_oversize",
    "generation.settle_barriers",
    "fork_join.chain_reads",
    "fork_join.generation_roots",
    "fork_join.chain_fallbacks",
    "structure.history_nodes",
    "structure.history_bytes",
    "view.hits",
    "view.body_writes",
    "view.publication_skips",
    "view.settle_stops",
    "view.generation_repair_skips",
    "view.membership_rereads",
    "history.fact_hits",
    "history.fact_fallbacks",
    "history.fact_writes",
    "history.change_reads",
    "history.publication_skips",
    "history.settle_stops",
    "history.revision_fallbacks",
];

pub(crate) fn count(name: &'static str, value: u64) {
    if !enabled() || !COUNTERS.contains(&name) {
        return;
    }
    TRACE.with(|cell| {
        let mut trace = cell.borrow_mut();
        let total = trace.counters.entry(name).or_default();
        *total = total.saturating_add(value);
    });
}

/// An open span; closes when dropped. A no-op while the diagnostic is off.
pub struct Span(Option<(u64, usize)>);

impl Span {
    pub fn id(&self) -> Option<usize> {
        self.0.map(|(_, id)| id)
    }
}

/// Open a span. Nesting follows the call order on this thread.
pub fn span(name: &'static str) -> Span {
    if !enabled() {
        return Span(None);
    }
    TRACE.with(|cell| {
        let mut trace = cell.borrow_mut();
        let origin = *trace.origin.get_or_insert_with(Instant::now);
        if trace.spans.len() >= MAX_SPANS {
            trace.dropped += 1;
            return Span(None);
        }
        let parent = trace.open.last().copied();
        trace.spans.push(Record {
            name,
            parent,
            start_us: origin.elapsed().as_micros(),
            dur_us: None,
            children_us: 0,
        });
        let index = trace.spans.len() - 1;
        trace.open.push(index);
        Span(Some((trace.generation, index)))
    })
}

impl Drop for Span {
    fn drop(&mut self) {
        let Some((generation, index)) = self.0 else {
            return;
        };
        TRACE.with(|cell| {
            let mut trace = cell.borrow_mut();
            if trace.generation != generation {
                return;
            }
            let Some(origin) = trace.origin else {
                return;
            };
            let now_us = origin.elapsed().as_micros();
            let (start, parent) = {
                let record = &trace.spans[index];
                (record.start_us, record.parent)
            };
            let dur = now_us.saturating_sub(start);
            trace.spans[index].dur_us = Some(dur);
            if let Some(parent) = parent {
                trace.spans[parent].children_us += dur;
            }
            if let Some(position) = trace.open.iter().rposition(|i| *i == index) {
                trace.open.truncate(position);
            }
        });
    }
}

/// Start a new request in a long-lived transport without emitting old or
/// idle time. Generation changes also invalidate outstanding span guards.
pub(crate) fn discard() {
    TRACE.with(|cell| {
        let mut trace = cell.borrow_mut();
        let generation = trace.generation.wrapping_add(1);
        *trace = Trace {
            generation,
            ..Trace::default()
        };
    });
}

/// The trace as one JSON line, or `None` while the diagnostic is off or no
/// span was opened. `context` is a static-shaped label (command and mode, or
/// tool name), never user content. Clears the trace.
pub fn take(context: &str, complete: bool) -> Option<String> {
    if !enabled() {
        return None;
    }
    TRACE.with(|cell| {
        let mut trace = cell.borrow_mut();
        let origin = trace.origin?;
        let total_us = origin.elapsed().as_micros();
        let still_open = trace.open.len();
        let mut spans = String::new();
        for (i, r) in trace.spans.iter().enumerate() {
            if i > 0 {
                spans.push(',');
            }
            let dur = r.dur_us.map(|d| d.to_string()).unwrap_or_else(|| "null".into());
            let exclusive = r
                .dur_us
                .map(|d| d.saturating_sub(r.children_us).to_string())
                .unwrap_or_else(|| "null".into());
            let parent = r.parent.map(|p| p.to_string()).unwrap_or_else(|| "null".into());
            spans.push_str(&format!(
                "{{\"id\":{i},\"parent\":{parent},\"name\":\"{}\",\"start_us\":{},\"dur_us\":{dur},\"exclusive_us\":{exclusive}}}",
                r.name, r.start_us
            ));
        }
        let counters = serde_json::to_string(&trace.counters).unwrap_or_else(|_| "{}".into());
        let children = serde_json::to_string(&trace.children).unwrap_or_else(|_| "[]".into());
        let line = format!(
            "{{\"schema\":\"{SCHEMA}\",\"context\":\"{}\",\"complete\":{},\"total_us\":{total_us},\"spans\":[{spans}],\"truncated\":{},\"dropped_spans\":{},\"open_spans\":{still_open},\"children\":{children},\"children_dropped\":{},\"counters\":{counters}}}",
            context.replace(['"', '\\', '\n'], "_"),
            complete && still_open == 0,
            trace.dropped > 0,
            trace.dropped,
            trace.children_dropped
        );
        let generation = trace.generation.wrapping_add(1);
        *trace = Trace { generation, ..Trace::default() };
        Some(line)
    })
}

/// The closure is never evaluated while off (including context formatting).
/// Diagnostic I/O is best effort: a broken stderr must not change the result.
pub fn emit(context: impl FnOnce() -> String, complete: bool) {
    if !enabled() {
        return;
    }
    if let Some(mut line) = take(&context(), complete) {
        line.push('\n');
        let _ = std::io::stderr().lock().write_all(line.as_bytes());
    }
}

// Only the bounded diagnostic schema is accepted from a subprocess. Do not
// copy arbitrary stderr, extension fields, paths or model content into traces.
const NAMES: &[&str] = &[
    "native.execute",
    "git.scope_fast",
    "git.observe_scope",
    "session.ensure_store",
    "session.record",
    "session.read",
    "hook_state.load",
    "hook_state.save",
    "store.read_selected",
    "store.parent_finished",
    "store.recent_selections",
    "ledger.append",
    "ledger.source_lock",
    "ledger.view_lock",
    "ledger.coverage_read",
    "ledger.coverage_update",
    "report.unassigned_scan",
    "report.history",
    "report.ledger_times",
    "report.ledger_attempt",
    "report.build_value",
    "session.sessions_for",
    "session.read_for_feedback",
    "store.other_work_snapshots",
    "hook.session_start",
    "hook.user_prompt",
    "hook.structure_delivery",
    "hook.stop",
    "hook.turn_counts",
    "hook.post_tool",
    "hook.pre_compact",
    "save.merge",
    "save.coverage",
    "save.base",
    "save.compose_publish",
    "save.acknowledge",
    "save.auto",
    "save.hook",
    "prepare.save_ordinary",
    "prepare.save_declared",
    "save.publish",
    "structure.recover_bases",
    "structure.history",
    "experience.trajectory",
    "verification.resolve",
    "experience.session_cost",
    "start.run",
    "start.earlier_heads",
    "start.projection",
    "start.git_observation",
    "start.selected_snapshot",
    "work.default_generation",
    "generation.warm",
    "fork_join.check_publication",
    "fork_join.origin",
    "fork_join.chain",
    "render.first_screen",
    "render.unverified",
    "render.user_report",
    "report.build",
    "report.open_sources",
    "report.lineage",
    "report.members",
    "report.sessions",
    "report.inner",
    "report.session_loop",
    "report.identity",
    "report.wait",
];
fn child_trace(line: &str) -> Option<serde_json::Value> {
    if line.len() > MAX_CHILD_BYTES {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    let obj = v.as_object()?;
    let keys = [
        "schema",
        "context",
        "complete",
        "total_us",
        "spans",
        "truncated",
        "dropped_spans",
        "open_spans",
        "children",
        "children_dropped",
        "counters",
    ];
    if obj.keys().any(|k| !keys.contains(&k.as_str())) {
        return None;
    }
    if let Some(counts) = obj.get("counters") {
        for (name, value) in counts.as_object()? {
            if !COUNTERS.contains(&name.as_str()) || value.as_u64().is_none() {
                return None;
            }
        }
    }
    let parts: Vec<_> = v["context"].as_str()?.split(' ').collect();
    let total = v["total_us"].as_u64()?;
    let spans = v["spans"].as_array()?;
    v["complete"].as_bool()?;
    v["truncated"].as_bool()?;
    v["dropped_spans"].as_u64()?;
    v["open_spans"].as_u64()?;
    if v["schema"] != SCHEMA
        || parts.len() != 3
        || parts[0] != "native"
        || !matches!(
            parts[1],
            "start"
                | "save"
                | "merge"
                | "fork"
                | "join"
                | "auto"
                | "close"
                | "hook"
                | "session-audit"
                | "export-experience"
                | "report"
                | "history"
                | "workflow"
                | "verify"
                | "verification-plan"
                | "classify-reports"
                | "store-query"
                | "state-transfer"
                | "work-context"
                | "host-status"
                | "migrate-identity"
        )
        || !matches!(parts[2], "json" | "text" | "agent" | "hook")
        || spans.len() > MAX_SPANS
        || obj
            .get("children")
            .is_some_and(|c| !c.as_array().is_some_and(|a| a.is_empty()))
        || obj
            .get("children_dropped")
            .is_some_and(|c| c.as_u64() != Some(0))
    {
        return None;
    }
    for (i, s) in spans.iter().enumerate() {
        let o = s.as_object()?;
        let names = ["id", "parent", "name", "start_us", "dur_us", "exclusive_us"];
        if o.len() != names.len()
            || o.keys().any(|k| !names.contains(&k.as_str()))
            || s["id"].as_u64()? != i as u64
            || !NAMES.contains(&s["name"].as_str()?)
            || s["start_us"].as_u64()? > total
        {
            return None;
        }
        for key in ["parent", "dur_us", "exclusive_us"] {
            if !s[key].is_null() {
                s[key].as_u64()?;
            }
        }
        if s["parent"].as_u64().is_some_and(|p| p >= i as u64)
            || s["dur_us"].as_u64().is_some_and(|d| d > total)
            || s["exclusive_us"]
                .as_u64()
                .zip(s["dur_us"].as_u64())
                .is_some_and(|(e, d)| e > d)
        {
            return None;
        }
    }
    Some(v)
}

/// Called inside mcp.subprocess, on the requesting thread after pipe readers
/// have joined. Child clocks remain relative to that child; never add their
/// duration to parent wall time (the subprocess span already includes it).
/// Strip diagnostic lines from business stderr even if malformed or over cap.
pub fn collect_child(stderr: String, exit_code: i32, wait_span: Option<usize>) -> String {
    if !enabled() {
        return stderr;
    }
    let mut ordinary = String::new();
    let mut traces = Vec::new();
    let mut invalid = false;
    for line in stderr.split_inclusive('\n') {
        if line.starts_with("{\"schema\":\"cord-plg-timing/") {
            if traces.is_empty() {
                if let Some(v) = child_trace(line.trim_end()) {
                    traces.push(v);
                } else {
                    invalid = true;
                }
            } else {
                invalid = true;
            }
        } else {
            ordinary.push_str(line);
        }
    }
    TRACE.with(|cell| {
        let mut t = cell.borrow_mut();
        if t.children.len() >= MAX_CHILDREN {
            t.children_dropped += 1;
            return;
        }
        let trace = if invalid { None } else { traces.pop() };
        let status = if invalid {
            "invalid"
        } else if trace.is_some() {
            "present"
        } else {
            "missing"
        };
        let mut entry = serde_json::json!({"wait_span":wait_span, "exit_code":exit_code,
            "status":status, "trace":trace});
        let mut bytes = entry.to_string().len();
        if t.child_bytes + bytes > MAX_CHILD_BYTES {
            entry["trace"] = serde_json::Value::Null;
            entry["status"] = "over_budget".into();
            bytes = entry.to_string().len();
        }
        if t.child_bytes + bytes > MAX_CHILD_BYTES {
            t.children_dropped += 1;
            return;
        }
        t.child_bytes += bytes;
        t.children.push(entry);
    });
    ordinary
}

/// Run `f` with timing on and return what it counted.
#[cfg(test)]
pub(crate) fn counted<T>(f: impl FnOnce() -> T) -> (T, serde_json::Value) {
    TEST_ENABLED.with(|v| v.set(Some(true)));
    let guard = span("native.execute");
    let result = f();
    drop(guard);
    let line = take("native report json", true).unwrap_or_default();
    TEST_ENABLED.with(|v| v.set(None));
    let counters = child_trace(&line).map_or(serde_json::Value::Null, |t| t["counters"].clone());
    (result, counters)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_by_default_opens_nothing_and_emits_nothing() {
        TEST_ENABLED.with(|v| v.set(Some(false)));
        let s = span("x");
        assert!(s.0.is_none());
        drop(s);
        assert!(take("native start hook", true).is_none());
        emit(|| panic!("OFF must not format"), true);
        TEST_ENABLED.with(|v| v.set(None));
    }

    #[test]
    fn on_records_nesting_exclusive_time_and_clears() {
        TEST_ENABLED.with(|v| v.set(Some(true)));
        {
            let _a = span("outer");
            {
                let _b = span("inner");
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
        let line = take("test \"ctx\"", true).expect("trace");
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["schema"], SCHEMA);
        assert_eq!(v["context"], "test _ctx_");
        assert_eq!(v["complete"], true);
        assert_eq!(v["truncated"], false);
        let spans = v["spans"].as_array().unwrap();
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0]["name"], "outer");
        assert!(spans[0]["parent"].is_null());
        assert_eq!(spans[1]["parent"], 0);
        let outer = spans[0]["dur_us"].as_u64().unwrap();
        let inner = spans[1]["dur_us"].as_u64().unwrap();
        let exclusive = spans[0]["exclusive_us"].as_u64().unwrap();
        assert!(inner >= 2_000 && outer >= inner && exclusive == outer - inner);
        assert!(take("again", true).is_none(), "trace cleared");
        TEST_ENABLED.with(|v| v.set(None));
    }

    #[test]
    fn on_caps_spans_and_marks_an_open_span_incomplete() {
        TEST_ENABLED.with(|v| v.set(Some(true)));
        let mut held = Vec::new();
        for _ in 0..(MAX_SPANS + 3) {
            held.push(span("many"));
        }
        let kept = span("extra");
        assert!(kept.id().is_none(), "dropped wait cannot alias an ancestor");
        let line = take("cap", true).unwrap();
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["truncated"], true);
        assert_eq!(v["dropped_spans"], 4);
        assert_eq!(v["complete"], false, "spans still open");
        assert_eq!(v["spans"].as_array().unwrap().len(), MAX_SPANS);
        drop(kept);
        drop(held);
        TRACE.with(|c| *c.borrow_mut() = Trace::default());
        TEST_ENABLED.with(|v| v.set(None));
    }
    fn begin_test() {
        TEST_ENABLED.with(|v| v.set(Some(true)));
        TRACE.with(|v| *v.borrow_mut() = Trace::default());
    }
    fn child_line() -> String {
        serde_json::json!({"schema":SCHEMA,"context":"native start json","complete":true,
            "total_us":10,"spans":[{"id":0,"parent":null,"name":"native.execute",
            "start_us":0,"dur_us":9,"exclusive_us":9}],"truncated":false,
            "dropped_spans":0,"open_spans":0})
        .to_string()
    }
    #[test]
    fn ledger_attempts_survive_child_trace_validation() {
        begin_test();
        {
            let _query = span("report.ledger_times");
            for _ in 0..2 {
                let _attempt = span("report.ledger_attempt");
            }
        }
        let line = take("native report json", true).unwrap();
        let parsed = child_trace(&line).unwrap();
        assert_eq!(parsed["complete"], true);
        assert_eq!(
            parsed["spans"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|s| s["name"] == "report.ledger_attempt")
                .count(),
            2
        );
        TEST_ENABLED.with(|v| v.set(None));
    }
    // Native format deliberately starts with schema; business stderr is not parsed.
    fn wire(v: &str) -> String {
        format!(
            "{{\"schema\":\"{SCHEMA}\",{}",
            v.trim_start_matches('{')
                .replace(&format!("\"schema\":\"{SCHEMA}\","), "")
        )
    }
    #[test]
    fn child_diagnostics_are_bounded_and_do_not_enter_business_stderr() {
        begin_test();
        let line = wire(&child_line());
        {
            let _root = span("mcp.tools_call");
            let _wait = span("mcp.subprocess");
            assert_eq!(
                collect_child(format!("business error\n{line}\n"), 1, _wait.id()),
                "business error\n"
            );
        }
        let v: serde_json::Value =
            serde_json::from_str(&take("mcp memory_start", false).unwrap()).unwrap();
        assert_eq!(v["children"][0]["wait_span"], 1);
        assert_eq!(v["children"][0]["exit_code"], 1);
        assert_eq!(
            v["children"][0]["trace"]["spans"][0]["name"],
            "native.execute"
        );
        assert_eq!(v["complete"], false);
        {
            let _root = span("mcp.tools_call");
            for _ in 0..MAX_CHILDREN + 2 {
                let _w = span("mcp.subprocess");
                collect_child(line.clone(), 0, _w.id());
            }
        }
        let v: serde_json::Value =
            serde_json::from_str(&take("mcp memory_start", true).unwrap()).unwrap();
        assert_eq!(v["children"].as_array().unwrap().len(), MAX_CHILDREN);
        assert_eq!(v["children_dropped"], 2);
        TEST_ENABLED.with(|v| v.set(None));
    }
    #[test]
    fn child_rejects_unknown_content_and_marks_missing_or_over_budget() {
        begin_test();
        let mut v: serde_json::Value = serde_json::from_str(&child_line()).unwrap();
        v["private_path"] = "/private-fixture/secret".into();
        assert!(child_trace(&v.to_string()).is_none());
        v.as_object_mut().unwrap().remove("private_path");
        v["spans"][0]["name"] = "prompt text".into();
        assert!(child_trace(&v.to_string()).is_none());
        {
            let _root = span("mcp.tools_call");
            let _wait = span("mcp.subprocess");
            collect_child(wire(&v.to_string()), 0, _wait.id());
            collect_child(String::new(), 124, _wait.id());
            TRACE.with(|c| c.borrow_mut().child_bytes = MAX_CHILD_BYTES - 200);
            collect_child(wire(&child_line()), 0, _wait.id());
        }
        let v: serde_json::Value =
            serde_json::from_str(&take("mcp memory_start", true).unwrap()).unwrap();
        assert_eq!(v["children"][0]["status"], "invalid");
        assert_eq!(v["children"][1]["status"], "missing");
        assert_eq!(v["children"][2]["status"], "over_budget");
        assert!(!v.to_string().contains("prompt text"));
        TEST_ENABLED.with(|v| v.set(None));
    }
    #[test]
    fn old_guard_cannot_close_a_new_trace() {
        begin_test();
        let old = span("native.execute");
        assert!(take("native start json", true).is_some());
        let current = span("native.execute");
        drop(old);
        drop(current);
        let v: serde_json::Value =
            serde_json::from_str(&take("native start json", true).unwrap()).unwrap();
        assert_eq!(v["complete"], true);
        assert_eq!(v["open_spans"], 0);
        TEST_ENABLED.with(|v| v.set(None));
    }
    #[test]
    fn every_product_span_name_is_accepted_from_a_child() {
        // A span missing from NAMES turns a child's whole trace "invalid".
        fn visit(dir: &std::path::Path, found: &mut Vec<(String, String)>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    visit(&path, found);
                } else if path.extension().is_some_and(|e| e == "rs")
                    && path.file_name().is_some_and(|n| n != "timing.rs")
                {
                    let text = std::fs::read_to_string(&path).unwrap();
                    for part in text.split("timing::span(\"").skip(1) {
                        let name = part.split('"').next().unwrap().to_owned();
                        found.push((path.display().to_string(), name));
                    }
                }
            }
        }
        let mut found = Vec::new();
        visit(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut found,
        );
        assert!(found.len() > 10, "scan found too few spans: {found:?}");
        let missing: Vec<_> = found
            .iter()
            // mcp.* spans live in the MCP parent only, never in a child trace.
            .filter(|(_, name)| !name.starts_with("mcp.") && !NAMES.contains(&name.as_str()))
            .collect();
        assert!(
            missing.is_empty(),
            "spans not accepted from a child: {missing:?}"
        );
    }

    #[test]
    fn counters_are_bounded_reset_and_child_validated() {
        TEST_ENABLED.with(|v| v.set(Some(true)));
        let guard = span("native.execute");
        count("capsule.query_reads", 2);
        count("capsule.query_reads", 3);
        count("private path", 99);
        drop(guard);
        let line = take("native report json", true).unwrap();
        let parsed = child_trace(&line).unwrap();
        assert_eq!(parsed["counters"]["capsule.query_reads"], 5);
        assert_eq!(parsed["counters"].as_object().unwrap().len(), 1);
        let guard = span("native.execute");
        drop(guard);
        let line = take("native report json", true).unwrap();
        assert!(child_trace(&line).unwrap()["counters"]
            .as_object()
            .unwrap()
            .is_empty());
        let mut bad = parsed;
        bad["counters"]["private path"] = 1.into();
        assert!(child_trace(&bad.to_string()).is_none());
        TEST_ENABLED.with(|v| v.set(Some(false)));
        count("capsule.query_reads", 100);
        assert!(take("native report json", true).is_none());
    }
}
