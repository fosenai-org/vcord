//! cord-experience/v1 (local mode): one line per recorded session — what the
//! world answered and what it cost (docs/contracts/experience-v1.md and its
//! JSON Schema).
//!
//! Reads only this prefix's session logs. A step is a verification exactly when
//! the hooks would call it one: the same `derive::classify` over the same
//! verifier rules (the grammar, plus a workspace's declared commands when
//! verify tiers are on). Nothing is guessed from command names. Cord states
//! facts; it never scores.
use crate::{derive, rules, session};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

const EDIT: [&str; 4] = ["Edit", "Write", "MultiEdit", "NotebookEdit"];
const READ: [&str; 6] = ["Read", "Grep", "Glob", "LS", "WebSearch", "WebFetch"];
// The names a host has listed this server under: the current one and the two before the rename.
const REGISTERED_AS: [&str; 3] = ["mcp__vcord__", "mcp__cord-memory__", "mcp__cord_memory__"];

fn h16(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))[..16].to_owned()
}

/// Keep exact time until display; never add rounded session seconds.
pub(crate) fn sum_milliseconds(mut durations: impl Iterator<Item = u64>) -> Result<u64, String> {
    durations.try_fold(0u64, |total, ms| {
        total
            .checked_add(ms)
            .ok_or_else(|| "duration_total_overflow".into())
    })
}

/// Nearest tenth of a second, with half-tenths rounded up, without `ms + 50`.
pub(crate) fn display_seconds(ms: u64) -> f64 {
    (ms / 100 + u64::from(ms % 100 >= 50)) as f64 / 10.0
}

/// Seconds since the epoch for the `YYYY-MM-DDTHH:MM:SSZ` timestamps Cord writes.
pub(crate) fn seconds(ts: &str) -> Option<i64> {
    let b = ts.as_bytes();
    if b.len() != 20 || b[4] != b'-' || b[10] != b'T' || b[19] != b'Z' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| ts.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let (hh, mm, ss) = (n(11..13)?, n(14..16)?, n(17..19)?);
    // Days from civil (Howard Hinnant), proleptic Gregorian.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hh * 3_600 + mm * 60 + ss)
}

/// The inverse of `seconds`.
pub(crate) fn iso(t: i64) -> String {
    let days = t.div_euclid(86_400);
    let rem = t.rem_euclid(86_400);
    // Civil from days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Edit,
    Verification,
    Command,
    Read,
    Other,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Edit => "edit",
            Kind::Verification => "verification",
            Kind::Command => "command",
            Kind::Read => "read",
            Kind::Other => "other",
        }
    }
}

struct Verif {
    command: String,
    pass: bool,
    ms: u64,
    redundant: bool,
    possibly: bool,
}

/// One trajectory from one session, or `None` when it has no tool steps.
pub(crate) fn trajectory(
    meta: &Map<String, Value>,
    events: &[Value],
    rules: &[derive::Rule],
    with_text: bool,
) -> Result<Option<(Vec<Value>, Value, Value)>, String> {
    trajectory_classified(meta, events, rules, with_text, None)
}

