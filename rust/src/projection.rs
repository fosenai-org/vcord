//! Pure, bounded rendering for the Agent-facing `start` projection.
//!
//! The caller owns all I/O and authority-bearing work: it obtains the actual
//! `start` result, verifies capsule and parent bytes, observes touched files and
//! evidence, and asks the existing workflow adjudicator for display lines. This
//! module only validates projection policy, derives display validity, renders a
//! UTF-8 byte-bounded Markdown view, and returns the diagnostic record that a
//! caller may append to the existing projection ledger.
//!
//! Python formats arbitrary objects and floating-point values with runtime-
//! specific `str()` rules. Supported capsule metrics are JSON numbers here:
//! arbitrary-size integer spelling is retained by serde_json's
//! `arbitrary_precision` feature, while floating-point spelling follows
//! `serde_json::Number::to_string()` and is not claimed byte-identical for every
//! Python float spelling. No lossy `f64` conversion is performed.

use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const VALID_TAGS: [&str; 4] = ["fresh", "needs_review", "stale", "invalid"];
const SECTION_KEYS: [&str; 10] = [
    "continuation",
    "unresolved",
    "objective",
    "constraints",
    "next",
    "evidence",
    "stage",
    "summary",
    "retained",
    "facts",
];
/// Sections a pack may list in `order` at most once, or leave out. `previous`
/// left out still renders, right after the continuation; `history` left out
/// does not render (a pack turns the index line off by omitting it).
const OPTIONAL_SECTION_KEYS: [&str; 3] = ["previous", "history", "decision"];
/// Names what produced a projection: recorded with every projection row, so a
/// replay is compared only with rows of the same renderer (L8-2). Bump it with
/// every change to the first screen; the golden fixtures refuse a changed
/// first screen under an unchanged version.
pub const RENDERER: &str = "agent-projection/13";
/// MCP text has its own version; legacy /3 mixed several implementations.
pub const MCP_RENDERER: &str = "agent-projection/mcp-14";
const FIELD_NAMES: [&str; 6] = [
    "objective",
    "constraints",
    "unresolved",
    "stage",
    "evidenceRefs",
    "next",
];

#[derive(Clone, Debug)]
struct Policy {
    id: String,
    budget: usize,
    order: Vec<String>,
    never_dropped: BTreeSet<String>,
    durable_fields: BTreeSet<String>,
    tiers: BTreeMap<String, String>,
    next_when_code_changed: String,
    closure_without_evidence: String,
    evidence_sha_mismatch: String,
    /// W3 N2 (`"selection": "whole_items"`): the first screen keeps a
    /// navigation shell, selects whole items in a fixed order and names what it
    /// did not deliver. Packs without the key keep the v0 reading (whole
    /// sections dropped, then a refusal).
    whole_items: bool,
}

/// One whole item of a section: the lines it spans and its snapshot
/// reference (a position, or a structure relation id). `title` is the line of
/// the group it belongs to, shown only when one of the group's items is.
#[derive(Clone, Debug)]
struct Item {
    reference: String,
    lines: std::ops::Range<usize>,
    title: Option<usize>,
}

#[derive(Clone, Debug)]
struct Section {
    key: String,
    droppable: bool,
    lines: Vec<String>,
    /// Whole items of an itemized section (empty: the section is one piece).
    items: Vec<Item>,
}

impl Section {
    fn new(key: &str, requested_droppable: bool, lines: Vec<String>, policy: &Policy) -> Self {
        Self {
            key: key.to_owned(),
            droppable: requested_droppable && !policy.never_dropped.contains(key),
            lines,
            items: Vec::new(),
        }
    }
}

struct ProjectionInput<'a> {
    start: &'a Map<String, Value>,
    capsule: Option<&'a Map<String, Value>>,
    capsule_source: Option<&'a str>,
    parent: Option<&'a Map<String, Value>>,
    facts: &'a Map<String, Value>,
    touched_changed: Vec<&'a str>,
    elsewhere_changed: Vec<&'a str>,
    evidence_observations: Vec<&'a str>,
    workflow_lines: Vec<&'a str>,
    /// L4: facts about what backs the saved fields (recorded runs, declared
    /// checks), appended to the Evidence section. Absent in older inputs.
    evidence_lines: Vec<&'a str>,
    /// L3: the decision frame (objective, obligation and instruction accounts,
    /// distance from the last closure, last verification). Absent in older
    /// inputs; shown only when the policy orders a `decision` section.
    decision_lines: Vec<&'a str>,
    /// W3 3b: the same frame's decision state for the first screen. Absent in
    /// older inputs; the whole-item first screen then shows the complete frame.
    decision_summary_lines: Vec<&'a str>,
    /// P-R: instruction sources of open obligations, keyed by the obligation
    /// text digest (`sha256:…`), each `{kind, session, sha256}`. Absent in
    /// older inputs; the Unresolved line then has no source suffix.
    obligation_sources: Option<&'a Map<String, Value>>,
    /// D1: inherited fields (`stage`, `evidenceRefs`) whose recorded basis is
    /// not the current one: a later save on a moved basis carried them without
    /// re-checking. Absent in older inputs.
    field_basis_moved: Vec<&'a str>,
    /// D2: `task_structure::review` of the structure's declared resources at
    /// this start (`{"relations": {id: [reasons]}}`). Absent in older inputs.
    structure_review: Option<&'a Value>,
    /// W5 step 4: the canonical task (`{work_id, generation}`) a confirm
    /// command names; absent when the task could not be resolved.
    confirm_task: Option<crate::task_structure::TaskIdentity>,
    /// D2 (plan §36.4): the basis observed at this start, `{head,
    /// dirty_fingerprint}` as the capsules record it; the facts shown to the
    /// reader carry no content fingerprint and cannot stand in for it. Absent
    /// in older inputs (then a relation's own basis is judged by `code_changed`).
    now_identity: Option<&'a Value>,
    /// P1: `checkpoint_store::project::resolve` of this capsule, read once by
    /// the caller. Absent in older inputs (then no project section).
    project: Option<&'a Value>,
}

/// P-R: " ← instruction <sha256:xxxxxxxx>" when the agent declared which
/// recorded instruction an open obligation comes from; the text itself is
/// read with memory_start(history:{kind:prompt}). Nothing is inferred here.
fn source_suffix(sources: Option<&Map<String, Value>>, text: &str) -> Option<String> {
    let sources = sources?;
    let key = crate::memory_save::obligation_sources::text_digest(text);
    let source = sources.get(&key)?;
    let sha = source.get("sha256")?.as_str()?;
    let short: String = sha
        .strip_prefix("sha256:")
        .unwrap_or(sha)
        .chars()
        .take(8)
        .collect();
    Some(format!(
        " ← instruction sha256:{short} (memory_start history:{{kind:prompt}})"
    ))
}

/// P1: the shared project goal, its version and this task's adoption, from
/// one `project::resolve` result. `unlinked` shows nothing: a task without a
/// project has only its objective, which is not a project goal.
fn project_lines(p: &Value) -> Option<Vec<String>> {
    let id = p["project_id"].as_str().unwrap_or("");
    let goal = p["goal_text"].as_str().unwrap_or("");
    let (head, rest): (String, Vec<String>) = match p["status"].as_str()? {
        "current" => (
            format!(
                "### Project goal — confirmed by the user, shared by tasks ({id} r{}; this task adopted it)",
                p["revision"]
            ),
            vec![
                format!("- {goal}"),
                "The objective below is this task's own part, not the project goal.".into(),
            ],
        ),
        "needs_review" => (
            format!(
                "### Project goal — changed since this task adopted it ({id}: now r{}, adopted r{}; needs review)",
                p["revision"], p["adopted_revision"]
            ),
            vec![
                format!("- {goal}"),
                format!(
                    "Re-read the current goal. To adopt it, memory_save project_ref {{\"project_id\":\"{id}\",\"adopted_revision\":{},\"adopted_digest\":\"{}\"}}; without it the old adoption stays and stays needs review. Cord does not adopt it for you.",
                    p["revision"],
                    p["digest"].as_str().unwrap_or("")
                ),
            ],
        ),
        "unavailable" => (
            format!(
                "### Project goal — unavailable ({})",
                p["reason"].as_str().unwrap_or("unknown")
            ),
            vec!["This task names a project version Cord cannot read now; the objective below is not the project goal. Check with `cord-plg --json memory project` op context.".into()],
        ),
        _ => return None,
    };
    let mut lines = vec![String::new(), head];
    lines.extend(rest);
    Some(lines)
}

fn invalid_policy<T>() -> Result<T, String> {
    Err("policy_invalid".into())
}

fn invalid_input<T>() -> Result<T, String> {
    Err("projection_input_invalid".into())
}

fn object(value: &Value) -> Result<&Map<String, Value>, String> {
    value
        .as_object()
        .ok_or_else(|| "projection_input_invalid".into())
}

fn nullable_object(value: &Value) -> Result<Option<&Map<String, Value>>, String> {
    if value.is_null() {
        Ok(None)
    } else {
        object(value).map(Some)
    }
}

fn string_array(value: &Value) -> Result<Vec<&str>, String> {
    value
        .as_array()
        .ok_or_else(|| "projection_input_invalid".to_string())?
        .iter()
        .map(|item| {
            item.as_str()
                .ok_or_else(|| "projection_input_invalid".to_string())
        })
        .collect()
}

fn policy_string_array(value: &Value) -> Result<Vec<&str>, String> {
    value
        .as_array()
        .ok_or_else(|| "policy_invalid".to_string())?
        .iter()
        .map(|item| item.as_str().ok_or_else(|| "policy_invalid".to_string()))
        .collect()
}

fn unique_set(values: &[&str]) -> Option<BTreeSet<String>> {
    let set: BTreeSet<String> = values.iter().map(|value| (*value).to_owned()).collect();
    (set.len() == values.len()).then_some(set)
}

fn valid_tag(value: &str) -> bool {
    VALID_TAGS.contains(&value)
}

fn parse_policy(value: &Value) -> Result<Policy, String> {
    let Some(policy) = value.as_object() else {
        return invalid_policy();
    };
    let allowed: BTreeSet<&str> = [
        "kind",
        "id",
        "budget_bytes",
        "order",
        "never_dropped",
        "durable_fields",
        "tiers",
        "next_when_code_changed",
        "closure_without_evidence",
        "evidence_sha_mismatch",
    ]
    .into_iter()
    .collect();
    let whole_items = match policy.get("selection") {
        None => false,
        Some(Value::String(mode)) if mode == "whole_items" => true,
        Some(_) => return invalid_policy(),
    };
    if policy.len() != allowed.len() + usize::from(whole_items)
        || policy
            .keys()
            .any(|key| !allowed.contains(key.as_str()) && key != "selection")
    {
        return invalid_policy();
    }
    if policy.get("kind").and_then(Value::as_str) != Some("cord-plg-policy") {
        return invalid_policy();
    }
    let Some(id) = policy
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    else {
        return invalid_policy();
    };

    // `as_u64` rejects JSON floats, negative integers, strings, and booleans.
    let Some(budget_u64) = policy.get("budget_bytes").and_then(Value::as_u64) else {
        return invalid_policy();
    };
    if !(1024..=65536).contains(&budget_u64) {
        return invalid_policy();
    }
    let budget = usize::try_from(budget_u64).map_err(|_| "policy_invalid".to_string())?;

    let order_values = policy_string_array(policy.get("order").ok_or("policy_invalid")?)?;
    let Some(order_set) = unique_set(&order_values) else {
        return invalid_policy();
    };
    let required: BTreeSet<String> = SECTION_KEYS.iter().map(|key| (*key).to_owned()).collect();
    let without_optional: BTreeSet<String> = order_set
        .iter()
        .filter(|key| !OPTIONAL_SECTION_KEYS.contains(&key.as_str()))
        .cloned()
        .collect();
    if without_optional != required {
        return invalid_policy();
    }

    let never_values = policy_string_array(policy.get("never_dropped").ok_or("policy_invalid")?)?;
    let Some(never_dropped) = unique_set(&never_values) else {
        return invalid_policy();
    };
    if !never_dropped.contains("unresolved")
        || never_dropped.iter().any(|key| !required.contains(key))
    {
        return invalid_policy();
    }

    let durable_values =
        policy_string_array(policy.get("durable_fields").ok_or("policy_invalid")?)?;
    let Some(durable_fields) = unique_set(&durable_values) else {
        return invalid_policy();
    };
    if durable_fields
        .iter()
        .any(|key| !matches!(key.as_str(), "objective" | "constraints" | "unresolved"))
    {
        return invalid_policy();
    }

    let Some(tiers_object) = policy.get("tiers").and_then(Value::as_object) else {
        return invalid_policy();
    };
    let tier_keys: BTreeSet<&str> = [
        "unchanged",
        "elsewhere_changed",
        "touched_changed",
        "no_touched_list",
    ]
    .into_iter()
    .collect();
    if tiers_object.len() != tier_keys.len()
        || tiers_object
            .keys()
            .any(|key| !tier_keys.contains(key.as_str()))
    {
        return invalid_policy();
    }
    let mut tiers = BTreeMap::new();
    for key in tier_keys {
        let Some(tag) = tiers_object.get(key).and_then(Value::as_str) else {
            return invalid_policy();
        };
        if !valid_tag(tag) {
            return invalid_policy();
        }
        tiers.insert(key.to_owned(), tag.to_owned());
    }

    let tag_value = |key: &str| -> Result<String, String> {
        let Some(tag) = policy.get(key).and_then(Value::as_str) else {
            return invalid_policy();
        };
        if !valid_tag(tag) {
            return invalid_policy();
        }
        Ok(tag.to_owned())
    };

    Ok(Policy {
        id: id.to_owned(),
        budget,
        order: order_values.into_iter().map(str::to_owned).collect(),
        never_dropped,
        durable_fields,
        tiers,
        next_when_code_changed: tag_value("next_when_code_changed")?,
        closure_without_evidence: tag_value("closure_without_evidence")?,
        evidence_sha_mismatch: tag_value("evidence_sha_mismatch")?,
        whole_items,
    })
}

fn validate_start(start: &Map<String, Value>) -> Result<(), String> {
    let work = match start.get("work_id") {
        None => crate::work_selection::Selection::Default,
        Some(Value::String(id)) => crate::work_selection::Selection::parse(Some(id))
            .map_err(|_| "projection_input_invalid".to_string())?,
        Some(_) => return invalid_input(),
    };
    let Some(result) = start.get("result").and_then(Value::as_str) else {
        return invalid_input();
    };
    match result {
        "ready" => {
            if !matches!(
                start.get("mode").and_then(Value::as_str),
                Some("resume" | "fresh" | "closed")
            ) || start.get("workspace").and_then(Value::as_str).is_none()
                || (start.get("mode").and_then(Value::as_str) == Some("closed")
                    && work.id().is_none())
            {
                return invalid_input();
            }
        }
        "failed" => {
            if start
                .get("mode")
                .is_some_and(|mode| !mode.is_null() && !mode.is_string())
            {
                return invalid_input();
            }
        }
        _ => return invalid_input(),
    }
    if start
        .get("continuation")
        .is_some_and(|value| !value.is_object())
        || start
            .get("mismatch_dimensions")
            .is_some_and(|value| string_array(value).is_err())
        || start
            .get("human_action_required")
            .is_some_and(|value| !value.is_boolean())
    {
        return invalid_input();
    }
    for key in ["workspace", "reason_class", "reason", "next", "instruction"] {
        if start
            .get(key)
            .is_some_and(|value| !value.is_null() && !value.is_string())
        {
            return invalid_input();
        }
    }
    Ok(())
}

/// Slice A.1: one phrase for the header line. A count when the tracked
/// upstream or the remote default branch was readable; `distance unknown`
/// when one was configured but not readable; nothing for a repository with
/// no upstream and no remote. Old replay inputs without status fields use
/// their recorded counts. Local refs only, never a fetch.
fn worktree_distance(facts: &Map<String, Value>) -> Option<String> {
    let text = |key: &str| facts.get(key).and_then(Value::as_str);
    let phrase = match text("upstream_status") {
        Some("available") => format!("{} behind upstream", text("upstream_behind").unwrap_or("?")),
        Some(status) => match text("default_status") {
            Some("available") => format!(
                "{} behind {}",
                text("default_behind").unwrap_or("?"),
                text("default_ref").unwrap_or("origin/HEAD")
            ),
            Some("missing" | "unavailable") => "distance unknown".into(),
            _ if status == "unavailable" => "distance unknown".into(),
            _ => return None,
        },
        None => match (
            text("upstream_behind"),
            text("default_ref"),
            text("default_behind"),
        ) {
            (Some(n), _, _) => format!("{n} behind upstream"),
            (None, Some(name), Some(n)) => format!("{n} behind {name}"),
            _ => return None,
        },
    };
    Some(format!("{phrase} (local refs, not fetched)"))
}

