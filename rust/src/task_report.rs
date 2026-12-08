//! Task report: the verified result of the current work in this workspace and
//! what it cost (correctness and cost are always reported
//! together).
//!
//! Explicit tasks use their recorded work identity; default work retains its
//! continuation-chain time window. Facts come from capsules, session logs and
//! the ledger, never from wall-clock ordering as a task-membership rule; the
//! same classification and cost as the experience export. It never says what
//! Cord "saved": one task has no control group.
use crate::work_selection::Selection;
use crate::{
    checkpoint_prepare, checkpoint_store, checkpoint_workflow, experience, git_basis, rules,
    session, verification_events, verify_record,
};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;

const MAX_CHAIN: usize = crate::checkpoint_store::TASK_REPORT_NODES;
pub mod history_page;
pub(crate) mod ledger_facts;
pub(crate) mod ledger_input;

pub(crate) fn complete_seconds(step: &Value) -> Option<f64> {
    (step["duration_status"] == "complete")
        .then(|| step["duration_ms"].as_u64().map(|ms| ms as f64 / 1000.0))
        .flatten()
}

pub(crate) fn ledger_times(prefix: &Path) -> HashMap<String, Value> {
    ledger_facts(prefix, false).0
}

fn ledger_facts(prefix: &Path, collect_claims: bool) -> (HashMap<String, Value>, Vec<Value>) {
    // Legacy navigation remains tolerant. Only complete report inputs may
    // support counts and provision; their strict path below returns errors.
    read_ledger_facts(prefix, collect_claims, false).unwrap_or_default()
}

fn read_ledger_facts(
    prefix: &Path,
    collect_claims: bool,
    strict: bool,
) -> Result<(HashMap<String, Value>, Vec<Value>), String> {
    let _timing = crate::timing::span("report.ledger_times");
    if strict {
        // Each failed attempt owns and drops its maps. Never replay a reader
        // into the previous attempt's claims (which would double-count them).
        crate::ledger_projection::read(prefix, collect_claims)
    } else {
        read_ledger_facts_once(prefix, collect_claims, false)
    }
}

fn read_ledger_facts_once(
    prefix: &Path,
    collect_claims: bool,
    strict: bool,
) -> Result<(HashMap<String, Value>, Vec<Value>), String> {
    let mut facts = ledger_facts::Facts::default();
    let mut consume = |row: Value| {
        facts.consume(row, collect_claims, |_, _, _| {});
    };
    if strict {
        ledger_input::read(prefix, &mut consume)?;
    } else if let Ok(file) = fs::File::open(prefix.join("ledger").join("projections.jsonl")) {
        for line in BufReader::new(file).lines().map_while(Result::ok) {
            if let Ok(row) = serde_json::from_str::<Value>(&line) {
                consume(row);
            }
        }
    }
    Ok(facts.into_parts())
}

pub(crate) fn known_list(capsule: &Value, field: &str) -> Vec<Value> {
    let f = &capsule["fields"][field];
    if f["state"] == "known" {
        f["value"].as_array().cloned().unwrap_or_default()
    } else {
        Vec::new()
    }
}

fn known_text(capsule: &Value, field: &str) -> Value {
    let f = &capsule["fields"][field];
    if f["state"] == "known" {
        f["value"].clone()
    } else {
        Value::Null
    }
}

/// Selected chain and attributed sessions. UTC orders the display only for an
/// explicit task; legacy default work keeps its root-time window.
pub(crate) struct Window {
    pub head: Value,
    pub head_digest: String,
    /// Head first. Read from the chain view, only the head and the root are
    /// whole capsules; a node between them carries its `lineage.children`.
    pub chain: Vec<(String, Value)>,
    /// Per node of `chain`: the obligations it closed.
    closed: Vec<Vec<Value>>,
    pub ledger: HashMap<String, Value>,
    pub root_ts: Option<String>,
    classifications: HashMap<String, Vec<Value>>,
    pub sessions: Vec<(Option<i64>, String, Value, Vec<Value>)>,
    // One read of each source feeds task membership and unassigned facts.
    unassigned: Option<Value>,
    claims: Vec<Value>,
    /// Which task this is and where it was read, for the reader of a report.
    task: Value,
}

pub(crate) fn window_for_work(
    prefix: &Path,
    workspace: &Path,
    work: Selection<'_>,
) -> Result<Option<Window>, String> {
    query_window(prefix, workspace, work, false, false, false)
}

/// `whole`: every node of the chain is the stored original, never the view.
fn query_window(
    prefix: &Path,
    workspace: &Path,
    work: Selection<'_>,
    report: bool,
    collect_claims: bool,
    whole: bool,
) -> Result<Option<Window>, String> {
    if report {
        return session::query_budget::run(|| {
            query_window_inner(prefix, workspace, work, report, collect_claims, whole)
        });
    }
    query_window_inner(prefix, workspace, work, report, collect_claims, whole)
}

fn query_window_inner(
    prefix: &Path,
    workspace: &Path,
    work: Selection<'_>,
    report: bool,
    collect_claims: bool,
    // Every node as its whole capsule (the relation history reads each one).
    whole: bool,
) -> Result<Option<Window>, String> {
    query_window_to(
        prefix,
        workspace,
        work,
        report,
        collect_claims,
        whole,
        Reach::Sessions,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// The task's chain, ledger rows and membership.
    Chain,
    Sessions,
}

fn query_window_to(
    prefix: &Path,
    workspace: &Path,
    work: Selection<'_>,
    report: bool,
    collect_claims: bool,
    whole: bool,
    reach: Reach,
) -> Result<Option<Window>, String> {
    let scope = git_basis::observe_scope(workspace)?;
    let snapshot = if report {
        checkpoint_store::read_report_snapshot(prefix, scope.stable(), work)?
    } else {
        checkpoint_store::read_selected_for_scope_for_work(prefix, scope.stable(), work)?
    };
    let Some(snapshot) = snapshot else {
        if work.id().is_some() {
            return Err("work_id_unknown".into());
        }
        return Ok(None);
    };
    let head = snapshot["capsule"].clone();
    let head_digest = snapshot["digest"].as_str().unwrap_or("").to_owned();
    // Follow this work only; fork is its root and join children are provenance.
    // Unlinked history needs source claims, but keeps history session-read semantics.
    let (ledger, claims) = read_ledger_facts(prefix, collect_claims, report)?;
    let lineage_timing = crate::timing::span("report.lineage");
    // A partial chain cannot support whole-task counts or source membership.
    // The reader returns a complete task chain or an explicit query failure.
    // Bounded in bytes as well as nodes: the report must not load an unbounded
    // chain into memory (the write-time fold is what removes this walk).
    // The consumers below take from the nodes between head and root only
    // their digest, what they closed, their joined children and, for a
    // registered task, the fields its membership reads from every node: the
    // chain view holds exactly that. Anything it cannot answer in full and a
    // reader of whole nodes read the chain strictly.
    let strict = || -> Result<(Vec<(String, Value)>, Vec<Vec<Value>>), String> {
        let chain = checkpoint_store::read_task_chain_within(
            prefix,
            &head_digest,
            MAX_CHAIN,
            checkpoint_store::TASK_HISTORY_BYTES,
        )?
        .nodes;
        if report
            && !whole
            && head.get("task_address").is_some()
            && checkpoint_store::generation::resolve(prefix, &snapshot).is_err()
        {
            crate::timing::count("view.generation_repair_skips", 1);
        }
        checkpoint_store::generation::view_settle(prefix, &chain);
        let closed = checkpoint_store::generation::closed_from(&chain);
        Ok((chain, closed))
    };
    let view = if whole {
        None
    } else {
        checkpoint_store::generation::view_chain(prefix, &head_digest, &head, MAX_CHAIN)
    };
    let viewed = view.is_some();
    let (mut chain, mut closed) = match view {
        Some(view) => (view.nodes, view.closed),
        None => strict()?,
    };
    drop(lineage_timing);
    let identity_timing = crate::timing::span("report.identity");
    let event_id = match work.id() {
        Some(id) => id.to_owned(),
        None => {
            let (digest, capsule) = chain.last().ok_or("task_context_lineage_invalid")?;
            let root = crate::work_selection::default_generation(
                prefix,
                &json!({"digest":digest,"capsule":capsule}),
            )?;
            crate::work_selection::generation_id(&root)
        }
    };
    drop(identity_timing);
    let event_work = Selection::Work(&event_id);
    let members_timing = crate::timing::span("report.members");
    let membership = |chain: &[(String, Value)]| {
        checkpoint_store::repo_task::membership::Members::from_chain(prefix, chain, scope.stable())
    };
    let members = match membership(&chain) {
        // The view is display only: a membership it does not support is
        // decided by the originals, and reported only if they say the same.
        Err(_) if viewed => {
            crate::timing::count("view.membership_rereads", 1);
            (chain, closed) = strict()?;
            membership(&chain)?
        }
        other => other?,
    };
    drop(members_timing);
    let task = json!({
        "work_id": event_id,
        "kind": if members.is_none() && head.get("work_id").is_none() {
            "default"
        } else {
            "named"
        },
        "workspace": scope.stable()["workspace"],
    });
    let root_ts = chain
        .iter()
        .rev()
        .find_map(|(d, _)| ledger.get(d)?.get("ts")?.as_str().map(str::to_owned));
    let since = root_ts.as_deref().and_then(experience::seconds);

    // Membership uses the existing task/world binding before presentation time.
    let workspace_text = scope
        .stable()
        .get("workspace")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let locations: Vec<&str> = members
        .as_ref()
        .map(|m| m.workspaces().collect())
        .unwrap_or_else(|| vec![workspace_text.as_str()]);
    if reach == Reach::Chain {
        return Ok(Some(Window {
            head,
            head_digest,
            chain,
            closed,
            ledger,
            root_ts,
            sessions: Vec::new(),
            classifications: HashMap::new(),
            unassigned: None,
            claims,
            task,
        }));
    }
    let _sessions_timing = crate::timing::span("report.sessions");
    let mut metas = Vec::new();
    for location in locations {
        // Registered tasks may have both original default-selection events
        // and canonical-id events. Fetch the exact location, then adjudicate
        // each original row below; no task-filtered cache may hide an alias.
        let rows = if report && members.is_none() {
            session::report_sessions_for(prefix, location, work)?
        } else {
            session::sessions_for(prefix, location)?
        };
        metas.extend(rows.as_array().cloned().unwrap_or_default());
    }
    // A recovered session has no `started`: fall back to when it was recovered,
    // then to its first event.
    let mut sessions = Vec::new();
    let mut classifications = HashMap::new();
    let report_rules = if report {
        Some(rules::load_rules_for(prefix, workspace, None)?)
    } else {
        None
    };
    let mut unassigned_entries = Vec::new();
    for meta in metas {
        let Some(sid) = meta["session_id"].as_str().map(str::to_owned) else {
            continue;
        };
        let report_scope = meta.as_object().is_some_and(session::is_report_scope);
        if report_scope && !report {
            continue;
        }
        // Report already required strict unassigned-source reads. Other
        // history/instruction consumers keep their existing read contract.
        let mut source = if report {
            session::read_report_inputs(prefix, &sid)?
        } else {
            session::read(prefix, &sid)?
        };
        if report && meta["workspace"] == workspace_text {
            unassigned_entries.extend(unassigned_from_source(&source, &sid)?);
        }
        if report_scope {
            continue;
        }
        let events = match source.get_mut("events").map(Value::take) {
            Some(Value::Array(events)) => events,
            _ => Vec::new(),
        };
        let matches = |e: &Value| {
            members.as_ref().map_or_else(
                || work.event_matches(e) || event_work.event_matches(e),
                |m| m.matches(meta["workspace"].as_str().unwrap_or_default(), e),
            )
        };
        // Lifecycle metadata alone does not assign a source to this task.
        // Use the same membership rule as selection/folding; mixed sources
        // count once for each participating task, empty legacy ones for default.
        if !session::events_match_task(
            &events,
            members.is_none() && work == Selection::Default,
            false,
            matches,
        ) {
            continue;
        }
        if let Some((rules, digest)) = &report_rules {
            let classified = session::report_classifications(
                prefix,
                &sid,
                &events,
                rules,
                digest,
                source.get("_cord_report_view"),
            )?;
            classifications.insert(
                sid.clone(),
                events
                    .iter()
                    .zip(classified)
                    .filter(|(e, _)| matches(e) && !verification_events::is_unassigned(e))
                    .map(|(_, c)| c)
                    .collect(),
            );
        }
        let events: Vec<Value> = events
            .into_iter()
            .filter(|e| matches(e) && !verification_events::is_unassigned(e))
            .collect();
        let first = events
            .iter()
            .find_map(|e| e["ts"].as_str().and_then(experience::seconds));
        let last = events
            .iter()
            .rev()
            .find_map(|e| e["ts"].as_str().and_then(experience::seconds));
        let started = meta["started"]
            .as_str()
            .and_then(experience::seconds)
            .or_else(|| meta["recovered_at"].as_str().and_then(experience::seconds))
            .or(first);
        if work.id().is_none() && started.is_none() {
            continue;
        }
        let ended = meta["ended"]
            .as_str()
            .and_then(experience::seconds)
            .or(last);
        if work.id().is_some() || since.is_none_or(|s| ended.is_none_or(|e| e >= s)) {
            sessions.push((started, sid, meta, events));
        }
    }
    sessions.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));

    Ok(Some(Window {
        head,
        head_digest,
        chain,
        closed,
        ledger,
        root_ts,
        sessions,
        classifications,
        unassigned: report.then(|| finish_unassigned(unassigned_entries, None, None, usize::MAX)),
        claims,
        task,
    }))
}

// R1 records facts before attribution. This world projection is shared by
// history and report; it never supplies the selected task's result or cost.
fn unassigned(
    prefix: &Path,
    workspace: &Path,
    kind: Option<&str>,
    grep: Option<&str>,
    last: usize,
) -> Result<Value, String> {
    let _timing = crate::timing::span("report.unassigned_scan");
    let scope = git_basis::observe_scope(workspace)?;
    let world = scope.stable()["workspace"].as_str().unwrap_or_default();
    let entries = unassigned_from_sessions(prefix, &session::sessions_for(prefix, world)?)?;
    Ok(finish_unassigned(entries, kind, grep, last))
}

/// The original strict source reader, shared by history and uncached summaries.
pub(crate) fn unassigned_from_sessions(
    prefix: &Path,
    sessions: &Value,
) -> Result<Vec<Value>, String> {
    let mut entries = Vec::new();
    for meta in sessions.as_array().into_iter().flatten() {
        let Some(sid) = meta["session_id"].as_str() else {
            continue;
        };
        let source = session::read_for_feedback(prefix, sid)?;
        entries.extend(unassigned_from_source(&source, sid)?);
    }
    Ok(entries)
}

pub(crate) fn unassigned_from_source(source: &Value, sid: &str) -> Result<Vec<Value>, String> {
    let mut entries = Vec::new();
    for (index, ev) in source["events"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        if !verification_events::is_unassigned(ev) {
            continue;
        }
        let reference = ev["kind"] == "verification_observation";
        let fact = if reference {
            &ev["verification_receipt"]
        } else {
            ev
        };
        let execution = verification_events::is_execution(ev);
        let classification = crate::derive::classify(ev, &[])?;
        let cv = &ev["cord_verification"];
        // Keep the source fact intact, including prompt text/digest/truncation.
        // Verification's existing public classification remains compatible;
        // original_kind and locator identify the underlying recorded event.
        let mut entry = ev.clone();
        entry["original_kind"] = ev["kind"].clone();
        entry["session"] = json!(sid);
        entry["attribution"] = json!("unassigned");
        entry["execution_recorded"] = json!(execution);
        entry["execution_duration_ms"] = if execution {
            ev["duration_ms"].clone()
        } else {
            Value::Null
        };
        entry["locator"] =
            json!({"path":source["events_locator"], "session":sid, "event_index":index});
        entry["reason"] = ev
            .get("attribution_error")
            .or_else(|| ev.get("reference_error"))
            .cloned()
            .unwrap_or_else(|| json!("no_explicit_task_attribution"));
        if reference || ev.get("cord_verification").is_some() {
            let verification = json!({
                "kind": if execution { "verification" } else { "verification_observation" },
                "role": if reference { json!("reference") } else { cv["role"].clone() },
                "source": if reference { json!("host") } else { cv["source"].clone() },
                "status": if reference { ev["reference_status"].clone() } else if verification_events::is_native(ev) { json!("recorded") } else { json!("inconclusive") },
                "command": fact["command"], "outcome": classification["outcome"],
                "exit_code": fact["exit_code"], "output_sha256": fact["output_sha256"],
                "observation_id": cv["observation_id"], "execution_id": cv["execution_id"],
                "event_ref": if reference { fact["recording"]["event_ref"].clone() } else { verification_events::event_reference(sid, ev) }, "execution_ref": cv["execution_ref"],
                "execution_duration_ms": if execution { ev["duration_ms"].clone() } else if verification_events::is_native(ev) { json!(0) } else { Value::Null },
                "error": ev["reference_error"],
            });
            entry
                .as_object_mut()
                .unwrap()
                .extend(verification.as_object().unwrap().clone());
        }
        entries.push(entry);
    }
    Ok(entries)
}

fn finish_unassigned(
    mut entries: Vec<Value>,
    kind: Option<&str>,
    grep: Option<&str>,
    last: usize,
) -> Value {
    entries.sort_by(|a, b| {
        a["ts"]
            .as_str()
            .cmp(&b["ts"].as_str())
            .then(a["session"].as_str().cmp(&b["session"].as_str()))
    });
    let needle = grep.map(str::to_lowercase);
    entries.retain(|e| {
        kind.is_none_or(|k| e["kind"] == k)
            && needle.as_ref().is_none_or(|n| {
                ["command", "text", "reason"].iter().any(|key| {
                    e[*key]
                        .as_str()
                        .is_some_and(|value| value.to_lowercase().contains(n))
                })
            })
    });
    unassigned_projection(entries, last)
}

pub(crate) fn unassigned_projection(entries: Vec<Value>, last: usize) -> Value {
    let matched = entries.len();
    let mut by_kind = std::collections::BTreeMap::<String, usize>::new();
    let mut by_reason = std::collections::BTreeMap::<String, usize>::new();
    for entry in &entries {
        *by_kind
            .entry(entry["kind"].as_str().unwrap_or("unknown").into())
            .or_default() += 1;
        *by_reason
            .entry(entry["reason"].as_str().unwrap_or("unknown").into())
            .or_default() += 1;
    }
    let runs = entries
        .iter()
        .filter(|e| e["execution_recorded"] == true)
        .count();
    let reuses = entries.iter().filter(|e| e["role"] == "reuse").count();
    let references = entries.iter().filter(|e| e["role"] == "reference").count();
    let ms: u64 = entries
        .iter()
        .filter_map(|e| e["execution_duration_ms"].as_u64())
        .sum();
    let shown: Vec<Value> = entries
        .into_iter()
        .skip(matched.saturating_sub(last))
        .collect();
    json!({"status":"pass", "scope": "world", "attribution": "unassigned", "matched": matched, "shown": shown.len(), "by_kind":by_kind, "by_reason":by_reason,
        "cost": {"verification_runs": runs, "verification_time_ms": ms, "reuse_observations": reuses, "host_references": references}, "entries": shown})
}

/// Compact first-screen view of the same world query used by history/report.
/// Unavailable evidence is explicit and does not prevent reading a valid task.
pub(crate) fn unassigned_summary_from_report(report: &Value) -> Option<Value> {
    let original = report.get("unassigned")?.as_object()?;
    if original.get("status")?.as_str()? != "pass" {
        return None;
    }
    // The complete report already checked these sources. Project its frozen
    // counts, without cloning the potentially large detailed entry list.
    let mut summary: Map<String, Value> = original
        .iter()
        .filter(|(key, _)| key.as_str() != "entries")
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    summary.insert("shown".into(), json!(0));
    Some(Value::Object(summary))
}