pub(crate) fn trajectory_classified(
    meta: &Map<String, Value>,
    events: &[Value],
    rules: &[derive::Rule],
    with_text: bool,
    classifications: Option<&[Value]>,
) -> Result<Option<(Vec<Value>, Value, Value)>, String> {
    if classifications.is_some_and(|c| c.len() != events.len()) {
        return Err("report_classification_coverage_mismatch".into());
    }
    let _timing = crate::timing::span("experience.trajectory");
    let started = meta
        .get("started")
        .and_then(Value::as_str)
        .and_then(seconds)
        .or_else(|| events.first()?.get("ts")?.as_str().and_then(seconds));
    let mut steps = Vec::new();
    let mut strict: HashSet<String> = HashSet::new();
    let mut loose: HashSet<String> = HashSet::new();
    let mut verifs: Vec<Verif> = Vec::new();
    for (index, ev) in events.iter().enumerate() {
        if ev.get("kind").and_then(Value::as_str) != Some("tool") {
            continue;
        }
        let name = ev.get("name").and_then(Value::as_str).unwrap_or("");
        let verification = match classifications {
            Some(c) => c[index].clone(),
            None => derive::classify(ev, rules)?,
        };
        let command = ev
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        let kind = if !verification.is_null() {
            Kind::Verification
        } else if crate::verification_events::is_unassigned(ev) {
            Kind::Read
        } else if EDIT.contains(&name) {
            Kind::Edit
        } else if !command.is_empty() {
            Kind::Command
        } else if READ.contains(&name)
            || REGISTERED_AS.iter().any(|server| name.starts_with(server))
        {
            Kind::Read
        } else {
            Kind::Other
        };
        let t = ev.get("ts").and_then(Value::as_str).and_then(seconds);
        let mut step = Map::new();
        step.insert(
            "t".into(),
            match (t, started) {
                (Some(t), Some(s)) => json!(t - s),
                _ => Value::Null,
            },
        );
        step.insert("tool".into(), json!(name));
        step.insert("kind".into(), json!(kind.name()));
        if let Some(files) = ev.get("files").and_then(Value::as_array) {
            step.insert("files".into(), json!(files.len()));
        }
        if !command.is_empty() {
            step.insert(
                "command".into(),
                json!(if with_text {
                    command.clone()
                } else {
                    format!("cmd:{}", h16(&command))
                }),
            );
            step.insert(
                "exit_code".into(),
                ev.get("exit_code").cloned().unwrap_or(Value::Null),
            );
            step.insert(
                "output_sha256".into(),
                ev.get("output_sha256").cloned().unwrap_or(Value::Null),
            );
        }
        let status = crate::event::duration_status(ev);
        let ms = ev.get("duration_ms").and_then(Value::as_u64);
        if !command.is_empty() {
            step.insert("duration_status".into(), json!(status));
            if let Some(id) = ev.get("background_task_id") {
                step.insert("background_task_id".into(), id.clone());
            }
        }
        if let Some(ms) = ms {
            step.insert("duration_ms".into(), json!(ms));
        }
        match kind {
            Kind::Verification => {
                let pass = verification["outcome"] == "pass";
                // Redundant (lower bound): the same command already verified and
                // nothing but reads or verifications since. Possibly redundant
                // (upper bound): no edit tool since; a shell command may still
                // have written files.
                let redundant = strict.contains(&command);
                let possibly = loose.contains(&command);
                step.insert(
                    "verification".into(),
                    json!({"outcome": verification["outcome"],
                           "by": if ev.get("verified_by").and_then(Value::as_str) == Some("cord") {"cord"} else {"grammar"},
                           "rule": verification["rule"]}),
                );
                step.insert("redundant".into(), json!(redundant));
                step.insert("possibly_redundant".into(), json!(possibly));
                strict.insert(command.clone());
                loose.insert(command.clone());
                verifs.push(Verif {
                    command,
                    pass,
                    ms: ms.filter(|_| status == "complete").unwrap_or(0),
                    redundant,
                    possibly,
                });
            }
            Kind::Edit => {
                strict.clear();
                loose.clear();
            }
            Kind::Command | Kind::Other => strict.clear(),
            Kind::Read => {}
        }
        steps.push(Value::Object(step));
    }
    if steps.is_empty() {
        return Ok(None);
    }
    let fail_to_pass = verifs.iter().enumerate().any(|(i, v)| {
        !v.pass
            && verifs[i + 1..]
                .iter()
                .any(|later| later.pass && later.command == v.command)
    });
    let ended = meta.get("ended").and_then(Value::as_str).and_then(seconds);
    let wall = match (ended, started) {
        (Some(e), Some(s)) => json!(e - s),
        _ => steps.last().map(|s| s["t"].clone()).unwrap_or(Value::Null),
    };
    let secs = |f: &dyn Fn(&Verif) -> bool| -> Result<f64, String> {
        sum_milliseconds(verifs.iter().filter(|v| f(v)).map(|v| v.ms)).map(display_seconds)
    };
    let outcome = json!({
        "verifications": verifs.len(),
        "final_verification": match verifs.last() { Some(v) if v.pass => "pass", Some(_) => "fail", None => "none" },
        "fail_to_pass": fail_to_pass,
        "external": null,
    });
    let mut cost = json!({
        "wall_s": wall,
        "tool_calls": steps.len(),
        "verification_runs": verifs.len(),
        "verification_time_s": secs(&|_| true)?,
        "redundant_verifications": verifs.iter().filter(|v| v.redundant).count(),
        "redundant_time_s": secs(&|v| v.redundant)?,
        "possibly_redundant_verifications": verifs.iter().filter(|v| v.possibly).count(),
        "possibly_redundant_time_s": secs(&|v| v.possibly)?,
        "tokens": null,
    });
    // Classification partitions cost, but only complete durations enter its
    // complete subtotal. Preserve partial return time separately, including old
    // events whose raw number cannot establish a complete execution.
    for (kind, field) in [
        ("verification", "verification"),
        ("command", "unclassified_command"),
    ] {
        let selected: Vec<_> = steps.iter().filter(|s| s["kind"] == kind).collect();
        for status in ["complete", "partial", "unknown"] {
            let matching: Vec<_> = selected
                .iter()
                .filter(|s| s["duration_status"] == status)
                .collect();
            cost[format!("{field}_{status}_time_ms")] =
                if status == "unknown" && !matching.is_empty() {
                    Value::Null // Raw numbers remain in steps; no unknown total is manufactured.
                } else {
                    json!(sum_milliseconds(
                        matching.iter().filter_map(|s| s["duration_ms"].as_u64())
                    )?)
                };
            cost[format!("{field}_{status}_calls")] = json!(matching.len());
        }
        cost[format!("{field}_time_ms")] = cost[format!("{field}_complete_time_ms")].clone();
        let incomplete = selected
            .iter()
            .filter(|s| s["duration_status"] != "complete")
            .count();
        let unknown_key = if kind == "verification" {
            "verification_unknown_time_runs"
        } else {
            "unclassified_command_unknown_time_calls"
        };
        cost[unknown_key] = json!(incomplete);
        if kind == "command" {
            cost["unclassified_command_calls"] = json!(selected.len());
        }
    }
    cost["timing_scope"] = json!(
        "complete subtotals only; partial/unknown raw times are separate, not full test time"
    );
    Ok(Some((steps, outcome, cost)))
}

/// Resolve only the observation's own native facts. Missing work ids on both
/// sides retain legacy session cost, not task attribution or completion proof.
pub(crate) fn resolve_cost_observation(
    prefix: &Path,
    workspace: &str,
    observation: &Value,
) -> Result<Value, String> {
    resolve_cost_observation_with_members(prefix, workspace, observation, None)
}

fn resolve_cost_observation_with_members(
    prefix: &Path,
    workspace: &str,
    observation: &Value,
    members: Option<&crate::checkpoint_store::repo_task::membership::Members>,
) -> Result<Value, String> {
    if observation["kind"] != "verification_observation"
        || observation.get("attribution_error").is_some()
        || observation["attribution"] == "unassigned"
    {
        return Err("verification cost observation is not attributable".into());
    }
    let native = crate::verification_events::resolve(
        prefix,
        workspace,
        &observation["verification_receipt"],
    )?;
    if crate::work_selection::Selection::from_value(observation)?
        != crate::work_selection::Selection::from_value(&native)?
        && !members.is_some_and(|m| m.original_default_observation(workspace, observation, &native))
    {
        return Err("verification cost work mismatch".into());
    }
    Ok(native)
}