// Only recorded facts are rendered: old replay inputs retain their original
// shape; current observations distinguish absent configuration from failed reads.
fn worktree_fact_lines(facts: &Map<String, Value>) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(status) = facts.get("upstream_status").and_then(Value::as_str) {
        if status == "available" {
            lines.push(format!(
                "- behind_upstream: {} (local refs, not fetched)",
                facts
                    .get("upstream_behind")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
            ));
        } else {
            let upstream = if status == "unavailable" {
                lines.push(
                    "- behind_upstream: unknown (upstream unavailable; local refs, not fetched)"
                        .into(),
                );
                "upstream unavailable"
            } else {
                "no upstream"
            };
            let name = facts
                .get("default_ref")
                .and_then(Value::as_str)
                .unwrap_or("origin/HEAD");
            match facts.get("default_status").and_then(Value::as_str) {
                Some("available") => lines.push(format!("- behind_default: {} ({name}; {upstream}; local refs, not fetched)",
                    facts.get("default_behind").and_then(Value::as_str).unwrap_or("unknown"))),
                Some("missing") => lines.push(format!("- behind_default: unknown ({name} missing; {upstream}; local refs, not fetched)")),
                Some("unavailable") => lines.push(format!("- behind_default: unknown ({name} unavailable; {upstream}; local refs, not fetched)")),
                _ => {},
            }
        }
        if facts.get("other_worktrees_status").and_then(Value::as_str) == Some("not_scanned") {
            lines.push("- other_worktrees: not scanned; discover saved records on demand: `cord-plg memory ls` (does not select a task)".into());
        }
    } else {
        let behind = facts.get("upstream_behind").and_then(Value::as_str);
        let default_ref = facts.get("default_ref").and_then(Value::as_str);
        let default_behind = facts.get("default_behind").and_then(Value::as_str);
        match (behind, default_ref, default_behind) {
            (Some(n), _, _) => lines.push(format!("- behind_upstream: {n}")),
            (None, Some(name), Some(n)) => lines.push(format!(
                "- behind_default: {n} ({name}; no upstream; local refs, not fetched)"
            )),
            _ => {}
        }
        if let Some(rows) = facts.get("other_worktrees").and_then(Value::as_array) {
            if !rows.is_empty() {
                let named: Vec<String> = rows
                    .iter()
                    .map(|r| {
                        let ws = r["workspace"].as_str().unwrap_or("?");
                        match r["saved"].as_str().filter(|s| !s.is_empty()) {
                            Some(saved) => format!("{ws} (saved {saved})"),
                            None => ws.to_owned(),
                        }
                    })
                    .collect();
                lines.push(format!(
                    "- other_worktrees_with_records: {} — this repository's work is also recorded there; this task is bound to this worktree",
                    named.join(", ")
                ));
            }
        }
    }
    lines
}

fn validate_facts(facts: &Map<String, Value>) -> Result<(), String> {
    if !matches!(
        facts.get("basis").and_then(Value::as_str),
        Some("git" | "dataset")
    ) || facts
        .get("branch")
        .is_none_or(|value| !value.is_null() && !value.is_string())
        || facts
            .get("head")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        || facts
            .get("head_short")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        || facts.get("dirty").and_then(Value::as_u64).is_none()
        || facts
            .get("upstream")
            .is_none_or(|value| !value.is_null() && !value.is_string())
        || ["upstream_behind", "default_ref", "default_behind"]
            .iter()
            .any(|key| {
                facts
                    .get(*key)
                    .is_some_and(|v| !v.is_null() && !v.is_string())
            })
        || [
            (
                "upstream_status",
                &["available", "not_configured", "unavailable"][..],
            ),
            (
                "default_status",
                &["available", "missing", "unavailable", "not_applicable"][..],
            ),
            ("other_worktrees_status", &["not_scanned"][..]),
        ]
        .iter()
        .any(|(key, allowed)| {
            facts
                .get(*key)
                .is_some_and(|v| v.as_str().is_none_or(|s| !allowed.contains(&s)))
        })
        || facts.get("other_worktrees").is_some_and(|v| {
            !v.is_null()
                && v.as_array().is_none_or(|rows| {
                    rows.iter().any(|r| {
                        !r["workspace"].is_string()
                            || r.get("saved").is_some_and(|s| !s.is_string())
                            || r.get("branch").is_some_and(|s| !s.is_string())
                    })
                })
        })
    {
        return invalid_input();
    }
    Ok(())
}

fn field_object<'a>(
    fields: &'a Map<String, Value>,
    name: &str,
) -> Result<&'a Map<String, Value>, String> {
    fields
        .get(name)
        .and_then(Value::as_object)
        .ok_or_else(|| "projection_input_invalid".into())
}

fn validate_fields(fields: &Map<String, Value>) -> Result<(), String> {
    for name in FIELD_NAMES {
        let field = field_object(fields, name)?;
        match field.get("state").and_then(Value::as_str) {
            Some("unknown") => {
                if field.get("reason").and_then(Value::as_str).is_none() {
                    return invalid_input();
                }
            }
            Some("known") => {
                let Some(value) = field.get("value") else {
                    return invalid_input();
                };
                let valid = match name {
                    "objective" | "stage" => value.is_string(),
                    "constraints" | "unresolved" => value
                        .as_array()
                        .is_some_and(|items| items.iter().all(Value::is_string)),
                    "next" => value.as_object().is_some_and(|next| {
                        next.get("kind").is_none_or(Value::is_string)
                            && next.get("text").is_none_or(Value::is_string)
                    }),
                    "evidenceRefs" => value.as_array().is_some_and(|refs| {
                        refs.iter().all(|reference| {
                            reference.as_object().is_some_and(|reference| {
                                reference.get("locator").is_none_or(Value::is_string)
                                    && reference.get("note").is_none_or(Value::is_string)
                                    && reference
                                        .get("metric")
                                        .is_none_or(|metric| metric.is_null() || metric.is_number())
                            })
                        })
                    }),
                    _ => false,
                };
                if !valid {
                    return invalid_input();
                }
            }
            _ => return invalid_input(),
        }
    }
    Ok(())
}

fn parse_input(input: &Value) -> Result<ProjectionInput<'_>, String> {
    let input = object(input)?;
    let start = object(input.get("start").ok_or("projection_input_invalid")?)?;
    validate_start(start)?;
    let capsule = nullable_object(input.get("capsule").ok_or("projection_input_invalid")?)?;
    let parent = nullable_object(input.get("parent").ok_or("projection_input_invalid")?)?;
    let capsule_source = match input
        .get("capsule_source")
        .ok_or("projection_input_invalid")?
    {
        Value::Null => None,
        Value::String(path) if Path::new(path).is_absolute() => Some(path.as_str()),
        _ => return invalid_input(),
    };
    let facts = object(input.get("facts").ok_or("projection_input_invalid")?)?;
    validate_facts(facts)?;
    let touched_changed = string_array(
        input
            .get("touched_changed")
            .ok_or("projection_input_invalid")?,
    )?;
    let elsewhere_changed = string_array(
        input
            .get("elsewhere_changed")
            .ok_or("projection_input_invalid")?,
    )?;
    let evidence_observations = string_array(
        input
            .get("evidence_observations")
            .ok_or("projection_input_invalid")?,
    )?;
    if evidence_observations
        .iter()
        .any(|observation| !matches!(*observation, "same" | "mismatch" | "unavailable"))
    {
        return invalid_input();
    }
    let workflow_lines = string_array(
        input
            .get("workflow_lines")
            .ok_or("projection_input_invalid")?,
    )?;
    let evidence_lines = match input.get("evidence_lines") {
        None => Vec::new(),
        Some(lines) => string_array(lines)?,
    };
    let decision_lines = match input.get("decision_lines") {
        None => Vec::new(),
        Some(lines) => string_array(lines)?,
    };
    let decision_summary_lines = match input.get("decision_summary_lines") {
        None | Some(Value::Null) => Vec::new(),
        Some(lines) => string_array(lines)?,
    };
    let obligation_sources = match input.get("obligation_sources") {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) => {
            if map.values().any(|v| {
                !v.as_object().is_some_and(|o| {
                    o.get("session").is_some_and(Value::is_string)
                        && o.get("sha256").is_some_and(Value::is_string)
                })
            }) {
                return invalid_input();
            }
            Some(map)
        }
        Some(_) => return invalid_input(),
    };
    let field_basis_moved = match input.get("field_basis_moved") {
        None => Vec::new(),
        Some(names) => string_array(names)?,
    };
    if field_basis_moved
        .iter()
        .any(|name| !matches!(*name, "stage" | "evidenceRefs"))
    {
        return invalid_input();
    }

    let structure_review = match input.get("structure_review") {
        None | Some(Value::Null) => None,
        Some(review) if review["relations"].is_object() => Some(review),
        Some(_) => return invalid_input(),
    };
    let confirm_task = input
        .get("confirm_task")
        .filter(|v| v["work_id"].is_string())
        .map(|v| crate::task_structure::TaskIdentity {
            work_id: v["work_id"].as_str().unwrap_or("").to_owned(),
            generation: v["generation"].as_str().map(str::to_owned),
        });
    let now_identity = match input.get("now_identity") {
        None | Some(Value::Null) => None,
        Some(id) if id["head"].is_string() && id["dirty_fingerprint"].is_string() => Some(id),
        Some(_) => return invalid_input(),
    };
    let project = match input.get("project") {
        None | Some(Value::Null) => None,
        Some(p) if p["status"].is_string() => Some(p),
        Some(_) => return invalid_input(),
    };

    if let Some(capsule) = capsule {
        if let Some(fields) = capsule.get("fields") {
            validate_fields(fields.as_object().ok_or("projection_input_invalid")?)?;
        }
        if capsule
            .get("touched_files")
            .is_some_and(|value| !value.is_array())
            || capsule
                .get("workspace_identity")
                .is_some_and(|value| !value.is_object())
            || capsule
                .get("provenance")
                .is_some_and(|value| !value.is_object())
            || capsule
                .get("workflow")
                .is_some_and(|value| !value.is_object())
            || capsule
                .get("summary")
                .is_some_and(|value| !value.is_string())
        {
            return invalid_input();
        }
    }

    let evidence_count = capsule
        .and_then(|capsule| capsule.get("fields"))
        .and_then(Value::as_object)
        .and_then(|fields| fields.get("evidenceRefs"))
        .and_then(Value::as_object)
        .filter(|field| field.get("state").and_then(Value::as_str) == Some("known"))
        .and_then(|field| field.get("value"))
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    if evidence_observations.len() != evidence_count {
        return invalid_input();
    }

    Ok(ProjectionInput {
        start,
        capsule,
        capsule_source,
        parent,
        facts,
        touched_changed,
        elsewhere_changed,
        evidence_observations,
        workflow_lines,
        evidence_lines,
        decision_lines,
        decision_summary_lines,
        obligation_sources,
        field_basis_moved,
        structure_review,
        confirm_task,
        now_identity,
        project,
    })
}

fn value_string(value: Option<&Value>, default: &str) -> String {
    match value {
        None => default.to_owned(),
        Some(Value::Null) => "None".into(),
        Some(Value::Bool(value)) => {
            if *value {
                "True".into()
            } else {
                "False".into()
            }
        }
        Some(Value::String(value)) => value.clone(),
        Some(Value::Number(value)) => value.to_string(),
        Some(value) => value.to_string(),
    }
}

fn nonempty_string(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
}

fn short(value: &str, length: usize) -> String {
    value.chars().take(length).collect()
}

fn fields_of(capsule: Option<&Map<String, Value>>) -> Option<&Map<String, Value>> {
    capsule?.get("fields")?.as_object()
}

fn known_strings(capsule: &Map<String, Value>, name: &str) -> Vec<String> {
    capsule
        .get("fields")
        .and_then(Value::as_object)
        .and_then(|fields| fields.get(name))
        .and_then(Value::as_object)
        .filter(|field| field.get("state").and_then(Value::as_str) == Some("known"))
        .and_then(|field| field.get("value"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn known_list_len(capsule: &Map<String, Value>, name: &str) -> usize {
    capsule
        .get("fields")
        .and_then(Value::as_object)
        .and_then(|fields| fields.get(name))
        .and_then(Value::as_object)
        .filter(|field| field.get("state").and_then(Value::as_str) == Some("known"))
        .and_then(|field| field.get("value"))
        .and_then(Value::as_array)
        .map_or(0, Vec::len)
}

fn closure_without_evidence(input: &ProjectionInput<'_>) -> Vec<String> {
    let (Some(capsule), Some(parent), Some(_)) =
        (input.capsule, input.parent, fields_of(input.capsule))
    else {
        return Vec::new();
    };
    let current = known_strings(capsule, "unresolved");
    let previous = known_strings(parent, "unresolved");
    let gone: Vec<String> = previous
        .into_iter()
        .filter(|item| !current.contains(item))
        .collect();
    let evidence = known_list_len(capsule, "evidenceRefs");
    let parent_evidence = known_list_len(parent, "evidenceRefs");
    if !gone.is_empty() && current.is_empty() && evidence == 0 && evidence <= parent_evidence {
        gone
    } else {
        Vec::new()
    }
}

fn field_validity(
    name: &str,
    policy: &Policy,
    tier: &str,
    closed_without_evidence: bool,
) -> String {
    if name == "unresolved" {
        if closed_without_evidence {
            return policy.closure_without_evidence.clone();
        }
        return "fresh".into();
    }
    if policy.durable_fields.contains(name) {
        return "fresh".into();
    }
    match name {
        "stage" | "evidenceRefs" => tier.to_owned(),
        "next" if tier != "fresh" => policy.next_when_code_changed.clone(),
        _ => "fresh".into(),
    }
}

fn evidence_validities(input: &ProjectionInput<'_>, policy: &Policy, tier: &str) -> Vec<String> {
    input
        .evidence_observations
        .iter()
        .map(|observation| match *observation {
            "mismatch" => policy.evidence_sha_mismatch.clone(),
            "unavailable" => "unknown".into(),
            "same" => tier.to_owned(),
            _ => unreachable!("observations are validated"),
        })
        .collect()
}

fn assemble(header: &[String], sections: &[Section], tail: &[String]) -> String {
    let mut lines = header.to_vec();
    for section in sections {
        lines.extend(section.lines.iter().cloned());
    }
    lines.extend(tail.iter().cloned());
    lines.join("\n") + "\n"
}

fn section_rank(policy: &Policy, key: &str) -> usize {
    if let Some(index) = policy.order.iter().position(|candidate| candidate == key) {
        return index * 2;
    }
    // P1: the project goal ranks with the objective it frames; it is pushed
    // first and the sort is stable, so it stays just above the objective.
    if key == "project" {
        return section_rank(policy, "objective");
    }
    if key == "previous" {
        return policy
            .order
            .iter()
            .position(|candidate| candidate == "continuation")
            .unwrap_or(0)
            * 2
            + 1;
    }
    policy.order.len() * 2 + 2
}

fn omitted_section(omitted: &[String], locator: &str) -> Section {
    Section {
        key: "omitted".into(),
        droppable: false,
        items: Vec::new(),
        lines: vec![
            String::new(),
            "## Omitted (over budget)".into(),
            String::new(),
            format!("- {} — read {locator}", omitted.join(", ")),
        ],
    }
}

fn with_omitted(current: &[Section], omitted: &[String], locator: &str) -> Vec<Section> {
    let mut result = current.to_vec();
    if !omitted.is_empty() {
        result.push(omitted_section(omitted, locator));
    }
    result
}

fn fit_budget(
    header: &[String],
    mut sections: Vec<Section>,
    tail: &[String],
    budget: usize,
    locator: &str,
    unresolved_is_known_array: bool,
) -> Result<(String, Vec<Section>, Vec<String>), String> {
    let mut omitted = Vec::new();
    loop {
        let candidate = with_omitted(&sections, &omitted, locator);
        if assemble(header, &candidate, tail).len() <= budget {
            sections = candidate;
            break;
        }
        let Some(index) = sections.iter().rposition(|section| section.droppable) else {
            sections = candidate;
            break;
        };
        omitted.insert(0, sections[index].key.clone());
        sections.remove(index);
    }

    if unresolved_is_known_array && assemble(header, &sections, tail).len() > budget {
        if let Some(index) = sections
            .iter()
            .position(|section| section.key == "unresolved")
        {
            let section = &sections[index];
            let items: Vec<String> = section
                .lines
                .iter()
                .filter(|line| line.starts_with("- "))
                .cloned()
                .collect();
            let heading: Vec<String> = section
                .lines
                .iter()
                .filter(|line| !line.starts_with("- "))
                .cloned()
                .collect();
            let mut kept = Vec::new();
            for item in &items {
                let mut trial = sections.clone();
                let mut lines = heading.clone();
                lines.extend(kept.iter().cloned());
                lines.push(item.clone());
                lines.push(format!(
                    "- … and {} more obligations — read {locator}",
                    items.len().saturating_sub(kept.len() + 1)
                ));
                trial[index].lines = lines;
                if assemble(header, &trial, tail).len() > budget {
                    break;
                }
                kept.push(item.clone());
            }
            if kept.len() < items.len() {
                let mut lines = heading;
                lines.extend(kept.iter().cloned());
                lines.push(format!(
                    "- … and {} more obligations — read {locator}",
                    items.len() - kept.len()
                ));
                sections[index].lines = lines;
            }
        }
    }

    let text = assemble(header, &sections, tail);
    if text.len() > budget {
        return Err("projection_budget_exceeded".into());
    }
    Ok((text, sections, omitted))
}

/// W3 N2: sections chosen first, in this order; the rest follow the policy's
/// display order. The navigation shell (header, continuation, a closed task,
/// the tail) is always present and is not in this list. W3 3b (Owner
/// 2026-10-31): the decision summary follows the structure and precedes
/// obligations; obligations keep their own order.
const SELECTION_FIRST: [&str; 6] = [
    "objective",
    "next",
    "structure",
    "decision",
    "unresolved",
    "constraints",
];
const SHELL_SECTIONS: [&str; 2] = ["continuation", "previous"];
// A linked project frames the task. Reserve its whole section before choosing
// task items; `droppable` belongs to the legacy fitter, not the item planner.
const REQUIRED_SECTIONS: [&str; 1] = ["project"];

/// What a whole-item first screen delivered: per section, `None` when the
/// section is not shown, else the indices of the items shown (empty for a
/// section that is one piece). Shared by every shape of the same start.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Plan(BTreeMap<String, Option<Vec<usize>>>);

/// Where the reader reads what the first screen left out.
struct ReadEntry<'a> {
    capsule: Option<&'a str>,
    /// The capsule file, as the v0 obligation line named it.
    locator: &'a str,
    work_flag: &'a str,
    budget: usize,
}

/// The details field that reads a section, when it has one.
fn details_field(key: &str) -> Option<&'static str> {
    Some(match key {
        "objective" => "objective",
        "next" => "next",
        "structure" => "structure",
        "unresolved" => "unresolved",
        "constraints" => "constraints",
        "evidence" => "evidenceRefs",
        "stage" => "stage",
        "summary" => "summary",
        _ => "context",
    })
}

/// Contiguous positions as `a–b` ranges, so a suffix stays one short entry.
fn ranges(positions: &[usize]) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < positions.len() {
        let mut j = i;
        while j + 1 < positions.len() && positions[j + 1] == positions[j] + 1 {
            j += 1;
        }
        out.push(if i == j {
            positions[i].to_string()
        } else {
            format!("{}–{}", positions[i], positions[j])
        });
        i = j + 1;
    }
    out.join(", ")
}