pub(crate) fn unassigned_summary(prefix: &Path, workspace: &Path) -> Value {
    let query = (|| {
        let scope = git_basis::observe_scope(workspace)?;
        session::unassigned_summary(
            prefix,
            scope.stable()["workspace"].as_str().unwrap_or_default(),
        )
    })();
    match query {
        Ok(mut value) => {
            value.as_object_mut().unwrap().remove("entries");
            value
        }
        Err(reason) => json!({"scope":"world", "attribution":"unassigned",
            "status":"inconclusive", "matched":null, "reason":reason}),
    }
}

/// The report for the work selected in `workspace`, or `{"result":"none"}`.
/// The task structure as the user report shows it: revision, what is in
/// force, and recent revocations with the words they cite. Null when none.
fn structure_summary(structure: &Value, workspace: &Path) -> Value {
    let Some(relations) = structure["relations"].as_array() else {
        return Value::Null;
    };
    // D2: which relations need recheck because a declared resource changed,
    // read now; relations that declared nothing are listed as undeclared.
    let review =
        crate::task_structure::review(structure, &crate::resource_basis::Observer::new(workspace));
    let now_identity = crate::git_basis::identity(workspace).ok();
    let undeclared =
        crate::task_structure::undeclared_moved(structure, now_identity.as_ref(), false);
    let settled = crate::task_structure::settled;
    let reviewed: Vec<Value> = relations
        .iter()
        .filter(|r| r["accepted"] != "revoked" && !settled(r))
        .filter_map(|r| {
            let at = r["depends_on"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|e| e["reviewed"]["revision"].as_u64())
                .max()?;
            Some(json!({"id": r["id"], "revision": at}))
        })
        .collect();
    let in_force = |kind: &str| {
        relations
            .iter()
            .filter(|r| r["accepted"] == "accepted" && r["kind"] == kind && !settled(r))
            .count()
    };
    let revoked: Vec<Value> = crate::task_structure::recent_revocations(structure)
        .into_iter()
        .map(
            |(id, text, quote, at)| json!({"id": id, "text": text, "quote": quote, "revision": at}),
        )
        .collect();
    json!({"revision": structure["revision"], "requirements": in_force("requirement"),
           "boundaries": in_force("boundary"),
           "proposed": relations.iter().filter(|r| r["accepted"] == "proposed").count(),
           "settled": relations.iter().filter(|r| settled(r)).count(),
           "recently_revoked": revoked,
           "needs_review": review["relations"], "dependencies_undeclared": undeclared,
           "reviewed": reviewed,
           "declared_none": relations.iter()
               .filter(|r| r["accepted"] != "revoked" && !settled(r) && r["depends_on"].as_array().is_some_and(Vec::is_empty))
               .filter_map(|r| r["id"].as_str()).collect::<Vec<_>>()})
}

pub fn report(prefix: &Path, workspace: &Path) -> Result<Value, String> {
    report_for_work(prefix, workspace, Selection::Default)
}

pub fn report_for_work(
    prefix: &Path,
    workspace: &Path,
    work: Selection<'_>,
) -> Result<Value, String> {
    let _timing = crate::timing::span("report.build");
    let window = query_window(prefix, workspace, work, true, true, false)?;
    report_from_window(prefix, workspace, work, window.as_ref())
}

/// The sources of the open obligations as the report states them, from the
/// same chain, ledger rows and merge, without reading the task's sessions.
pub(crate) fn open_sources_for_work(
    prefix: &Path,
    workspace: &Path,
    work: Selection<'_>,
) -> Result<Value, String> {
    let _timing = crate::timing::span("report.open_sources");
    let window = session::query_budget::run(|| {
        query_window_to(prefix, workspace, work, true, true, false, Reach::Chain)
    })?;
    Ok(match window {
        Some(window) => open_sources(
            &window.claims,
            &window.chain,
            &known_list(&window.head, "unresolved"),
        ),
        None => json!({}),
    })
}

/// Presentation caller needing language context consumes the same frozen fact
/// window. Do not start a second lineage/session/ledger query after building
/// the report, and do not store prompt text in another durable object.
pub(crate) fn report_with_latest_instruction(
    prefix: &Path,
    workspace: &Path,
    work: Selection<'_>,
) -> Result<(Value, Option<Value>), String> {
    let _timing = crate::timing::span("report.build");
    let window = query_window(prefix, workspace, work, true, true, false)?;
    let latest = window.as_ref().and_then(latest_in_window);
    let report = report_from_window(prefix, workspace, work, window.as_ref())?;
    Ok((report, latest))
}

/// MessageDisplay is a synchronous host callback. Bound only its read-only
/// fact query; provision is performed by the caller after a successful result.
/// A late worker cannot publish or advance any report cursor. The native hook
/// process exits after the reply; this is not a persistent background job.
pub(crate) fn display_report(
    prefix: &Path,
    workspace: &Path,
    work: Selection<'_>,
    session_prompt: Option<String>,
    reply_text: String,
) -> Result<(Value, bool), String> {
    let prefix = prefix.to_path_buf();
    let workspace = workspace.to_path_buf();
    let work_id = work.id().map(str::to_owned);
    bounded_report(std::time::Duration::from_secs(15), move || {
        let _timing = crate::timing::span("report.build");
        let work = Selection::parse(work_id.as_deref())?;
        let window = query_window(&prefix, &workspace, work, true, true, false)?;
        let prompt = session_prompt.or_else(|| {
            window
                .as_ref()
                .and_then(latest_in_window)
                .and_then(|i| i["text"].as_str().map(str::to_owned))
        });
        let zh = report_in_chinese(&prefix, None, prompt.as_deref().unwrap_or(&reply_text));
        let report = report_from_window(&prefix, &workspace, work, window.as_ref())?;
        Ok((report, zh))
    })
}

fn bounded_report<T: Send + 'static>(
    budget: std::time::Duration,
    query: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let wait = crate::timing::span("report.wait");
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("report-read".into())
        .spawn(move || {
            let result = query();
            let trace = crate::timing::take("native report json", result.is_ok());
            let _ = tx.send((result, trace));
        })
        .map_err(|_| "report_worker_unavailable".to_owned())?;
    match rx.recv_timeout(budget) {
        Ok((result, trace)) => {
            if let Some(trace) = trace {
                let _ = crate::timing::collect_child(trace, i32::from(result.is_err()), wait.id());
            }
            result
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err("report_read_timeout".into()),
        Err(_) => Err("report_worker_unavailable".into()),
    }
}

/// Export and report must consume the same complete fact window. History-only
/// windows intentionally omit claims and cannot be used to render a report.
/// The export leaves the store, so its window is read from the originals:
/// the chain view is display only and supports nothing that is handed on.
pub(crate) fn report_with_window(
    prefix: &Path,
    workspace: &Path,
    work: Selection<'_>,
) -> Result<(Window, Value), String> {
    let _timing = crate::timing::span("report.build");
    let window =
        query_window(prefix, workspace, work, true, true, true)?.ok_or("work_id_unknown")?;
    let report = report_from_window(prefix, workspace, work, Some(&window))?;
    Ok((window, report))
}

fn report_from_window(
    prefix: &Path,
    workspace: &Path,
    work: Selection<'_>,
    window: Option<&Window>,
) -> Result<Value, String> {
    let inner_timing = crate::timing::span("report.inner");
    let mut result = report_inner(prefix, workspace, work, window)?;
    drop(inner_timing);
    if let Some(id) = work.id() {
        result["work_id"] = json!(id);
        // A mixed host session's elapsed wall time cannot be charged to one task.
        if let Some(cost) = result.get_mut("cost").and_then(Value::as_object_mut) {
            cost.insert("wall_s".into(), Value::Null);
        }
    }
    Ok(result)
}

fn report_inner(
    prefix: &Path,
    workspace: &Path,
    work: Selection<'_>,
    window: Option<&Window>,
) -> Result<Value, String> {
    let unassigned = match window.and_then(|w| w.unassigned.as_ref()) {
        Some(facts) => facts.clone(),
        None => unassigned(prefix, workspace, None, None, usize::MAX)?,
    };
    let Some(Window {
        head,
        head_digest,
        chain,
        closed: closed_by_node,
        ledger,
        root_ts,
        sessions,
        claims,
        task,
        ..
    }) = window
    else {
        return Ok(json!({"command": "task_report", "result": "none",
                         "next": "no saved work here yet; save with memory_save first", "unassigned": unassigned}));
    };
    let mut closed = 0u64;
    let mut closed_without_evidence = 0u64;
    // Recover names from the already-read continuation chain, newest closures
    // first. Exclude obligations subsequently reopened; closure is not success.
    let current_open = known_list(head, "unresolved");
    let mut closed_items = Vec::new();
    for item in closed_by_node.iter().flatten() {
        if !current_open.contains(item) && !closed_items.contains(item) {
            closed_items.push(item.clone());
        }
    }
    for (digest, _) in chain {
        if let Some(delta) = ledger.get(digest).map(|row| &row["delta"]) {
            closed += delta["obligations_closed"].as_u64().unwrap_or(0);
            closed_without_evidence += u64::from(delta["closed_without_evidence"] == true);
        }
    }
    let rules = rules::load_rules_for(prefix, workspace, None)?.0;
    let committed = verify_record::committed(workspace);
    let declared_checks: Vec<(String, String)> = committed
        .as_ref()
        .map(|(_, declared)| {
            declared
                .iter()
                .map(|d| (d.id.clone(), d.run.clone()))
                .collect()
        })
        .unwrap_or_default();
    let full: Vec<String> = committed
        .map(|(_, declared)| {
            declared
                .into_iter()
                .filter(|d| d.full)
                .map(|d| d.run.trim().to_owned())
                .collect()
        })
        .unwrap_or_default();
    let mut verifications = Vec::new();
    // Display order: sessions by available start, steps by append order. This
    // does not establish causal ordering between independent session clocks.
    let mut seq = 0u64;
    let mut last_edit: Option<u64> = None;
    let mut edit_positions = Vec::new();
    let (mut calls, mut compactions, mut killed) = (0u64, 0u64, 0u64);
    let mut wall = 0i64;
    let mut resume_steps = Vec::new();
    // Decision frame (L3): instruction accounting by session containment, and
    // the step of the last save that closed an obligation. Facts only.
    let (mut instructions, mut instructions_idle) = (0u64, Vec::new());
    let (mut instructions_unknown, mut records_not_instructions) = (0u64, 0u64);
    let mut last_closure_seq: Option<u64> = None;
    let mut last_verification_seq: Option<u64> = None;
    // Runs Cord executed live in their own MCP session, which sorts after the
    // host session that asked for them; a host observation of the run gives
    // it a position in the host's own order, where the edits are.
    let mut observed: HashMap<String, u64> = HashMap::new();
    let mut reuse_evidence: Vec<Value> = Vec::new();
    let session_loop_timing = crate::timing::span("report.session_loop");
    for (started, sid, meta, events) in sessions {
        // W5 S0: notifications and other agents' messages are not
        // instructions; an instruction of unknown source is counted and said.
        let sources: Vec<_> = events
            .iter()
            .filter(|e| matches!(e["kind"].as_str(), Some("prompt" | "host_notification")))
            .map(crate::prompt_source::of_event)
            .collect();
        let prompts = sources.iter().filter(|s| s.instruction()).count() as u64;
        instructions_unknown += sources
            .iter()
            .filter(|s| s.class == crate::prompt_source::Class::Unknown)
            .count() as u64;
        records_not_instructions += sources.iter().filter(|s| !s.instruction()).count() as u64;
        let edited = events.iter().any(|e| {
            e["kind"] == "tool"
                && e.get("files")
                    .is_some_and(|f| f.as_array().is_some_and(|a| !a.is_empty()))
        });
        let save_rows: Vec<Option<&Value>> = events
            .iter()
            .filter(|e| e["kind"] == "tool" && e["save"] == true)
            .map(|e| e["capsule_sha256"].as_str().and_then(|d| ledger.get(d)))
            .collect();
        let opened = save_rows.iter().flatten().any(|row| {
            row["delta"]["unresolved"].as_u64().unwrap_or(0) > 0
                || row["delta"]["obligations_closed"].as_u64().unwrap_or(0) > 0
        });
        instructions += prompts;
        if meta["ended"].as_str().is_some() && prompts > 0 && !edited && !opened {
            instructions_idle.push(instructions);
        }
        let mut save_rows = save_rows.into_iter();
        let mut meta = meta.as_object().cloned().unwrap_or_default();
        if let Some(started) = started {
            meta.insert("started".into(), json!(experience::iso(*started)));
        }
        compactions += events.iter().filter(|e| e["kind"] == "compact").count() as u64;
        killed += u64::from(meta.get("end_kind").and_then(Value::as_str) == Some("killed"));
        let Some((steps, _, cost)) = experience::trajectory_classified(
            &meta,
            events,
            &rules,
            true,
            window
                .and_then(|w| w.classifications.get(sid))
                .map(Vec::as_slice),
        )?
        else {
            continue;
        };
        calls += steps.len() as u64;
        wall += cost["wall_s"].as_i64().unwrap_or(0);
        if let Some(first_edit) = steps.iter().position(|s| s["kind"] == "edit") {
            resume_steps.push(first_edit as u64);
        }
        for slot in slots(events, &steps) {
            let (step, event) = match slot {
                Slot::Step(step, event) => (step, event),
                Slot::Observed(id) => {
                    // The host saw this run here: its position in the host's
                    // order is the step before it (see `slots`).
                    observed.entry(id).or_insert(seq);
                    continue;
                }
            };
            seq += 1;
            // A reuse of a recorded run (this task's or another's) is evidence
            // for backings, never a run: it does not enter `verifications`, so
            // run counts, last verification and edits-after stay execution-only.
            if event["cord_verification"]["role"] == "reuse" {
                let origin = crate::verification_events::reused_origin(prefix, workspace, event);
                reuse_evidence.push(json!({
                    "seq": seq, "command": event["command"],
                    "observation_id": event["cord_verification"]["observation_id"],
                    "execution_id": event["cord_verification"]["execution_id"],
                    "outcome": origin.as_ref().ok().map(|o| if o["exit_code"] == 0 && o["result"] == "pass" { "pass" } else { "fail" }),
                    "valid": origin.is_ok(),
                    "error": origin.err(),
                }));
            }
            let at = started.and_then(|s| {
                step["t"]
                    .as_i64()
                    .map(|t| s + t)
                    .or_else(|| work.id().is_none().then_some(s))
            });
            if step["kind"] == "edit" {
                last_edit = Some(seq);
                edit_positions.push(seq);
            }
            if step["tool"]
                .as_str()
                .is_some_and(|t| t.ends_with("memory_save"))
            {
                // Steps and save events share the session's tool order.
                if let Some(Some(row)) = save_rows.next() {
                    if row["delta"]["obligations_closed"].as_u64().unwrap_or(0) > 0 {
                        last_closure_seq = Some(seq);
                    }
                }
            }
            if step["kind"] == "verification" {
                last_verification_seq = Some(seq);
                let command = step["command"].as_str().unwrap_or("").to_owned();
                let rule = step["verification"]["rule"].as_str().unwrap_or("");
                let source = if rule == "cord-verify:declared" {
                    "declared (Cord ran it)"
                } else if rule.starts_with("cord-verify") {
                    "Cord ran it"
                } else if rule.starts_with("observed-verify") {
                    "declared, run in Bash"
                } else {
                    "recognised in output"
                };
                verifications.push(json!({
                    "seq": seq, "at": at, "command": command, "outcome": step["verification"]["outcome"],
                    // The run's identity (memory_save backed_by names it); the
                    // export's step shape stays as published.
                    "observation_id": event["cord_verification"]["observation_id"],
                    "source": source, "duration_s": complete_seconds(step),
                    "duration_ms": step["duration_ms"], "duration_status": step["duration_status"],
                    "background_task_id": step["background_task_id"],
                    "full": full.iter().any(|f| *f == command), "redundant": step["redundant"],
                    "possibly_redundant": step["possibly_redundant"],
                }));
            }
        }
    }
    drop(session_loop_timing);
    for v in verifications.iter_mut().chain(reuse_evidence.iter_mut()) {
        if let Some(position) = v["observation_id"].as_str().and_then(|id| observed.get(id)) {
            v["seq"] = json!(position);
        }
    }
    if last_verification_seq.is_some() {
        last_verification_seq = verifications.iter().filter_map(|v| v["seq"].as_u64()).max();
    }
    let since = |mark: Option<u64>| mark.map_or(seq, |m| seq.saturating_sub(m));
    let edits_after_last_verification = last_verification_seq.map_or(0, |m| {
        // Edits are steps too; count those recorded after the last verification.
        edit_positions.iter().filter(|seq| **seq > m).count() as u64
    });
    let after_edit = |v: &Value| last_edit.is_none_or(|e| v["seq"].as_u64().unwrap_or(0) >= e);
    let final_checks: Vec<&Value> = verifications.iter().filter(|v| after_edit(v)).collect();
    let millis = |f: &dyn Fn(&Value) -> bool| {
        experience::sum_milliseconds(
            verifications
                .iter()
                .filter(|v| f(v) && v["duration_status"] == "complete")
                .filter_map(|v| v["duration_ms"].as_u64()),
        )
    };
    let total_ms = millis(&|_| true)?;
    let iteration_ms = millis(&|v| !after_edit(v))?;
    let final_ms = millis(&|v| after_edit(v))?;
    let full_ms = if full.is_empty() {
        None
    } else {
        Some(millis(&|v| v["full"] == true)?)
    };
    let open = known_list(&head, "unresolved");
    // The historical checks below deliberately retain earlier failures and
    // their costs. Current completion is a different question, answered only
    // by the native workflow gate against the current world and selected task.
    let current_completion = if head["workflow"].is_null() {
        checkpoint_workflow::completion_not_selected()
    } else {
        (|| -> Result<Value, String> {
            let id = head["workflow"]["spec"]
                .as_str()
                .ok_or("workflow_parent_invalid")?;
            let spec =
                checkpoint_workflow::load_spec(prefix, id)?.ok_or("workflow_spec_unavailable")?;
            checkpoint_prepare::completion_projection(
                prefix,
                workspace,
                &spec,
                &head,
                &head_digest,
                work,
            )
        })()
        .unwrap_or_else(|reason| checkpoint_workflow::completion_unavailable(&reason))
    };
    let managed = crate::execution_interval::project(sessions.iter().flat_map(|s| s.3.iter()))?;
    Ok(json!({
        "command": "task_report", "result": "pass", "managed_execution":managed,
        "task": task,
        "work": {"capsule_sha256": head_digest, "checkpoints": chain.len(), "since": root_ts,
            "lineage": head["lineage"],
            "oldest_observed_lineage": chain.last().map(|(_, c)| &c["lineage"]),
            "joined_children": chain.iter().filter_map(|(_, c)| c["lineage"]["children"].as_array())
                .flatten().collect::<Vec<_>>()},
        "result_part": {
            // P1: the shared project goal and this task's adoption, as of this
            // report; a provided report keeps the version it was written with.
            "project": crate::checkpoint_store::project::resolve(prefix, &head),
            "objective": known_text(&head, "objective"),
            // R1: the agent's own stage and next step, for the user report (claims).
            "stage": known_text(&head, "stage"),
            "next": known_text(&head, "next"),
            // Who wrote them: declared/inherited by the agent, or derived by the tool.
            "stage_provenance": head["provenance"]["stage"],
            "next_provenance": head["provenance"]["next"],
            "constraints_recorded": !known_list(&head, "constraints").is_empty(),
            "structure": structure_summary(&head["structure"], workspace),
            "current_completion": current_completion,
            "closure_recorded": !head["closed"].is_null(),
            "closure_carry_over": head["closed"]["carry_over"] == true,
            "obligations": {"closed": closed, "closed_without_evidence": closed_without_evidence,
                            "open": open.len(), "open_items": open, "closed_items": closed_items,
                            "open_sources": open_sources(claims, chain, &open)},
            "requirements_backing": requirements_backing(claims, workspace, chain, &structure_requirements(&head["structure"]), &known_list(&head, "constraints"), &open,
                                                         &verifications, &reuse_evidence, &declared_checks, last_edit),
            "instructions_without_source_link": instructions_without_source_link(claims, chain, &sessions),
            "verified_after_last_change": !final_checks.is_empty()
                && final_checks.iter().all(|v| v["outcome"] == "pass"),
            "final_verifications": final_checks.len(),
            "final_failed": final_checks.iter().filter(|v| v["outcome"] == "fail").count(),
            "historical_check_scope": "all recorded checks after the last observed edit; not current completion eligibility",
        },
        "process": {"sessions": sessions.len(), "compactions": compactions, "killed_sessions": killed,
                    "steps_to_first_edit_per_session": resume_steps,
                    "instructions": {"received": instructions, "without_obligation_or_edit": instructions_idle,
                        "unknown_source": instructions_unknown, "not_instructions": records_not_instructions,
                        "source_rule": crate::prompt_source::RULE_VERSION}},
        "decision": {"steps_since_last_closure": since(last_closure_seq),
                     "last_closure_recorded": last_closure_seq.is_some(),
                     "last_verification": latest_verification(&verifications).map(|v| json!({"outcome": v["outcome"], "command": v["command"], "at": v["at"]})).unwrap_or(Value::Null),
                     "edits_after_last_verification": edits_after_last_verification},
        "cost": {"wall_s": wall, "tool_calls": calls, "verification_runs": verifications.len(),
                 "verification_time_ms": total_ms,
                 "verification_time_s": experience::display_seconds(total_ms),
                 "verification_incomplete_time_runs": verifications.iter().filter(|v| v["duration_status"] != "complete").count(),
                 "timing_scope": "complete known subtotals only; raw partial/unknown durations remain in verifications, not full test time",
                 "iteration_verification_time_ms": iteration_ms,
                 "iteration_verification_time_s": experience::display_seconds(iteration_ms),
                 "final_verification_time_ms": final_ms,
                 "final_verification_time_s": experience::display_seconds(final_ms),
                 "full_suite_time_ms": full_ms,
                 "full_suite_time_s": full_ms.map(experience::display_seconds),
                 "redundant_verifications": verifications.iter().filter(|v| v["redundant"] == true).count(),
                 "possibly_redundant_verifications": verifications.iter().filter(|v| v["possibly_redundant"] == true).count()},
        "verifications": verifications,
        "unassigned": unassigned,
        "note": "facts only; historical checks and costs are retained; current_completion is read-only eligibility, not a published close or proof of objective success; what Cord changed is measured by A/B, not by one task",
    }))
}