/// Shared observation normalization: a receipt, its repeated host references,
/// and cache reads never become multiple paid executions.
#[derive(Default)]
struct CostProjection<'a> {
    members: Option<&'a crate::checkpoint_store::repo_task::membership::Members>,
    events: Vec<Value>,
    executions: Vec<Value>,
    seen: HashSet<String>,
    reuses: HashSet<String>,
    unresolved: usize,
    unresolved_facts: Vec<Value>,
}
impl CostProjection<'_> {
    fn push(
        &mut self,
        prefix: &Path,
        workspace: &str,
        event: &Value,
        strict: bool,
    ) -> Result<(), String> {
        let observation = event["kind"] == "verification_observation";
        let mut native = if observation {
            match resolve_cost_observation_with_members(prefix, workspace, event, self.members) {
                Ok(native) => native,
                Err(error) if strict => return Err(error),
                Err(error) => {
                    self.unresolved += 1;
                    // The host event is immutable; its referenced facts need
                    // not remain available. Keep this read-time explanation
                    // only in the projection, never in another journal.
                    self.unresolved_facts.push(json!({
                        "reference": event["verification_receipt"], "reason": error,
                        "attribution": event["attribution"],
                        "attribution_error": event["attribution_error"]
                    }));
                    self.events.push(
                        json!({"kind":"tool", "name":"mcp__cord-memory__verify", "ts":event["ts"]}),
                    );
                    return Ok(());
                }
            }
        } else {
            event.clone()
        };
        if crate::verification_events::is_native(&native) {
            let provenance = &native["cord_verification"];
            if crate::verification_events::is_execution(&native) {
                if !self
                    .seen
                    .insert(provenance["execution_id"].as_str().unwrap().into())
                {
                    return Ok(());
                }
                self.executions.push(native.clone());
            } else {
                if strict && !provenance["execution_ref"].is_null() {
                    let original = crate::verification_events::read_reference(
                        prefix,
                        workspace,
                        &provenance["execution_ref"],
                    )?;
                    if !crate::verification_events::is_execution(&original)
                        || original["cord_verification"]["execution_id"]
                            != provenance["execution_id"]
                    {
                        return Err("verification reuse origin differs".into());
                    }
                }
                let id = provenance["observation_id"]
                    .as_str()
                    .ok_or("verification observation missing")?;
                if !self.reuses.insert(id.into()) {
                    return Ok(());
                }
                native.as_object_mut().unwrap().remove("command");
            }
        }
        if observation {
            native["ts"] = event["ts"].clone();
        }
        self.events.push(native);
        Ok(())
    }
}

/// Cost of one live host session, using the export's computation. Resolve only
/// native references actually observed here; never copy them into the journal.
pub(crate) fn session_cost(
    prefix: &Path,
    sid: &str,
    rules: &[derive::Rule],
) -> Result<Option<Value>, String> {
    let _timing = crate::timing::span("experience.session_cost");
    let s = session::read(prefix, sid)?;
    let Some(meta) = s["meta"].as_object() else {
        return Ok(None);
    };
    let events = s["events"].as_array().cloned().unwrap_or_default();
    let started = meta
        .get("started")
        .and_then(Value::as_str)
        .and_then(seconds)
        .or_else(|| events.first()?.get("ts")?.as_str().and_then(seconds));
    let mut projection = CostProjection::default();
    for event in &events {
        projection.push(
            prefix,
            meta.get("workspace").and_then(Value::as_str).unwrap_or(""),
            event,
            false,
        )?;
    }
    Ok(
        trajectory(meta, &projection.events, rules, false)?.map(|(steps, _, mut cost)| {
            cost["started"] = json!(started);
            cost["unresolved_verification_observations"] = json!(projection.unresolved);
            cost["verification_reuses"] = json!(projection.reuses.len());
            // Identify exceptional facts, not their cardinality. A reference
            // can recover while another becomes unreadable at the same count.
            // Include incomplete steps after current-rule classification too.
            let incomplete: Vec<_> = steps
                .iter()
                .enumerate()
                .filter(|(_, s)| {
                    matches!(s["kind"].as_str(), Some("verification" | "command"))
                        && s["duration_status"] != "complete"
                })
                .collect();
            let facts = json!({"unresolved": projection.unresolved_facts,
                "incomplete": incomplete});
            cost["exceptional_facts_sha256"] = json!(format!(
                "{:x}",
                Sha256::digest(facts.to_string().as_bytes())
            ));
            cost
        }),
    )
}

/// Write every recorded session of `prefix` to `out` (which must not exist).
pub fn export(prefix: &Path, out: &Path, with_text: bool, now: &str) -> Result<Value, String> {
    let root = prefix.join("sessions");
    let mut names: Vec<String> = match fs::read_dir(&root) {
        Ok(entries) => entries
            .filter_map(|e| e.ok())
            .filter(|e| e.path().join("meta.json").is_file())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(format!("cannot read sessions: {e}")),
    };
    names.sort();
    let (_, rules_digest) = rules::load_rules_with_digest(prefix)?;
    let mut lines = Vec::new();
    for sid in names {
        let s = session::read(prefix, &sid)?;
        let Some(meta) = s["meta"].as_object() else {
            continue;
        };
        let workspace = meta.get("workspace").and_then(Value::as_str).unwrap_or("");
        // The hooks' own rules for this workspace (declared commands join them
        // when verify tiers are on).
        let rules = if workspace.is_empty() {
            rules::load_rules(prefix)?
        } else {
            rules::load_rules_for(prefix, Path::new(workspace), None)?.0
        };
        let events = s["events"].as_array().cloned().unwrap_or_default();
        let Some((steps, outcome, cost)) = trajectory(meta, &events, &rules, with_text)? else {
            continue;
        };
        lines.push(json!({
            "schema": "cord-experience/v1",
            "mode": "local",
            "trajectory_id": format!("tr:{}", h16(&format!("{sid}\0{workspace}"))),
            "source": {"host": meta.get("host"),
                       "workspace": if workspace.is_empty() { Value::Null } else { json!(format!("ws:{}", h16(workspace))) },
                       "started": meta.get("started"), "ended": meta.get("ended"),
                       "end_kind": meta.get("end_kind")},
            "steps": steps, "outcome": outcome, "cost": cost,
            "provenance": {"exporter": "cord-plg", "rules_sha256": rules_digest,
                           "redaction": if with_text { "with-text" } else { "default" },
                           "exported": now},
        }));
    }
    write_export(out, &lines, with_text)
}