fn materialize(sections: &[Section], plan: &Plan, read: &ReadEntry<'_>) -> Vec<Section> {
    let mut out = Vec::new();
    for section in sections {
        let Some(Some(shown)) = plan.0.get(&section.key) else {
            if !plan.0.contains_key(&section.key) {
                out.push(section.clone());
            }
            continue;
        };
        if section.items.is_empty() {
            out.push(section.clone());
            continue;
        }
        let inside: BTreeSet<usize> = section
            .items
            .iter()
            .flat_map(|item| item.lines.clone().chain(item.title))
            .collect();
        let mut keep: BTreeSet<usize> = (0..section.lines.len())
            .filter(|index| !inside.contains(index))
            .collect();
        for index in shown {
            let item = &section.items[*index];
            keep.extend(item.lines.clone());
            keep.extend(item.title);
        }
        let mut lines: Vec<String> = keep.iter().map(|i| section.lines[*i].clone()).collect();
        let missing = references(
            section
                .items
                .iter()
                .enumerate()
                .filter(|(index, _)| !shown.contains(index))
                .map(|(_, item)| item),
        )
        .len();
        if missing > 0 {
            let what = if section.key == "unresolved" {
                "obligations"
            } else {
                "items"
            };
            lines.push(format!(
                "- … and {missing} more {what} — listed under Omitted; read {}",
                read.locator
            ));
        }
        out.push(Section {
            lines,
            ..section.clone()
        });
    }
    out
}

/// The distinct references of `items`, in order. A structure relation can
/// show in more than one group (a boundary in force is also a pending
/// relaxation); it is one thing to the reader and is counted and named once.
fn references<'a>(items: impl Iterator<Item = &'a Item>) -> Vec<&'a str> {
    let mut seen = Vec::new();
    for item in items {
        if !seen.contains(&item.reference.as_str()) {
            seen.push(item.reference.as_str());
        }
    }
    seen
}

/// The items shown with `index`: every item of the same reference, so a
/// relation is shown in all its groups or named, never shown and named at once.
fn unit(section: &Section, index: usize) -> impl Iterator<Item = usize> + '_ {
    let reference = &section.items[index].reference;
    (0..section.items.len()).filter(move |other| &section.items[*other].reference == reference)
}

/// The undelivered set of a plan, as data (`view_incomplete`) and as the
/// notice the reader sees. `None` when everything was delivered.
fn incomplete(sections: &[Section], plan: &Plan, read: &ReadEntry<'_>) -> Option<(Value, Section)> {
    let mut undelivered = Vec::new();
    let mut parts = Vec::new();
    let mut omitted = Vec::new();
    for section in sections {
        let Some(choice) = plan.0.get(&section.key) else {
            continue;
        };
        let refs: Vec<&Item> = match choice {
            None if section.items.is_empty() => {
                omitted.push(section.key.clone());
                undelivered
                    .push(json!({"section": section.key, "field": details_field(&section.key)}));
                continue;
            }
            None => section.items.iter().collect(),
            Some(shown) => section
                .items
                .iter()
                .enumerate()
                .filter(|(index, _)| !shown.contains(index))
                .map(|(_, item)| item)
                .collect(),
        };
        if refs.is_empty() {
            continue;
        }
        let total = section.items.len();
        let field = details_field(&section.key);
        if section.key == "structure" {
            let ids = references(refs.iter().copied());
            let total = references(section.items.iter()).len();
            parts.push(format!(
                "structure {} ({} of {total})",
                ids.join(", "),
                ids.len()
            ));
            undelivered.push(json!({"section": section.key, "field": field,
                "relation_ids": ids, "total": total}));
        } else if total == 1 && matches!(section.key.as_str(), "objective" | "next") {
            parts.push(format!("{} (not provided)", section.key));
            undelivered.push(json!({"section": section.key, "field": field,
                "positions": [0], "total": 1}));
        } else {
            let positions: Vec<usize> = refs
                .iter()
                .filter_map(|item| item.reference.parse().ok())
                .collect();
            let from = positions.first().copied().unwrap_or(0);
            parts.push(format!(
                "{} [{}] ({} of {total}; from:{from})",
                section.key,
                ranges(&positions),
                positions.len()
            ));
            undelivered.push(json!({"section": section.key, "field": field,
                "positions": positions, "total": total, "from": from}));
        }
    }
    if undelivered.is_empty() {
        return None;
    }
    if !omitted.is_empty() {
        parts.push(format!("sections {}", omitted.join(", ")));
    }
    let capsule = read.capsule.unwrap_or("<capsule_sha256 above>");
    let mcp = format!("memory_start(details:{{field:<field>,capsule_sha256:{capsule}}})");
    let cli = format!(
        "cord-plg --json{} memory details --field <field> --capsule {capsule}",
        read.work_flag
    );
    let lines = vec![
        String::new(),
        "## Omitted (over budget)".into(),
        String::new(),
        format!("- Not shown within the {}-byte first screen: {}", read.budget, parts.join("; ")),
        "- What is not shown still holds: read it before deciding a related action.".into(),
        format!("- First read (sections without a field: field=context): {mcp} · {cli}"),
        "- Continue: items from:<next_from> (CLI --from); a chunked item offset:<next_offset> with the same from (CLI --offset); stage, summary, evidenceRefs and context offset:<next_offset> (CLI --from); context also observation_sha256 (CLI --observation).".into(),
    ];
    let value = json!({
        "undelivered": undelivered,
        "sections_omitted": omitted,
        "read": {"mcp": mcp, "cli": cli, "capsule_sha256": read.capsule},
        "budget": read.budget,
    });
    Some((
        value,
        Section {
            key: "incomplete".into(),
            droppable: false,
            lines,
            items: Vec::new(),
        },
    ))
}

/// The order a section's items are chosen in: display order, except that the
/// structure takes boundaries and pending relaxations first.
fn item_order(section: &Section, priority: &BTreeMap<String, u8>) -> Vec<usize> {
    let mut order: Vec<usize> = (0..section.items.len()).collect();
    if section.key == "structure" {
        order.sort_by_key(|index| {
            (
                priority
                    .get(&section.items[*index].reference)
                    .copied()
                    .unwrap_or(9),
                *index,
            )
        });
    }
    order
}

type Fitted = (String, Vec<Section>, Vec<String>, Option<Value>, Plan);

/// W3 N2: fit by whole items. Everything that fits is shown; otherwise the
/// navigation shell and the notice of what is missing are reserved first, then
/// sections are chosen in `SELECTION_FIRST` order and the policy's display
/// order, whole item by whole item, stopping at the first item of a section
/// that does not fit. Nothing is cut inside an item. Deterministic: the same
/// input gives the same plan.
#[allow(clippy::too_many_arguments)]
fn fit_items(
    header: &[String],
    sections: &[Section],
    tail: &[String],
    incomplete_tail: &[String],
    budget: usize,
    read: &ReadEntry<'_>,
    priority: &BTreeMap<String, u8>,
    forced: Option<&Plan>,
) -> Result<Fitted, String> {
    let complete = assemble(header, sections, tail);
    if complete.len() <= budget && forced.is_none_or(|plan| plan.0.is_empty()) {
        return Ok((
            complete,
            sections.to_vec(),
            Vec::new(),
            None,
            Plan(BTreeMap::new()),
        ));
    }
    let render = |plan: &Plan| -> (String, Vec<Section>, Option<Value>) {
        let mut shown = materialize(sections, plan, read);
        let notice = incomplete(sections, plan, read);
        let value = notice.as_ref().map(|(value, _)| value.clone());
        if let Some((_, section)) = notice {
            let at = shown
                .iter()
                .position(|s| !SHELL_SECTIONS.contains(&s.key.as_str()))
                .unwrap_or(shown.len());
            shown.insert(at, section);
        }
        let text = if value.is_some() {
            assemble(header, &shown, incomplete_tail)
        } else {
            assemble(header, &shown, tail)
        };
        (text, shown, value)
    };
    let finish = |plan: Plan| -> Result<Fitted, String> {
        let (text, shown, value) = render(&plan);
        if text.len() > budget || !required_sections_present(sections, &plan) {
            return Err("projection_budget_exceeded".into());
        }
        let omitted = plan
            .0
            .iter()
            .filter(|(_, choice)| choice.is_none())
            .map(|(key, _)| key.clone())
            .collect();
        Ok((text, shown, omitted, value, plan))
    };
    if let Some(plan) = forced.filter(|plan| !plan.0.is_empty()) {
        if required_sections_present(sections, plan) && render(plan).0.len() <= budget {
            return finish(plan.clone());
        }
    }
    let mut keys: Vec<&str> = SELECTION_FIRST.to_vec();
    keys.extend(
        sections
            .iter()
            .map(|section| section.key.as_str())
            .filter(|key| {
                !SELECTION_FIRST.contains(key)
                    && !SHELL_SECTIONS.contains(key)
                    && !REQUIRED_SECTIONS.contains(key)
            }),
    );
    // Reserve the navigation and complete project goal first. Optional task
    // sections start undelivered; their notice shrinks as items are added.
    let mut plan = Plan(
        sections
            .iter()
            .filter(|section| !SHELL_SECTIONS.contains(&section.key.as_str()))
            .map(|section| {
                (
                    section.key.clone(),
                    REQUIRED_SECTIONS
                        .contains(&section.key.as_str())
                        .then(Vec::new),
                )
            })
            .collect(),
    );
    if render(&plan).0.len() > budget {
        return Err("projection_budget_exceeded".into());
    }
    for key in keys {
        let Some(section) = sections.iter().find(|section| section.key == key) else {
            continue;
        };
        if section.items.is_empty() {
            let mut trial = plan.clone();
            trial.0.insert(key.to_owned(), Some(Vec::new()));
            if render(&trial).0.len() <= budget {
                plan = trial;
            }
            continue;
        }
        let mut chosen: Vec<usize> = Vec::new();
        for index in item_order(section, priority) {
            if chosen.contains(&index) {
                continue;
            }
            let mut trial = plan.clone();
            let mut next = chosen.clone();
            next.extend(unit(section, index));
            next.sort_unstable();
            trial.0.insert(key.to_owned(), Some(next.clone()));
            if render(&trial).0.len() > budget {
                break;
            }
            chosen = next;
            plan = trial;
        }
    }
    finish(plan)
}

fn required_sections_present(sections: &[Section], plan: &Plan) -> bool {
    sections
        .iter()
        .filter(|s| REQUIRED_SECTIONS.contains(&s.key.as_str()))
        .all(|s| plan.0.get(&s.key).is_some_and(Option::is_some))
}

struct FieldSection<'a> {
    key: &'a str,
    title: &'a str,
    name: &'a str,
    tag: &'a str,
    droppable: bool,
}

/// Unknown reasons Cord writes when nothing was declared (as opposed to a
/// reason an agent gave).
const MACHINE_UNKNOWN: [&str; 2] = ["auto_save_no_agent_summary", "not_provided"];
const NOT_RECORDED: &str = "(not recorded yet)";
/// D1: a carried conclusion keeps the basis it was reached on.
const INHERITED_ON_EARLIER_BASIS: &str =
    "- note: concluded on an earlier basis and carried unchanged since; not re-checked";

fn push_field_section(
    sections: &mut Vec<Section>,
    policy: &Policy,
    fields: &Map<String, Value>,
    provenance: Option<&Map<String, Value>>,
    spec: FieldSection<'_>,
    render_known: impl FnOnce(&Value, &mut Vec<String>),
) {
    let field = fields
        .get(spec.name)
        .and_then(Value::as_object)
        .expect("validated fields contain every field object");
    let origin = provenance
        .and_then(|provenance| provenance.get(spec.name))
        .and_then(Value::as_str);
    let who = match origin {
        Some("derived") => " (tool saw)",
        Some("inherited") => " (inherited)",
        _ => "",
    };
    let mut body = vec![
        String::new(),
        format!("### {}{who} — {}", spec.title, spec.tag),
    ];
    if field.get("state").and_then(Value::as_str) == Some("unknown") {
        let reason = field.get("reason").and_then(Value::as_str).unwrap_or("");
        // Nothing was ever declared: say so, not as a list item an agent
        // could take for an obligation. A reason an agent gave stays verbatim.
        if MACHINE_UNKNOWN.contains(&reason) {
            body.push(NOT_RECORDED.into());
        } else {
            body.push(format!("- unknown ({reason})"));
        }
    } else {
        render_known(
            field
                .get("value")
                .expect("validated known fields contain value"),
            &mut body,
        );
    }
    sections.push(Section::new(spec.key, spec.droppable, body, policy));
}

/// W3 N2: mark the whole items of a known field section just pushed: one item
/// per line for lists, one item for a single field (its lines after the
/// heading, a note included).
fn itemize(sections: &mut [Section], fields: &Map<String, Value>, name: &str, list: bool) {
    let Some(section) = sections.last_mut() else {
        return;
    };
    if fields[name]["state"] != "known" || section.lines.len() <= 2 {
        return;
    }
    let end = section.lines.len();
    section.items = if list {
        (2..end)
            .filter(|index| section.lines[*index].starts_with("- "))
            .enumerate()
            .map(|(position, index)| Item {
                reference: position.to_string(),
                lines: index..index + 1,
                title: None,
            })
            .collect()
    } else {
        vec![Item {
            reference: "0".into(),
            lines: 2..end,
            title: None,
        }]
    };
}