enum Slot<'a> {
    /// A step and the tool event it came from.
    Step(&'a Value, &'a Value),
    /// A resolved host observation of a Cord run, by observation id.
    Observed(String),
}

/// A session's steps in event order, with the resolved verification
/// observations the host recorded between them. One step per tool event
/// (`experience::trajectory`); an observation is not a step and takes the
/// position of the step before it.
fn slots<'a>(events: &'a [Value], steps: &'a [Value]) -> Vec<Slot<'a>> {
    let mut out = Vec::with_capacity(steps.len());
    let mut steps = steps.iter();
    for ev in events {
        if ev["kind"] == "tool" {
            if let Some(step) = steps.next() {
                out.push(Slot::Step(step, ev));
            }
        } else if ev["kind"] == "verification_observation" && ev["reference_status"] == "resolved" {
            if let Some(id) = ev["cord_verification"]["observation_id"].as_str() {
                out.push(Slot::Observed(id.to_owned()));
            }
        }
    }
    out
}

/// L3 decision frame: the facts an agent needs to judge its own position
/// against the goal — objective, obligation account, instruction account,
/// distance from the last closure, last verification and edits after it.
/// Cord states these; it never says whether the work has drifted.
/// The run at the latest position. Runs Cord executed live sit in their own
/// MCP session and are moved to the host's order when the host observed them,
/// so the vector order (session order) is not time order: take the greatest
/// position; on a tie, the later entry.
fn latest_verification(verifications: &[Value]) -> Option<&Value> {
    verifications
        .iter()
        .enumerate()
        .max_by_key(|(i, v)| (v["seq"].as_u64().unwrap_or(0), *i))
        .map(|(_, v)| v)
}

pub fn decision_frame(r: &Value) -> Value {
    if r["result"] != "pass" {
        return Value::Null;
    }
    let o = &r["result_part"]["obligations"];
    let open: Vec<String> = o["open_items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    json!({
        "objective": r["result_part"]["objective"],
        "closed": o["closed"], "closed_without_evidence": o["closed_without_evidence"],
        "open": open.len(), "open_items": open.iter().take(3).collect::<Vec<_>>(),
        "open_sources": o["open_sources"],
        "requirements_backing": r["result_part"]["requirements_backing"],
        "instructions_without_source_link": r["result_part"]["instructions_without_source_link"],
        "constraints_recorded": r["result_part"]["constraints_recorded"],
        "instructions": r["process"]["instructions"],
        "steps_since_last_closure": r["decision"]["steps_since_last_closure"],
        "last_closure_recorded": r["decision"]["last_closure_recorded"],
        "last_verification": r["decision"]["last_verification"],
        "edits_after_last_verification": r["decision"]["edits_after_last_verification"],
    })
}

/// P-R: for each open obligation, the instruction it was declared to come
/// from (ledger rows `obligation_source` of this work's chain; latest wins).
/// Keyed by the obligation text digest; a reworded item simply has no source.
fn open_sources(claims: &[Value], chain: &[(String, Value)], open: &[Value]) -> Value {
    let digests: std::collections::HashSet<&str> = chain.iter().map(|(d, _)| d.as_str()).collect();
    let mut by_text: HashMap<String, Value> = HashMap::new();
    for row in claims {
        if row["kind"] != "obligation_source"
            || !row["capsule_sha256"]
                .as_str()
                .is_some_and(|d| digests.contains(d))
        {
            continue;
        }
        for item in row["sources"].as_array().into_iter().flatten() {
            if let Some(key) = item["text_sha256"].as_str() {
                by_text.insert(key.to_owned(), item["source"].clone());
            }
        }
    }
    let mut out = Map::new();
    for item in open.iter().filter_map(Value::as_str) {
        let key = crate::memory_save::obligation_sources::text_digest(item);
        if let Some(source) = by_text.get(&key) {
            out.insert(key, source.clone());
        }
    }
    Value::Object(out)
}

/// P2: for each requirement (constraint or open obligation) the backing the
/// agent declared (ledger rows `requirement_backing` of this chain, latest per
/// statement) and what the recorded runs say about it now: `current` (a passing
/// run after the last edit), `stale` (passed, but edited since), `failed`, or
/// `unknown_run` (no recorded run of this work matches). Cord does not judge
/// whether the check covers the requirement; `unbacked` lists what has none.
#[allow(clippy::too_many_arguments)]
/// The requirements and boundaries in force in the task structure, as
/// (relation id, text): the user's words, listed beside the agent's Constraints.
fn structure_requirements(structure: &Value) -> Vec<(String, String)> {
    structure["relations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| {
            r["accepted"] == "accepted"
                && !crate::task_structure::settled(r)
                && matches!(r["kind"].as_str(), Some("requirement" | "boundary"))
        })
        .filter_map(|r| Some((r["id"].as_str()?.to_owned(), r["text"].as_str()?.to_owned())))
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn requirements_backing(
    claims: &[Value],
    workspace: &Path,
    chain: &[(String, Value)],
    relations: &[(String, String)],
    constraints: &[Value],
    open: &[Value],
    verifications: &[Value],
    reused: &[Value],
    declared: &[(String, String)],
    last_edit: Option<u64>,
) -> Value {
    let digests: std::collections::HashSet<&str> = chain.iter().map(|(d, _)| d.as_str()).collect();
    let mut by_text: HashMap<String, Value> = HashMap::new();
    let mut readings: HashMap<String, Value> = HashMap::new();
    let mut by_relation: HashMap<String, Value> = HashMap::new();
    let mut readings_by_relation: HashMap<String, Value> = HashMap::new();
    // Flow relief: claims saved without a requirement (never coverage).
    let mut unbound_claims: Vec<Value> = Vec::new();
    for row in claims {
        if !row["capsule_sha256"]
            .as_str()
            .is_some_and(|d| digests.contains(d))
        {
            continue;
        }
        // Codex #342 F1: a claim bound by a typed relation reference is
        // indexed by that relation's id, never by its text, so two
        // relations with the same words do not share a backing.
        if row["kind"] == "requirement_backing" {
            for item in row["backings"].as_array().into_iter().flatten() {
                if let Some(id) = item["relation_ref"]["id"].as_str() {
                    by_relation.insert(id.to_owned(), item.clone());
                } else if let Some(key) = item["text_sha256"].as_str() {
                    by_text.insert(key.to_owned(), item.clone());
                }
            }
        } else if row["kind"] == "requirement_interpretation" {
            // C1: the agent's reading of a requirement; latest declaration wins,
            // the earlier rows stay in the ledger.
            for item in row["items"].as_array().into_iter().flatten() {
                let mut item = item.clone();
                item["declared_at"] = row["ts"].clone();
                if let Some(id) = item["relation_ref"]["id"].as_str() {
                    readings_by_relation.insert(id.to_owned(), item);
                } else if let Some(key) = item["text_sha256"].as_str() {
                    readings.insert(key.to_owned(), item);
                }
            }
        } else if row["kind"] == "requirement_claim_unbound" {
            // R1: the nearest instruction is context kept beside the claims,
            // never a binding.
            for claim in row["claims"].as_array().into_iter().flatten() {
                let mut claim = claim.clone();
                if !row["nearest_instruction"].is_null() {
                    claim["nearest_instruction"] = row["nearest_instruction"].clone();
                }
                unbound_claims.push(claim);
            }
        }
    }
    // A run is current when the last edit is not after its position; an
    // observed run sits at the step before its observation, so `>=`.
    let current = |v: &Value| last_edit.is_none_or(|e| v["seq"].as_u64().unwrap_or(0) >= e);
    // `by` says whether the deciding evidence was this task's execution or a reuse.
    let tag = |mut by: Value, v: &Value| -> Value {
        if v.get("valid").is_some() {
            by["reused"] = json!(true);
        }
        by
    };
    // Process constraints: what changed since the work's first checkpoint,
    // read once from Git and only when some backing names paths.
    let base = chain
        .last()
        .and_then(|(_, c)| c["workspace_identity"]["head"].as_str())
        .map(str::to_owned);
    let changed: std::cell::OnceCell<Result<Vec<String>, String>> = std::cell::OnceCell::new();
    let changed_paths = || {
        changed.get_or_init(|| match &base {
            Some(base) => crate::git_basis::changed_paths_since(workspace, base),
            None => Err("no_recorded_basis".into()),
        })
    };
    let status_of = |b: &Value| -> (&'static str, Value) {
        if let Some(globs) = b["paths"]["unchanged"].as_array() {
            let globs: Vec<&str> = globs.iter().filter_map(Value::as_str).collect();
            return match changed_paths() {
                Err(reason) => (
                    "unknown_paths",
                    json!({"paths": {"unchanged": globs}, "error": reason}),
                ),
                Ok(paths) => {
                    let violated: Vec<&String> = paths
                        .iter()
                        .filter(|p| {
                            globs
                                .iter()
                                .any(|g| crate::git_basis::path_glob_matches(g, p))
                        })
                        .collect();
                    let by = json!({"paths": {"unchanged": globs}, "checked": "net change since the work's first checkpoint (not the whole history; ignored files excluded)",
                                    "since": base, "violations": violated.iter().take(3).collect::<Vec<_>>(),
                                    "violations_total": violated.len()});
                    if violated.is_empty() {
                        ("current", by)
                    } else {
                        ("failed", by)
                    }
                }
            };
        }
        if let Some(id) = b["check"].as_str() {
            let Some((_, command)) = declared.iter().find(|(i, _)| i == id) else {
                return ("unknown_check", json!({"check": id}));
            };
            // The latest evidence for that command: an execution of this task, or a
            // valid reuse of a recorded execution (latest position wins).
            let latest = verifications
                .iter()
                .filter(|v| v["command"] == *command)
                .chain(
                    reused
                        .iter()
                        .filter(|r| r["valid"] == true && r["command"] == *command),
                )
                .max_by_key(|v| v["seq"].as_u64().unwrap_or(0));
            return match latest {
                None => ("no_run", json!({"check": id})),
                Some(v) if v["outcome"] != "pass" => ("failed", tag(json!({"check": id}), v)),
                Some(v) if current(v) => ("current", tag(json!({"check": id}), v)),
                Some(v) => ("stale", tag(json!({"check": id}), v)),
            };
        }
        if let Some(run) = b["run"].as_str() {
            // The run named is an execution id: this task's own execution, or a
            // valid reuse of it here (the latest such position decides currency).
            let hit = verifications
                .iter()
                .filter(|v| v["observation_id"] == run)
                .chain(
                    reused
                        .iter()
                        .filter(|r| r["valid"] == true && r["execution_id"] == run),
                )
                .max_by_key(|v| v["seq"].as_u64().unwrap_or(0));
            return match hit {
                None => ("unknown_run", json!({"run": run})),
                Some(v) if v["outcome"] != "pass" => ("failed", tag(json!({"run": run}), v)),
                Some(v) if current(v) => ("current", tag(json!({"run": run}), v)),
                Some(v) => ("stale", tag(json!({"run": run}), v)),
            };
        }
        ("none", Value::Null)
    };
    let mut items = Vec::new();
    let mut unbacked = Vec::new();
    let mut without_criterion = Vec::new();
    // Flow relief: declared conflicts and risks seen but not checked, per
    // requirement (claims; the report shows them so the reader can decide).
    let mut flagged: Vec<Value> = Vec::new();
    let mut counts: HashMap<&str, u64> = HashMap::new();
    let mut shared: HashMap<String, u64> = HashMap::new();
    let relation_texts: Vec<Value> = relations.iter().map(|(_, t)| json!(t)).collect();
    for (kind, list) in [
        ("relation", &relation_texts[..]),
        ("constraint", constraints),
        ("obligation", open),
    ] {
        for (index, text) in list.iter().filter_map(Value::as_str).enumerate() {
            let key = crate::memory_save::obligation_sources::text_digest(text);
            let prefix60: String = text.chars().take(60).collect();
            // A structure relation is looked up by its id only; constraints
            // and obligations by their text, as before.
            let relation_id = (kind == "relation").then(|| relations[index].0.as_str());
            let backing = match relation_id {
                Some(id) => by_relation.get(id),
                None => by_text.get(&key),
            };
            let reading = match relation_id {
                Some(id) => readings_by_relation.get(id),
                None => readings.get(&key),
            };
            let criterion = backing
                .and_then(|b| b["criterion"].as_str())
                .map(str::to_owned);
            if criterion.is_none() {
                without_criterion.push(prefix60.clone());
            }
            for entry in reading
                .and_then(|r| r["unspecified"].as_array())
                .into_iter()
                .flatten()
            {
                if let Some(k) = entry["kind"]
                    .as_str()
                    .filter(|k| *k == "conflict" || *k == "unchecked")
                {
                    flagged.push(json!({"kind": k, "requirement": prefix60, "point": entry["point"], "choice": entry["choice"]}));
                }
            }
            let mut item = json!({"kind": kind, "text": prefix60, "text_sha256": key, "criterion": criterion,
                "relation": if kind == "relation" { json!(relations[index].0) } else { Value::Null },
                "reading": reading.map(|r| r["reading"].clone()).unwrap_or(Value::Null),
                "unspecified": reading.map(|r| r["unspecified"].clone()).unwrap_or(Value::Null),
                "reading_declared_at": reading.map(|r| r["declared_at"].clone()).unwrap_or(Value::Null)});
            match backing {
                None => {
                    *counts.entry("none").or_default() += 1;
                    unbacked.push(prefix60.clone());
                    item["status"] = json!("none");
                }
                Some(b) if b["check"].is_null() && b["run"].is_null() && b["paths"].is_null() => {
                    // A criterion alone: declared, not yet checked.
                    *counts.entry("none").or_default() += 1;
                    unbacked.push(prefix60.clone());
                    item["status"] = json!("none");
                }
                Some(b) => {
                    let (status, by) = status_of(b);
                    *counts.entry(status).or_default() += 1;
                    let id = b["check"]
                        .as_str()
                        .or(b["run"].as_str())
                        .map(str::to_owned)
                        .unwrap_or_else(|| b["paths"].to_string());
                    *shared.entry(id).or_default() += 1;
                    if status != "current" {
                        unbacked.push(prefix60.clone());
                    }
                    item["status"] = json!(status);
                    item["by"] = by;
                }
            }
            items.push(item);
        }
    }
    // An unbound reading's declared conflicts and unchecked risks are still the
    // agent's claims the reader should see; they say they are unbound.
    for c in &unbound_claims {
        for entry in c["unspecified"].as_array().into_iter().flatten() {
            if let Some(k) = entry["kind"]
                .as_str()
                .filter(|k| *k == "conflict" || *k == "unchecked")
            {
                let named: String = c["text"].as_str().unwrap_or("").chars().take(60).collect();
                flagged.push(json!({"kind": k, "requirement": format!("{named} (unbound)"), "point": entry["point"], "choice": entry["choice"]}));
            }
        }
    }
    let total = relations.len() + constraints.len() + open.len();
    json!({
        "total": total,
        // "current" = associated checks passing after the last edit; it does not
        // say the requirement is satisfied.
        "current": counts.get("current").copied().unwrap_or(0),
        "without_current_backing": unbacked.len(),
        "unbacked": unbacked,
        "without_criterion": without_criterion.len(),
        "without_criterion_items": without_criterion,
        "shared_backing_max": shared.values().copied().max().unwrap_or(0),
        "items": items,
        "conflicts": flagged.iter().filter(|f| f["kind"] == "conflict").cloned().collect::<Vec<_>>(),
        "unchecked": flagged.iter().filter(|f| f["kind"] == "unchecked").cloned().collect::<Vec<_>>(),
        "unbound_claims": unbound_claims.len(),
        "unbound_claim_items": unbound_claims.iter().rev().take(3).map(|c| json!({"claim": c["claim"], "reason": c["reason"],
            "text": c["text"].as_str().unwrap_or("").chars().take(60).collect::<String>(),
            "reading": c["reading"], "nearest_instruction": c["nearest_instruction"]["first_line"]})).collect::<Vec<_>>(),
        "note": "declared association and recorded runs only; whether a check covers the requirement is not judged; criterion and reading are the agent's claims",
    })
}

/// R1: this work's recorded instructions (prompt events, verbatim as stored),
/// oldest first.
fn instruction_list(sessions: &[(Option<i64>, String, Value, Vec<Value>)]) -> Vec<Value> {
    let mut out: Vec<Value> = sessions
        .iter()
        .flat_map(|(_, sid, _, events)| {
            events
                .iter()
                .filter(|e| e["kind"] == "prompt")
                .filter_map(move |e| {
                    let source = crate::prompt_source::of_event(e);
                    source.instruction().then(|| {
                        json!({"session": sid, "sha256": e["sha256"], "ts": e["ts"],
                            "text": e["text"], "source": source.class.as_str()})
                    })
                })
        })
        .collect();
    out.sort_by(|a, b| a["ts"].as_str().cmp(&b["ts"].as_str()));
    out
}

/// R1: the latest recorded instruction of this work (verbatim as stored), the
/// target a claim is bound to when it names no constraint or obligation.
pub fn latest_instruction(prefix: &Path, workspace: &Path, work: Selection<'_>) -> Option<Value> {
    let window = window_for_work(prefix, workspace, work).ok()??;
    latest_in_window(&window)
}

fn latest_in_window(window: &Window) -> Option<Value> {
    instruction_list(&window.sessions)
        .into_iter()
        .filter(|i| i["text"].as_str().is_some_and(|t| !t.trim().is_empty()))
        .last()
}