fn write_export(out: &Path, lines: &[Value], with_text: bool) -> Result<Value, String> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(out)
        .map_err(|e| format!("export_target_unavailable: {e}"))?;
    for line in lines {
        writeln!(file, "{line}").map_err(|e| format!("export_write_failed: {e}"))?;
    }
    file.sync_all()
        .map_err(|e| format!("export_write_failed: {e}"))?;
    Ok(
        json!({"command": "experience_export", "result": "pass", "path": out,
              "trajectories": lines.len(),
              "redaction": if with_text { "with-text" } else { "default" }}),
    )
}

/// One explicit task, across its attributed sessions. Parent/child costs remain
/// separate rows; a join edge does not duplicate the child's facts or cost.
pub fn export_for_work(
    prefix: &Path,
    workspace: &Path,
    work: crate::work_selection::Selection<'_>,
    out: &Path,
    with_text: bool,
    now: &str,
) -> Result<Value, String> {
    let id = work.id().ok_or("explicit work_id required")?;
    let (window, report) = crate::task_report::report_with_window(prefix, workspace, work)?;
    let scope = crate::git_basis::observe_scope(workspace)?;
    let current =
        crate::checkpoint_store::read_selected_for_scope_for_work(prefix, scope.stable(), work)?;
    if current.as_ref().map(|c| &c["digest"]) != Some(&json!(window.head_digest)) {
        return Err("task_changed_during_export".into());
    }
    let world = scope.workspace().to_string_lossy().into_owned();
    let (rules, _) = rules::load_rules_for(prefix, workspace, None)?;
    let (_, rules_digest) = rules::load_rules_with_digest(prefix)?;
    let members = crate::checkpoint_store::repo_task::membership::Members::from_chain(
        prefix,
        &window.chain,
        scope.stable(),
    )?;
    let mut projected = CostProjection {
        members: members.as_ref(),
        ..Default::default()
    };
    let mut segments = Vec::new();
    for (_, sid, meta, events) in &window.sessions {
        // The strict task window already proves each source's membership.
        // A receipt remains bound to that source's actual location, even when
        // this task is now being exported from another registered worktree.
        let source_world = meta["workspace"]
            .as_str()
            .ok_or("session workspace missing")?;
        let mut refs = Vec::new();
        let mut local = CostProjection {
            members: members.as_ref(),
            ..Default::default()
        };
        for event in events {
            projected.push(prefix, source_world, event, true)?;
            local.push(prefix, source_world, event, true)?;
            let cv = if event["kind"] == "verification_observation" {
                event["verification_receipt"]["recording"].clone()
            } else {
                event["cord_verification"].clone()
            };
            refs.push(json!({"sha256":crate::verification_events::digest(event),
                "kind":event["kind"], "observation_id":cv["observation_id"], "execution_id":cv["execution_id"]}));
        }
        let steps = trajectory(
            meta.as_object().ok_or("session metadata missing")?,
            &local.events,
            &rules,
            with_text,
        )?
        .map(|(steps, _, _)| steps)
        .unwrap_or_default();
        let mut segment =
            json!({"session_id":format!("ss:{}", h16(sid)), "event_refs":refs, "steps":steps});
        if with_text {
            segment["content"] = json!(events);
        }
        segments.push(segment);
    }
    let (outcome, cost) = match trajectory(&Map::new(), &projected.events, &rules, with_text)? {
        Some((_, outcome, mut cost)) => {
            cost["wall_s"] = Value::Null;
            (outcome, cost)
        }
        None => (Value::Null, Value::Null),
    };
    let origin = &window.chain.last().ok_or("capsule_lineage_invalid")?.1["lineage"];
    if matches!(origin["kind"].as_str(), Some("resume" | "join")) {
        return Err("task_lineage_incomplete".into());
    }
    let parent = if origin["kind"] == "fork" {
        let cap = crate::checkpoint_store::read_verified_digest(
            prefix,
            origin["parent_capsule_sha256"]
                .as_str()
                .ok_or("capsule_lineage_invalid")?,
        )?;
        cap["work_id"].clone()
    } else {
        Value::Null
    };
    let executions: Vec<_> = projected.executions.iter().map(|event| json!({
        "execution_id":event["cord_verification"]["execution_id"], "event_sha256":crate::verification_events::digest(event),
        "exit_code":event["exit_code"], "duration_ms":event["duration_ms"],
        "duration_status":crate::event::duration_status(event), "result":event["result"],
        "cancelled":event["cancelled"], "output_sha256":event["output_sha256"]})).collect();
    // C1: the agent's declarations of this chain (obligation sources, backings,
    // interpretations) ride along so a consumer can rebuild the requirement
    // statuses of the completion report from the export alone.
    let declarations = declarations_of(prefix, &window.chain);
    let mut row = json!({"schema":"cord-experience/task-v1", "mode":"task", "trajectory_id":format!("task:{id}"),
        "task":{"work_id":id,"world":format!("ws:{}",h16(&world)), "capsule_sha256":window.head_digest,
            "parent_work_id":parent,"joined_children":report["work"]["joined_children"],
            "closure_recorded":report["result_part"]["closure_recorded"],
            "current_completion":report["result_part"]["current_completion"],
            "open_obligations":report["result_part"]["obligations"]["open"]},
        "segments":segments,"executions":executions,"outcome":outcome,"cost":cost,
        "declarations":declarations,
        "requirements":requirements_projection(&report["result_part"]["requirements_backing"]),
        "unassigned":{"scope":"world","count":report["unassigned"]["matched"]},
        "provenance":{"exporter":"cord-plg","rules_sha256":rules_digest,
            "redaction":if with_text {"with-text"} else {"default"},"exported":now}});
    if with_text {
        row["managed_execution"] = report["managed_execution"].clone();
    }
    write_export(out, &[row], with_text)
}