/// Render an Agent projection and its existing-ledger diagnostic record.
///
/// This function performs no I/O and has no authority to start, save, select,
/// adjudicate, or append a ledger record. Duplicate-key rejection belongs to
/// the caller that parses JSON into `Value`.
pub fn render(input: &Value, policy: &Value, now: &str, trigger: &str) -> Result<Value, String> {
    let _timing = crate::timing::span("render.first_screen");
    // W3 N3: every shape of one start delivers the same items. The compact
    // (MCP) shape takes the plan the full shape chose, and chooses its own
    // only when that plan does not fit it (recorded as `plan_basis`).
    let forced = if trigger == "mcp" && parse_policy(policy)?.whole_items {
        Some(render_planned(input, policy, now, "agent", None)?.1)
    } else {
        None
    };
    Ok(render_planned(input, policy, now, trigger, forced.as_ref())?.0)
}

fn render_planned(
    input: &Value,
    policy: &Value,
    _now: &str,
    trigger: &str,
    forced: Option<&Plan>,
) -> Result<(Value, Plan), String> {
    let policy = parse_policy(policy)?;
    let input = parse_input(input)?;
    let compact = trigger == "mcp";
    let start = input.start;
    let work_id = start.get("work_id").and_then(Value::as_str);
    let work_flag = work_id
        .map(|id| format!(" --work-id {id}"))
        .unwrap_or_default();
    let continuation = start.get("continuation").and_then(Value::as_object);
    let fields = fields_of(input.capsule);

    // Preserve the host-wide hook's silent no-memory behavior, but only after
    // the selected policy and normalized renderer input have been validated.
    // Agent mode still renders the ordinary fresh projection.
    if trigger == "hook"
        && start.get("result").and_then(Value::as_str) == Some("ready")
        && start.get("mode").and_then(Value::as_str) == Some("fresh")
        && continuation.is_none()
        && start.get("retained_checkpoint").is_none()
        && start.get("previous").is_none()
        && input.capsule.is_none()
        && start.get("unassigned").is_none()
    {
        return Ok((
            json!({"text":"", "record":Value::Null}),
            Plan(BTreeMap::new()),
        ));
    }

    let mut dimensions: Vec<String> = start
        .get("mismatch_dimensions")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if let Some(moved) = continuation
        .and_then(|continuation| continuation.get("basis_moved"))
        .and_then(Value::as_object)
    {
        if moved.contains_key("current_line") {
            dimensions.push("branch_ref".into());
        }
        if moved.get("saved_head") != moved.get("current_head") {
            dimensions.push("head".into());
        }
        dimensions.push("dirty_fingerprint".into());
    }

    let basis_head = input
        .capsule
        .and_then(|capsule| capsule.get("workspace_identity"))
        .and_then(Value::as_object)
        .and_then(|identity| identity.get("head"))
        .and_then(Value::as_str);
    let head = input
        .facts
        .get("head")
        .and_then(Value::as_str)
        .expect("validated facts contain head");
    let head_moved = dimensions.iter().any(|dimension| dimension == "head")
        || basis_head.is_some_and(|basis_head| basis_head != head);
    let tree_moved = dimensions
        .iter()
        .any(|dimension| dimension == "dirty_fingerprint");
    // Main's byte checks are a stronger observation than Git's index/worktree
    // proxy (for example, assume-unchanged can hide a touched-file mutation).
    let code_changed = head_moved || tree_moved || !input.touched_changed.is_empty();

    let touched = input
        .capsule
        .and_then(|capsule| capsule.get("touched_files"))
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty());
    let tier_for = |changed: bool| -> String {
        let tier_key = if !changed {
            "unchanged"
        } else if touched.is_none() {
            "no_touched_list"
        } else if !input.touched_changed.is_empty() {
            "touched_changed"
        } else {
            "elsewhere_changed"
        };
        policy
            .tiers
            .get(tier_key)
            .expect("validated policy has all tiers")
            .clone()
    };
    let tier = tier_for(code_changed);
    // A stage or evidence list this save inherited from a save on another
    // basis is judged against that basis: the carrying save re-checked nothing.
    let inherited_moved = |name: &str| input.field_basis_moved.contains(&name);
    let field_tier = |name: &str| tier_for(code_changed || inherited_moved(name));
    let closed_without_evidence = closure_without_evidence(&input);
    let evidence_validities = evidence_validities(&input, &policy, &field_tier("evidenceRefs"));

    let ready = start.get("result").and_then(Value::as_str) == Some("ready");
    let workspace = start.get("workspace").and_then(Value::as_str).unwrap_or("");
    let mut header = vec![
        if compact {
            "# Cord task state (navigation)"
        } else {
            "# Cord PLG handoff projection"
        }
        .into(),
        String::new(),
        format!(
            "- result: {}",
            start.get("result").and_then(Value::as_str).unwrap_or("")
        ),
    ];
    if ready {
        header.push(format!(
            "- mode: {}",
            start.get("mode").and_then(Value::as_str).unwrap_or("")
        ));
        header.push(format!("- workspace: {workspace}"));
        // W2: which task this is, always visible (the header is never dropped
        // for budget); how its `next` came to be, in the capsule's own word.
        if let Some(task) = start.get("task").and_then(Value::as_object) {
            let selection = task
                .get("selection")
                .and_then(Value::as_str)
                .unwrap_or("none");
            let id = task.get("work_id").and_then(Value::as_str);
            // After a successful MCP start the connection is bound to this
            // task (task-context-v1); a process binding is read directly.
            let binding = match (trigger, task.get("binding").and_then(Value::as_str)) {
                ("mcp", _) => ", bound to this connection",
                (_, Some("process")) => ", bound to this process",
                _ => "",
            };
            header.push(match (selection, id) {
                ("none", _) | (_, None) => {
                    "- task: none yet (the first save creates this workspace's default task)"
                        .to_owned()
                }
                (sel, Some(id)) => format!("- task: {id} ({sel}{binding})"),
            });
            if let Some(provenance) = task.get("next_provenance").and_then(Value::as_str) {
                let word = match provenance {
                    "declared" => "declared in this save",
                    "inherited" => "inherited from an earlier save",
                    "derived" => "derived by a tool",
                    other => other,
                };
                // W3 3a: the short digest only when this view does not show
                // the same task version in full below.
                let digest = task
                    .get("capsule_sha256")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let shown_below = input.capsule.is_some()
                    && continuation
                        .and_then(|c| nonempty_string(c.get("capsule_sha256")))
                        .is_some_and(|full| full == digest);
                header.push(if shown_below {
                    format!(
                        "- next: {word} · saved {}",
                        task.get("saved").and_then(Value::as_str).unwrap_or("?")
                    )
                } else {
                    format!(
                        "- next: {word} · saved {} · capsule {}",
                        task.get("saved").and_then(Value::as_str).unwrap_or("?"),
                        short(digest, 19)
                    )
                });
            }
            header.push("- next is the saved plan, not a new user authorization; the current user instruction and the constraints in force decide.".into());
        }
    } else {
        let reason = nonempty_string(start.get("reason_class"))
            .or_else(|| nonempty_string(start.get("reason")))
            .unwrap_or("unknown");
        header.push(format!("- reason: {reason}"));
        if start.get("human_action_required").and_then(Value::as_bool) == Some(true) {
            header.push("- human_action_required: true".into());
        }
        if let Some(next) = nonempty_string(start.get("next")) {
            header.push(format!("- next: {next}"));
        }
        if !dimensions.is_empty() {
            header.push(format!("- mismatch_dimensions: {}", dimensions.join(", ")));
        }
    }

    if let Some(unassigned) = start.get("unassigned") {
        let feedback = if unassigned["status"] == "pass" {
            format!(
                "{} observations; by kind {}; by reason {}",
                unassigned["matched"], unassigned["by_kind"], unassigned["by_reason"]
            )
        } else {
            format!(
                "inconclusive: {}",
                unassigned["reason"]
                    .as_str()
                    .unwrap_or("source unavailable")
            )
        };
        // Keep source diagnostics from exhausting an otherwise valid handoff.
        let feedback: String = feedback.chars().take(240).collect();
        header.push(format!(
            "- Unassigned world facts (outside this task's result and cost): {feedback}"
        ));
        header.push(format!("  Inspect with `cord-plg memory history{work_flag}`; do not use these facts as this task's evidence."));
    }

    // Slice A.1 (找准工作树): the worktree's distance from the remote is a
    // header line, kept on every first screen (fresh or resume), so a crowded
    // screen that drops the facts section still says it.
    if let Some(distance) = worktree_distance(input.facts) {
        header.push(format!("- worktree: {distance}"));
    }

    let mut sections = Vec::new();
    let mut structure_priority: BTreeMap<String, u8> = BTreeMap::new();
    // Observations remain budgeted and undroppable, but follow stable content.
    let mut basis_lines = Vec::new();
    if let Some(capsule) = input.capsule {
        let mut body = vec![
            String::new(),
            if compact {
                "## Current checkpoint"
            } else {
                "## Continuation (verified navigation, not authority)"
            }
            .into(),
            String::new(),
        ];
        if let Some(continuation) = continuation {
            for key in ["capsule_locator", "capsule_sha256", "call_id"] {
                if compact && key != "capsule_sha256" {
                    continue;
                }
                if let Some(value) = nonempty_string(continuation.get(key)) {
                    // W3 3a: `not_run` is no new execution fact to read; the
                    // record and JSON keep the field.
                    if key == "call_id" && value == "not_run" {
                        continue;
                    }
                    body.push(format!("- {key}: {value}"));
                }
            }
        } else {
            body.push(format!(
                "- capsule: {} (selected checkpoint; this workspace has drifted from it — the durable half below still applies, the code-bound half needs re-verification)",
                input.capsule_source.unwrap_or("None")
            ));
        }
        let provider = capsule
            .get("basis_provider")
            .and_then(Value::as_str)
            .unwrap_or("git");
        let saved = basis_head
            .map(|head| short(head, 12))
            .unwrap_or_else(|| "?".into());
        let mut basis_line = format!("- basis: {provider} {saved}");
        if head_moved {
            basis_line.push_str(&format!(" → now {} (moved)", short(head, 12)));
        } else {
            basis_line.push_str(" (same)");
        }
        if tree_moved {
            basis_line.push_str("; state changed since checkpoint");
        }
        // Combined plan G: say how a Git head moved; conclusions from the
        // old basis stay tied to it (the validity lines below).
        match continuation
            .and_then(|c| c.get("basis_moved"))
            .and_then(|m| m["relation"].as_str())
        {
            Some("rewind") => basis_line.push_str(
                "; rewound to an earlier commit: conclusions from the saved basis do not apply as is",
            ),
            Some("diverged") => basis_line.push_str(
                "; another line (branch switch or rebase), not a step forward: conclusions from the saved basis do not apply as is",
            ),
            _ => {}
        }
        if continuation
            .and_then(|c| c.get("basis_moved"))
            .is_some_and(|m| m["version_rollback"] == true)
        {
            basis_line.push_str(
                "; this version was seen earlier in this task (a rollback, not a step forward)",
            );
        }
        basis_lines.push(basis_line);
        body.extend(input.workflow_lines.iter().map(|line| (*line).to_owned()));
        if !closed_without_evidence.is_empty() {
            body.push(format!(
                "- {} obligation(s) closed since the previous checkpoint with no evidence recorded — unresolved {}: check what closed them",
                closed_without_evidence.len(), policy.closure_without_evidence
            ));
        }
        if code_changed {
            if let Some(touched) = touched {
                if !input.touched_changed.is_empty() {
                    let shown = input
                        .touched_changed
                        .iter()
                        .take(8)
                        .copied()
                        .collect::<Vec<_>>()
                        .join(", ");
                    let extra = if input.touched_changed.len() > 8 {
                        format!(" … +{}", input.touched_changed.len() - 8)
                    } else {
                        String::new()
                    };
                    basis_lines.push(format!(
                        "- touched files changed: {shown}{extra} — code-bound half is {tier} (policy {})",
                        policy.id
                    ));
                } else {
                    basis_lines.push(format!(
                        "- {} file(s) changed elsewhere, none of the {} this work touched — code-bound half is {tier} (policy {})",
                        input.elsewhere_changed.len(),
                        touched.len(), policy.id
                    ));
                }
            }
        }
        sections.push(Section::new("continuation", false, body, &policy));

        if let Some(fields) = fields {
            let provenance = capsule.get("provenance").and_then(Value::as_object);
            let unresolved_tag = field_validity(
                "unresolved",
                &policy,
                &tier,
                !closed_without_evidence.is_empty(),
            );
            push_field_section(
                &mut sections,
                &policy,
                fields,
                provenance,
                FieldSection {
                    key: "unresolved",
                    title: "Unresolved obligations (never dropped)",
                    name: "unresolved",
                    tag: &unresolved_tag,
                    droppable: false,
                },
                |value, body| {
                    body.extend(
                        value
                            .as_array()
                            .expect("validated unresolved is an array")
                            .iter()
                            .enumerate()
                            .map(|(index, item)| {
                                let text = item.as_str().unwrap();
                                match source_suffix(input.obligation_sources, text) {
                                    Some(suffix) => format!("- [{index}] {text}{suffix}"),
                                    None => format!("- [{index}] {text}"),
                                }
                            }),
                    );
                },
            );
            if policy.whole_items {
                itemize(&mut sections, fields, "unresolved", true);
            }
            // The task structure in force: what the task holds now (requirements,
            // boundaries, pending relaxations, recent revocations). Never dropped
            // for budget: a boundary that falls off the first screen is lost.
            if policy.whole_items {
                if let Some(view) = crate::task_structure::decision_groups(
                    capsule.get("structure").unwrap_or(&Value::Null),
                    input.structure_review,
                    input.now_identity,
                    code_changed,
                    false,
                    input.confirm_task.as_ref(),
                ) {
                    let mut section = Section::new(
                        "structure",
                        false,
                        vec![
                            "### Task structure — kept by Cord from the user's words".to_owned(),
                            view.header,
                        ],
                        &policy,
                    );
                    for (title, items) in view.groups {
                        if items.is_empty() {
                            continue;
                        }
                        let at = section.lines.len();
                        section.lines.push(title);
                        for item in items {
                            structure_priority.insert(item.id.clone(), item.priority);
                            section.items.push(Item {
                                reference: item.id,
                                lines: section.lines.len()..section.lines.len() + 1,
                                title: Some(at),
                            });
                            section.lines.push(item.line);
                        }
                    }
                    section.lines.push(
                        "Where Constraints below differ, this structure is authoritative; Constraints are the agent's own declarations.".into(),
                    );
                    sections.push(section);
                }
            } else if let Some(view) = crate::task_structure::decision_view_with(
                capsule.get("structure").unwrap_or(&Value::Null),
                input.structure_review,
                input.now_identity,
                code_changed,
                false,
                1500,
                work_id,
                input.confirm_task.as_ref(),
            ) {
                let mut body =
                    vec!["### Task structure — kept by Cord from the user's words".to_owned()];
                body.extend(view.lines().map(str::to_owned));
                body.push(
                    "Where Constraints below differ, this structure is authoritative; Constraints are the agent's own declarations.".into(),
                );
                sections.push(Section::new("structure", false, body, &policy));
            }
            // Step 4d: the task's recorded checks, each judged against the code
            // observed now (head and dirty fingerprint).
            if let Some(view) = capsule.get("experience").and_then(|e| {
                crate::task_structure::experience_view(e, Some(&json!(input.facts)), false)
            }) {
                let mut body = vec!["### Recent checks — recorded by Cord".to_owned()];
                body.extend(view.lines().skip(1).map(str::to_owned));
                sections.push(Section::new("experience", true, body, &policy));
            }
            // P1: the project goal the user confirmed, before this task's own
            // objective and never merged into it. Kept whole: it is authority.
            if let Some(body) = input.project.and_then(project_lines) {
                sections.push(Section::new("project", false, body, &policy));
            }
            let objective_tag = field_validity("objective", &policy, &tier, false);
            push_field_section(
                &mut sections,
                &policy,
                fields,
                provenance,
                FieldSection {
                    key: "objective",
                    title: "Objective",
                    name: "objective",
                    tag: &objective_tag,
                    droppable: true,
                },
                |value, body| body.push(format!("- {}", value.as_str().unwrap())),
            );
            if policy.whole_items {
                itemize(&mut sections, fields, "objective", false);
            }
            let constraints_tag = field_validity("constraints", &policy, &tier, false);
            push_field_section(
                &mut sections,
                &policy,
                fields,
                provenance,
                FieldSection {
                    key: "constraints",
                    title: "Constraints",
                    name: "constraints",
                    tag: &constraints_tag,
                    droppable: true,
                },
                |value, body| {
                    body.extend(
                        value
                            .as_array()
                            .expect("validated constraints is an array")
                            .iter()
                            .map(|item| format!("- {}", item.as_str().unwrap())),
                    );
                },
            );
            if policy.whole_items {
                itemize(&mut sections, fields, "constraints", true);
            }
            let next_tag = field_validity("next", &policy, &tier, false);
            push_field_section(
                &mut sections,
                &policy,
                fields,
                provenance,
                FieldSection {
                    key: "next",
                    title: "Next",
                    name: "next",
                    tag: &next_tag,
                    droppable: true,
                },
                |value, body| {
                    let next = value.as_object().expect("validated next is an object");
                    body.push(format!(
                        "- [{}] {}",
                        next.get("kind")
                            .and_then(Value::as_str)
                            .unwrap_or("instruction"),
                        next.get("text").and_then(Value::as_str).unwrap_or("")
                    ));
                    if code_changed {
                        body.push("- note: code changed since this was written; re-check stage and evidence before following it".into());
                    }
                },
            );
            if policy.whole_items {
                itemize(&mut sections, fields, "next", false);
            }
            let evidence_tag =
                field_validity("evidenceRefs", &policy, &field_tier("evidenceRefs"), false);
            push_field_section(
                &mut sections,
                &policy,
                fields,
                provenance,
                FieldSection {
                    key: "evidence",
                    title: "Evidence (locators only; read on demand)",
                    name: "evidenceRefs",
                    tag: &evidence_tag,
                    droppable: true,
                },
                |value, body| {
                    for (index, reference) in value
                        .as_array()
                        .expect("validated evidence is an array")
                        .iter()
                        .enumerate()
                    {
                        let reference = reference
                            .as_object()
                            .expect("validated evidence ref is an object");
                        let locator = reference
                            .get("locator")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let mut extra = reference
                            .get("note")
                            .and_then(Value::as_str)
                            .filter(|note| !note.is_empty())
                            .map(|note| format!(" — {note}"))
                            .unwrap_or_default();
                        if compact {
                            extra.clear();
                        }
                        if let Some(metric) =
                            reference.get("metric").filter(|value| !value.is_null())
                        {
                            extra = format!(" = {}{extra}", value_string(Some(metric), ""));
                        }
                        body.push(format!(
                            "- {}: {locator}{extra}",
                            evidence_validities[index]
                        ));
                    }
                    if code_changed {
                        body.push("- note: evidence was recorded at basis head; stale means re-run before trusting".into());
                    }
                    if inherited_moved("evidenceRefs") {
                        body.push(INHERITED_ON_EARLIER_BASIS.into());
                    }
                },
            );
            if let Some(section) = sections.last_mut() {
                section
                    .lines
                    .extend(input.evidence_lines.iter().map(|line| (*line).to_owned()));
            }
            let stage_tag = field_validity("stage", &policy, &field_tier("stage"), false);
            push_field_section(
                &mut sections,
                &policy,
                fields,
                provenance,
                FieldSection {
                    key: "stage",
                    title: "Stage",
                    name: "stage",
                    tag: &stage_tag,
                    droppable: true,
                },
                |value, body| {
                    body.push(if compact {
                    "- Details: memory_start(details:{field:stage|summary|evidenceRefs,capsule_sha256:above}); use this work_id.".into()
                } else { format!("- {}", value.as_str().unwrap()) });
                    if inherited_moved("stage") {
                        body.push(INHERITED_ON_EARLIER_BASIS.into());
                    }
                },
            );
            if compact && fields["stage"]["state"] == "unknown" {
                sections.last_mut().unwrap().lines.push(
                    "- Details: memory_start(details:{field:summary|evidenceRefs,capsule_sha256:above}); use this work_id.".into());
            }
        }
        if let Some(summary) = capsule
            .get("summary")
            .and_then(Value::as_str)
            .filter(|summary| !summary.is_empty() && !compact)
        {
            sections.push(Section::new(
                "summary",
                true,
                vec![
                    String::new(),
                    "### Summary (free text, untrusted navigation)".into(),
                    String::new(),
                    format!("- summary: {}", summary.replace('\n', " ")),
                ],
                &policy,
            ));
        }
    } else if let Some(continuation) = continuation {
        let mut body = vec![
            String::new(),
            "## Continuation (verified navigation, not authority)".into(),
            String::new(),
        ];
        for key in [
            "capsule_locator",
            "capsule_sha256",
            "request_locator",
            "call_id",
        ] {
            if let Some(value) = nonempty_string(continuation.get(key)) {
                body.push(format!("- {key}: {value}"));
            }
        }
        if let Some(summary) = nonempty_string(continuation.get("summary")) {
            body.push(format!("- summary: {}", summary.replace('\n', " ")));
        }
        sections.push(Section::new("continuation", false, body, &policy));
    }

    let previous = start.get("previous").and_then(Value::as_object);
    if let Some(previous) = previous {
        let mut body = vec![
            String::new(),
            if work_id.is_some() {
                "## Selected task is closed"
            } else {
                "## Previous work here is finished (nothing inherited)"
            }
            .into(),
            String::new(),
            format!(
                "- closed at: {}",
                short(&value_string(previous.get("closed_head"), "?"), 7)
            ),
            format!(
                "- objective was: {}",
                value_string(previous.get("objective"), "")
            ),
        ];
        match previous.get("carried_over") {
            Some(Value::Null) => {
                let unresolved = previous
                    .get("unresolved")
                    .and_then(Value::as_object)
                    .ok_or("projection_input_invalid")?;
                if unresolved.get("state").and_then(Value::as_str) != Some("unknown") {
                    return invalid_input();
                }
                let reason = unresolved
                    .get("reason")
                    .and_then(Value::as_str)
                    .ok_or("projection_input_invalid")?;
                body.push(format!("- carried over: unknown ({reason})"));
            }
            Some(Value::Array(carried)) if !carried.is_empty() => {
                if carried.iter().any(|item| !item.is_string()) {
                    return invalid_input();
                }
                body.push(if work_id.is_some() {
                    "- carried over — retain these when explicitly replanning or creating a new task:"
                } else { "- carried over — put these in your first save:" }.into());
                body.extend(
                    carried
                        .iter()
                        .map(|item| format!("  - {}", item.as_str().unwrap())),
                );
            }
            Some(Value::Array(_)) | None => {}
            Some(_) => return invalid_input(),
        }
        body.push(format!(
            "- retained: {}",
            value_string(previous.get("capsule_locator"), "")
        ));
        sections.push(Section::new("previous", false, body, &policy));
    }

    if previous.is_none() {
        if let Some(retained) = start.get("retained_checkpoint").and_then(Value::as_object) {
            let mut body = vec![
                String::new(),
                "## Retained checkpoint (not selected for this work)".into(),
                String::new(),
            ];
            for key in ["capsule_locator", "capsule_sha256"] {
                if let Some(value) = nonempty_string(retained.get(key)) {
                    body.push(format!("- {key}: {value}"));
                }
            }
            sections.push(Section::new("retained", true, body, &policy));
        }
    }

    let branch = value_string(input.facts.get("branch"), "None");
    let head_short = input
        .facts
        .get("head_short")
        .and_then(Value::as_str)
        .expect("validated facts contain head_short");
    let dirty = value_string(input.facts.get("dirty"), "0");
    let upstream = input
        .facts
        .get("upstream")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if input.facts.get("upstream_status").and_then(Value::as_str) == Some("unavailable") {
                "unknown (upstream unavailable)".into()
            } else {
                "unknown (no upstream)".into()
            }
        });
    let basis = input
        .facts
        .get("basis")
        .and_then(Value::as_str)
        .unwrap_or("git");
    let fact_lines = if basis == "git" {
        let mut lines = vec![
            String::new(),
            "## Fresh workspace facts (read now; not authority)".into(),
            String::new(),
            format!("- branch: {branch}"),
            format!("- head: {head_short}"),
            format!("- dirty_files: {dirty}"),
            format!("- unpushed_commits: {upstream}"),
        ];
        lines.extend(worktree_fact_lines(input.facts));
        lines
    } else {
        vec![
            String::new(),
            format!("## Fresh {basis} facts (read now; not authority)"),
            String::new(),
            format!("- basis: {basis}"),
            format!("- line: {branch}"),
            format!("- version: {head_short}"),
            format!("- files_diverged_from_manifest: {dirty}"),
        ]
    };
    sections.push(Section::new("facts", true, fact_lines, &policy));

    // F4 index line: earlier instructions are kept verbatim and read on
    // demand, not summarized here. No count: a count needs this work's start,
    // which belongs to the task boundary (R2), not to one display line.
    if start.get("mode").and_then(Value::as_str) == Some("resume")
        && policy.order.iter().any(|key| key == "history")
    {
        let body = vec![
            String::new(),
            "### Earlier task instructions (verbatim where the host records them)".into(),
            if compact {
                "- memory_start(history:{kind:prompt}); use this work_id.".into()
            } else {
                match work_id {
                Some(id) => format!("- read on demand: `memory_start` with `work_id: \"{id}\"` and `history: {{\"kind\": \"prompt\"}}`, or `cord-plg memory history --kind prompt{work_flag}`"),
                None => "- read on demand: `memory_start` with `history: {\"kind\": \"prompt\"}`, or `cord-plg memory history --kind prompt`".into(),
            }
            },
        ];
        sections.push(Section::new("history", true, body, &policy));
    }

    // L3 decision frame: facts for the agent's own judgement of its position
    // against the goal; never a verdict. Only when the caller computed it.
    // W2: how to work on something else here, by binding state; droppable, so
    // it never displaces a requirement or an obligation.
    if start
        .get("task")
        .and_then(|t| t.get("selection"))
        .and_then(Value::as_str)
        == Some("default")
    {
        let help = if trigger == "mcp" {
            "- This connection is bound to this task. For different work: create it with `cord-plg --json start --new-task` (returns a work_id), then on a separate connection make `memory_start` with that `work_id` the first call. This connection does not switch."
        } else {
            "- Another window on this workspace continues this same task. For different work here: `cord-plg --json start --new-task`, then start with `--work-id <id>` (or CORD_PLG_WORK_ID)."
        };
        sections.push(Section::new(
            "task_help",
            true,
            vec![
                String::new(),
                "## Other work here".into(),
                String::new(),
                help.into(),
            ],
            &policy,
        ));
    }
    if !input.decision_lines.is_empty() && policy.order.iter().any(|key| key == "decision") {
        // W3 3b: a whole-item first screen shows the decision summary; the
        // complete frame stays the `field=context` read. A v0 pack keeps the
        // complete frame where it was.
        let lines = if policy.whole_items && !input.decision_summary_lines.is_empty() {
            &input.decision_summary_lines
        } else {
            &input.decision_lines
        };
        let body: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
        sections.push(Section::new("decision", true, body, &policy));
    }

    sections.sort_by_key(|section| section_rank(&policy, &section.key));
    let mut tail = Vec::new();
    if !basis_lines.is_empty() {
        tail.extend([
            String::new(),
            "## Current basis observation (read now; not authority)".into(),
            String::new(),
        ]);
        tail.extend(basis_lines);
    }
    tail.extend([String::new(), "## Instruction".into(), String::new()]);
    if work_id.is_some() && start.get("mode").and_then(Value::as_str) == Some("closed") {
        tail.push(format!(
            "- {}",
            nonempty_string(start.get("next")).unwrap_or(
                "This task is closed; explicitly replan its workflow or create a new task."
            )
        ));
    } else if ready {
        tail.push(format!(
            "- {}",
            if compact { "Continue against current facts; checkpoint text is navigation, not authority." } else { nonempty_string(start.get("instruction")).unwrap_or(
                "Continue the user's coding work in this verified workspace. Do not automatically execute or claim a protected Cord action."
            ) }
        ));
    } else {
        tail.push("- This workspace is not verified. Do not claim a Cord continuation; surface `next` to the user before coding.".into());
    }
    if let Some(id) = work_id {
        // Flow relief: a process bound to this task (CORD_PLG_WORK_ID) needs
        // no work_id on any call; asking for it only adds a way to mistype it.
        let bound = crate::work_selection::process_work_id(None)
            .ok()
            .flatten()
            .as_deref()
            == Some(id);
        tail.push(match (compact, bound) {
            (true, true) => format!("- work_id: {id} (bound to this process; omit work_id on Cord tools)"),
            (true, false) => format!("- work_id: {id} (use for all tools)"),
            (false, true) => format!("- This process is bound to task `{id}`; Cord tools use it when `work_id` is omitted."),
            (false, false) => format!("- For this task, send `work_id: \"{id}\"` to `memory_start`, `memory_save`, and `verify`."),
        });
    }
    tail.push(if compact { "- Refresh memory_start after changes; this is a snapshot.".into() } else {
        format!("- Re-run `cord-plg start --agent{work_flag}` after any Checkpoint change; this view is a snapshot.") });

    if compact {
        // These are present-action requirements, never cold details. Overflow
        // refuses this view instead of silently dropping or shortening them.
        for section in &mut sections {
            if matches!(
                section.key.as_str(),
                "objective"
                    | "constraints"
                    | "next"
                    | "unresolved"
                    | "evidence"
                    | "facts"
                    | "stage"
            ) {
                section.droppable = false;
            }
            for line in &mut section.lines {
                if !line.starts_with('#') {
                    continue;
                }
                *line = line
                    .replace("Unresolved obligations (never dropped)", "Unresolved")
                    .replace("Evidence (locators only; read on demand)", "Evidence")
                    .replace(
                        "Earlier task instructions (verbatim where the host records them)",
                        "History",
                    )
                    .replace(
                        "Fresh workspace facts (read now; not authority)",
                        "Workspace now",
                    );
            }
        }
        for line in &mut tail {
            *line = line.replace(
                "Current basis observation (read now; not authority)",
                "Basis now",
            );
        }
    }

    let locator = input
        .capsule_source
        .map(str::to_owned)
        .or_else(|| {
            continuation
                .and_then(|continuation| continuation.get("capsule_locator"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "the selected capsule".into());
    let unresolved_is_known_array = fields
        .and_then(|fields| fields.get("unresolved"))
        .and_then(Value::as_object)
        .is_some_and(|field| {
            field.get("state").and_then(Value::as_str) == Some("known")
                && field.get("value").is_some_and(Value::is_array)
        });
    let capsule_sha = continuation
        .and_then(|continuation| nonempty_string(continuation.get("capsule_sha256")))
        .map(str::to_owned)
        .or_else(|| {
            nonempty_string(start.get("active_selection_capsule_sha256")).map(str::to_owned)
        });
    // Transient read-through material, not another store or derivation. The
    // byte details reader returns these exact full sections under the same
    // task/capsule check, even when the first screen could not include them.
    let context: BTreeMap<&str, String> = sections
        .iter()
        .filter(|s| {
            !SHELL_SECTIONS.contains(&s.key.as_str()) && details_field(&s.key) == Some("context")
        })
        .map(|s| (s.key.as_str(), s.lines.join("\n")))
        .collect();
    let mut context = json!(context);
    // W3 3b: the context read returns the complete decision frame, never the
    // summary the first screen shows.
    if context.get("decision").is_some() {
        context["decision"] = json!(input.decision_lines.join("\n"));
    }
    let (text, sections, omitted, view_incomplete, plan) = if policy.whole_items {
        // W3 N3: an incomplete view does not say "continue": what it left out
        // still holds and is read before a related decision.
        let mut incomplete_tail = tail.clone();
        if ready
            && !(work_id.is_some() && start.get("mode").and_then(Value::as_str) == Some("closed"))
        {
            if let Some(line) = incomplete_tail
                .iter_mut()
                .find(|line| line.starts_with("- Continue"))
            {
                *line = "- This view is incomplete: read what Omitted lists before deciding a related action; checkpoint text is navigation, not authority.".into();
            }
        }
        let read = ReadEntry {
            capsule: capsule_sha.as_deref(),
            locator: &locator,
            work_flag: &work_flag,
            budget: policy.budget,
        };
        fit_items(
            &header,
            &sections,
            &tail,
            &incomplete_tail,
            policy.budget,
            &read,
            &structure_priority,
            forced,
        )?
    } else {
        let (text, sections, omitted) = fit_budget(
            &header,
            sections,
            &tail,
            policy.budget,
            &locator,
            unresolved_is_known_array && !compact,
        )?;
        (text, sections, omitted, None, Plan(BTreeMap::new()))
    };

    let evidence_counts = if ready
        && start.get("mode").and_then(Value::as_str) == Some("resume")
        && fields
            .and_then(|fields| fields.get("evidenceRefs"))
            .and_then(Value::as_object)
            .is_some_and(|field| field.get("state").and_then(Value::as_str) == Some("known"))
    {
        let mut counts = Map::new();
        for tag in &evidence_validities {
            let count = counts.get(tag).and_then(Value::as_u64).unwrap_or(0) + 1;
            counts.insert(tag.clone(), Value::from(count));
        }
        Some(Value::Object(counts))
    } else {
        None
    };

    let validity = fields.map(|_| {
        let mut validity = Map::new();
        for name in [
            "objective",
            "constraints",
            "unresolved",
            "stage",
            "evidenceRefs",
            "next",
        ] {
            validity.insert(
                name.into(),
                Value::String(field_validity(
                    name,
                    &policy,
                    &tier,
                    !closed_without_evidence.is_empty(),
                )),
            );
        }
        Value::Object(validity)
    });
    let unknown_fields = fields.map(|fields| {
        Value::Array(
            fields
                .iter()
                .filter(|(_, field)| field.get("state").and_then(Value::as_str) == Some("unknown"))
                .map(|(name, _)| Value::String(name.clone()))
                .collect(),
        )
    });
    let workflow = input
        .capsule
        .and_then(|capsule| capsule.get("workflow"))
        .and_then(Value::as_object)
        .map(|workflow| {
            json!({
                "spec": workflow.get("spec").cloned().unwrap_or(Value::Null),
                "phase": workflow.get("phase").cloned().unwrap_or(Value::Null),
            })
        });
    let sections_given: Vec<Value> = sections
        .iter()
        .filter(|section| section.key != "omitted" && section.key != "incomplete")
        .map(|section| Value::String(section.key.clone()))
        .collect();
    let mut record = json!({
        "kind": "projection",
        "renderer": if compact { MCP_RENDERER } else { RENDERER },
        "trigger": trigger,
        "policy": policy.id,
        "result": start.get("result").cloned().unwrap_or(Value::Null),
        "mode": start.get("mode").cloned().unwrap_or(Value::Null),
        "reason_class": start.get("reason_class").cloned().unwrap_or(Value::Null),
        "workspace": workspace,
        "head": if head_short.is_empty() { Value::Null } else { Value::String(head_short.into()) },
        "capsule_sha256": capsule_sha.map(Value::String).unwrap_or(Value::Null),
        "capsule_schema": input.capsule.and_then(|capsule| capsule.get("schema_version")).cloned().unwrap_or(Value::Null),
        "basis": input.facts.get("basis").cloned().unwrap_or(Value::Null),
        "code_changed": code_changed,
        "validity": validity.unwrap_or(Value::Null),
        "evidence_validity_counts": evidence_counts.unwrap_or(Value::Null),
        "workflow": workflow.unwrap_or(Value::Null),
        "unknown_fields": unknown_fields.unwrap_or(Value::Null),
        "sections_given": sections_given,
        "sections_omitted": omitted,
        "bytes": text.len(),
        "text_sha256": crate::checkpoint_format::digest(text.as_bytes()),
        "budget": policy.budget,
    });
    if compact {
        record["evidence_validities"] = json!(evidence_validities);
    }
    if policy.whole_items {
        record["selection"] = json!("whole_items");
        record["view_incomplete"] = view_incomplete.unwrap_or(Value::Null);
        if let Some(forced) = forced {
            record["plan_basis"] = json!(if *forced == plan
                || forced.0.is_empty() && plan.0.is_empty()
            {
                "shared"
            } else {
                "own"
            });
        }
    }
    Ok((
        json!({"text": text, "record": record, "context": context}),
        plan,
    ))
}

/// The agent view of a directory start could not verify at all (outside Git,
/// or Git unusable): no basis facts and no capsule, only the refusal. Same
/// words and diagnostic record as the compatibility renderer.
pub fn render_unverified(
    start: &Value,
    workspace: &str,
    policy: &Value,
    trigger: &str,
) -> Result<Value, String> {
    let _timing = crate::timing::span("render.unverified");
    let policy = parse_policy(policy)?;
    let reason = start["reason_class"].as_str().unwrap_or("unknown");
    let mut lines = vec![
        "# Cord PLG handoff projection".to_owned(),
        String::new(),
        "- result: failed".into(),
        format!("- reason: {reason}"),
    ];
    if start["human_action_required"] == true {
        lines.push("- human_action_required: true".into());
    }
    if let Some(next) = nonempty_string(start.get("next")) {
        lines.push(format!("- next: {next}"));
    }
    if let Some(binding) = start.get("binding").filter(|b| b.is_object()) {
        // W2 (review of #350, F1): the session binding does not apply; say which.
        lines.push(format!(
            "- binding: task {} in {} ({})",
            binding["work_id"].as_str().unwrap_or("?"),
            binding["workspace"].as_str().unwrap_or("?"),
            binding["state"].as_str().unwrap_or("?")
        ));
    }
    if let Some(rows) = start.get("workspaces_recent").and_then(Value::as_array) {
        // W2: saved work elsewhere; not loaded, not selected.
        lines.push(String::new());
        lines.push(
            crate::start_projection::recent_work_text(
                rows,
                start.get("scan_complete") == Some(&Value::Bool(true)),
                start
                    .get("scan_skipped_unreadable")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize,
            )
            .trim_end()
            .to_owned(),
        );
    }
    lines.extend([
        String::new(),
        "## Instruction".into(),
        String::new(),
        "- This workspace is not verified. Do not claim a Cord continuation; surface `next` to the user before coding.".into(),
        "- Re-run `cord-plg start --agent` after any Checkpoint change; this view is a snapshot.".into(),
    ]);
    let text = lines.join("\n") + "\n";
    let record = json!({
        "kind": "projection", "renderer": RENDERER, "trigger": trigger, "policy": policy.id,
        "result": "failed", "mode": Value::Null, "reason_class": reason,
        "workspace": workspace, "head": Value::Null, "capsule_sha256": Value::Null,
        "capsule_schema": Value::Null, "basis": "git", "code_changed": false,
        "validity": Value::Null, "evidence_validity_counts": Value::Null,
        "workflow": Value::Null, "unknown_fields": Value::Null,
        "sections_given": [], "sections_omitted": [],
        "bytes": text.len(), "text_sha256": crate::checkpoint_format::digest(text.as_bytes()),
        "budget": policy.budget,
    });
    Ok(json!({"text": text, "record": record}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> Value {
        json!({
            "kind":"cord-plg-policy",
            "id":"v0",
            "budget_bytes":8192,
            "order":["continuation","unresolved","objective","constraints","next","evidence","stage","summary","retained","facts"],
            "never_dropped":["continuation","unresolved"],
            "durable_fields":["objective","constraints","unresolved"],
            "tiers":{
                "unchanged":"fresh",
                "elsewhere_changed":"needs_review",
                "touched_changed":"stale",
                "no_touched_list":"stale"
            },
            "next_when_code_changed":"needs_review",
            "closure_without_evidence":"needs_review",
            "evidence_sha_mismatch":"invalid"
        })
    }

    fn fields() -> Value {
        json!({
            "objective":{"state":"known","value":"ship the renderer"},
            "constraints":{"state":"known","value":["pure Rust"]},
            "unresolved":{"state":"known","value":["wire Main"]},
            "stage":{"state":"known","value":"candidate"},
            "evidenceRefs":{"state":"known","value":[
                {"locator":"evidence/a","sha256":"sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}
            ]},
            "next":{"state":"known","value":{"kind":"instruction","text":"wire it"}}
        })
    }

    fn capsule(touched: Option<Value>) -> Value {
        let mut capsule = json!({
            "schema_version":"cord-plg-workspace-checkpoint/v3",
            "basis_provider":"git",
            "workspace_identity":{"head":"1111111111111111111111111111111111111111"},
            "fields":fields(),
            "summary":"short summary",
            "provenance":{"objective":"inherited","stage":"derived"}
        });
        if let Some(touched) = touched {
            capsule["touched_files"] = touched;
        }
        capsule
    }

    fn input(capsule: Value) -> Value {
        json!({
            "start":{
                "command":"start",
                "result":"ready",
                "mode":"resume",
                "workspace":"/work",
                "continuation":{
                    "capsule_locator":"file:///capsule.json",
                    "capsule_sha256":"sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                    "call_id":"not_run"
                }
            },
            "capsule":capsule,
            "capsule_source":"/capsule.json",
            "parent":null,
            "facts":{
                "basis":"git",
                "branch":"main",
                "head":"1111111111111111111111111111111111111111",
                "head_short":"111111111111",
                "dirty":0,
                "upstream":"0"
            },
            "touched_changed":[],
            "elsewhere_changed":[],
            "evidence_observations":["same"],
            "workflow_lines":[]
        })
    }

    fn output(input: &Value, policy: &Value) -> Value {
        render(input, policy, "2026-09-20T00:00:00Z", "agent").unwrap()
    }

    #[test]
    fn obligation_source_suffix_points_only_declared_items() {
        let digest = crate::memory_save::obligation_sources::text_digest("  fix   the\tpager ");
        let sources = json!({digest: {"kind": "prompt", "session": "s1", "sha256": "sha256:abcdef0123456789"}});
        let map = sources.as_object().unwrap();
        assert_eq!(
            source_suffix(Some(map), "fix the pager"),
            Some(" ← instruction sha256:abcdef01 (memory_start history:{kind:prompt})".into())
        );
        assert_eq!(source_suffix(Some(map), "Fix the pager"), None);
        assert_eq!(source_suffix(None, "fix the pager"), None);
    }

    #[test]
    fn decision_lines_form_their_own_section_only_when_ordered() {
        let mut with = input(capsule(None));
        with["decision_lines"] = json!([
            "",
            "## Decision frame",
            "- objective: x",
            "- obligations: closed 0 (with evidence 0, without 0) · open 1 — u1"
        ]);
        let mut ordered = policy();
        ordered["order"] = json!([
            "continuation",
            "decision",
            "unresolved",
            "objective",
            "constraints",
            "next",
            "evidence",
            "stage",
            "summary",
            "retained",
            "facts"
        ]);
        let text = output(&with, &ordered)["text"].as_str().unwrap().to_owned();
        let at = text.find("## Decision frame").unwrap();
        assert!(
            text.find("## Continuation").map_or(true, |c| c < at)
                && at < text.find("### Unresolved").unwrap()
        );
        let plain = output(&with, &policy())["text"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(!plain.contains("Decision frame"));
    }

    #[test]
    fn evidence_lines_follow_the_evidence_section_and_are_optional() {
        let plain = input(capsule(None));
        let mut with = plain.clone();
        with["evidence_lines"] =
            json!(["- declared checks: none in this workspace (no .cord/verify.json)"]);
        let a = output(&plain, &policy())["text"]
            .as_str()
            .unwrap()
            .to_owned();
        let b = output(&with, &policy())["text"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(!a.contains("declared checks"));
        let at = b.find("- declared checks: none").unwrap();
        assert!(b.find("### Evidence").unwrap() < at && at < b.find("### Stage").unwrap());
    }

    #[test]
    fn worktree_distance_is_a_header_line_even_when_facts_are_dropped() {
        // Slice A.1: the header carries the distance; a budget that drops the
        // facts section keeps it; local-only repositories add nothing.
        let mut tracking = input(capsule(None));
        tracking["facts"]["upstream_status"] = json!("available");
        tracking["facts"]["upstream_behind"] = json!("3");
        let text = render(&tracking, &policy(), "2026-09-20T00:00:00Z", "agent").unwrap()["text"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            text.contains("\n- worktree: 3 behind upstream (local refs, not fetched)\n"),
            "{text}"
        );
        assert!(
            text.contains("- basis: git 111111111111 (same)\n"),
            "{text}"
        );
        let mut detached = input(capsule(None));
        detached["facts"]["upstream"] = Value::Null;
        detached["facts"]["upstream_status"] = json!("not_configured");
        detached["facts"]["default_status"] = json!("available");
        detached["facts"]["default_ref"] = json!("origin/main");
        detached["facts"]["default_behind"] = json!("523");
        let text = render(&detached, &policy(), "2026-09-20T00:00:00Z", "agent").unwrap()["text"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            text.contains("\n- worktree: 523 behind origin/main (local refs, not fetched)\n"),
            "{text}"
        );
        let mut tight = policy();
        tight["budget_bytes"] = json!(1200);
        let small = render(&detached, &tight, "2026-09-20T00:00:00Z", "agent").unwrap()["text"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(!small.contains("## Fresh workspace facts"), "{small}");
        assert!(
            small.contains("- worktree: 523 behind origin/main"),
            "{small}"
        );
        let mut unknown = input(capsule(None));
        unknown["facts"]["upstream_status"] = json!("unavailable");
        unknown["facts"]["default_status"] = json!("missing");
        let text = render(&unknown, &policy(), "2026-09-20T00:00:00Z", "agent").unwrap()["text"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            text.contains("\n- worktree: distance unknown (local refs, not fetched)\n"),
            "{text}"
        );
        let mut local = input(capsule(None));
        local["facts"]["upstream"] = Value::Null;
        local["facts"]["upstream_status"] = json!("not_configured");
        local["facts"]["default_status"] = json!("not_applicable");
        let text = render(&local, &policy(), "2026-09-20T00:00:00Z", "agent").unwrap()["text"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            text.contains("- basis: git 111111111111 (same)\n"),
            "{text}"
        );
        assert!(!text.contains("- worktree:"), "{text}");
    }

    #[test]
    fn worktree_statuses_and_legacy_replay_stay_distinct() {
        let legacy = json!({});
        assert!(worktree_fact_lines(legacy.as_object().unwrap()).is_empty());
        let legacy = json!({"upstream_behind":"3"});
        assert_eq!(
            worktree_fact_lines(legacy.as_object().unwrap()),
            vec!["- behind_upstream: 3"]
        );
        let current = json!({"upstream_status":"unavailable", "default_status":"missing",
            "other_worktrees_status":"not_scanned"});
        let text = worktree_fact_lines(current.as_object().unwrap()).join("\n");
        assert!(text.contains("behind_upstream: unknown"));
        assert!(text.contains("origin/HEAD missing"));
        assert!(text.contains("other_worktrees: not scanned"));
        assert!(!text.contains("no upstream") && !text.contains("none found"));
        let local = json!({"upstream_status":"not_configured", "default_status":"not_applicable"});
        assert!(worktree_fact_lines(local.as_object().unwrap()).is_empty());
        // An input without the new status fields continues to render its recorded
        // list verbatim, not the current discovery policy or current filesystem.
        let old = json!({"other_worktrees":[{"workspace":"/old/gone", "saved":"then"}]});
        let old_text = worktree_fact_lines(old.as_object().unwrap()).join("\n");
        assert!(old_text.contains("/old/gone (saved then)") && !old_text.contains("not scanned"));
        let mut bad = input(capsule(None));
        bad["facts"]["upstream_status"] = json!("guessed");
        assert!(render(&bad, &policy(), "now", "agent").is_err());
    }

    #[test]
    fn worktree_facts_render_only_when_present_and_validate_their_shape() {
        // Slice A (找准工作树): behind the tracked upstream, or behind the
        // remote default branch without an upstream, and the repository's
        // other worktrees with records; absent facts leave the old lines.
        let plain = input(capsule(None));
        let text = render(&plain, &policy(), "2026-09-20T00:00:00Z", "agent").unwrap()["text"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(!text.contains("behind_") && !text.contains("other_worktrees"));
        let mut tracking = plain.clone();
        tracking["facts"]["upstream_behind"] = json!("3");
        tracking["facts"]["other_worktrees"] = json!([
            {"workspace": "/elsewhere/wt", "saved": "2026-11-05 19:01", "branch": "main"},
            {"workspace": "/third", "saved": ""}
        ]);
        let text = render(&tracking, &policy(), "2026-09-20T00:00:00Z", "agent").unwrap()["text"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(text.contains("- behind_upstream: 3"), "{text}");
        assert!(
            text.contains("- other_worktrees_with_records: /elsewhere/wt (saved 2026-11-05 19:01), /third — this repository's work is also recorded there; this task is bound to this worktree"),
            "{text}"
        );
        let mut detached = plain.clone();
        detached["facts"]["upstream"] = Value::Null;
        detached["facts"]["default_ref"] = json!("origin/main");
        detached["facts"]["default_behind"] = json!("509");
        detached["facts"]["other_worktrees"] = json!([]);
        let text = render(&detached, &policy(), "2026-09-20T00:00:00Z", "agent").unwrap()["text"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            text.contains(
                "- behind_default: 509 (origin/main; no upstream; local refs, not fetched)"
            ),
            "{text}"
        );
        assert!(!text.contains("other_worktrees"));
        // Shape: a row without a workspace string, or a non-string count, is invalid input.
        let mut bad = plain.clone();
        bad["facts"]["other_worktrees"] = json!([{"saved": "x"}]);
        assert!(render(&bad, &policy(), "2026-09-20T00:00:00Z", "agent").is_err());
        let mut bad = plain.clone();
        bad["facts"]["upstream_behind"] = json!(3);
        assert!(render(&bad, &policy(), "2026-09-20T00:00:00Z", "agent").is_err());
    }

    #[test]
    fn clock_does_not_change_projection_and_basis_follows_durable_fields() {
        let original = input(capsule(None));
        let a = render(&original, &policy(), "2026-09-20T00:00:00Z", "agent").unwrap();
        let b = render(&original, &policy(), "2026-09-21T12:00:00Z", "agent").unwrap();
        assert_eq!(a, b);
        let text = a["text"].as_str().unwrap();
        assert!(!text.contains("- generated:"));
        assert!(text.find("### Constraints").unwrap() < text.find("- basis:").unwrap());
        let mut moved = original.clone();
        moved["facts"]["head"] = json!("2222222222222222222222222222222222222222");
        moved["facts"]["head_short"] = json!("2222222");
        let changed = output(&moved, &policy());
        let changed_text = changed["text"].as_str().unwrap();
        assert_ne!(text, changed_text);
        assert_eq!(
            text.split("### Next").next(),
            changed_text.split("### Next").next()
        );
        assert!(changed_text.contains("(moved)"));
    }

    #[test]
    fn renders_positive_projection_and_actual_diagnostics() {
        let output = output(
            &input(capsule(Some(json!([{"path":"rust/src/x.rs"}])))),
            &policy(),
        );
        let text = output["text"].as_str().unwrap();
        assert!(text.contains("### Objective (inherited) — fresh"));
        assert!(text.contains("### Stage (tool saw) — fresh"));
        assert_eq!(output["record"]["bytes"], text.len());
        assert_eq!(output["record"]["code_changed"], false);
        assert_eq!(output["record"]["evidence_validity_counts"]["fresh"], 1);
    }

    #[test]
    fn preserves_unknown_state_and_provenance() {
        let mut capsule = capsule(Some(json!([{"path":"rust/src/x.rs"}])));
        capsule["fields"]["objective"] = json!({"state":"unknown","reason":"not_provided"});
        let output = output(&input(capsule), &policy());
        let text = output["text"].as_str().unwrap();
        assert!(text.contains("### Objective (inherited) — fresh\n(not recorded yet)"));
        assert!(output["record"]["unknown_fields"]
            .as_array()
            .unwrap()
            .contains(&Value::String("objective".into())));
    }

    #[test]
    fn applies_all_three_changed_tiers() {
        let mut no_list = input(capsule(None));
        no_list["start"]["continuation"]["basis_moved"] = json!({
            "saved_head":"111111111111",
            "current_head":"222222222222",
            "forward":true
        });
        no_list["facts"]["head"] = json!("2222222222222222222222222222222222222222");
        no_list["facts"]["head_short"] = json!("222222222222");
        assert_eq!(
            output(&no_list, &policy())["record"]["validity"]["stage"],
            "stale"
        );

        let mut elsewhere = input(capsule(Some(json!([{"path":"rust/src/x.rs"}]))));
        elsewhere["start"]["continuation"]["basis_moved"] =
            json!({"saved_head":"111","current_head":"111","forward":true});
        elsewhere["elsewhere_changed"] = json!(["README.md"]);
        let elsewhere_output = output(&elsewhere, &policy());
        assert_eq!(
            elsewhere_output["record"]["validity"]["stage"],
            "needs_review"
        );
        assert!(elsewhere_output["text"]
            .as_str()
            .unwrap()
            .contains("1 file(s) changed elsewhere"));

        let mut touched = elsewhere;
        touched["touched_changed"] = json!(["rust/src/x.rs"]);
        assert_eq!(
            output(&touched, &policy())["record"]["validity"]["stage"],
            "stale"
        );
    }

    #[test]
    fn touched_byte_change_overrides_unchanged_git_proxy() {
        let mut changed = input(capsule(Some(json!([{"path":"rust/src/x.rs"}]))));
        changed["touched_changed"] = json!(["rust/src/x.rs"]);
        let output = output(&changed, &policy());
        assert_eq!(output["record"]["code_changed"], true);
        assert_eq!(output["record"]["validity"]["stage"], "stale");
        assert!(output["text"]
            .as_str()
            .unwrap()
            .contains("touched files changed: rust/src/x.rs"));
    }

    #[test]
    fn explanatory_labels_follow_custom_policy() {
        let mut candidate = input(capsule(Some(json!([{"path":"x"}]))));
        let mut custom = policy();
        custom["tiers"]["touched_changed"] = json!("invalid");
        custom["tiers"]["elsewhere_changed"] = json!("stale");
        candidate["touched_changed"] = json!(["x"]);
        let rendered = output(&candidate, &custom);
        assert!(rendered["text"]
            .as_str()
            .unwrap()
            .contains("code-bound half is invalid (policy v0)"));
        assert_eq!(rendered["record"]["validity"]["stage"], "invalid");
        candidate["touched_changed"] = json!([]);
        candidate["start"]["continuation"]["basis_moved"] =
            json!({"saved_head":"111", "current_head":"111"});
        let rendered = output(&candidate, &custom);
        assert!(rendered["text"]
            .as_str()
            .unwrap()
            .contains("code-bound half is stale (policy v0)"));
        assert_eq!(rendered["record"]["validity"]["stage"], "stale");
    }

    #[test]
    fn previous_unknown_unresolved_keeps_original_reason() {
        let mut fresh = input(Value::Null);
        fresh["capsule_source"] = Value::Null;
        fresh["evidence_observations"] = json!([]);
        fresh["start"]["mode"] = json!("fresh");
        fresh["start"]
            .as_object_mut()
            .unwrap()
            .remove("continuation");
        fresh["start"]["previous"] = json!({
            "closed_head":"1111111111111111111111111111111111111111",
            "objective":"prior work",
            "carried_over":null,
            "unresolved":{"state":"unknown","reason":"all_revoked_by_owner"},
            "capsule_locator":"file:///capsule.json"
        });
        let output = output(&fresh, &policy());
        assert!(output["text"]
            .as_str()
            .unwrap()
            .contains("- carried over: unknown (all_revoked_by_owner)"));
        fresh["start"]["work_id"] = json!("work-0123456789abcdef0123456789abcdef");
        fresh["start"]["mode"] = json!("closed");
        let closed = render(&fresh, &policy(), "now", "agent").unwrap();
        assert!(closed["text"]
            .as_str()
            .unwrap()
            .contains("## Selected task is closed"));
        assert!(closed["text"]
            .as_str()
            .unwrap()
            .contains("This task is closed"));
    }

    #[test]
    fn history_index_line_only_on_resume_and_only_when_the_pack_lists_it() {
        const HEADING: &str = "### Earlier task instructions";
        let mut with_history = policy();
        with_history["order"] = json!([
            "continuation",
            "unresolved",
            "objective",
            "constraints",
            "next",
            "evidence",
            "history",
            "stage",
            "summary",
            "retained",
            "facts"
        ]);
        let resume = input(capsule(None));
        let shown = output(&resume, &with_history);
        let text = shown["text"].as_str().unwrap();
        assert!(text.contains(HEADING));
        assert!(text.contains("`cord-plg memory history --kind prompt`"));
        assert!(text.find("### Evidence").unwrap() < text.find(HEADING).unwrap());
        assert!(text.find(HEADING).unwrap() < text.find("### Stage").unwrap());
        assert!(shown["record"]["sections_given"]
            .as_array()
            .unwrap()
            .contains(&json!("history")));
        let id = "work-0123456789abcdef0123456789abcdef";
        let mut explicit = resume.clone();
        explicit["start"]["work_id"] = json!(id);
        explicit["capsule"]["work_id"] = json!(id);
        let explicit_output = output(&explicit, &with_history);
        let text = explicit_output["text"].as_str().unwrap();
        assert!(text.contains(&format!("`cord-plg start --agent --work-id {id}`")));
        assert!(text.contains(&format!(
            "`cord-plg memory history --kind prompt --work-id {id}`"
        )));
        assert!(text.contains(&format!(
            "`work_id: \"{id}\"` to `memory_start`, `memory_save`, and `verify`"
        )));
        assert!(!text.contains("`cord-plg start --agent`"));
        assert!(!text.contains("`cord-plg memory history --kind prompt`"));
        explicit["start"]["work_id"] = Value::Null;
        assert_eq!(
            render(&explicit, &with_history, "now", "agent"),
            Err("projection_input_invalid".into())
        );
        // Left out of the pack's order: not rendered (how a pack turns it off).
        let hidden = output(&resume, &policy());
        assert!(!hidden["text"].as_str().unwrap().contains(HEADING));
        // Nothing earlier to point to when this is not a resume.
        let mut fresh = resume.clone();
        fresh["start"]["mode"] = json!("fresh");
        fresh["start"]
            .as_object_mut()
            .unwrap()
            .remove("continuation");
        fresh["capsule"] = Value::Null;
        fresh["capsule_source"] = Value::Null;
        fresh["evidence_observations"] = json!([]);
        let fresh = output(&fresh, &with_history);
        assert!(!fresh["text"].as_str().unwrap().contains(HEADING));
        // Listed twice, or an unknown optional key: refused like any bad order.
        let mut twice = with_history.clone();
        twice["order"]
            .as_array_mut()
            .unwrap()
            .push(json!("history"));
        assert_eq!(
            render(&resume, &twice, "2026-09-20T00:00:00Z", "agent"),
            Err("policy_invalid".into())
        );
        let mut unknown = with_history.clone();
        unknown["order"]
            .as_array_mut()
            .unwrap()
            .push(json!("extra"));
        assert_eq!(
            render(&resume, &unknown, "2026-09-20T00:00:00Z", "agent"),
            Err("policy_invalid".into())
        );
    }

    #[test]
    fn every_projection_record_names_its_renderer() {
        let resume = output(&input(capsule(None)), &policy());
        assert_eq!(resume["record"]["renderer"], RENDERER);
        let unverified = render_unverified(
            &json!({"result":"failed","reason_class":"not_git"}),
            "/work",
            &policy(),
            "agent",
        )
        .unwrap();
        assert_eq!(unverified["record"]["renderer"], RENDERER);
    }

    #[test]
    fn empty_fresh_hook_is_silent_after_validation() {
        let mut fresh = input(Value::Null);
        fresh["capsule_source"] = Value::Null;
        fresh["evidence_observations"] = json!([]);
        fresh["start"]["mode"] = json!("fresh");
        fresh["start"]
            .as_object_mut()
            .unwrap()
            .remove("continuation");
        let output = render(&fresh, &policy(), "2026-09-20T00:00:00Z", "hook").unwrap();
        assert_eq!(output, json!({"text":"", "record":null}));

        let mut invalid = policy();
        invalid["budget_bytes"] = json!(true);
        assert_eq!(
            render(&fresh, &invalid, "2026-09-20T00:00:00Z", "hook"),
            Err("policy_invalid".into())
        );
    }

    #[test]
    fn evidence_observations_override_tier_safely() {
        let mut capsule = capsule(Some(json!([{"path":"rust/src/x.rs"}])));
        capsule["fields"]["evidenceRefs"]["value"] = json!([
            {"locator":"a"},
            {"locator":"b"},
            {"locator":"c","metric":123456789012345678901234567890u128}
        ]);
        let mut input = input(capsule);
        input["evidence_observations"] = json!(["mismatch", "unavailable", "same"]);
        let output = output(&input, &policy());
        let text = output["text"].as_str().unwrap();
        assert!(text.contains("- invalid: a"));
        assert!(text.contains("- unknown: b"));
        assert!(text.contains("- fresh: c = 123456789012345678901234567890"));
        assert_eq!(output["record"]["evidence_validity_counts"]["invalid"], 1);
        assert_eq!(output["record"]["evidence_validity_counts"]["unknown"], 1);
        assert_eq!(output["record"]["evidence_validity_counts"]["fresh"], 1);
    }

    #[test]
    fn a_carried_field_is_judged_against_its_own_basis() {
        // D1: nothing changed since this save, but its stage and evidence were
        // inherited from a save on another basis: they are not fresh, the
        // declared next is. Only stage/evidenceRefs may be named.
        let mut capsule = capsule(Some(json!([{"path":"rust/src/x.rs"}])));
        capsule["fields"]["evidenceRefs"]["value"] = json!([{"locator":"a"}]);
        capsule["provenance"] =
            json!({"stage":"inherited","evidenceRefs":"inherited","next":"declared"});
        let mut input = input(capsule);
        input["evidence_observations"] = json!(["same"]);
        input["field_basis_moved"] = json!(["stage", "evidenceRefs"]);
        let text = output(&input, &policy())["text"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            text.contains("### Stage (inherited) — needs_review"),
            "{text}"
        );
        assert!(text.contains("- needs_review: a"), "{text}");
        assert!(
            text.contains("- note: concluded on an earlier basis"),
            "{text}"
        );
        assert!(
            text.contains("### Next (declared) — fresh") || text.contains("### Next — fresh"),
            "{text}"
        );
        input["field_basis_moved"] = json!(["next"]);
        assert_eq!(
            render(&input, &policy(), "2026-01-01T00:00:00Z", "cli").unwrap_err(),
            "projection_input_invalid"
        );
    }

    #[test]
    fn budget_names_omissions_and_rejects_unfittable_core() {
        let mut lean = policy();
        lean["budget_bytes"] = json!(1024);
        let mut large_capsule = capsule(Some(json!([{"path":"rust/src/x.rs"}])));
        large_capsule["summary"] = json!("s".repeat(4000));
        large_capsule["fields"]["objective"]["value"] = json!("o".repeat(2000));
        let output = output(&input(large_capsule), &lean);
        let text = output["text"].as_str().unwrap();
        assert!(text.len() <= 1024);
        assert!(text.contains("## Omitted (over budget)"));
        assert!(text.contains("- basis:"));
        assert!(!output["record"]["sections_omitted"]
            .as_array()
            .unwrap()
            .is_empty());

        let mut unfittable = input(capsule(Some(json!([{"path":"x"}]))));
        unfittable["start"]["instruction"] = json!("x".repeat(2000));
        assert_eq!(
            render(&unfittable, &lean, "2026-09-20T00:00:00Z", "hook"),
            Err("projection_budget_exceeded".into())
        );

        let mut unknown_capsule = capsule(Some(json!([{"path":"x"}])));
        unknown_capsule["fields"]["unresolved"] =
            json!({"state":"unknown","reason":"r".repeat(2000)});
        let unknown = input(unknown_capsule);
        assert_eq!(
            render(&unknown, &lean, "2026-09-20T00:00:00Z", "agent"),
            Err("projection_budget_exceeded".into())
        );
    }

    #[test]
    fn rejects_non_integer_or_boolean_policy_budget() {
        let mut float = policy();
        float["budget_bytes"] = json!(8192.0);
        assert_eq!(
            render(&input(capsule(None)), &float, "now", "agent"),
            Err("policy_invalid".into())
        );
        let mut boolean = policy();
        boolean["budget_bytes"] = json!(true);
        assert_eq!(
            render(&input(capsule(None)), &boolean, "now", "agent"),
            Err("policy_invalid".into())
        );

        let mut unknown_key = policy();
        unknown_key["extension"] = json!(true);
        assert_eq!(
            render(&input(capsule(None)), &unknown_key, "now", "agent"),
            Err("policy_invalid".into())
        );
    }

    // ── W3 slice 2 (N2–N4): whole-item selection ──────────────────────────

    fn v1(budget: u64) -> Value {
        let mut p = policy();
        p["selection"] = json!("whole_items");
        p["budget_bytes"] = json!(budget);
        p
    }

    /// 23 obligations, a long conditional boundary, a pending relaxation and
    /// a few requirements: more than a lean first screen holds.
    fn crowded() -> Value {
        let mut c = capsule(Some(json!([{"path":"rust/src/x.rs"}])));
        let open: Vec<String> = (0..23)
            .map(|i| format!("obligation {i}: {}", "keep the receipt exact ".repeat(4)))
            .collect();
        c["fields"]["unresolved"]["value"] = json!(open);
        c["fields"]["constraints"]["value"] = json!((0..5)
            .map(|i| format!("constraint {i} {}", "c".repeat(60)))
            .collect::<Vec<_>>());
        let boundary = format!(
            "不要修改 tests/，除非用户另外明确说明可以修改，{}",
            "并且修改前先列出要改的断言".repeat(6)
        );
        c["structure"] = json!({"revision": 4, "relations": [
            {"id":"r1.1","kind":"boundary","accepted":"accepted","text":boundary},
            {"id":"r1.2","kind":"requirement","accepted":"accepted","text":"keep the projection pure"},
            {"id":"r2.1","kind":"boundary","accepted":"accepted","text":"do not push to main",
             "revoke_proposed":{"source":{"quote":"maybe push later"}}},
            {"id":"r3.1","kind":"requirement","accepted":"accepted","text":"report exact digests"},
            {"id":"r3.2","kind":"suggestion","accepted":"proposed","text":"consider a cache"}
        ]});
        c
    }

    fn shown_lines(text: &str) -> BTreeSet<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn whole_items_complete_view_has_no_incomplete_notice() {
        let out = output(&input(capsule(None)), &v1(8192));
        let text = out["text"].as_str().unwrap();
        assert!(!text.contains("## Omitted"));
        assert!(text.contains("- Continue the user's coding work"));
        assert_eq!(out["record"]["view_incomplete"], Value::Null);
        assert_eq!(out["record"]["selection"], "whole_items");
    }

    #[test]
    fn whole_items_keep_objective_next_and_never_cut_an_item() {
        let c = crowded();
        let full = output(&input(c.clone()), &v1(65536));
        let complete: BTreeSet<String> = shown_lines(full["text"].as_str().unwrap());
        assert_eq!(full["record"]["view_incomplete"], Value::Null);
        let out = output(&input(c), &v1(4096));
        let text = out["text"].as_str().unwrap();
        assert!(text.len() <= 4096, "{}", text.len());
        // X1/X2: every item line shown is a whole line of the complete view.
        for line in text
            .lines()
            .filter(|l| l.starts_with("- [") || l.starts_with("  - ["))
        {
            assert!(complete.contains(line), "cut or invented line: {line}");
        }
        assert!(text.contains("- ship the renderer"), "objective first");
        assert!(text.contains("- [instruction] wire it"), "next second");
        let view = &out["record"]["view_incomplete"];
        let undelivered = view["undelivered"].as_array().unwrap();
        let unresolved = undelivered
            .iter()
            .find(|u| u["section"] == "unresolved")
            .expect("obligations left out are named");
        let missing = unresolved["positions"].as_array().unwrap();
        assert!(!missing.is_empty() && unresolved["total"] == 23);
        // The ones shown and the ones named are the whole list, each once.
        for i in 0..23 {
            let shown = text.contains(&format!("- [{i}] obligation {i}:"));
            let named = missing.contains(&json!(i));
            assert!(
                shown ^ named,
                "obligation {i}: shown {shown}, named {named}"
            );
        }
        assert!(text.contains("## Omitted (over budget)"));
        assert!(text.contains("memory_start(details:{field:<field>,capsule_sha256:sha256:bbbb"));
        assert!(text.contains("cord-plg --json memory details --field <field>"));
        // N3: the tail no longer says "continue" over missing evidence.
        assert!(!text.contains("- Continue the user's coding work"));
        assert!(text.contains("read what Omitted lists before deciding"));
    }

    #[test]
    fn linked_project_is_reserved_before_crowded_task_fields() {
        let mut i = input(crowded());
        let goal = "目标必须保持完整。".repeat(111); // 999 characters, not bytes
        i["capsule"]["fields"]["objective"]["value"] = json!("任务目标。".repeat(190));
        i["capsule"]["fields"]["next"]["value"]["text"] = json!("下一步。".repeat(240));
        for status in ["current", "needs_review", "unavailable"] {
            i["project"] = json!({"status":status,"project_id":"project-fixture",
                "revision":2,"adopted_revision":1,"digest":"sha256:new",
                "adopted_digest":"sha256:old","goal_text":goal,"reason":"project_missing"});
            for trigger in ["agent", "hook", "mcp"] {
                let out = render(&i, &v1(8192), "now", trigger).unwrap();
                let text = out["text"].as_str().unwrap();
                assert!(text.len() <= 8192);
                assert!(text.contains("### Project goal"), "{status}/{trigger}");
                if status != "unavailable" {
                    assert!(text.contains(&goal));
                }
                assert!(out["record"]["sections_given"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("project")));
                assert!(!out["record"]["sections_omitted"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("project")));
            }
        }
    }

    #[test]
    fn unfittable_project_fails_instead_of_becoming_omitted() {
        let mut i = input(capsule(None));
        i["project"] = json!({"status":"current","goal_text":"界".repeat(1000),
            "project_id":"project-fixture","revision":1});
        for trigger in ["agent", "hook", "mcp"] {
            assert_eq!(
                render(&i, &v1(2048), "now", trigger),
                Err("projection_budget_exceeded".into())
            );
        }
    }

    #[test]
    fn whole_items_take_boundaries_and_pending_relaxations_first() {
        let out = output(&input(crowded()), &v1(2400));
        let text = out["text"].as_str().unwrap();
        assert!(text.len() <= 2400);
        let undelivered = out["record"]["view_incomplete"]["undelivered"]
            .as_array()
            .unwrap()
            .clone();
        let structure_missing: Vec<Value> = undelivered
            .iter()
            .find(|u| u["section"] == "structure")
            .map(|u| u["relation_ids"].as_array().unwrap().clone())
            .unwrap_or_default();
        // X2/X4: a boundary is either shown in full or named, never half.
        let boundary_shown = text.contains("不要修改 tests/，除非用户另外明确说明可以修改");
        assert!(boundary_shown ^ structure_missing.contains(&json!("r1.1")));
        if boundary_shown {
            assert!(text.contains(&"并且修改前先列出要改的断言".repeat(6)));
        }
        // A pending relaxation is shown as pending or named; never shown lifted.
        let pending_shown = text.contains("the agent proposes lifting it");
        assert!(pending_shown || structure_missing.contains(&json!("r2.1")));
        // A requirement is chosen only after every boundary and relaxation.
        if text.contains("[r3.1] report exact digests") {
            assert!(boundary_shown && pending_shown);
        }
    }

    #[test]
    fn whole_items_show_a_relation_in_every_group_or_name_it_once() {
        // A boundary with a pending relaxation shows in two groups under one
        // id. At every budget it is shown in both or named once, never shown
        // in one group and named for the other.
        let mut c = crowded();
        c["structure"]["relations"][0]["revoke_proposed"] =
            json!({"source": {"quote": "you may now change tests/"}});
        let i = input(c);
        let mut seen_partial = false;
        for (budget, trigger) in (1600..6000)
            .step_by(8)
            .flat_map(|budget| [(budget, "agent"), (budget, "mcp")])
        {
            let Ok(out) = render(&i, &v1(budget), "now", trigger) else {
                continue;
            };
            let text = out["text"].as_str().unwrap();
            let named: Vec<String> = out["record"]["view_incomplete"]["undelivered"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|u| u["section"] == "structure")
                .flat_map(|u| u["relation_ids"].as_array().unwrap().clone())
                .map(|id| id.as_str().unwrap().to_owned())
                .collect();
            let mut unique = named.clone();
            unique.dedup();
            assert_eq!(
                named, unique,
                "{trigger} budget {budget}: a relation named twice"
            );
            for (id, groups) in [("r1.1", 2), ("r2.1", 2), ("r1.2", 1), ("r3.1", 1)] {
                let shown = text.matches(&format!("[{id}]")).count();
                let is_named = named.contains(&id.to_owned());
                assert!(
                    (shown == groups && !is_named) || (shown == 0 && is_named),
                    "{trigger} budget {budget}: {id} shown {shown} of {groups}, named {is_named}"
                );
            }
            seen_partial |=
                named.contains(&"r1.1".to_owned()) != named.contains(&"r2.1".to_owned());
            if let Some(line) = text.lines().find(|l| l.starts_with("- Not shown within")) {
                if let Some(at) = line.find("structure ") {
                    let total = out["record"]["view_incomplete"]["undelivered"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|u| u["section"] == "structure")
                        .unwrap()["total"]
                        .clone();
                    assert_eq!(
                        total,
                        json!(5),
                        "{trigger} budget {budget}: {}",
                        &line[at..]
                    );
                }
            }
        }
        assert!(
            seen_partial,
            "the sweep never reached a budget that drops only some relations"
        );
    }

    #[test]
    fn whole_items_shell_that_cannot_fit_is_a_presentation_failure() {
        let mut unfittable = input(capsule(Some(json!([{"path":"x"}]))));
        unfittable["start"]["instruction"] = json!("x".repeat(2000));
        assert_eq!(
            render(&unfittable, &v1(1024), "now", "agent"),
            Err("projection_budget_exceeded".into())
        );
    }

    #[test]
    fn whole_items_shapes_share_one_plan() {
        let i = input(crowded());
        let agent = render(&i, &v1(4096), "now", "agent").unwrap();
        let hook = render(&i, &v1(4096), "now", "hook").unwrap();
        let mcp = render(&i, &v1(4096), "now", "mcp").unwrap();
        // X5: the same undelivered set in every shape of one start. The
        // compact shape never carries the free-text summary (it is read with
        // details in every compact view), so that one section is not compared.
        let set = |v: &Value| -> Vec<Value> {
            v["record"]["view_incomplete"]["undelivered"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|u| u["section"] != "summary")
                .cloned()
                .collect()
        };
        assert_eq!(set(&agent), set(&hook));
        assert_eq!(set(&agent), set(&mcp));
        assert_eq!(mcp["record"]["plan_basis"], "shared");
        assert!(mcp["text"].as_str().unwrap().len() <= 4096);
    }

    #[test]
    fn selection_value_is_validated() {
        let mut bad = v1(8192);
        bad["selection"] = json!("sections");
        assert_eq!(
            render(&input(capsule(None)), &bad, "now", "agent"),
            Err("policy_invalid".into())
        );
        // A v0 pack keeps its reading: overflow is still refused.
        let mut unfittable = input(capsule(Some(json!([{"path":"x"}]))));
        unfittable["start"]["instruction"] = json!("x".repeat(2000));
        let mut lean = policy();
        lean["budget_bytes"] = json!(1024);
        assert_eq!(
            render(&unfittable, &lean, "now", "agent"),
            Err("projection_budget_exceeded".into())
        );
    }

    #[test]
    fn slice3a_reading_view_drops_only_repeated_or_constant_lines() {
        let mut i = input(capsule(None));
        i["start"]["task"] = json!({"selection":"default","work_id":null,
            "next_provenance":"declared","saved":"2026-10-31 07:00Z",
            "capsule_sha256":"sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"});
        let text = output(&i, &v1(8192))["text"].as_str().unwrap().to_owned();
        // U5: not_run is not shown; the record and JSON still carry it.
        assert!(!text.contains("call_id: not_run"));
        // U2: the same version is shown in full below, so no short digest.
        assert!(text.contains("- next: declared in this save · saved 2026-10-31 07:00Z\n"));
        assert!(text.contains("- capsule_sha256: sha256:bbbb"));
        // A real call id stays; a different version keeps its short digest.
        i["start"]["continuation"]["call_id"] = json!("call-123");
        i["start"]["task"]["capsule_sha256"] =
            json!("sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc");
        let text = output(&i, &v1(8192))["text"].as_str().unwrap().to_owned();
        assert!(text.contains("- call_id: call-123"));
        assert!(text.contains("· capsule sha256:cccccccccccc"));
    }

    #[test]
    fn slice3a_notice_gives_first_read_continue_and_from() {
        let out = output(&input(crowded()), &v1(4096));
        let text = out["text"].as_str().unwrap();
        assert!(text.contains("- First read (sections without a field: field=context): memory_start(details:{field:<field>,capsule_sha256:sha256:bbbb"));
        assert!(!text.contains("--from <n>"));
        assert!(text.contains("- Continue: items from:<next_from> (CLI --from)"));
        assert!(text.contains("context also observation_sha256 (CLI --observation)"));
        let u = out["record"]["view_incomplete"]["undelivered"]
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["section"] == "unresolved")
            .unwrap()
            .clone();
        let first = u["positions"][0].as_u64().unwrap();
        assert_eq!(u["from"], json!(first));
        assert!(text.contains(&format!("from:{first})")));
    }

    fn with_decision(c: Value) -> Value {
        let mut i = input(c);
        let mut full = vec![
            "".to_owned(),
            "## Decision frame".to_owned(),
            "- objective: ship".to_owned(),
        ];
        full.push(format!(
            "- obligations: closed 3 (with evidence 2, without 1) · open 23 — {}",
            "sample ".repeat(30)
        ));
        full.push(format!(
            "- requirements without current backing: 4 of 5 (relations in force + constraints + open obligations) — {}",
            "r ".repeat(80)
        ));
        i["decision_lines"] = json!(full);
        i["decision_summary_lines"] = json!([
            "",
            "## Decision summary (complete frame: details field=context)",
            "- obligations: closed 3 (with evidence 2, without 1) · open 23",
            "- requirements without current backing: 4 of 5 (relations in force + constraints + open obligations)"
        ]);
        i
    }

    fn v1_ordered(budget: u64) -> Value {
        let mut p = v1(budget);
        p["order"] = json!([
            "continuation",
            "decision",
            "unresolved",
            "objective",
            "constraints",
            "next",
            "evidence",
            "stage",
            "summary",
            "retained",
            "facts"
        ]);
        p
    }

    #[test]
    fn slice3b_summary_chosen_before_obligations_context_keeps_full_frame() {
        let i = with_decision(crowded());
        let out = render(&i, &v1_ordered(4096), "now", "agent").unwrap();
        let text = out["text"].as_str().unwrap();
        assert!(text.len() <= 4096);
        assert!(text.contains("## Decision summary (complete frame: details field=context)"));
        assert!(!text.contains("## Decision frame") && !text.contains("sample sample"));
        // The context read returns the complete frame, not the summary.
        let context = out["context"]["decision"].as_str().unwrap();
        assert!(context.contains("## Decision frame") && context.contains("sample sample"));
        // Obligations keep their own order: shown ones are a prefix.
        let shown: Vec<usize> = (0..23)
            .filter(|n| text.contains(&format!("- [{n}] obligation {n}:")))
            .collect();
        assert_eq!(shown, (0..shown.len()).collect::<Vec<_>>());
        // Without the decision section the same budget shows more obligations.
        let mut no_frame = i.clone();
        no_frame.as_object_mut().unwrap().remove("decision_lines");
        no_frame
            .as_object_mut()
            .unwrap()
            .remove("decision_summary_lines");
        let plain = render(&no_frame, &v1_ordered(4096), "now", "agent").unwrap();
        let more = (0..23)
            .filter(|n| {
                plain["text"]
                    .as_str()
                    .unwrap()
                    .contains(&format!("- [{n}] obligation {n}:"))
            })
            .count();
        assert!(more >= shown.len());
    }

    #[test]
    fn slice3b_decision_whole_or_named_and_shapes_share_it() {
        let i = with_decision(crowded());
        for budget in [2048u64, 2600, 3200, 4096] {
            let agent = render(&i, &v1_ordered(budget), "now", "agent").unwrap();
            let mcp = render(&i, &v1_ordered(budget), "now", "mcp").unwrap();
            let text = agent["text"].as_str().unwrap();
            let named = agent["record"]["view_incomplete"]["undelivered"]
                .as_array()
                .map(|u| u.iter().any(|u| u["section"] == "decision"))
                .unwrap_or(false);
            let shown = text.contains("## Decision summary");
            assert!(
                shown ^ named,
                "budget {budget}: shown {shown}, named {named}"
            );
            if shown {
                assert!(text.contains("- requirements without current backing: 4 of 5 (relations in force + constraints + open obligations)"));
            }
            // The compact shape never carries the free-text summary (slice 2).
            let set = |v: &Value| -> Vec<Value> {
                v["record"]["view_incomplete"]["undelivered"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|u| u["section"] != "summary")
                    .cloned()
                    .collect()
            };
            assert_eq!(set(&agent), set(&mcp), "budget {budget}");
        }
    }

    #[test]
    fn slice3b_v0_pack_keeps_the_complete_frame() {
        let mut legacy = policy();
        legacy["order"] = json!([
            "continuation",
            "decision",
            "unresolved",
            "objective",
            "constraints",
            "next",
            "evidence",
            "stage",
            "summary",
            "retained",
            "facts"
        ]);
        legacy["budget_bytes"] = json!(65536);
        let text = output(&with_decision(capsule(None)), &legacy)["text"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(text.contains("## Decision frame") && !text.contains("## Decision summary"));
    }

    #[test]
    fn ranges_join_contiguous_positions() {
        assert_eq!(ranges(&[0, 1, 2, 5, 7, 8]), "0–2, 5, 7–8");
        assert_eq!(ranges(&[4]), "4");
    }
}