/// C1: recorded instructions (prompt events of this work's sessions) that no
/// obligation source of this chain points at. A missing link only; an
/// instruction with five requirements and one registered still counts as linked.
fn instructions_without_source_link(
    claims: &[Value],
    chain: &[(String, Value)],
    sessions: &[(Option<i64>, String, Value, Vec<Value>)],
) -> Value {
    let digests: std::collections::HashSet<&str> = chain.iter().map(|(d, _)| d.as_str()).collect();
    let mut linked: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
    for row in claims {
        if row["kind"] != "obligation_source"
            || !row["capsule_sha256"]
                .as_str()
                .is_some_and(|d| digests.contains(d))
        {
            continue;
        }
        for item in row["sources"].as_array().into_iter().flatten() {
            if let (Some(sid), Some(sha)) = (
                item["source"]["session"].as_str(),
                item["source"]["sha256"].as_str(),
            ) {
                linked.insert((sid.to_owned(), sha.to_owned()));
            }
        }
    }
    let mut total = 0u64;
    let mut unlinked = Vec::new();
    for (index, (_, sid, _, events)) in sessions.iter().enumerate() {
        for ev in events
            .iter()
            .filter(|e| e["kind"] == "prompt" && crate::prompt_source::of_event(e).instruction())
        {
            total += 1;
            let sha = ev["sha256"].as_str().unwrap_or("");
            if !linked.contains(&(sid.clone(), sha.to_owned())) {
                unlinked.push(json!({"session_index": index + 1, "session": sid, "sha256": sha, "ts": ev["ts"]}));
            }
        }
    }
    json!({"total": total, "count": unlinked.len(), "items": unlinked,
        "note": "instructions no obligation source points at; a link says nothing about how many of its requirements were registered"})
}

/// P-R: the newest recorded instructions of this work, for a refusal that
/// asks the agent to reference a source instead of restating it. Candidates
/// only: the agent declares which one, if any, the obligation comes from.
pub fn recent_prompts(
    prefix: &Path,
    workspace: &Path,
    work: Selection<'_>,
    n: usize,
) -> Vec<Value> {
    let fallback = || {
        // Sessions outside this work's window (for example before its first
        // save) are still this workspace's recorded instructions.
        crate::session::recent_prompts_for_workspace(prefix, &workspace.to_string_lossy(), n)
            .unwrap_or_default()
    };
    let Ok(Some(window)) = window_for_work(prefix, workspace, work) else {
        return fallback();
    };
    let mut prompts = Vec::new();
    for (_, sid, _, events) in &window.sessions {
        for ev in events
            .iter()
            .filter(|e| e["kind"] == "prompt" && crate::prompt_source::of_event(e).instruction())
        {
            let first_line: String = ev["text"]
                .as_str()
                .unwrap_or("")
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(80)
                .collect();
            prompts.push(json!({"session": sid, "sha256": ev["sha256"], "ts": ev["ts"], "first_line": first_line}));
        }
    }
    if prompts.is_empty() {
        return fallback();
    }
    prompts.sort_by(|a, b| a["ts"].as_str().cmp(&b["ts"].as_str()));
    prompts.into_iter().rev().take(n).collect()
}

pub fn frame_lines(frame: &Value) -> Vec<String> {
    frame_view(frame, false)
}

/// W3 3b: the decision state for the first screen, from the same frame facts
/// field by field: counts with their scope, unknown and "not recorded" states,
/// closure without evidence, the last check and the edits after it, and what
/// "no source link" means. Samples, id lists, command text and how-to hints
/// stay in the complete frame (`field=context`).
pub fn frame_summary_lines(frame: &Value) -> Vec<String> {
    frame_view(frame, true)
}

/// Display text of a recorded command: control characters escaped so one
/// recorded value stays one line; the record itself is unchanged.
fn display_command(command: &str) -> String {
    command
        .chars()
        .flat_map(char::escape_debug)
        .collect::<String>()
}

fn frame_view(frame: &Value, summary: bool) -> Vec<String> {
    if frame.is_null() {
        return Vec::new();
    }
    let n = |k: &str| frame[k].as_u64().unwrap_or(0);
    let objective = frame["objective"]
        .as_str()
        .filter(|t| !t.is_empty())
        .map(|t| t.chars().take(160).collect::<String>());
    let mut lines = vec![
        String::new(),
        if summary {
            "## Decision summary (complete frame: details field=context)".into()
        } else {
            "## Decision frame".into()
        },
    ];
    // The summary does not repeat a recorded objective (the first screen shows
    // it); an objective not recorded is a state and stays.
    match (objective, summary) {
        (Some(_), true) => {}
        (Some(t), false) => lines.push(format!("- objective: {t}")),
        (None, true) => lines.push("- objective: not recorded".into()),
        (None, false) => lines.push("- objective: not recorded (memory_save fields.objective); earlier instructions: memory_start(history:{kind:prompt})".into()),
    }
    if frame["constraints_recorded"] == false {
        lines.push(if summary {
            "- constraints: none recorded".into()
        } else {
            "- constraints: none recorded (memory_save fields.constraints holds the rules and boundaries the work must keep)".into()
        });
    }
    let items: Vec<&str> = frame["open_items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    lines.push(format!(
        "- obligations: closed {} (with evidence {}, without {}) · open {}{}",
        n("closed"),
        n("closed").saturating_sub(n("closed_without_evidence")),
        n("closed_without_evidence"),
        n("open"),
        if items.is_empty() || summary {
            String::new()
        } else {
            format!(
                " — {}",
                items
                    .iter()
                    .map(|i| i.chars().take(60).collect::<String>())
                    .collect::<Vec<_>>()
                    .join(" | ")
            )
        }
    ));
    if n("closed") == 0 && n("open") == 0 {
        *lines.last_mut().expect("obligations line") =
            "- obligations: none registered (coverage unknown)".into();
    }
    let idle: Vec<String> = frame["instructions"]["without_obligation_or_edit"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| v.to_string())
        .collect();
    let unknown = frame["instructions"]["unknown_source"]
        .as_u64()
        .unwrap_or(0);
    let excluded = frame["instructions"]["not_instructions"]
        .as_u64()
        .unwrap_or(0);
    lines.push(format!(
        "- instructions: {} received{} · {} with no registered obligation and no file change{}",
        frame["instructions"]["received"].as_u64().unwrap_or(0),
        match (unknown, excluded) {
            (0, 0) => String::new(),
            (u, 0) => format!(" ({u} of unknown source)"),
            (0, x) => format!(" ({x} host or agent records not counted)"),
            (u, x) => format!(" ({u} of unknown source; {x} host or agent records not counted)"),
        },
        idle.len(),
        if idle.is_empty() || summary {
            String::new()
        } else {
            format!(" (#{})", idle.join(", #"))
        }
    ));
    lines.push(if frame["last_closure_recorded"] == true {
        format!(
            "- since last closed obligation: {} tool calls",
            n("steps_since_last_closure")
        )
    } else {
        format!(
            "- no obligation closed yet; {} tool calls recorded",
            n("steps_since_last_closure")
        )
    });
    let lv = &frame["last_verification"];
    lines.push(if lv.is_null() {
        "- last verification: none recorded".into()
    } else if summary {
        format!(
            "- last verification: {} · {} edit(s) after it",
            lv["outcome"].as_str().unwrap_or("?"),
            n("edits_after_last_verification")
        )
    } else {
        format!(
            "- last verification: {} ({}) · {} edit(s) after it",
            lv["outcome"].as_str().unwrap_or("?"),
            display_command(lv["command"].as_str().unwrap_or(""))
                .chars()
                .take(60)
                .collect::<String>(),
            n("edits_after_last_verification")
        )
    });
    let rb = &frame["requirements_backing"];
    if let (Some(total), Some(missing)) =
        (rb["total"].as_u64(), rb["without_current_backing"].as_u64())
    {
        if total > 0 {
            let names: Vec<&str> = rb["unbacked"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .take(3)
                .collect();
            lines.push(format!(
                "- requirements without current backing: {missing} of {total} (relations in force + constraints + open obligations){}",
                if names.is_empty() || summary { String::new() } else { format!(" — {}", names.join(" | ")) }
            ));
            // C1: a criterion says how the agent will observe the requirement holding.
            if let Some(no_criterion) = rb["without_criterion"].as_u64() {
                lines.push(if summary {
                    format!("- requirements without a criterion: {no_criterion} of {total} (relations in force + constraints + open obligations)")
                } else {
                    format!(
                        "- requirements without a criterion: {no_criterion} of {total} (memory_save backed_by {{relation|text, criterion, check|run}})"
                    )
                });
            }
        }
    }
    let unlinked = &frame["instructions_without_source_link"];
    if let Some(count) = unlinked["count"].as_u64().filter(|c| *c > 0) {
        // W3 3a: the count of prompts and how to read exactly those prompts;
        // listing each one's session grew without bound with the task.
        lines.push(if summary {
            format!(
                "- instructions with no source link: {count} of {} prompts (no obligation names them as its source; not a measure of whether their requirements were registered)",
                unlinked["total"].as_u64().unwrap_or(0),
            )
        } else {
            format!(
                "- instructions with no source link: {count} of {} prompts — no obligation names them as its source; this says nothing about whether their requirements were registered. Read them: memory_start(history:{{kind:prompt,unlinked:true,last:{count}}}) · cord-plg --json{} memory history --kind prompt --unlinked --last {count}",
                unlinked["total"].as_u64().unwrap_or(0),
                frame["work_id"].as_str().map(|id| format!(" --work-id {id}")).unwrap_or_default(),
            )
        });
    }
    lines
}

/// C1: the completion report, derived from the same task report — every line
/// is a fact Cord recorded or a claim the agent declared, never mixed. Returned
/// as structured data; `completion_report_lines` renders it.
pub fn completion_report(r: &Value) -> Value {
    let res = &r["result_part"];
    let rb = &res["requirements_backing"];
    let items: Vec<Value> = rb["items"].as_array().cloned().unwrap_or_default();
    let mut per = Vec::new();
    for item in &items {
        let mut row = json!({
            "kind": item["kind"], "text": item["text"],
            "status": {"value": item["status"], "tag": "fact"},
        });
        // A structure relation is named by its id; the text is a preview.
        if !item["relation"].is_null() {
            row["relation"] = item["relation"].clone();
        }
        if !item["criterion"].is_null() {
            row["criterion"] = json!({"value": item["criterion"], "tag": "claim"});
        }
        if !item["reading"].is_null() {
            row["reading"] = json!({"value": item["reading"], "tag": "claim", "declared_at": item["reading_declared_at"]});
        }
        if item["unspecified"]
            .as_array()
            .is_some_and(|u| !u.is_empty())
        {
            row["unspecified"] = json!({"value": item["unspecified"], "tag": "claim"});
        }
        if !item["by"].is_null() {
            row["by"] = json!({"value": item["by"], "tag": "fact"});
        }
        per.push(row);
    }
    let c = &r["cost"];
    json!({
        "schema": "cord-completion-report/v0",
        "result": {"value": {"current_completion": res["current_completion"]["status"], "eligible": res["current_completion"]["eligible"],
                             "closure_recorded": res["closure_recorded"], "carry_over": res["closure_carry_over"]}, "tag": "fact"},
        "requirements": {"value": {"total": rb["total"], "associated_checks_passing": rb["current"],
                                   "without_current_backing": rb["without_current_backing"], "without_criterion": rb["without_criterion"],
                                   "shared_backing_max": rb["shared_backing_max"],
                                   "unbound_claims": rb["unbound_claims"]}, "tag": "fact"},
        "per_requirement": per,
        "unbound_claims": {"value": rb["unbound_claim_items"], "tag": "claim"},
        "conflicts": {"value": rb["conflicts"], "tag": "claim"},
        "unchecked": {"value": rb["unchecked"], "tag": "claim"},
        "instructions_without_source_link": {"value": {"count": res["instructions_without_source_link"]["count"], "total": res["instructions_without_source_link"]["total"]}, "tag": "fact"},
        "last_verification": {"value": r["decision"]["last_verification"], "tag": "fact"},
        "edits_after_last_verification": {"value": r["decision"]["edits_after_last_verification"], "tag": "fact"},
        "cost": {"value": {"tool_calls": c["tool_calls"], "verification_runs": c["verification_runs"], "verification_time_s": c["verification_time_s"]}, "tag": "fact"},
        "note": "facts are what Cord recorded; claims are what the agent declared; neither says a requirement is satisfied",
    })
}

/// Render the workflow completion facts and agent declarations separately.
macro_rules! report_format {
    ($zh:expr, $en:literal, $cn:literal $(, $arg:expr)* $(,)?) => {
        if $zh { format!($cn $(, $arg)*) } else { format!($en $(, $arg)*) }
    }
}

pub fn completion_report_lines(report: &Value) -> Vec<String> {
    localized_completion_lines(report, false)
}

fn localized_completion_lines(report: &Value, zh: bool) -> Vec<String> {
    let mut lines = vec![if zh {
        "## 完成报告（区分事实与声明）"
    } else {
        "## Completion report (facts and claims kept apart)"
    }
    .to_owned()];
    let result = &report["result"]["value"];
    lines.push(report_format!(
        zh,
        "- result: completion {} (eligible {}), closure recorded {}{}  [fact]",
        "- 结果：完成状态 {}（具备资格 {}），已记录关闭 {}{}  [事实]",
        result["current_completion"].as_str().unwrap_or("unknown"),
        result["eligible"],
        result["closure_recorded"] == true,
        if result["carry_over"] == true {
            if zh {
                "，已结转"
            } else {
                ", carry-over"
            }
        } else {
            ""
        }
    ));
    let req = &report["requirements"]["value"];
    lines.push(report_format!(zh, "- requirements: {} — associated checks passing {}, without current backing {}, without criterion {}, one check shared by up to {}  [fact]", "- 要求：{} 项，关联检查通过 {} 项，缺少当前依据 {} 项，缺少判据 {} 项，单个检查最多由 {} 项共用  [事实]",
        req["total"], req["associated_checks_passing"], req["without_current_backing"], req["without_criterion"], req["shared_backing_max"]
    ));
    for row in report["per_requirement"].as_array().into_iter().flatten() {
        let mut parts = vec![report_format!(
            zh,
            "  - [{}] \"{}\" — status {} [fact]",
            "  - [{}] “{}” — 状态 {} [事实]",
            row["kind"]
                .as_str()
                .unwrap_or("?")
                .chars()
                .next()
                .unwrap_or('?'),
            row["text"].as_str().unwrap_or(""),
            row["status"]["value"].as_str().unwrap_or("?")
        )];
        if let Some(globs) = row["by"]["value"]["paths"]["unchanged"].as_array() {
            let by = &row["by"]["value"];
            let total = by["violations_total"].as_u64().unwrap_or(0);
            parts.push(report_format!(zh, "paths unchanged {} — {} [fact: net change since the first checkpoint, read from Git; a change undone before now and ignored files are not seen]", "路径是否保持不变 {} — {} [事实：Git 相对首个保存点的净变化，已撤销的改动和被忽略的文件不可见]",
                globs
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", "),
                if total == 0 {
                    (if zh { "没有净变化" } else { "no net change" }).to_owned()
                } else {
                    report_format!(zh, "{total} changed: {}", "{total} 处变化：{}",
                        by["violations"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                }
            ));
        } else if let Some(by) = row["by"]["value"].as_object() {
            parts.push(report_format!(
                zh,
                "by {} [fact]",
                "依据 {} [事实]",
                by.iter()
                    .map(|(k, v)| format!("{k} {}", v.as_str().unwrap_or("")))
                    .collect::<Vec<_>>()
                    .join(" ")
            ));
        }
        if let Some(c) = row["criterion"]["value"].as_str() {
            parts.push(report_format!(
                zh,
                "criterion \"{}\" [claim]",
                "判据“{}” [声明]",
                c.chars().take(80).collect::<String>()
            ));
        }
        if let Some(rd) = row["reading"]["value"].as_str() {
            parts.push(report_format!(
                zh,
                "reading \"{}\" [claim]",
                "解读“{}” [声明]",
                rd.chars().take(80).collect::<String>()
            ));
        }
        if let Some(u) = row["unspecified"]["value"].as_array() {
            let shown: Vec<String> = u
                .iter()
                .map(|e| {
                    format!(
                        "{}{} → {}",
                        e["kind"]
                            .as_str()
                            .map(|k| format!("[{k}] "))
                            .unwrap_or_default(),
                        e["point"].as_str().unwrap_or(""),
                        e["choice"].as_str().unwrap_or("")
                    )
                })
                .collect();
            parts.push(report_format!(
                zh,
                "unspecified: {} [claim]",
                "未明确：{} [声明]",
                shown.join("; ")
            ));
        }
        lines.push(parts.join(" — "));
    }
    for (key, label) in [
        ("conflicts", if zh { "冲突" } else { "conflict" }),
        (
            "unchecked",
            if zh {
                "已看到、未核查"
            } else {
                "seen, not checked"
            },
        ),
    ] {
        for f in report[key]["value"].as_array().into_iter().flatten() {
            lines.push(report_format!(
                zh,
                "- {label}: \"{}\" — {} → {}  [claim]",
                "- {label}：“{}” — {} → {}  [声明]",
                f["requirement"].as_str().unwrap_or(""),
                f["point"].as_str().unwrap_or(""),
                f["choice"].as_str().unwrap_or("")
            ));
        }
    }
    if req["unbound_claims"].as_u64().is_some_and(|n| n > 0) {
        lines.push(report_format!(
            zh,
            "- claims saved without a requirement (not counted): {}  [fact]",
            "- 未关联要求的声明（未计入）：{}  [事实]",
            req["unbound_claims"]
        ));
    }
    let u = &report["instructions_without_source_link"]["value"];
    lines.push(report_format!(
        zh,
        "- instructions with no source link: {} of {}  [fact]",
        "- 没有来源链接的指令：{} / {}  [事实]",
        u["count"],
        u["total"]
    ));
    let lv = &report["last_verification"]["value"];
    lines.push(if lv.is_null() {
        if zh {
            "- 上次验证：无记录  [事实]"
        } else {
            "- last verification: none recorded  [fact]"
        }
        .to_owned()
    } else {
        report_format!(
            zh,
            "- last verification: {} ({}), {} edit(s) after it  [fact]",
            "- 上次验证：{}（{}），之后有 {} 次编辑  [事实]",
            lv["outcome"].as_str().unwrap_or("?"),
            lv["command"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(60)
                .collect::<String>(),
            report["edits_after_last_verification"]["value"]
        )
    });
    let c = &report["cost"]["value"];
    lines.push(report_format!(
        zh,
        "- cost: {} tool calls, {} verification run(s), {} s verification  [fact]",
        "- 成本：{} 次工具调用，{} 次验证，验证耗时 {} 秒  [事实]",
        c["tool_calls"],
        c["verification_runs"],
        c["verification_time_s"]
    ));
    lines
}

/// What backs this work's objective and constraints (L4): the recorded
/// verification runs by origin and outcome, and whether the project declares
/// any check at all. Facts from the same report as `memory report`; the
/// judgement of whether that is enough stays with the reader.
/// The task report of this work as a value, or None when it is unavailable.
/// R1: what happened in this turn, counted from the session log after the
/// last report delivered in it (facts only).
#[derive(Debug, Default, Clone)]
pub struct TurnCounts {
    /// Connection save observations do not establish execution coverage.
    pub execution_coverage_unknown: bool,
    /// Failed report messages observed in this session's provision range.
    pub report_failures: u64,
    /// Verified executions (resolved, not reuse, once per execution).
    pub verifications: u64,
    pub edits: u64,
    /// Verification receipts whose reference could not be resolved.
    pub unverified: u64,
    /// Resolved receipts handed in for this task that belong to another task.
    pub other_task: u64,
    /// An explicitly saved progress statement observed in this report window.
    pub progress: Option<String>,
    /// Every distinct declared progress statement in the window, oldest first.
    pub progress_all: Vec<String>,
    /// Obligations newly registered by those observed saves, not a relevance guess.
    pub opened: Vec<String>,
    /// Obligations those observed saves removed (closed, merged or moved: the
    /// agent's record of this update, named only here).
    pub closed: Vec<String>,
    /// Set when this window's saves could not be read back in full
    /// (`task_history_unavailable:*`): progress, opened and closed are then unknown.
    pub saves_unavailable: Option<String>,
    /// Those saves will not be retried (a structural reason, or the third
    /// provision in a row that could not read them): the range advances past them.
    pub saves_given_up: bool,
}

/// R1: true when the text has a CJK character (the report speaks the user's
/// language, judged from the latest instruction).
pub fn speaks_chinese(text: &str) -> bool {
    text.chars()
        .any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c) || ('\u{3400}'..='\u{4dbf}').contains(&c))
}