/// C1: the requirement statuses of the task report, without free text: the
/// consumer rebuilds each backing from `declarations` and checks every status
/// against the declared check/run and the exported executions.
fn requirements_projection(rb: &Value) -> Value {
    let items: Vec<Value> = rb["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|i| {
            json!({
        "kind": i["kind"], "text_sha256": i["text_sha256"], "status": i["status"], "by": i["by"],
        "has_criterion": !i["criterion"].is_null()})
        })
        .collect();
    json!({"total": rb["total"], "current": rb["current"],
        "without_current_backing": rb["without_current_backing"], "without_criterion": rb["without_criterion"], "items": items})
}

/// Ledger declaration rows of a capsule chain, in ledger order: the kinds the
/// completion report reads (`obligation_source`, `requirement_backing`,
/// `requirement_interpretation`). Rows are copied as recorded.
pub(crate) fn declarations_of(prefix: &Path, chain: &[(String, Value)]) -> Vec<Value> {
    use std::io::BufRead;
    let digests: std::collections::HashSet<&str> = chain.iter().map(|(d, _)| d.as_str()).collect();
    let mut out = Vec::new();
    if let Ok(file) = std::fs::File::open(prefix.join("ledger").join("projections.jsonl")) {
        for line in std::io::BufReader::new(file).lines().map_while(Result::ok) {
            let Ok(row) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let kind = row["kind"].as_str().unwrap_or("");
            if matches!(
                kind,
                "obligation_source" | "requirement_backing" | "requirement_interpretation"
            ) && row["capsule_sha256"]
                .as_str()
                .is_some_and(|d| digests.contains(d))
            {
                out.push(row);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> Vec<derive::Rule> {
        derive::load_rules(
            &json!({"rules": [{"id": "go", "report": "^(ok|FAIL)\\s", "summary": "^(ok.*)$"}]}),
        )
        .unwrap()
    }

    fn tool(ts: &str, name: &str, extra: Value) -> Value {
        let mut ev = json!({"kind": "tool", "ts": ts, "name": name});
        ev.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        ev
    }

    #[test]
    fn the_three_registered_names_read_and_another_server_does_not() {
        let events: Vec<_> = [
            "mcp__vcord__memory_start",
            "mcp__cord-memory__memory_start",
            "mcp__cord_memory__memory_start",
            "mcp__vcordx__memory_start",
            "mcp__other__memory_start",
        ]
        .into_iter()
        .map(|name| tool("2026-10-01T00:00:01Z", name, json!({})))
        .collect();
        let (steps, _, _) = trajectory(&Map::new(), &events, &rules(), true)
            .unwrap()
            .unwrap();
        let kinds: Vec<_> = steps
            .iter()
            .map(|step| step["kind"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["read", "read", "read", "other", "other"]);
    }

    #[test]
    fn millisecond_totals_round_only_at_display_and_reject_overflow() {
        for (ms, seconds) in [
            (0, 0.0),
            (49, 0.0),
            (50, 0.1),
            (51, 0.1),
            (31449, 31.4),
            (31450, 31.5),
            (31451, 31.5),
        ] {
            assert_eq!(display_seconds(ms), seconds);
        }
        assert!(display_seconds(u64::MAX).is_finite());
        assert_eq!(sum_milliseconds([u64::MAX, 0].into_iter()), Ok(u64::MAX));
        assert_eq!(
            sum_milliseconds([u64::MAX, 1].into_iter()),
            Err("duration_total_overflow".into())
        );
        let events: Vec<_> = [11152, 11227, 9071]
            .into_iter()
            .map(|ms| {
                tool(
                    "2026-10-01T00:00:01Z",
                    "Bash",
                    json!({"command":"go test ./...", "exit_code":0,
            "output_tail":"ok pkg", "duration_ms":ms, "duration_status":"complete"}),
                )
            })
            .collect();
        for ordered in [events.clone(), events.into_iter().rev().collect()] {
            let (_, _, cost) = trajectory(&Map::new(), &ordered, &rules(), true)
                .unwrap()
                .unwrap();
            assert_eq!(cost["verification_time_ms"], 31450);
            assert_eq!(cost["verification_time_s"], 31.5);
        }
        for output in ["ok pkg", "not a verification"] {
            let events: Vec<_> = [u64::MAX, 1]
                .into_iter()
                .map(|ms| {
                    tool(
                        "2026-10-01T00:00:01Z",
                        "Bash",
                        json!({"command":"go test ./...", "exit_code":0,
                "output_tail":output, "duration_ms":ms, "duration_status":"complete"}),
                    )
                })
                .collect();
            assert_eq!(
                trajectory(&Map::new(), &events, &rules(), true).unwrap_err(),
                "duration_total_overflow"
            );
        }
    }

    struct CostSession(std::path::PathBuf);
    impl CostSession {
        fn new() -> Self {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path =
                std::env::temp_dir().join(format!("cord-cost-{}-{nonce}", std::process::id()));
            fs::create_dir(&path).unwrap();
            let result = Self(path.canonicalize().unwrap());
            fs::create_dir(result.0.join("world")).unwrap();
            session::open(
                &result.0,
                "host",
                result.world().to_str().unwrap(),
                "claude-code",
                None,
                "2026-10-01T00:00:00Z",
            )
            .unwrap();
            result
        }
        fn world(&self) -> std::path::PathBuf {
            self.0.join("world")
        }
        fn record(&self, event: &Value) {
            session::record(&self.0, "host", event, "2026-10-01T00:00:10Z").unwrap();
        }
        fn native(&self, mut receipt: Value, work: Option<&str>, world: &Path) -> Value {
            crate::verification_events::record_for_work(
                &self.0,
                world,
                &mut receipt,
                "2026-10-01T00:00:01Z",
                crate::work_selection::Selection::parse(work).unwrap(),
            );
            assert_eq!(receipt["recording"]["status"], "recorded");
            receipt
        }
        fn cost(&self) -> Value {
            session_cost(&self.0, "host", &rules()).unwrap().unwrap()
        }
    }
    impl Drop for CostSession {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn receipt(ms: u64, code: i32) -> Value {
        json!({"command":"go test ./...", "exit_code":code, "duration_ms":ms,
            "result":if code == 0 {"pass"} else {"fail"}, "tier":"agent",
            "output_tail":if code == 0 {"ok pkg"} else {"FAIL pkg"},
            "output_sha256":"sha256:fixture", "ran_at":"2026-10-01T00:00:01Z"})
    }
    fn observation(receipt: &Value) -> Value {
        let mut event = json!({"kind":"verification_observation", "ts":"2026-10-01T00:00:10Z",
            "name":"mcp__cord-memory__verify", "verification_receipt":receipt});
        if let Some(id) = receipt["recording"].get("work_id") {
            event["work_id"] = id.clone();
        }
        event
    }

    #[test]
    fn session_cost_joins_only_observed_executions_and_preserves_raw_export() {
        let s = CostSession::new();
        let work = Some("work-11111111111111111111111111111111");
        let mut bash = tool(
            "2026-10-01T00:00:02Z",
            "Bash",
            json!({
            "command":"go test ./...", "exit_code":0, "output_tail":"ok pkg",
            "duration_ms":1000, "duration_status":"complete", "request_id":"post-tool:t1", "request_sha256":"sha256:same"}),
        );
        s.record(&bash);
        s.record(&bash); // Exact host retry stays one event.
        bash["request_id"] = json!("post-tool:t2");
        s.record(&bash); // Another genuine equal run must count.
        s.record(&tool(
            "2026-10-01T00:00:03Z",
            "Bash",
            json!({
            "command":"go test ./...", "exit_code":1, "output_tail":"FAIL pkg"}),
        ));
        let first = s.native(receipt(2000, 0), work, &s.world());
        s.record(&observation(&first));
        s.record(&observation(&first)); // A second reference is not a second execution.
        s.record(&observation(&s.native(receipt(500, 1), work, &s.world())));
        s.record(&observation(&s.native(receipt(2000, 0), work, &s.world())));
        let mut reused = first.clone();
        reused["reused"] = json!(true);
        let reused = s.native(reused, work, &s.world());
        s.record(&observation(&reused));
        s.record(&observation(&reused));
        s.native(receipt(9000, 0), work, &s.world()); // Unobserved source never enters this session.
        let before = session::read(&s.0, "host").unwrap();
        let cost = s.cost();
        assert_eq!(cost["verification_runs"], 6);
        assert_eq!(cost["verification_time_s"], 6.5);
        assert_eq!(cost["verification_unknown_time_runs"], 1);
        assert_eq!(cost["unresolved_verification_observations"], 0);
        assert_eq!(cost["verification_reuses"], 1);
        assert_eq!(cost["unclassified_command_calls"], 0);
        assert_eq!(cost["unclassified_command_time_ms"], 0);
        assert_eq!(session::read(&s.0, "host").unwrap(), before);
        let (_, outcome, raw_cost) = trajectory(
            before["meta"].as_object().unwrap(),
            before["events"].as_array().unwrap(),
            &rules(),
            false,
        )
        .unwrap()
        .unwrap();
        assert_eq!(outcome["final_verification"], "fail");
        assert_eq!(raw_cost["verification_runs"], 3);
        assert_eq!(raw_cost["verification_time_s"], 2.0);
        assert!(raw_cost
            .get("unresolved_verification_observations")
            .is_none());
    }

    #[test]
    fn command_cost_is_conserved_without_result_recognition() {
        let s = CostSession::new();
        // Quiet/filtered/custom outputs and ordinary queries all have costs;
        // none gain a verification outcome merely from their command name.
        for (i, (command, output, ms)) in [
            ("pytest -q", "710 passed in 1s", json!(1011)),
            ("pytest -q | tail", "189 errors", json!(2203)),
            ("python probe.py", "yes", json!(3337)),
            ("grep pattern file", "text", json!(17)),
            ("pytest -q", "no duration", Value::Null),
            ("grep pattern file", "bad clock", json!(-681)),
        ]
        .iter()
        .enumerate()
        {
            let event = tool(
                "2026-10-01T00:00:02Z",
                "Bash",
                json!({
                "command":command, "output_tail":output, "exit_code":0,
                "duration_ms":ms, "duration_status":"complete", "request_id":format!("post-tool:{i}"),
                "request_sha256":format!("sha256:{i}") }),
            );
            s.record(&event);
            s.record(&event); // Replayed hook is still one execution.
        }
        let cost = s.cost();
        assert_eq!(cost["verification_runs"], 0);
        assert_eq!(cost["verification_time_ms"], 0);
        assert_eq!(cost["unclassified_command_calls"], 6);
        assert_eq!(cost["unclassified_command_time_ms"], 6568);
        assert_eq!(cost["unclassified_command_unknown_time_calls"], 2);
        let raw = session::read(&s.0, "host").unwrap();
        let (_, outcome, _) = trajectory(
            raw["meta"].as_object().unwrap(),
            raw["events"].as_array().unwrap(),
            &rules(),
            false,
        )
        .unwrap()
        .unwrap();
        assert_eq!(outcome["final_verification"], "none");
        // Recognition may improve later. It changes the partition, never
        // whether the original 6568 ms were accounted or the stored facts.
        let quiet = derive::load_rules(&json!({"rules":[
            {"id":"quiet", "report":"^710 passed", "summary":"^(710 passed.*)$"}
        ]}))
        .unwrap();
        let changed = session_cost(&s.0, "host", &quiet).unwrap().unwrap();
        assert_eq!(changed["verification_runs"], 1);
        assert_eq!(changed["verification_time_ms"], 1011);
        assert_eq!(changed["unclassified_command_time_ms"], 5557);
        assert_eq!(changed["unclassified_command_unknown_time_calls"], 2);
        assert_eq!(session::read(&s.0, "host").unwrap(), raw);
    }

    #[test]
    fn partial_and_legacy_times_stay_out_of_complete_cost_and_keep_raw_facts() {
        let s = CostSession::new();
        for (i, status) in [json!("complete"), json!("partial"), Value::Null]
            .iter()
            .enumerate()
        {
            let mut ev = tool(
                "2026-10-01T00:00:02Z",
                "Bash",
                json!({
                "command":"go test ./...", "exit_code":0, "output_tail":"ok pkg",
                "duration_ms":110, "request_id":format!("post-tool:{i}")}),
            );
            if !status.is_null() {
                ev["duration_status"] = status.clone();
            }
            if status == "partial" {
                ev["background_task_id"] = json!("bg1");
            }
            s.record(&ev);
            s.record(&ev);
        }
        s.record(&tool(
            "2026-10-01T00:00:03Z",
            "TaskOutput",
            json!({
            "duration_ms":9000, "duration_status":"complete", "background_task_id":"bg1",
            "status":"completed", "exit_code":0}),
        ));
        let raw = session::read(&s.0, "host").unwrap();
        let cost = s.cost();
        assert_eq!(cost["verification_runs"], 3);
        assert_eq!(cost["verification_time_ms"], 110);
        assert_eq!(cost["verification_partial_time_ms"], 110);
        assert!(cost["verification_unknown_time_ms"].is_null());
        assert_eq!(cost["verification_partial_calls"], 1);
        assert_eq!(cost["verification_unknown_calls"], 1);
        assert_eq!(cost["verification_unknown_time_runs"], 2);
        let (steps, outcome, exported) = trajectory(
            raw["meta"].as_object().unwrap(),
            raw["events"].as_array().unwrap(),
            &rules(),
            true,
        )
        .unwrap()
        .unwrap();
        assert_eq!(outcome["final_verification"], "pass"); // Timing grants no qualification.
        assert_eq!(exported["verification_time_ms"], 110);
        assert_eq!(exported["redundant_time_s"], 0.0);
        assert_eq!(steps[1]["background_task_id"], "bg1");
        assert_eq!(steps[2]["duration_ms"], 110);
        assert_eq!(steps[2]["duration_status"], "unknown");
        assert_eq!(crate::task_report::complete_seconds(&steps[0]), Some(0.11));
        assert_eq!(crate::task_report::complete_seconds(&steps[1]), None);
        assert_eq!(crate::task_report::complete_seconds(&steps[2]), None);
        assert_eq!(session::read(&s.0, "host").unwrap(), raw);
    }

    #[test]
    fn session_cost_rejects_bad_receipt_work_world_and_missing_source() {
        let s = CostSession::new();
        let good = s.native(
            receipt(2000, 0),
            Some("work-11111111111111111111111111111111"),
            &s.world(),
        );
        let mut changed = observation(&good);
        changed["verification_receipt"]["duration_ms"] = json!(1);
        let mut wrong_work = observation(&good);
        wrong_work["work_id"] = json!("work-22222222222222222222222222222222");
        let mut denied = observation(&good);
        denied["attribution_error"] = json!("verification_work_conflict");
        let mut absent = observation(&good);
        absent["verification_receipt"]["recording"]["event_ref"]["session"] =
            json!("mcp-00000000000000000000000000000000");
        absent["verification_receipt"]["recording"]["event_ref"]["observation_id"] =
            json!("mcp-00000000000000000000000000000000");
        let other = s.0.join("other-world");
        fs::create_dir(&other).unwrap();
        let wrong_world = observation(&s.native(receipt(1000, 0), None, &other));
        for bad in [
            changed,
            wrong_work,
            denied,
            absent,
            wrong_world,
            observation(&Value::Null),
        ] {
            assert!(resolve_cost_observation(&s.0, s.world().to_str().unwrap(), &bad).is_err());
            s.record(&bad);
        }
        let cost = s.cost();
        assert_eq!(cost["verification_runs"], 0);
        assert_eq!(cost["verification_time_s"], 0.0);
        assert_eq!(cost["unresolved_verification_observations"], 6);
        assert_eq!(cost["verification_reuses"], 0);
    }

    #[test]
    fn session_cost_reuse_only_does_not_import_previous_session_time() {
        let s = CostSession::new();
        let first = s.native(
            receipt(5000, 0),
            Some("work-11111111111111111111111111111111"),
            &s.world(),
        );
        let mut reused = first.clone();
        reused["reused"] = json!(true);
        let reused = s.native(reused, None, &s.world());
        let seen = observation(&reused);
        assert_eq!(
            resolve_cost_observation(&s.0, s.world().to_str().unwrap(), &seen).unwrap()
                ["duration_ms"],
            0
        );
        s.record(&seen);
        let cost = s.cost();
        assert_eq!(cost["verification_runs"], 0);
        assert_eq!(cost["verification_time_s"], 0.0);
        assert_eq!(cost["verification_reuses"], 1);
        assert_eq!(cost["unresolved_verification_observations"], 0);
        assert_eq!(cost["unclassified_command_calls"], 0);
        fs::remove_dir_all(
            s.0.join("sessions")
                .join(first["recording"]["event_ref"]["session"].as_str().unwrap()),
        )
        .unwrap();
        let cost = s.cost();
        assert_eq!(cost["verification_runs"], 0);
        assert_eq!(cost["verification_reuses"], 0);
        assert_eq!(cost["unresolved_verification_observations"], 1);
    }

    #[test]
    fn timestamps_are_epoch_seconds() {
        assert_eq!(seconds("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(seconds("2026-10-01T00:00:00Z"), Some(1_790_812_800));
        assert_eq!(seconds("2026-10-01 00:00:00"), None);
        for t in [0, 1_790_812_800, 1_790_812_800 + 86_399, 951_782_400] {
            assert_eq!(seconds(&iso(t)), Some(t));
        }
    }

    #[test]
    fn native_reuse_and_host_reference_do_not_recount_execution() {
        let mut fresh = tool(
            "2026-10-01T00:00:01Z",
            "verify",
            json!({
            "command":"go test ./...", "exit_code":0, "output_tail":"ok pkg",
            "output_sha256":"sha256:x", "verified_by":"cord", "tier":"agent", "duration_ms":2000,
            "cord_verification":{"schema":"cord-verification/v1", "source":"cord_mcp",
                "attribution":"unassigned", "role":"execution", "observation_id":"o1", "execution_id":"o1", "receipt_duration_ms":2000}}),
        );
        let mut reuse = fresh.clone();
        reuse["cord_verification"]["role"] = json!("reuse");
        reuse["cord_verification"]["observation_id"] = json!("o2");
        reuse["duration_ms"] = json!(0);
        let mut reference = fresh.clone();
        reference["kind"] = json!("verification_observation");
        let meta = json!({"host":"cord_mcp", "started":"2026-10-01T00:00:00Z"});
        let (steps, outcome, cost) = trajectory(
            meta.as_object().unwrap(),
            &[fresh.clone(), reuse.clone(), reference],
            &rules(),
            true,
        )
        .unwrap()
        .unwrap();
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[1]["kind"], "read");
        assert!(steps[1].get("verification").is_none());
        assert_eq!(outcome["verifications"], 1);
        assert_eq!(cost["verification_time_s"], 2.0);
        assert_eq!(cost["tool_calls"], 2);
        // Explicit unknown schemas do not fall through the legacy Cord or
        // grammar paths, even when their old-looking output says "ok".
        fresh["cord_verification"]["schema"] = json!("future");
        assert!(derive::classify(&fresh, &rules()).unwrap().is_null());
        let (_, outcome, cost) = trajectory(meta.as_object().unwrap(), &[reuse], &rules(), true)
            .unwrap()
            .unwrap();
        assert_eq!(outcome["final_verification"], "none");
        assert_eq!(cost["verification_runs"], 0);
    }

    #[test]
    fn verifications_redundancy_and_fail_to_pass_are_counted_from_the_log() {
        let test = |ts: &str, code: i64, out: &str, ms: u64| {
            tool(
                ts,
                "Bash",
                json!({"command": "go test ./...", "exit_code": code,
                "output_tail": out, "output_sha256": "sha256:x", "duration_ms": ms, "duration_status":"complete"}),
            )
        };
        let events = vec![
            test("2026-10-01T00:00:10Z", 1, "FAIL\tpkg\n", 1000),
            tool("2026-10-01T00:00:20Z", "Edit", json!({"files": ["a.go"]})),
            test("2026-10-01T00:00:30Z", 0, "ok  \tpkg\n", 2000),
            tool("2026-10-01T00:00:31Z", "Read", json!({})),
            test("2026-10-01T00:00:40Z", 0, "ok  \tpkg\n", 3000),
            tool(
                "2026-10-01T00:00:41Z",
                "Bash",
                json!({"command": "git status", "exit_code": 0, "output_tail": ""}),
            ),
            test("2026-10-01T00:00:50Z", 0, "ok  \tpkg\n", 4000),
        ];
        let meta = json!({"started": "2026-10-01T00:00:00Z", "ended": "2026-10-01T00:01:00Z"});
        let (steps, outcome, cost) =
            trajectory(meta.as_object().unwrap(), &events, &rules(), false)
                .unwrap()
                .unwrap();
        assert_eq!(steps.len(), 7);
        assert_eq!(steps[0]["t"], 10);
        assert!(steps[0]["command"].as_str().unwrap().starts_with("cmd:"));
        assert_eq!(outcome["verifications"], 4);
        assert_eq!(outcome["fail_to_pass"], true);
        assert_eq!(outcome["final_verification"], "pass");
        // Third run: only a Read since the second → redundant. Fourth: a shell
        // command since → only possibly redundant.
        assert_eq!(cost["redundant_verifications"], 1);
        assert_eq!(cost["redundant_time_s"], 3.0);
        assert_eq!(cost["possibly_redundant_verifications"], 2);
        assert_eq!(cost["verification_time_s"], 10.0);
        assert_eq!(cost["wall_s"], 60);
        let (steps, ..) = trajectory(meta.as_object().unwrap(), &events, &rules(), true)
            .unwrap()
            .unwrap();
        assert_eq!(steps[0]["command"], "go test ./...");
    }
}