/// Resolve a newly rendered report. A retrieved report already has its own text.
pub fn report_in_chinese(prefix: &Path, once: Option<&str>, text: &str) -> bool {
    match once {
        Some("zh") => return true,
        Some("en") => return false,
        _ => {}
    }
    let settings = rules::read_bounded_regular(&prefix.join("ui.json"), 65536, "UI settings")
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok());
    match settings
        .as_ref()
        .and_then(|v| v["report_language"].as_str())
    {
        Some("zh") => true,
        Some("en") => false,
        _ => conversation_in_chinese(text),
    }
}

fn conversation_in_chinese(text: &str) -> bool {
    // Quoted task names and code are data, even when their script differs
    // from the surrounding instruction.
    static QUOTED: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let quoted = QUOTED.get_or_init(|| {
        regex::Regex::new(
        r#"(?s)```.*?```|`[^`]*`|"[^"]*"|“[^”]*”|「[^」]*」|『[^』]*』|‘[^’]*’|(?:^|\s)'[^']*'"#
    ).expect("report quote pattern")
    });
    let text = quoted.replace_all(text, " ");
    let (mut han, mut words, mut foreign) = (0, 0, 0);
    for line in text
        .lines()
        .filter(|line| crate::hook_runtime::report_marker(line).is_none())
    {
        words += line
            .split(|c: char| !c.is_ascii_alphabetic())
            .filter(|s| !s.is_empty())
            .count();
        for c in line.chars() {
            match c {
                '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' => han += 1,
                '\u{3040}'..='\u{30ff}' | '\u{ac00}'..='\u{d7af}' | '\u{1100}'..='\u{11ff}' => {
                    foreign += 1
                }
                _ => {}
            }
        }
    }
    han > 0 && han >= words && foreign == 0
}

/// N6: a capsule's stage is this save's own statement only when the save
/// declared it and it is known; inherited and derived stages are not.
pub(crate) fn stage_declared_in(capsule: &Value) -> bool {
    // A whole-field save supplies every field and records no provenance at
    // all; a merge records each field as declared or inherited, an automatic
    // save as derived.
    let declared = match capsule.get("provenance") {
        None | Some(Value::Null) => true,
        Some(provenance) => provenance["stage"] == "declared",
    };
    declared && capsule["fields"]["stage"]["state"] == "known"
}

/// User view of the same task facts. It never supplies a generic product goal,
/// ranks unrelated obligations by age, or turns a command result into acceptance.
pub fn user_report_text(r: &Value, zh: bool, turn: Option<TurnCounts>) -> String {
    render_user_report(r, zh, turn, None)
}

/// A successful save knows its explicitly supplied progress, but MCP alone
/// does not establish a host session or this turn's execution counts.
pub(crate) fn user_report_for_save(r: &Value, zh: bool, progress_declared: bool) -> String {
    let progress = progress_declared
        .then(|| r["result_part"]["stage"].as_str())
        .flatten()
        // Null: a whole-field save, which supplies the stage itself.
        .filter(|_| {
            matches!(
                r["result_part"]["stage_provenance"].as_str(),
                None | Some("declared")
            )
        });
    render_user_report(r, zh, None, progress)
}

fn render_user_report(
    r: &Value,
    zh: bool,
    turn: Option<TurnCounts>,
    saved_progress: Option<&str>,
) -> String {
    let _timing = crate::timing::span("render.user_report");
    let t = |a: &str, b: &str| if zh { a.to_owned() } else { b.to_owned() };
    // Keep statements intact (especially trailing conditions and negation).
    // Render saved text as one paragraph, not as injected Markdown sections.
    let text = |v: &Value| -> Option<String> {
        v.as_str()
            .or_else(|| v["text"].as_str())
            .map(report_statement)
            .filter(|s| !s.is_empty())
    };
    let res = &r["result_part"];
    let report = completion_report(r);
    let ob = &res["obligations"];
    let mut lines = vec![
        t("**Cord report：任务进展**", "**Cord report: task update**"),
        String::new(),
    ];
    let mut line = |label: String, value: String| {
        lines.push(format!("- **{}** {value}", label.trim_end()));
    };
    if let Some(id) = r["task"]["work_id"].as_str() {
        // Short enough for the report; the data keeps the whole path.
        let workspace = report_statement(
            Path::new(r["task"]["workspace"].as_str().unwrap_or("?"))
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("?"),
        );
        let place = if r["task"]["kind"] == "default" {
            t(
                &format!("工作区 {workspace} 的默认任务"),
                &format!("the default task of workspace {workspace}"),
            )
        } else {
            t(
                &format!("按任务号选定，读自工作区 {workspace}"),
                &format!("selected by its id, read from workspace {workspace}"),
            )
        };
        line(
            t("任务：", "Task: "),
            t(&format!("{id}（{place}）"), &format!("{id} ({place})")),
        );
    }
    let pj = &res["project"];
    match pj["status"].as_str() {
        Some("current") => line(
            t("项目总目标：", "Project goal: "),
            t(
                &format!("{}（用户确认的第 {} 版；本任务已采用）", report_statement(pj["goal_text"].as_str().unwrap_or("")), pj["revision"]),
                &format!("{} (confirmed by you, r{}; this task adopted it)", report_statement(pj["goal_text"].as_str().unwrap_or("")), pj["revision"]),
            ),
        ),
        Some("needs_review") => line(
            t("项目总目标：", "Project goal: "),
            t(
                &format!("{}（已改为第 {} 版；本任务采用的是第 {} 版，待核对，Cord 不替任务采用）", report_statement(pj["goal_text"].as_str().unwrap_or("")), pj["revision"], pj["adopted_revision"]),
                &format!("{} (now r{}; this task adopted r{} and needs review; Cord does not adopt it for the task)", report_statement(pj["goal_text"].as_str().unwrap_or("")), pj["revision"], pj["adopted_revision"]),
            ),
        ),
        Some("unavailable") => line(
            t("项目总目标：", "Project goal: "),
            t(
                &format!("本任务引用的项目目标现在读不到（{}），任务目标不能代替它。", pj["reason"].as_str().unwrap_or("unknown")),
                &format!("this task's project goal cannot be read now ({}); the task goal does not stand in for it.", pj["reason"].as_str().unwrap_or("unknown")),
            ),
        ),
        _ => {}
    }
    line(
        // The task's own objective; a project goal is a separate, versioned
        // reference (step 6). A local objective must not read as the whole goal.
        t("任务目标：", "Task goal: "),
        text(&res["objective"])
            .map(|s| {
                format!(
                    "{s}{}",
                    t(
                        "（按 agent 登记，尚未核对用户原话）",
                        " (registered by the agent; not checked against the user's words)"
                    )
                )
            })
            .unwrap_or_else(|| {
                t(
                    "尚未登记，不能替你推定。",
                    "Not recorded; Cord cannot infer your goal.",
                )
            }),
    );
    if let Some(count) = turn.as_ref().map(|c| c.report_failures).filter(|n| *n > 0) {
        line(t("报告交付：", "Report delivery: "), t(
            &format!("本会话、本次覆盖范围内 {count} 条消息曾未能生成报告；重试去重，后续成功不抹去这段历史。"),
            &format!("{count} message(s) failed to generate a report in this session's covered range; retries counted once, including failures followed by recovery."),
        ));
    }
    let st = &res["structure"];
    if st.is_object() {
        let mut value = t(
            &format!(
                "第 {} 版：生效要求 {} 条、边界 {} 条，未确认提议 {} 条。",
                st["revision"], st["requirements"], st["boundaries"], st["proposed"]
            ),
            &format!(
                "revision {}: {} requirements and {} boundaries in force, {} unconfirmed proposals.",
                st["revision"], st["requirements"], st["boundaries"], st["proposed"]
            ),
        );
        for r in st["recently_revoked"].as_array().into_iter().flatten() {
            let quote = r["quote"].as_str();
            value.push_str("\n  - ");
            value.push_str(&match (zh, quote) {
                (true, Some(q)) => format!("已撤销 [{}] {}（第 {} 版，依据原话「{}」；如果不是你的意思，直接说）", r["id"].as_str().unwrap_or(""), report_statement(r["text"].as_str().unwrap_or("")), r["revision"], report_statement(q)),
                (false, Some(q)) => format!("Revoked [{}] {} (revision {}, citing \"{}\"; say so if this was not what you meant)", r["id"].as_str().unwrap_or(""), report_statement(r["text"].as_str().unwrap_or("")), r["revision"], report_statement(q)),
                (true, None) => format!("已撤回 [{}] {}（第 {} 版，agent 自己的提议）", r["id"].as_str().unwrap_or(""), report_statement(r["text"].as_str().unwrap_or("")), r["revision"]),
                (false, None) => format!("Retracted [{}] {} (revision {}, the agent's own proposal)", r["id"].as_str().unwrap_or(""), report_statement(r["text"].as_str().unwrap_or("")), r["revision"]),
            });
        }
        // D2 (codex §33.5): what the environment found about the relations'
        // resources, and what the agent only declared, reach the user here too.
        for (id, reasons) in st["needs_review"].as_object().into_iter().flatten() {
            let parts: Vec<String> = reasons
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| {
                    let resource = c["resource"].as_str().unwrap_or("");
                    match (c["kind"].as_str(), zh) {
                        (Some("missing"), true) => format!("{resource} 已不存在"),
                        (Some("missing"), false) => format!("{resource} is gone"),
                        (Some("unknown"), true) => format!("{resource} 无法观测"),
                        (Some("unknown"), false) => format!("{resource} not observable"),
                        (_, true) => format!("{resource} 已变"),
                        (_, false) => format!("{resource} changed"),
                    }
                })
                .collect();
            value.push_str("\n  - ");
            value.push_str(&t(
                &format!("[{id}] 待复核：{}（尚未复核）", parts.join("；")),
                &format!("Recheck [{id}]: {} (not re-checked)", parts.join("; ")),
            ));
        }
        let undeclared: Vec<&str> = st["dependencies_undeclared"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if !undeclared.is_empty() {
            value.push_str("\n  - ");
            value.push_str(&t(
                &format!("依赖未登记，影响未知：{}", undeclared.join(", ")),
                &format!(
                    "Dependencies not declared, effect unknown: {}",
                    undeclared.join(", ")
                ),
            ));
        }
        let declared_none: Vec<&str> = st["declared_none"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if !declared_none.is_empty() {
            value.push_str("\n  - ");
            value.push_str(&t(
                &format!(
                    "agent 声明无依赖（非环境证明）：{}",
                    declared_none.join(", ")
                ),
                &format!(
                    "agent declares no dependencies (not an environment finding): {}",
                    declared_none.join(", ")
                ),
            ));
        }
        for r in st["reviewed"].as_array().into_iter().flatten() {
            value.push_str("\n  - ");
            value.push_str(&t(
                &format!(
                    "[{}] agent 声明已复核（第 {} 版；非验证）",
                    r["id"].as_str().unwrap_or(""),
                    r["revision"]
                ),
                &format!(
                    "[{}] agent declared re-checked (revision {}; not a verification)",
                    r["id"].as_str().unwrap_or(""),
                    r["revision"]
                ),
            ));
        }
        line(t("任务结构：", "Task structure: "), value);
    }
    let stage = text(&res["stage"]).filter(|_| res["stage_provenance"] != "derived");
    let progress = turn
        .as_ref()
        .filter(|c| c.progress_all.len() > 1)
        .map(|c| {
            c.progress_all
                .iter()
                .enumerate()
                .map(|(i, s)| format!("{}) {}", i + 1, report_statement(s)))
                .collect::<Vec<_>>()
                .join(&t("；", "; "))
        })
        .or_else(|| {
            turn.as_ref()
                .and_then(|c| c.progress.as_ref())
                .map(|s| report_statement(s))
        })
        .or_else(|| saved_progress.map(report_statement));
    line(
        t("本次进展：", "This update: "),
        progress
            .map(|s| format!("{s}{}", t("（agent 说明）", " (agent's account)")))
            .unwrap_or_else(|| {
                if turn.as_ref().is_some_and(|c| c.saves_unavailable.is_some()) {
                    // Not "nothing recorded": the saves that may hold it could not be read.
                    t(
                        "无法判断：本次的保存记录读不全（见下方「保存记录」）。",
                        "Cannot tell: this update's saves could not be read in full (see Saves below).",
                    )
                } else {
                    t(
                        "未记录新的进展说明；不代表没有工作发生。",
                        "No new progress statement recorded; this does not mean no work happened.",
                    )
                }
            }),
    );
    if let Some(c) = turn.as_ref().filter(|c| c.saves_unavailable.is_some()) {
        let reason = c.saves_unavailable.as_deref().unwrap_or_default();
        let text = if c.saves_given_up {
            t(
                &format!("本次的保存记录无法完整读取（{reason}），上面的进展和下面的义务变化可能不全；这些保存不会再重试，以后的报告也不会补上。"),
                &format!("this update's saves could not be read in full ({reason}); the progress above and the obligation changes below may be incomplete, and these saves will not be retried or reported later."),
            )
        } else {
            t(
                &format!("本次的保存记录无法完整读取（{reason}），上面的进展和下面的义务变化可能不全；下次报告会重试。"),
                &format!("this update's saves could not be read in full ({reason}); the progress above and the obligation changes below may be incomplete. The next report retries them."),
            )
        };
        line(t("保存记录：", "Saves: "), text);
    }
    // A saved stage is not necessarily from this session or this response.
    if saved_progress.is_none() && turn.as_ref().and_then(|c| c.progress.as_ref()).is_none() {
        if let Some(stage) = stage {
            line(
                t("此前进展：", "Previously recorded: "),
                format!(
                    "{stage}{}",
                    t(
                        "（agent 说明，非本次新增）",
                        " (agent's account, not new in this update)"
                    )
                ),
            );
        }
    }
    // Only this update's observed saves name what they closed: across history
    // a removed item may have been rewritten, merged or moved, so history is a
    // count, never a list of achievements.
    let closed_now: Vec<String> = turn
        .as_ref()
        .map(|c| {
            c.closed
                .iter()
                .map(|s| list_item(&report_statement(s)))
                .collect()
        })
        .unwrap_or_default();
    let closed_total = ob["closed"].as_u64().unwrap_or(0);
    line(
        t("累计进展：", "Recorded progress: "),
        if closed_now.is_empty() && closed_total == 0 {
            t(
                "尚无已关闭事项的记录；整体目标是否达成尚未确认。",
                "No closed items recorded; overall goal achievement is not established.",
            )
        } else {
            let mut parts = Vec::new();
            if !closed_now.is_empty() {
                parts.push(format!(
                    "{}{}",
                    t("本次关闭：", "closed in this update: "),
                    closed_now.join("；")
                ));
            }
            if closed_total > 0 {
                parts.push(t(
                    &format!("累计关闭 {closed_total} 项（含合并、改写或改为长期规则的条目）"),
                    &format!("{closed_total} item(s) closed so far (including merged, rewritten or moved ones)"),
                ));
            }
            format!(
                "{}{}",
                parts.join("；"),
                t(
                    "。记录为关闭不代表整体目标已达成。",
                    ". Recorded closure does not establish overall success."
                )
            )
        },
    );
    let open: Vec<String> = ob["open_items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(&text)
        .collect();
    let mut current: Vec<&String> = open
        .iter()
        .filter(|s| {
            open.len() <= 3
                || turn
                    .as_ref()
                    .is_some_and(|c| c.opened.iter().any(|o| report_statement(o) == **s))
        })
        .collect();
    // Nothing newly registered: the newest registered items (appended last)
    // are named, so the open work never collapses into a bare count.
    if current.is_empty() {
        current = open.iter().rev().take(3).collect();
    }
    let remaining = open.len().saturating_sub(current.len());
    line(
        t("仍未完成：", "Still open: "),
        if open.is_empty() {
            t(
                "没有登记中的待办；不能据此认定所有要求均已满足。",
                "No open items are registered; this is not proof that all requirements are met.",
            )
        } else {
            // One item per line: long responsibilities joined into one
            // paragraph are unreadable.
            let mut out = t(
                &format!("共 {} 项", open.len()),
                &format!("{} in total", open.len()),
            );
            for item in &current {
                out.push_str("\n  - ");
                out.push_str(&list_item(item));
            }
            if remaining > 0 {
                out.push_str("\n  - ");
                out.push_str(&t(&format!("另有 {remaining} 项责任仍保留，与本次工作的关系尚未整理；可让 agent 展开完整清单。"),
                &format!("{remaining} other responsibilities are retained; their relevance to this update is not established. Ask the agent for the full list.")));
            }
            out
        },
    );
    let lv = &report["last_verification"]["value"];
    let mut checked = Vec::new();
    if let Some(c) = &turn {
        checked.push(if c.execution_coverage_unknown {
            t("本连接范围内的检查执行数量未知；下列最近检查为本任务累计状态",
              "Check execution coverage in this connection range is unknown; the latest check below is task-wide state")
        } else if c.verifications == 0 {
            t(
                "本次没有记录到新的检查执行",
                "No new check execution recorded in this update",
            )
        } else {
            t(
                &format!("本次记录到 {} 次检查执行", c.verifications),
                &format!(
                    "{} check execution(s) recorded in this update",
                    c.verifications
                ),
            )
        });
        if c.unverified > 0 {
            checked.push(t(
                &format!("{} 个回执无法核实，未算作检查", c.unverified),
                &format!(
                    "{} receipt(s) could not be verified and were not counted",
                    c.unverified
                ),
            ));
        }
        if c.other_task > 0 {
            checked.push(t(
                &format!("{} 个回执属于其他任务，未计入", c.other_task),
                &format!(
                    "{} receipt(s) belong to another task and were not counted",
                    c.other_task
                ),
            ));
        }
    }
    checked.push(match lv["outcome"].as_str() {
        Some("pass") => t("本任务最近一次检查命令返回成功，但是否覆盖整体目标尚未确认", "The task's latest check command succeeded; coverage of the overall goal is not established"),
        Some(_) => t("本任务最近一次检查未通过，需先查明原因", "The task's latest check did not pass; investigate before treating it as complete"),
        None => t("尚无本任务的检查结果", "No check result for this task is available"),
    });
    if report["edits_after_last_verification"]["value"]
        .as_u64()
        .is_some_and(|n| n > 0)
    {
        checked.push(t("检查后又记录到改动，不能沿用该结果确认当前版本", "Edits were recorded after that check; it cannot establish the current version's result"));
    }
    line(t("核对结果：", "Checks: "), checked.join("；"));
    // Negative evidence and unresolved choices are never cut to meet a prose budget.
    let items = res["requirements_backing"]["items"]
        .as_array()
        .into_iter()
        .flatten();
    let mut problems = Vec::new();
    for item in items {
        let label = match item["status"].as_str() {
            Some("failed") => t("检查未通过：", "Check failed: "),
            Some("stale") => t("原有依据需复核：", "Evidence needs rechecking: "),
            _ => continue,
        };
        if let Some(s) = text(&item["text"]) {
            problems.push(format!("{label}{s}"));
        }
    }
    for risk in report["unchecked"]["value"]
        .as_array()
        .into_iter()
        .flatten()
    {
        problems.push(format!(
            "{}{} — {}",
            t(
                "agent 提醒但尚未检查：",
                "Agent-reported risk not checked: "
            ),
            text(&risk["point"]).unwrap_or_default(),
            text(&risk["choice"]).unwrap_or_default()
        ));
    }
    let unbound = report["unbound_claims"]["value"]
        .as_array()
        .map_or(0, Vec::len);
    if unbound > 0 {
        problems.push(t(&format!("{unbound} 条解读尚未对应到要求，不能作为覆盖证明"), &format!("{unbound} interpretation(s) have not been linked to requirements and cannot establish coverage")));
    }
    if !problems.is_empty() {
        line(t("需要注意：", "Attention: "), problems.join("；"));
    }
    line(
        t("下一步：", "Next: "),
        text(&res["next"])
            .filter(|_| res["next_provenance"] != "derived")
            .map(|s| format!("{s}{}", t("（agent 建议）", " (agent's proposal)")))
            .unwrap_or_else(|| {
                t(
                    "尚未登记，需要先整理剩余工作。",
                    "Not recorded; remaining work needs to be organized.",
                )
            }),
    );
    let conflicts: Vec<String> = report["conflicts"]["value"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            format!(
                "{} — {}",
                text(&c["point"]).unwrap_or_default(),
                text(&c["choice"]).unwrap_or_default()
            )
        })
        .collect();
    // No recorded tradeoff: no line. The closing sentence already says what
    // was never recorded is unknown; a standing placeholder is noise.
    if !conflicts.is_empty() {
        line(
            t("待确认：", "Decisions: "),
            format!(
                "{}{}{}",
                t("agent 记录了取舍：", "Agent-reported tradeoffs: "),
                conflicts.join("；"),
                t(
                    "。是否需要你审批仍须按已有授权判断。",
                    ". Whether approval is needed depends on the existing authorization."
                )
            ),
        );
    }
    lines.push(String::new());
    lines.push(t("仅据已登记目标、agent 说明与观测记录；未登记或未观测的部分仍未知。", "Based on the recorded goal, agent statements and observations; unrecorded or unobserved work remains unknown."));
    lines.join("\n")
}

/// A statement inside a joined list: its own closing punctuation is dropped so
/// the separator is not doubled.
fn list_item(text: &str) -> String {
    text.trim_end_matches(['。', '.', '；', ';']).to_owned()
}

fn report_statement(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\\', "\\\\")
        .replace('*', "\\*")
        .replace('_', "\\_")
        .replace('[', "\\[")
        .replace(']', "\\]")
        .replace('`', "\\`")
}

pub fn report_for_work_value(
    prefix: &Path,
    workspace: &Path,
    work: Selection<'_>,
) -> Option<Value> {
    let _timing = crate::timing::span("report.build_value");
    report_for_work(prefix, workspace, work).ok()
}

pub fn work_views(
    prefix: &Path,
    workspace: &Path,
    work: Selection<'_>,
) -> (Value, Value, Vec<String>) {
    let report = report_for_work(prefix, workspace, work);
    work_views_from_report(workspace, &report)
}

pub(crate) fn work_views_from_report(
    workspace: &Path,
    report: &Result<Value, String>,
) -> (Value, Value, Vec<String>) {
    let declared = verify_record::declared_count(workspace);
    let r = report.as_ref().unwrap_or(&Value::Null);
    let basis = summarize_basis(&r["verifications"], declared.as_ref().ok().copied());
    let mut lines = basis_lines(&basis);
    if let Err(reason) = &report {
        lines.push(format!("- task views unavailable: {reason}"));
    }
    if let Err(reason) = &declared {
        lines.push(format!("- declared checks unavailable: {reason}"));
    }
    (basis, decision_frame(r), lines)
}

pub(crate) fn summarize_basis(verifications: &Value, declared_checks: Option<usize>) -> Value {
    let runs: Vec<&Value> = verifications.as_array().into_iter().flatten().collect();
    fn declared(v: &Value) -> bool {
        v["source"]
            .as_str()
            .is_some_and(|s| s.starts_with("declared"))
    }
    json!({
        "recorded_runs": verifications.is_array().then(|| runs.len()),
        "pass": verifications.is_array().then(|| runs.iter().filter(|v| v["outcome"] == "pass").count()),
        "fail": verifications.is_array().then(|| runs.iter().filter(|v| v["outcome"] == "fail").count()),
        "agent_chosen_runs": verifications.is_array().then(|| runs.iter().filter(|v| !declared(v)).count()),
        "declared_runs": verifications.is_array().then(|| runs.iter().filter(|v| declared(v)).count()),
        "declared_checks": declared_checks,
    })
}

/// First-screen lines for a basis: counts and the absence of any declared
/// check, stated as facts an agent can act on, never as a verdict.
pub fn basis_lines(basis: &Value) -> Vec<String> {
    let n = |key: &str| basis[key].as_u64().unwrap_or(0);
    let mut lines = Vec::new();
    if basis["recorded_runs"].is_null() {
        lines.push("- verification basis: unavailable; recorded runs are unknown".into());
    } else if n("recorded_runs") == 0 {
        lines.push("- verification basis: no verification run recorded for this work yet".into());
    } else {
        lines.push(format!(
            "- verification basis: {} run(s) recorded — {} pass, {} fail; {} agent-chosen, {} against declared checks",
            n("recorded_runs"), n("pass"), n("fail"), n("agent_chosen_runs"), n("declared_runs")
        ));
    }
    if basis["declared_checks"].is_null() {
        let scope = if basis["recorded_runs"].is_null() {
            "unavailable"
        } else {
            "partial"
        };
        lines.push(format!(
            "- verification basis: {scope}; declared checks unavailable (not zero)"
        ));
    } else if n("declared_checks") == 0 {
        lines.push(format!(
            "- declared checks: none in this workspace ({} absent or declares no commands) — only commands you chose back the objective and constraints",
            verify_record::DECLARED
        ));
    } else {
        lines.push(format!(
            "- declared checks: {} declared, {} run(s) recorded against them",
            n("declared_checks"),
            basis["declared_runs"]
                .as_u64()
                .map(|n| n.to_string())
                .unwrap_or("unavailable".into())
        ));
    }
    lines
}

/// The compact part of a report that travels with `memory close` and the
/// ledger: counts and booleans only, never text (paths, commands, objectives).
pub fn summary(r: &Value) -> Value {
    let res = &r["result_part"];
    let c = &r["cost"];
    // Preserve exact totals; displayed seconds have already lost precision.
    json!({
        "checkpoints": r["work"]["checkpoints"],
        "project_status": res["project"]["status"],
        "project_revision": res["project"]["revision"],
        "project_adopted_revision": res["project"]["adopted_revision"],
        "obligations_closed": res["obligations"]["closed"],
        "closed_without_evidence": res["obligations"]["closed_without_evidence"],
        "obligations_open": res["obligations"]["open"],
        "verified_after_last_change": res["verified_after_last_change"],
        "current_completion_eligible": res["current_completion"]["eligible"],
        "sessions": r["process"]["sessions"],
        "compactions": r["process"]["compactions"],
        "killed_sessions": r["process"]["killed_sessions"],
        "steps_to_first_edit_per_session": r["process"]["steps_to_first_edit_per_session"],
        "wall_s": c["wall_s"],
        "tool_calls": c["tool_calls"],
        "verification_runs": c["verification_runs"],
        "verification_time_ms": c["verification_time_ms"],
        "verification_incomplete_time_runs": c["verification_incomplete_time_runs"],
        "iteration_verification_time_ms": c["iteration_verification_time_ms"],
        "final_verification_time_ms": c["final_verification_time_ms"],
        "full_suite_time_ms": c["full_suite_time_ms"],
        "redundant_verifications": c["redundant_verifications"],
        "possibly_redundant_verifications": c["possibly_redundant_verifications"],
    })
}

/// The ledger row a closed task leaves.
pub fn ledger_row(r: &Value, now: &str) -> Value {
    json!({"kind": "task_report", "ts": now, "capsule_sha256": r["work"]["capsule_sha256"],
           "report": summary(r)})
}

/// The human view of `report`.
pub fn render(r: &Value) -> String {
    render_localized(r, false)
}

pub fn render_localized(r: &Value, zh: bool) -> String {
    if r["result"] == "none" {
        return report_format!(
            zh,
            "task report: {}\n{}",
            "任务报告：{}\n{}",
            if zh {
                "尚未保存任务，请先用 memory_save 保存"
            } else {
                r["next"].as_str().unwrap_or("")
            },
            render_unassigned(&r["unassigned"], zh)
        );
    }
    let res = &r["result_part"];
    let o = &res["obligations"];
    let c = &r["cost"];
    let p = &r["process"];
    let mut out = String::new();
    out.push_str(if zh {
        "任务报告\n\n结果\n"
    } else {
        "task report\n\nResult\n"
    });
    let pj = &res["project"];
    match pj["status"].as_str() {
        Some(status @ ("current" | "needs_review")) => out.push_str(&report_format!(
            zh,
            "  project goal: {} ({} r{}, adopted r{}: {status})\n",
            "  项目目标：{}（{} 第 {} 版，已采纳第 {} 版：{status}）\n",
            pj["goal_text"].as_str().unwrap_or(""),
            pj["project_id"].as_str().unwrap_or(""),
            pj["revision"],
            pj["adopted_revision"]
        )),
        Some("unavailable") => out.push_str(&report_format!(
            zh,
            "  project goal: unavailable ({})\n",
            "  项目目标：暂不可用（{}）\n",
            pj["reason"].as_str().unwrap_or("unknown")
        )),
        _ => {}
    }
    if let Some(objective) = res["objective"].as_str() {
        out.push_str(&report_format!(
            zh,
            "  objective: {objective}\n",
            "  目标：{objective}\n"
        ));
    }
    if let Some(status) = res["current_completion"]["status"].as_str() {
        let completion = &res["current_completion"];
        out.push_str(&report_format!(zh, "  current completion eligibility: {status} (native workflow judgment; no transition performed)\n", "  当前完成资格：{status}（工作流判定，未切换阶段）\n"
        ));
        let blocking: Vec<&str> = completion["blocking"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if !blocking.is_empty() {
            out.push_str(&report_format!(
                zh,
                "  completion conditions: {}\n",
                "  完成条件：{}\n",
                blocking.join(", ")
            ));
        }
        out.push_str(&report_format!(
            zh,
            "  closure recorded: {}{}\n",
            "  已记录关闭：{}{}\n",
            res["closure_recorded"] == true,
            if res["closure_carry_over"] == true {
                if zh {
                    "（结转，未声明目标达成）"
                } else {
                    " (carry-over; no claim of objective success)"
                }
            } else {
                ""
            }
        ));
    }
    out.push_str(&report_format!(
        zh,
        "  obligations: {} closed ({} without evidence), {} open\n",
        "  待办：已关闭 {} 项（其中 {} 项无证据），未关闭 {} 项\n",
        o["closed"],
        o["closed_without_evidence"],
        o["open"]
    ));
    out.push_str(&report_format!(zh, "  historical checks: verified after the last change: {} ({} check(s), {} failed); not current completion eligibility\n", "  历史检查：上次改动后已验证：{}（共 {} 项，失败 {} 项）。当前完成资格另行判断。\n",
        if res["verified_after_last_change"] == true {
            if zh { "是" } else { "yes" }
        } else {
            if zh { "否" } else { "no" }
        },
        res["final_verifications"],
        res["final_failed"]
    ));
    for line in localized_completion_lines(&completion_report(r), zh) {
        out.push_str("  ");
        out.push_str(line.trim_start_matches("## "));
        out.push('\n');
    }
    out.push_str(&report_format!(
        zh,
        "\nProcess\n  {} session(s), {} compaction(s), {} killed; {} checkpoint(s)\n",
        "\n过程\n  {} 个会话，{} 次压缩，{} 个会话被终止，{} 个保存点\n",
        p["sessions"],
        p["compactions"],
        p["killed_sessions"],
        r["work"]["checkpoints"]
    ));
    // Resumption diagnostic: how many tool calls each session spent before its
    // first edit. Sessions work on different parts of the task, so this is a
    // number to look at, not a before/after comparison or a benefit.
    if let Some(steps) = p["steps_to_first_edit_per_session"].as_array() {
        let shown: Vec<String> = steps.iter().map(|v| v.to_string()).collect();
        out.push_str(&report_format!(zh, "  tool calls before the first edit, per session: {} (diagnostic; sessions differ in what they work on)\n", "  各会话首次编辑前的工具调用次数：{}（诊断值，各会话工作内容不同）\n",
            if shown.is_empty() { (if zh { "无" } else { "none" }).to_owned() } else { shown.join(", ") }
        ));
    }
    out.push_str(&report_format!(zh, "\nCost\n  {} s, {} tool calls; {} verification run(s), {} s complete known subtotal (iteration {} s, final {} s)\n", "\n成本\n  {} 秒，{} 次工具调用；{} 次验证，完整计时的小计 {} 秒（迭代 {} 秒，最终 {} 秒）\n",
        c["wall_s"], c["tool_calls"], c["verification_runs"], c["verification_time_s"],
        c["iteration_verification_time_s"], c["final_verification_time_s"]
    ));
    out.push_str(&report_format!(
        zh,
        "  {} run(s) with incomplete or unknown time; not full test time\n",
        "  {} 次运行缺少完整耗时，以上并非总测试时间\n",
        c["verification_incomplete_time_runs"]
    ));
    if !c["full_suite_time_s"].is_null() {
        out.push_str(&report_format!(
            zh,
            "  full suite: {} s of that\n",
            "  其中全套测试 {} 秒\n",
            c["full_suite_time_s"]
        ));
    }
    out.push_str(&report_format!(
        zh,
        "  re-runs of the same check on unchanged code: {} (up to {})\n",
        "  代码未变时重复运行相同检查：{} 次（最多 {} 次）\n",
        c["redundant_verifications"],
        c["possibly_redundant_verifications"]
    ));
    out.push_str(&render_unassigned(&r["unassigned"], zh));
    out
}

/// F4: the current task's history — user prompts, verifications, saves and
/// save refusals — in record order, filtered by kind and text, last `last`.
/// One query for every "what happened earlier" question (JAZ: pass the
/// record, not a summary).
pub fn history(
    prefix: &Path,
    workspace: &Path,
    kind: Option<&str>,
    grep: Option<&str>,
    last: usize,
) -> Result<Value, String> {
    let _timing = crate::timing::span("report.history");
    history_for_work(prefix, workspace, kind, grep, last, Selection::Default)
}

/// One relation's history in this task (step 2 §3.2): its state now, and,
/// walking the task's capsule chain, each change it went through (set, pending
/// relaxation, revoked) with the words and capsule that carried it; then the
/// relations it points at, the same way, to a bounded depth. A relation this
/// task never had is `not_found_in_task`; a cycle and a cut chain are said,
/// never read as complete.
pub fn relation_history_for_work(
    prefix: &Path,
    workspace: &Path,
    id: &str,
    work: Selection<'_>,
) -> Result<Value, String> {
    // The trail reads every node's structure: whole capsules, read strictly.
    let Some(w) = query_window_inner(prefix, workspace, work, false, false, true)? else {
        return Ok(
            json!({"command": "history", "relation": id, "result": "none",
                         "next": "no saved work here yet"}),
        );
    };
    // query_window reached the task's root, including a fork/adopt boundary;
    // unavailable/truncated history never becomes a Window.
    let complete = true;
    let mut seen = std::collections::BTreeSet::new();
    let trail = relation_trail(&w.chain, id, 0, &mut seen);
    let mut reply = json!({"command": "history", "result": "pass", "relation": id,
        "chain_capsules": w.chain.len(), "chain_complete": complete, "trail": trail});
    if let Some(wid) = work.id() {
        reply["work_id"] = json!(wid);
    }
    Ok(reply)
}

const RELATION_DEPTH: usize = 4;

fn relation_trail(
    chain: &[(String, Value)],
    id: &str,
    depth: usize,
    seen: &mut std::collections::BTreeSet<String>,
) -> Value {
    if !seen.insert(id.to_owned()) {
        return json!({"id": id, "state": "cycle"});
    }
    // Oldest first: each capsule whose snapshot shows a different state of
    // this relation than the one before is a change.
    let mut changes = Vec::new();
    let mut last: Option<(Value, Value)> = None;
    let mut latest: Option<Value> = None;
    for (digest, capsule) in chain.iter().rev() {
        let Some(r) = capsule["structure"]["relations"]
            .as_array()
            .and_then(|rs| rs.iter().find(|r| r["id"] == id))
        else {
            continue;
        };
        // A settlement is a change of state of its own: still accepted,
        // out of force, with what the user agreed to.
        let settlement =
            crate::task_structure::settled(r).then(|| r["inapplicable_reason"].clone());
        let key = (
            r["accepted"].clone(),
            json!([r["revoke_proposed"], settlement.is_some()]),
        );
        if last.as_ref() != Some(&key) {
            let mut change = json!({"capsule_sha256": digest, "revision": capsule["structure"]["revision"],
                "accepted": r["accepted"], "revoke_proposed": r.get("revoke_proposed"),
                "revoked": r.get("revoked")});
            if let Some(why) = &settlement {
                change["settled"] = why.clone();
            }
            changes.push(change);
            last = Some(key);
        }
        latest = Some(r.clone());
    }
    let Some(r) = latest else {
        return json!({"id": id, "state": "not_found_in_task"});
    };
    let in_head = chain.first().is_some_and(|(_, head)| {
        head["structure"]["relations"]
            .as_array()
            .is_some_and(|rs| rs.iter().any(|x| x["id"] == id))
    });
    // A settled requirement that left the snapshot to make room was never
    // revoked: its last recorded state says what it is.
    let settled = crate::task_structure::settled(&r);
    let state = match (in_head, r["accepted"].as_str()) {
        _ if settled => "settled",
        (true, Some("revoked")) | (false, _) => "revoked",
        (true, Some(other)) => other,
        _ => "unknown",
    };
    let mut entry = json!({"id": id, "state": state, "current": in_head,
        "kind": r["kind"], "text": r["text"], "source": r["source"],
        "since_revision": r["since_revision"], "changes": changes});
    if settled {
        entry["settled"] = r["inapplicable_reason"].clone();
    }
    if let Some(target) = r["target"].as_str() {
        entry["target"] = if depth + 1 >= RELATION_DEPTH {
            json!({"id": target, "state": "depth_limit"})
        } else {
            relation_trail(chain, target, depth + 1, seen)
        };
    }
    entry
}

pub fn history_for_work(
    prefix: &Path,
    workspace: &Path,
    kind: Option<&str>,
    grep: Option<&str>,
    last: usize,
    work: Selection<'_>,
) -> Result<Value, String> {
    let mut result = history_inner(prefix, workspace, kind, grep, false, last, work)?;
    result.as_object_mut().unwrap().remove("_history_root");
    if let Some(id) = work.id() {
        result["work_id"] = json!(id);
    }
    Ok(result)
}

fn history_inner(
    prefix: &Path,
    workspace: &Path,
    kind: Option<&str>,
    grep: Option<&str>,
    unlinked: bool,
    last: usize,
    work: Selection<'_>,
) -> Result<Value, String> {
    let unassigned = unassigned(prefix, workspace, kind, grep, last)?;
    let Some(w) = query_window(prefix, workspace, work, false, unlinked, false)? else {
        return Ok(json!({"command": "history", "result": "none",
                         "next": "no saved work here yet; save with memory_save first", "unassigned": unassigned}));
    };
    let rules = rules::load_rules_for(prefix, workspace, None)?.0;
    // W3 3a: `unlinked` keeps the prompts the decision frame counts as having
    // no source link, by the same classification over the same window.
    let unlinked_set: Option<std::collections::HashSet<(String, String)>> = unlinked.then(|| {
        instructions_without_source_link(&w.claims, &w.chain, &w.sessions)["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|i| {
                Some((
                    i["session"].as_str()?.to_owned(),
                    i["sha256"].as_str()?.to_owned(),
                ))
            })
            .collect()
    });
    let mut entries: Vec<(String, Value)> = Vec::new();
    for (_, sid, _, events) in &w.sessions {
        for ev in events {
            let ts = ev["ts"].as_str().unwrap_or("").to_owned();
            if verification_events::is_native(ev) {
                entries.push((
                    ts.clone(),
                    json!({"kind":"verification", "ts":ts, "session":sid,
                    "command":ev["command"], "outcome":ev["result"], "exit_code":ev["exit_code"],
                    "role":ev["cord_verification"]["role"], "work_id":ev["work_id"],
                    "execution_duration_ms":ev["duration_ms"],
                    "event_ref":verification_events::event_reference(sid, ev),
                    "execution_ref":ev["cord_verification"]["execution_ref"]}),
                ));
            } else if matches!(ev["kind"].as_str(), Some("prompt" | "host_notification")) {
                if unlinked_set.as_ref().is_some_and(|set| {
                    !set.contains(&(sid.clone(), ev["sha256"].as_str().unwrap_or("").to_owned()))
                }) {
                    continue;
                }
                // W5 S0: every recorded prompt stays readable verbatim, with
                // its source; an agent's message or host notice is not the
                // user's instruction and says so.
                entries.push((ts.clone(), json!({"kind": "prompt", "ts": ts, "session": sid,
                    "text": ev["text"], "sha256": ev["sha256"], "chars": ev["chars"], "truncated": ev.get("truncated").is_some(),
                    "source": crate::prompt_source::of_event(ev).class.as_str(), "recorded_kind": ev["kind"]})));
            } else if ev["kind"] == "tool" {
                let verification = crate::derive::classify(ev, &rules)?;
                if !verification.is_null() {
                    entries.push((
                        ts.clone(),
                        json!({"kind": "verification", "ts": ts, "session": sid,
                        "command": ev["command"], "outcome": verification["outcome"],
                        "exit_code": ev["exit_code"], "summary": verification["summary"]}),
                    ));
                } else if ev["save"] == true {
                    entries.push((
                        ts.clone(),
                        json!({"kind": "save", "ts": ts, "session": sid,
                        "capsule_sha256": ev["capsule_sha256"]}),
                    ));
                }
            }
        }
    }
    if let Ok(file) = fs::File::open(prefix.join("ledger").join("projections.jsonl")) {
        for line in BufReader::new(file).lines().map_while(Result::ok) {
            let Ok(row) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let ts = row["ts"].as_str().unwrap_or("").to_owned();
            if row["kind"] == "refusal"
                && work.event_matches(&row)
                && (work.id().is_none()
                    || row["workspace"].as_str()
                        == w.head["workspace_identity"]["workspace"].as_str())
                && (work.id().is_some()
                    || w.root_ts.as_deref().is_none_or(|root| ts.as_str() >= root))
            {
                let mut entry = json!({"kind": "refusal", "ts": ts,
                    "reason": row["reason"], "origin": row["origin"]});
                // A refused request is not a verifier execution. Keep its
                // measured handling cost distinct when the owner recorded it.
                for key in ["duration_ms", "command_executed"] {
                    if let Some(value) = row.get(key) {
                        entry[key] = value.clone();
                    }
                }
                entries.push((ts.clone(), entry));
            }
        }
    }
    // Stable by timestamp: events keep their record order within a second.
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let needle = grep.map(str::to_lowercase);
    let kept: Vec<Value> = entries
        .into_iter()
        .map(|(_, e)| e)
        .filter(|e| kind.is_none_or(|k| e["kind"] == k))
        .filter(|e| {
            needle.as_ref().is_none_or(|n| {
                ["text", "command", "reason", "summary", "sha256"]
                    .iter()
                    .filter_map(|f| e[*f].as_str())
                    .any(|t| t.to_lowercase().contains(n.as_str()))
            })
        })
        .collect();
    let total = kept.len();
    let shown: Vec<Value> = kept.into_iter().skip(total.saturating_sub(last)).collect();
    Ok(
        json!({"command": "history", "result": "pass", "matched": total,
              "shown": shown.len(), "entries": shown, "unassigned": unassigned,
              "_history_root": w.chain.last().map(|(digest, _)| digest)}),
    )
}

/// The human view of `history`.
pub fn render_history(h: &Value) -> String {
    let mut out = if h["result"] == "none" {
        format!("history: {}\n", h["next"].as_str().unwrap_or(""))
    } else {
        format!(
            "history: {} of {} matching entries\n",
            h["shown"], h["matched"]
        )
    };
    for e in h["entries"].as_array().into_iter().flatten() {
        let ts = e["ts"].as_str().unwrap_or("");
        let line = match e["kind"].as_str().unwrap_or("") {
            "prompt" => format!("prompt: {}", e["text"].as_str().unwrap_or("")),
            "verification" => format!(
                "verification {}: {} ({})",
                e["outcome"].as_str().unwrap_or(""),
                e["command"].as_str().unwrap_or(""),
                e["summary"].as_str().unwrap_or("")
            ),
            "save" => format!("save: {}", e["capsule_sha256"].as_str().unwrap_or("")),
            "refusal" => format!(
                "{} refused: {}",
                e["origin"].as_str().unwrap_or("request"),
                e["reason"].as_str().unwrap_or("")
            ),
            other => other.to_owned(),
        };
        out.push_str(&format!("- {ts} {line}\n"));
    }
    out.push_str(&render_unassigned(&h["unassigned"], false));
    for fragment in h["fragments"].as_array().into_iter().flatten() {
        out.push_str(&format!(
            "\n{} record {} bytes {} (JSON fragment): {}\n",
            fragment["collection"],
            fragment["record"],
            fragment["offset"],
            fragment["data"].as_str().unwrap_or("")
        ));
    }
    if let Some(cursor) = h["page"]["next_cursor"].as_str() {
        out.push_str(&format!(
            "\nMore history: repeat the same query with --cursor {cursor}\n"
        ));
    }
    out
}

fn render_unassigned(u: &Value, zh: bool) -> String {
    if u["matched"].as_u64().unwrap_or(0) == 0 {
        return String::new();
    }
    let mut text = report_format!(
        zh,
        "\nUnassigned world observations (outside this task's result and cost): {} of {}\n",
        "\n未归属的观察（不计入本任务结果与成本）：{} / {}\n",
        u["shown"],
        u["matched"]
    );
    for e in u["entries"].as_array().into_iter().flatten() {
        text.push_str(&format!(
            "- {} {} {}: {}{}\n",
            e["ts"].as_str().unwrap_or(""),
            e["kind"].as_str().unwrap_or("unknown"),
            e["reason"].as_str().unwrap_or("inconclusive"),
            e["text"]
                .as_str()
                .or_else(|| e["command"].as_str())
                .unwrap_or(""),
            e["outcome"]
                .as_str()
                .map(|o| format!(" ({o})"))
                .unwrap_or_default()
        ));
        text.push_str(&report_format!(
            zh,
            "  source: {} event_index={}\n",
            "  来源：{} event_index={}\n",
            e["locator"]["path"].as_str().unwrap_or(""),
            e["locator"]["event_index"]
        ));
    }
    text
}

#[cfg(test)]
mod basis_tests {
    use super::*;

    #[test]
    fn report_language_uses_the_instruction_outside_quotes() {
        for text in [
            "Summarize the task named「發布」",
            "Summarize `发布`",
            "Cord report:",
            "日本語で報告",
            "",
            "review 一下 SECURITY.md",
            "123",
            "「發布」",
            "한국어 混合",
        ] {
            assert!(!super::conversation_in_chinese(text), "{text}");
        }
        for text in [
            "交给 Codex",
            "合并 PR",
            "批 1–2，3 交 Codex",
            "看一下 PR #42 的 CI 和 README",
            "CI 过了就合并",
            "先保留",
            "please 更新",
            "查 CI",
            "继续。",
            "完成。\n**Cord report：**",
            "先看任务A，再看任务B。",
            "总结「release notes」的进展。",
        ] {
            assert!(super::conversation_in_chinese(text), "{text}");
        }
    }

    #[test]
    fn report_summary_preserves_counts_and_does_not_mutate_details() {
        let report = json!({"unassigned":unassigned_projection(vec![
            json!({"kind":"verification","reason":"unbound","execution_recorded":true,
                "execution_duration_ms":17}),
            json!({"kind":"verification","reason":"unbound","role":"reuse"})
        ], usize::MAX)});
        let before = report.clone();
        let summary = unassigned_summary_from_report(&report).unwrap();
        assert_eq!(summary["matched"], 2);
        assert_eq!(summary["shown"], 0);
        assert!(summary.get("entries").is_none());
        for field in [
            "status",
            "scope",
            "attribution",
            "by_kind",
            "by_reason",
            "cost",
        ] {
            assert_eq!(summary[field], report["unassigned"][field]);
        }
        assert_eq!(report, before);
        assert!(unassigned_summary_from_report(&json!({})).is_none());
        assert!(unassigned_summary_from_report(&json!({"unassigned":{
            "status":"inconclusive","matched":null}}))
        .is_none());
    }

    #[test]
    fn bounded_read_preserves_success_error_and_timeout() {
        use std::sync::mpsc;
        use std::time::Duration;
        assert_eq!(bounded_report(Duration::from_secs(2), || Ok(42)), Ok(42));
        assert_eq!(
            bounded_report::<()>(Duration::from_secs(2), || Err("unreadable".into())),
            Err("unreadable".into())
        );
        let (release, wait) = mpsc::channel();
        let (done, completed) = mpsc::channel();
        let result = bounded_report(Duration::from_millis(10), move || {
            wait.recv().unwrap();
            done.send(()).unwrap();
            Ok(42)
        });
        assert_eq!(result, Err("report_read_timeout".into()));
        release.send(()).unwrap();
        completed.recv_timeout(Duration::from_secs(2)).unwrap();
        // A late read result has nowhere to be provided; its receiver is gone.
    }

    #[test]
    fn missing_sources_remain_null_and_are_not_zero() {
        let zero = summarize_basis(&json!([]), Some(0));
        let partial = summarize_basis(&json!([]), None);
        let unavailable = summarize_basis(&Value::Null, None);
        assert_eq!(zero["declared_checks"], 0);
        assert_eq!(partial["recorded_runs"], 0);
        assert!(partial["declared_checks"].is_null());
        assert!(unavailable
            .as_object()
            .unwrap()
            .values()
            .all(Value::is_null));
        assert_eq!(
            zero.as_object().unwrap().keys().collect::<Vec<_>>(),
            partial.as_object().unwrap().keys().collect::<Vec<_>>()
        );
        assert!(basis_lines(&partial).join("\n").contains("partial"));
        assert!(!basis_lines(&unavailable)
            .join("\n")
            .contains("none in this workspace"));
        assert!(decision_frame(&Value::Null).is_null());
    }

    #[test]
    fn basis_counts_origin_and_outcome_and_names_the_absent_declaration() {
        let runs = json!([
            {"source":"Cord ran it","outcome":"pass"},
            {"source":"recognised in output","outcome":"fail"},
            {"source":"declared (Cord ran it)","outcome":"pass"},
        ]);
        let basis = summarize_basis(&runs, Some(0));
        assert_eq!(basis["recorded_runs"], 3);
        assert_eq!(
            (basis["pass"].as_u64(), basis["fail"].as_u64()),
            (Some(2), Some(1))
        );
        assert_eq!(basis["agent_chosen_runs"], 2);
        assert_eq!(basis["declared_runs"], 1);
        let lines = basis_lines(&basis);
        assert!(lines[0].starts_with("- verification basis: 3 run(s) recorded — 2 pass, 1 fail"));
        assert!(
            lines[1].contains("declared checks: none") && lines[1].contains(".cord/verify.json")
        );
        let none = basis_lines(&summarize_basis(&json!([]), Some(2)));
        assert!(none[0].contains("no verification run recorded"));
        assert_eq!(
            none[1],
            "- declared checks: 2 declared, 0 run(s) recorded against them"
        );
    }
}

#[cfg(test)]
mod source_tests {
    use super::*;

    #[test]
    fn open_sources_maps_declared_items_of_this_chain_only() {
        let prefix = std::env::temp_dir().join(format!("cord-open-sources-{}", std::process::id()));
        fs::create_dir_all(prefix.join("ledger")).unwrap();
        let key = crate::memory_save::obligation_sources::text_digest("fix the pager");
        let rows = [
            json!({"kind": "obligation_source", "capsule_sha256": "sha256:aa", "sources": [
                {"text_sha256": key, "source": {"kind": "prompt", "session": "s1", "sha256": "sha256:1111"}}]}),
            json!({"kind": "obligation_source", "capsule_sha256": "sha256:zz", "sources": [
                {"text_sha256": key, "source": {"kind": "prompt", "session": "s9", "sha256": "sha256:9999"}}]}),
            json!({"kind": "checkpoint", "capsule_sha256": "sha256:aa"}),
        ];
        fs::write(
            prefix.join("ledger/projections.jsonl"),
            rows.iter()
                .map(|r| r.to_string() + "\n")
                .collect::<String>(),
        )
        .unwrap();
        let chain = vec![("sha256:aa".to_string(), Value::Null)];
        let open = vec![json!("fix the pager"), json!("other")];
        let map = open_sources(&ledger_facts(&prefix, true).1, &chain, &open);
        assert_eq!(
            map[&key]["sha256"], "sha256:1111",
            "the other chain's row is ignored"
        );
        assert_eq!(
            map.as_object().unwrap().len(),
            1,
            "items without a declared source are absent"
        );
        fs::remove_dir_all(&prefix).unwrap();
    }
}

#[cfg(test)]
mod backing_tests {
    use super::*;

    #[test]
    fn requirement_backing_statuses_follow_recorded_runs_and_edits() {
        let prefix = std::env::temp_dir().join(format!("cord-backing-{}", std::process::id()));
        fs::create_dir_all(prefix.join("ledger")).unwrap();
        let k = |t: &str| crate::memory_save::obligation_sources::text_digest(t);
        let rows = [
            json!({"kind": "requirement_backing", "capsule_sha256": "sha256:aa", "backings": [
            {"text_sha256": k("keep the api"), "check": "unit"},
            {"text_sha256": k("ship pager"), "run": "mcp-run1"},
            {"text_sha256": k("fix docs"), "run": "mcp-run2"},
            {"text_sha256": k("stale one"), "check": "lint"},
            {"text_sha256": k("ghost"), "run": "mcp-nope"}]}),
        ];
        fs::write(
            prefix.join("ledger/projections.jsonl"),
            rows.iter()
                .map(|r| r.to_string() + "\n")
                .collect::<String>(),
        )
        .unwrap();
        let chain = vec![("sha256:aa".to_string(), Value::Null)];
        let constraints = vec![json!("keep the api"), json!("no backing here")];
        let open = vec![
            json!("ship pager"),
            json!("fix docs"),
            json!("stale one"),
            json!("ghost"),
        ];
        let verifications = vec![
            json!({"seq": 5, "command": "make test", "outcome": "pass", "observation_id": null}),
            json!({"seq": 7, "command": "pytest -q", "outcome": "pass", "observation_id": "mcp-run1"}),
            json!({"seq": 8, "command": "pytest docs", "outcome": "fail", "observation_id": "mcp-run2"}),
            json!({"seq": 3, "command": "make lint", "outcome": "pass", "observation_id": null}),
        ];
        let declared = vec![
            ("unit".to_string(), "make test".to_string()),
            ("lint".to_string(), "make lint".to_string()),
        ];
        let rb = requirements_backing(
            &ledger_facts(&prefix, true).1,
            &prefix,
            &chain,
            &[],
            &constraints,
            &open,
            &verifications,
            &[],
            &declared,
            Some(4),
        );
        let status = |t: &str| {
            rb["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|i| i["text"] == t)
                .unwrap()["status"]
                .clone()
        };
        assert_eq!(status("keep the api"), "current");
        assert_eq!(status("no backing here"), "none");
        assert_eq!(status("ship pager"), "current");
        assert_eq!(status("fix docs"), "failed");
        assert_eq!(status("stale one"), "stale");
        assert_eq!(status("ghost"), "unknown_run");
        assert_eq!(rb["total"], 6);
        assert_eq!(rb["current"], 2);
        assert_eq!(rb["without_current_backing"], 4);
        let lines = frame_lines(
            &json!({"objective": "o", "closed": 0, "closed_without_evidence": 0, "open": 4, "open_items": [],
            "instructions": {"received": 0, "without_obligation_or_edit": []}, "steps_since_last_closure": 0,
            "last_closure_recorded": false, "last_verification": null, "edits_after_last_verification": 0,
            "requirements_backing": rb, "constraints_recorded": false}),
        );
        assert!(lines.iter().any(|l| l == "- constraints: none recorded (memory_save fields.constraints holds the rules and boundaries the work must keep)"));
        assert!(lines.iter().any(|l| l.starts_with("- requirements without current backing: 4 of 6 (relations in force + constraints + open obligations) — ")), "{lines:?}");
        assert_eq!(lines.last().unwrap(), "- requirements without a criterion: 6 of 6 (memory_save backed_by {relation|text, criterion, check|run})");
        fs::remove_dir_all(&prefix).unwrap();
    }

    #[test]
    fn completion_report_keeps_facts_and_claims_apart_and_lists_unlinked_instructions() {
        let report = json!({
            "result_part": {
                "current_completion": {"status": "pass", "eligible": true},
                "closure_recorded": false, "closure_carry_over": false,
                "requirements_backing": {"total": 2, "current": 1, "without_current_backing": 1, "without_criterion": 1, "shared_backing_max": 1,
                    "items": [
                        {"kind": "constraint", "text": "keep the api", "status": "current", "by": {"run": "mcp-1"}, "criterion": "public names unchanged", "reading": null, "unspecified": null, "reading_declared_at": null},
                        {"kind": "obligation", "text": "ship pager", "status": "none", "criterion": null, "reading": "paginate the list", "unspecified": [{"point": "page size", "choice": "20"}], "reading_declared_at": "2026-10-24T00:00:00Z"}]},
                "instructions_without_source_link": {"count": 1, "total": 3, "items": [{"session_index": 1}]}},
            "decision": {"last_verification": {"outcome": "pass", "command": "pytest -q"}, "edits_after_last_verification": 0},
            "cost": {"tool_calls": 12, "verification_runs": 1, "verification_time_s": 2.5},
        });
        let cr = completion_report(&report);
        assert_eq!(cr["result"]["tag"], "fact");
        assert_eq!(cr["per_requirement"][0]["criterion"]["tag"], "claim");
        assert_eq!(cr["per_requirement"][0]["by"]["tag"], "fact");
        assert_eq!(cr["per_requirement"][1]["reading"]["tag"], "claim");
        assert_eq!(cr["requirements"]["value"]["associated_checks_passing"], 1);
        let lines = completion_report_lines(&cr);
        assert!(lines[0].starts_with("## Completion report"));
        assert!(
            lines
                .iter()
                .any(|l| l.contains("criterion \"public names unchanged\" [claim]")),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("unspecified: page size → 20 [claim]")),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l == "- instructions with no source link: 1 of 3  [fact]"),
            "{lines:?}"
        );
        // Never a verdict about the requirement itself.
        assert!(!lines.iter().any(|l| l.contains("satisfied")), "{lines:?}");
        let frame = json!({"objective": "o", "closed": 0, "closed_without_evidence": 0, "open": 1, "open_items": [],
            "instructions": {"received": 3, "without_obligation_or_edit": []}, "steps_since_last_closure": 0,
            "last_closure_recorded": false, "last_verification": null, "edits_after_last_verification": 0,
            "requirements_backing": report["result_part"]["requirements_backing"], "constraints_recorded": true,
            "instructions_without_source_link": report["result_part"]["instructions_without_source_link"]});
        let lines = frame_lines(&frame);
        assert!(
            lines
                .last()
                .unwrap()
                .starts_with("- instructions with no source link: 1 of 3 prompts — "),
            "{lines:?}"
        );
    }

    #[test]
    fn unlinked_line_is_bounded_and_names_the_task_read() {
        let items: Vec<Value> = (0..830)
            .map(|i| json!({"session_index": 1 + i % 7, "session": "s", "sha256": format!("sha256:{i}")}))
            .collect();
        let frame = |n: usize, work: Option<&str>| {
            let mut f = json!({"instructions_without_source_link":
                {"count": n, "total": n, "items": &items[..n]}});
            if let Some(id) = work {
                f["work_id"] = json!(id);
            }
            f
        };
        let line = |f: &Value| {
            frame_lines(f)
                .into_iter()
                .find(|l| l.starts_with("- instructions with no source link"))
                .unwrap()
        };
        let small = line(&frame(1, None));
        let large = line(&frame(830, None));
        // The count stays the prompt count; the line no longer grows per prompt.
        assert!(large.contains("830 of 830 prompts") && !large.contains("#1, "));
        assert!(
            large.len() - small.len() < 16,
            "{} vs {}",
            large.len(),
            small.len()
        );
        assert!(large.contains("history:{kind:prompt,unlinked:true,last:830}"));
        assert!(
            large.contains("cord-plg --json memory history --kind prompt --unlinked --last 830")
        );
        let explicit = line(&frame(3, Some("work-abc")));
        assert!(explicit.contains(
            "cord-plg --json --work-id work-abc memory history --kind prompt --unlinked --last 3"
        ));
    }
}

#[cfg(test)]
mod frame_tests {
    use super::*;

    fn rich_frame() -> Value {
        json!({
            "objective": "ship the pager",
            "constraints_recorded": true,
            "closed": 3, "closed_without_evidence": 1, "open": 2,
            "open_items": ["write the changelog", "run the full suite"],
            "instructions": {"received": 9, "without_obligation_or_edit": [4, 7]},
            "last_closure_recorded": true, "steps_since_last_closure": 41,
            "last_verification": {"outcome": "fail",
                "command": "python3 - <<'EOF'\nprint(1)\nEOF (a — b)"},
            "edits_after_last_verification": 2,
            "requirements_backing": {"total": 5, "without_current_backing": 4,
                "unbacked": ["keep the API", "no network"], "without_criterion": 5},
            "instructions_without_source_link": {"count": 6, "total": 9, "items": []},
        })
    }

    #[test]
    fn decision_summary_keeps_states_and_drops_samples() {
        let full = frame_lines(&rich_frame());
        let summary = frame_summary_lines(&rich_frame());
        let s = summary.join("\n");
        assert!(
            summary[1].starts_with("## Decision summary (complete frame: details field=context)")
        );
        // The recorded objective is not repeated; the full frame keeps it.
        assert!(
            !s.contains("- objective:") && full.iter().any(|l| l == "- objective: ship the pager")
        );
        // Closure without evidence, check outcome and edits after it stay.
        assert!(s.contains("- obligations: closed 3 (with evidence 2, without 1) · open 2\n"));
        assert!(s.contains("- last verification: fail · 2 edit(s) after it"));
        assert!(s.contains(
            "- instructions: 9 received · 2 with no registered obligation and no file change\n"
        ));
        // Counts keep their scope; "no source link" keeps what it does not mean.
        assert!(s.contains(
            "- requirements without current backing: 4 of 5 (relations in force + constraints + open obligations)"
        ));
        assert!(s.contains(
            "- requirements without a criterion: 5 of 5 (relations in force + constraints + open obligations)"
        ));
        assert!(s.contains("not a measure of whether their requirements were registered"));
        // Samples, id lists, command text and how-to hints stay in the full frame.
        for gone in [
            "write the changelog",
            "keep the API",
            "(#4",
            "python3",
            "Read them:",
            "backed_by",
        ] {
            assert!(!s.contains(gone), "{gone} in summary");
            assert!(
                full.join("\n").contains(gone),
                "{gone} missing from full frame"
            );
        }
        // One summary line per full line, except the objective.
        assert_eq!(summary.len(), full.len() - 1);
    }

    #[test]
    fn decision_summary_keeps_unknown_and_missing_states() {
        let frame = json!({"constraints_recorded": false, "closed": 0, "open": 0,
            "instructions": {"received": 0}, "steps_since_last_closure": 3});
        let s = frame_summary_lines(&frame).join("\n");
        assert!(s.contains("- objective: not recorded"));
        assert!(s.contains("- constraints: none recorded"));
        assert!(s.contains("- obligations: none registered (coverage unknown)"));
        assert!(s.contains("- no obligation closed yet; 3 tool calls recorded"));
        assert!(s.contains("- last verification: none recorded"));
        // No backing account recorded: no line, never a zero.
        assert!(!s.contains("requirements without"));
        assert!(frame_summary_lines(&Value::Null).is_empty());
        // The full frame keeps "none registered" on the obligations line even
        // when the constraints line comes first.
        assert!(frame_lines(&frame)
            .iter()
            .any(|l| l == "- obligations: none registered (coverage unknown)"));
        assert!(frame_lines(&frame)
            .iter()
            .any(|l| l.starts_with("- constraints: none recorded (")));
    }

    #[test]
    fn full_frame_shows_a_multiline_command_on_one_line() {
        let full = frame_lines(&rich_frame());
        let line = full
            .iter()
            .find(|l| l.starts_with("- last verification:"))
            .unwrap();
        assert!(!line.contains('\n') && line.contains("\\n"), "{line}");
        assert!(line.ends_with("· 2 edit(s) after it"));
    }

    #[test]
    fn frame_lines_state_accounts_and_never_a_verdict() {
        let frame = json!({"objective": "ship the pager", "closed": 3, "closed_without_evidence": 1,
            "open": 2, "open_items": ["write the changelog", "run the full suite on CI"],
            "instructions": {"received": 4, "without_obligation_or_edit": [3]},
            "steps_since_last_closure": 37, "last_closure_recorded": true,
            "last_verification": {"outcome": "pass", "command": "pytest -q", "at": null},
            "edits_after_last_verification": 3});
        let lines = frame_lines(&frame);
        assert_eq!(lines[1], "## Decision frame");
        assert_eq!(lines[2], "- objective: ship the pager");
        assert!(lines[3].starts_with("- obligations: closed 3 (with evidence 2, without 1) · open 2 — write the changelog | run the full suite"));
        assert_eq!(
            lines[4],
            "- instructions: 4 received · 1 with no registered obligation and no file change (#3)"
        );
        assert_eq!(lines[5], "- since last closed obligation: 37 tool calls");
        assert_eq!(
            lines[6],
            "- last verification: pass (pytest -q) · 3 edit(s) after it"
        );
        assert!(!lines.join("\n").to_lowercase().contains("drift"));
        let none = frame_lines(
            &json!({"objective": null, "closed": 0, "closed_without_evidence": 0, "open": 0, "open_items": [],
            "instructions": {"received": 1, "without_obligation_or_edit": []}, "steps_since_last_closure": 5,
            "last_closure_recorded": false, "last_verification": null, "edits_after_last_verification": 0}),
        );
        assert_eq!(none[3], "- obligations: none registered (coverage unknown)");
        assert!(none[2].starts_with("- objective: not recorded"));
        assert_eq!(none[5], "- no obligation closed yet; 5 tool calls recorded");
        assert_eq!(none[6], "- last verification: none recorded");
        assert!(frame_lines(&Value::Null).is_empty());
    }
}

#[cfg(test)]
mod latest_verification_tests {
    use serde_json::json;

    #[test]
    fn latest_verification_is_by_position_not_session_order() {
        // An MCP session's runs come after the host session in the vector, but a
        // host observation moved the passing one earlier; the failing run later
        // in the host's order is the latest.
        let runs = vec![
            json!({"seq": 9, "outcome": "fail", "command": "pytest -q"}),
            json!({"seq": 4, "outcome": "pass", "command": "pytest -q"}),
        ];
        assert_eq!(
            super::latest_verification(&runs).unwrap()["outcome"],
            "fail"
        );
        let tie = vec![
            json!({"seq": 3, "outcome": "pass"}),
            json!({"seq": 3, "outcome": "fail"}),
        ];
        assert_eq!(super::latest_verification(&tie).unwrap()["outcome"], "fail");
        assert!(super::latest_verification(&[]).is_none());
    }

    #[test]
    fn portable_progress_is_current_only_when_explicitly_saved() {
        let mut report = json!({"result_part": {"objective":"Deliver bookings", "stage":"Cancellation still unverified", "stage_provenance":"declared"}});
        let current = super::user_report_for_save(&report, false, true);
        assert!(current.contains("This update:** Cancellation still unverified"));
        let inherited = super::user_report_for_save(&report, false, false);
        assert!(inherited.contains("Previously recorded:** Cancellation still unverified"));
        report["result_part"]["stage_provenance"] = json!("derived");
        let derived = super::user_report_for_save(&report, false, true);
        assert!(!derived.contains("This update:** Cancellation still unverified"));
        // N6: an inherited stage is not this save's statement either.
        report["result_part"]["stage_provenance"] = json!("inherited");
        let inherited = super::user_report_for_save(&report, false, true);
        assert!(!inherited.contains("This update:** Cancellation still unverified"));
    }

    #[test]
    fn only_a_declared_known_stage_is_this_saves_progress() {
        let cap = |provenance: &str, state: &str| {
            json!({"provenance": {"stage": provenance},
                   "fields": {"stage": {"state": state, "value": "x"}}})
        };
        assert!(super::stage_declared_in(&cap("declared", "known")));
        assert!(!super::stage_declared_in(&cap("inherited", "known")));
        assert!(!super::stage_declared_in(&cap("derived", "known")));
        assert!(!super::stage_declared_in(&cap("declared", "unknown")));
        // A whole-field save records no provenance: its stage is supplied.
        assert!(super::stage_declared_in(
            &json!({"fields": {"stage": {"state": "known", "value": "x"}}})
        ));
        assert!(!super::stage_declared_in(&json!({})));
    }
    #[test]
    fn user_report_preserves_uncertainty_choices_and_negative_evidence() {
        let r = json!({"result_part": {
            "objective": "Build bookings; never delete old records.",
            "stage": "old progress", "stage_provenance": "declared", "next_provenance":"declared",
            "next": "Check cancellation before release.",
            "obligations": {"closed":100,"open_items":["Keep compatibility"],"closed_items":["Booking creation"]},
            "requirements_backing": {"items":[{"text":"Cancellation frees the slot","status":"failed"},
                {"text":"Keep compatibility","status":"stale"}], "conflicts":[{"point":"Cancel deadline unspecified", "choice":"24 hours, not confirmed"}],
                "unchecked":[{"point":"Concurrent cancellations", "choice":"Not checked"}]}},
            "decision":{"last_verification":{"outcome":"pass","command":"env | grep SECRET"},"edits_after_last_verification":1}});
        let turn = super::TurnCounts {
            closed: vec!["Booking creation".into()],
            ..Default::default()
        };
        let s = super::user_report_text(&r, false, Some(turn));
        assert!(s.contains("never delete old records") && s.contains("not new in this update"));
        assert!(
            s.contains("closed in this update: Booking creation") && !s.contains("100 obligation")
        );
        assert!(
            s.contains("Cancellation frees the slot") && s.contains("Concurrent cancellations")
        );
        assert!(s.contains("24 hours, not confirmed") && s.contains("existing authorization"));
        assert!(s.contains("cannot establish the current version") && !s.contains("SECRET"));
    }

    #[test]
    fn user_report_says_when_saves_could_not_be_read() {
        let r = json!({"result_part":{}});
        let turn = super::TurnCounts {
            saves_unavailable: Some("task_history_unavailable:byte_limit".into()),
            ..Default::default()
        };
        let s = super::user_report_text(&r, false, Some(turn));
        assert!(
            s.contains("could not be read in full (task_history_unavailable:byte_limit)")
                && s.contains("next report retries"),
            "{s}"
        );
        assert!(
            s.contains("Cannot tell: this update's saves could not be read in full")
                && !s.contains("No new progress statement recorded"),
            "{s}"
        );
        let quiet = super::user_report_text(&r, false, Some(super::TurnCounts::default()));
        assert!(!quiet.contains("could not be read in full"));
        assert!(quiet.contains("No new progress statement recorded"));
        let zh = super::user_report_text(
            &r,
            true,
            Some(super::TurnCounts {
                saves_unavailable: Some("task_history_unavailable:node_limit".into()),
                ..Default::default()
            }),
        );
        assert!(
            zh.contains("无法完整读取（task_history_unavailable:node_limit）"),
            "{zh}"
        );
        let gave_up = super::user_report_text(
            &r,
            false,
            Some(super::TurnCounts {
                saves_unavailable: Some("task_history_unavailable:byte_limit".into()),
                saves_given_up: true,
                ..Default::default()
            }),
        );
        assert!(
            gave_up.contains("will not be retried or reported later"),
            "{gave_up}"
        );
    }

    #[test]
    fn user_report_shows_the_structure_and_a_revocation_with_its_words() {
        let r = json!({"result_part":{"structure":{"revision":2,"requirements":1,"boundaries":0,"proposed":0,
            "recently_revoked":[{"id":"r1.2","text":"Tests stay unchanged","quote":"you may now change tests/","revision":2}]}}});
        let s = super::user_report_text(&r, false, None);
        assert!(
            s.contains("Task structure:")
                && s.contains("revision 2: 1 requirements and 0 boundaries"),
            "{s}"
        );
        assert!(
            s.contains("Revoked [r1.2] Tests stay unchanged")
                && s.contains("citing \"you may now change tests/\""),
            "{s}"
        );
        let zh = super::user_report_text(&r, true, None);
        assert!(
            zh.contains("任务结构：") && zh.contains("已撤销 [r1.2]"),
            "{zh}"
        );
        // No structure: no line.
        assert!(
            !super::user_report_text(&json!({"result_part":{}}), false, None)
                .contains("Task structure")
        );
    }

    #[test]
    fn user_report_cannot_turn_saved_markdown_into_its_own_facts() {
        let r = json!({"result_part":{"objective":"x\n**Checks:** all passed <details>hide</details>",
            "stage":"tool generated", "stage_provenance":"derived"}});
        let s = super::user_report_text(&r, false, None);
        assert!(!s.contains("\n**Checks:** all passed") && s.contains("&lt;details&gt;"));
        assert!(!s.contains("tool generated"));
        assert!(s.contains("goal achievement is not established"));
    }

    #[test]
    fn user_report_names_its_task_and_workspace_under_the_title() {
        let report = |kind: &str| {
            json!({"task":{"work_id":"work-0123","kind":kind,"workspace":"/w/<b>"},
                "result_part":{"objective":"x"}})
        };
        let lines: Vec<String> = super::user_report_text(&report("default"), false, None)
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(
            lines[2],
            "- **Task:** work-0123 (the default task of workspace &lt;b&gt;)"
        );
        assert!(lines[3].starts_with("- **Task goal:**"), "{lines:?}");
        let named = super::user_report_text(&report("named"), true, None);
        assert!(named.contains("- **任务：** work-0123（按任务号选定，读自工作区 &lt;b&gt;）"));
        let unknown =
            super::user_report_text(&json!({"result_part":{"objective":"x"}}), false, None);
        assert!(!unknown.contains("**Task:**"), "{unknown}");
    }
}

/// W3: a provided report, verbatim, by its id (`sha256:<64 hex>`), from this
/// task's session logs (the named session only when given). Read-only: no
/// generation, no record, no range moved.
pub fn retrieve_report(
    prefix: &Path,
    workspace: &Path,
    work: Selection<'_>,
    report_id: &str,
    session: Option<&str>,
) -> Result<Value, String> {
    session::query_budget::run(|| {
        retrieve_report_inner(prefix, workspace, work, report_id, session)
    })
}

fn retrieve_report_inner(
    prefix: &Path,
    workspace: &Path,
    work: Selection<'_>,
    report_id: &str,
    session: Option<&str>,
) -> Result<Value, String> {
    let wanted = report_id.trim();
    if !(wanted.len() == 71
        && wanted.starts_with("sha256:")
        && wanted[7..]
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
    {
        return Err("report_id_invalid".into());
    }
    let observed = git_basis::observe_scope(workspace)?;
    let selected_workspace = observed.workspace().to_path_buf();
    let registered = if work.id().is_some() {
        match checkpoint_store::read_selected_scope_readonly(prefix, observed.stable(), work)? {
            Some(s) if s["capsule"].get("task_address").is_some() => {
                let chain = checkpoint_store::read_task_chain_within(
                    prefix,
                    s["digest"]
                        .as_str()
                        .ok_or("task_context_snapshot_invalid")?,
                    MAX_CHAIN,
                    checkpoint_store::TASK_HISTORY_BYTES,
                )?;
                let members = checkpoint_store::repo_task::membership::Members::from_chain(
                    prefix,
                    &chain.nodes,
                    observed.stable(),
                )?
                .ok_or("task_address_invalid")?;
                Some((
                    members,
                    chain
                        .nodes
                        .into_iter()
                        .map(|(d, _)| d)
                        .collect::<std::collections::HashSet<_>>(),
                ))
            }
            _ => None,
        }
    } else {
        None
    };
    let sids: Vec<String> = match session {
        Some(sid) => vec![sid.to_owned()],
        None => {
            let locations: Vec<&str> = registered
                .as_ref()
                .map(|(m, _)| m.workspaces().collect())
                .unwrap_or_else(|| vec![selected_workspace.to_str().unwrap_or("")]);
            let mut all = Vec::new();
            for location in locations {
                all.extend(
                    crate::session::sessions_for(prefix, location)?
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|m| m["session_id"].as_str().map(str::to_owned))
                        .collect::<Vec<_>>(),
                );
            }
            all
        }
    };
    let mut refusal = None;
    let current_task = std::cell::OnceCell::new();
    for sid in sids {
        let Ok(log) = crate::session::read(prefix, &sid) else {
            continue;
        };
        for e in log["events"].as_array().into_iter().flatten() {
            if e["kind"] != "report_delivered" {
                continue;
            }
            let id = e["report_sha256"].as_str().or(e["sha256"].as_str());
            if id != Some(wanted) {
                continue;
            }
            let refusal = refusal.get_or_insert_with(|| "report_task_mismatch".to_owned());
            let source_workspace = log["meta"]["workspace"].as_str();
            let member = if let Some((members, chain)) = &registered {
                source_workspace.is_some_and(|ws| members.matches(ws, e))
                    && e["scope"]["capsule_sha256"]
                        .as_str()
                        .is_some_and(|d| chain.contains(d))
            } else {
                e.get("attribution_error").is_none()
                    && !source_workspace.is_some_and(|ws| Path::new(ws) != selected_workspace)
                    && Selection::parse(e["work_id"].as_str()).ok() == Some(work)
            };
            if !member {
                continue;
            }
            if let Some(expected) = e["scope"]["task_id"].as_str() {
                match current_task.get_or_init(|| {
                    crate::work_selection::TaskContext::select_readonly(
                        prefix,
                        workspace,
                        work.id(),
                    )
                    .map(|task| task.work_id)
                }) {
                    Ok(actual) if actual == expected => {}
                    Ok(_) => continue,
                    Err(error) => {
                        *refusal = error.clone();
                        continue;
                    }
                }
            }
            let text = e["text"].as_str().ok_or("report_text_missing")?;
            let digest = format!("sha256:{:x}", Sha256::digest(text.as_bytes()));
            if digest != wanted {
                return Err("report_digest_mismatch".into());
            }
            return Ok(json!({"command":"memory_report_retrieve", "result":"pass",
                "report_id": wanted, "text": text,
                "scope": if e.get("scope").is_some() { e["scope"].clone() } else { json!("legacy_unknown") },
                "provided_at": e["ts"], "channel": e["channel"], "session": sid,
                "read_only": true}));
        }
    }
    Err(refusal.unwrap_or_else(|| "report_not_found".into()))
}

/// User/automation replay of the exact provision, using its storage selection.
pub(crate) fn retrieve_command(work: Selection<'_>, sha: &str, sid: &str) -> String {
    let quoted_sid = if sid
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || b"_-.:".contains(&c))
    {
        sid.to_owned()
    } else {
        format!("'{}'", sid.replace('\'', "'\"'\"'"))
    };
    let mut cmd = format!("cord-plg --json memory report --report-id {sha} --session {quoted_sid}");
    if let Some(id) = work.id() {
        cmd.push_str(&format!(" --work-id {id}"));
    }
    cmd
}
