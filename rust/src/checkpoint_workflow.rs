//! Isolated workflow-v0 adjudication for the Rust hot-path candidate.
//!
//! This module ports the data-only phase machine from `bin/lib/plg-workflow.py`.
//! It does not publish a capsule, authorize a save, close Core work, or own a
//! lifecycle journal.  Callers remain responsible for installer, basis,
//! protected-action, closure, and publication admission.

use crate::checkpoint_format;
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

const DEFAULT_SPEC: &str = "coding/v0";
const SELECT_FILE: &str = "cord-workflow.json";
const MAX_CONFIG_BYTES: u64 = 16 * 1024;
const MAX_SPEC_BYTES: u64 = 64 * 1024;
const MAX_PHASES: usize = 32;
const MAX_CONDITIONS: usize = 64;
const MAX_HISTORY: usize = 64;
const MAX_OBLIGATIONS: usize = 256;

const REQUEST_KEYS: [&str; 8] = [
    "parent_workflow",
    "fields",
    "parent_fields",
    "touched",
    "requested",
    "carry_over",
    "head",
    "parent_sha",
];
const WORKFLOW_KEYS: [&str; 5] = ["spec", "phase", "entered_head", "carry_over", "history"];
const PHASE_KEYS: [&str; 4] = ["name", "exit", "enter", "terminal"];
const EXIT_KEYS: [&str; 6] = [
    "known",
    "known_nonempty",
    "evidence_min",
    "touched_min",
    "closed_with_evidence",
    "required_verifications",
];
const ENTER_KEYS: [&str; 2] = ["unresolved_empty_or_carry_over", "required_verifications"];

fn only_keys(object: &Map<String, Value>, allowed: &[&str]) -> bool {
    object.keys().all(|key| allowed.contains(&key.as_str()))
}

fn exact_keys(object: &Map<String, Value>, expected: &[&str]) -> bool {
    object.len() == expected.len() && expected.iter().all(|key| object.contains_key(*key))
}

fn nonempty_string(value: &Value) -> bool {
    value.as_str().is_some_and(|text| !text.is_empty())
}

fn string_list(value: &Value, limit: usize) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.len() <= limit && items.iter().all(nonempty_string))
}

fn unsigned(value: &Value) -> bool {
    value.as_u64().is_some()
}

fn validate_conditions(object: &Map<String, Value>, kind: &str) -> bool {
    let allowed = if kind == "exit" {
        EXIT_KEYS.as_slice()
    } else {
        ENTER_KEYS.as_slice()
    };
    if !only_keys(object, allowed) {
        return false;
    }
    if object.get("required_verifications").is_some_and(|ids| {
        !string_list(ids, MAX_CONDITIONS) || ids.as_array().is_some_and(Vec::is_empty)
    }) {
        return false;
    }
    if kind == "exit" {
        for key in ["known", "known_nonempty"] {
            if let Some(value) = object.get(key) {
                if !string_list(value, MAX_CONDITIONS) {
                    return false;
                }
            }
        }
        for key in ["evidence_min", "touched_min"] {
            if object.get(key).is_some_and(|value| !unsigned(value)) {
                return false;
            }
        }
        if let Some(value) = object.get("closed_with_evidence") {
            let valid = value == &Value::Bool(true)
                || value.as_object().is_some_and(|condition| {
                    exact_keys(condition, &["since"]) && nonempty_string(&condition["since"])
                });
            if !valid {
                return false;
            }
        }
    } else if object
        .get("unresolved_empty_or_carry_over")
        .is_some_and(|value| value != &Value::Bool(true))
    {
        return false;
    }
    true
}

fn validate_spec(spec: &Value) -> Result<(), String> {
    let object = spec.as_object().ok_or("workflow_spec_invalid")?;
    if !only_keys(object, &["kind", "id", "phases", "requirements"])
        || spec["kind"] != "cord-workflow-spec"
        || !nonempty_string(&spec["id"])
    {
        return Err("workflow_spec_invalid".into());
    }
    if let Some(requirements) = object.get("requirements") {
        let requirements = requirements
            .as_object()
            .filter(|r| !r.is_empty() && r.len() <= 64)
            .ok_or("workflow_requirements_invalid")?;
        for (id, checks) in requirements {
            let checks = checks
                .as_array()
                .filter(|v| !v.is_empty() && v.len() <= 32)
                .ok_or("workflow_requirements_invalid")?;
            let mut seen = BTreeSet::new();
            if id.is_empty()
                || id.len() > 128
                || checks
                    .iter()
                    .any(|v| !nonempty_string(v) || !seen.insert(v.as_str().unwrap_or_default()))
            {
                return Err("workflow_requirements_invalid".into());
            }
        }
    }
    let phases = spec["phases"]
        .as_array()
        .filter(|phases| !phases.is_empty() && phases.len() <= MAX_PHASES)
        .ok_or("workflow_spec_invalid")?;
    let mut names = BTreeSet::new();
    for phase in phases {
        let phase = phase.as_object().ok_or("workflow_spec_invalid")?;
        if !only_keys(phase, &PHASE_KEYS)
            || !phase.contains_key("name")
            || !nonempty_string(&phase["name"])
            || !names.insert(phase["name"].as_str().unwrap().to_owned())
            || phase
                .get("terminal")
                .is_some_and(|terminal| !terminal.is_boolean())
        {
            return Err("workflow_spec_invalid".into());
        }
        for kind in ["exit", "enter"] {
            if let Some(value) = phase.get(kind) {
                let conditions = value.as_object().ok_or("workflow_spec_invalid")?;
                if !validate_conditions(conditions, kind) {
                    return Err("workflow_spec_invalid".into());
                }
            }
        }
    }
    for phase in phases {
        if let Some(since) = phase
            .get("exit")
            .and_then(Value::as_object)
            .and_then(|exit| exit.get("closed_with_evidence"))
            .and_then(Value::as_object)
            .and_then(|condition| condition.get("since"))
            .and_then(Value::as_str)
        {
            if !names.contains(since) {
                return Err("workflow_spec_invalid".into());
            }
        }
    }
    Ok(())
}

/// Validate the capsule workflow shape without assigning it authority.
pub fn valid_workflow(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    let required = ["spec", "phase", "entered_head"];
    if !only_keys(object, &WORKFLOW_KEYS)
        || required.iter().any(|key| !object.contains_key(*key))
        || !value["spec"].is_string()
        || !nonempty_string(&value["phase"])
        || !(value["entered_head"].is_null() || value["entered_head"].is_string())
        || object
            .get("carry_over")
            .is_some_and(|carry| carry != &Value::Bool(true))
    {
        return false;
    }
    let history: &[Value] = match object.get("history") {
        None => &[],
        Some(value) => match value.as_array() {
            Some(history) => history,
            None => return false,
        },
    };
    if history.len() > MAX_HISTORY {
        return false;
    }
    history.iter().all(|entry| {
        let Some(entry) = entry.as_object() else {
            return false;
        };
        exact_keys(entry, &["left", "from", "unresolved", "evidence"])
            && entry["left"].is_string()
            && (entry["from"].is_null() || entry["from"].is_string())
            && entry["unresolved"].as_array().is_some_and(|items| {
                items.len() <= MAX_OBLIGATIONS && items.iter().all(Value::is_string)
            })
            && unsigned(&entry["evidence"])
    })
}

fn validate_request(request: &Value) -> Result<&Map<String, Value>, String> {
    let object = request.as_object().ok_or("workflow_request_invalid")?;
    // Optional: declared full verifications without a pass on the current
    // code (verify tiers); entering a terminal phase needs none.
    let full_ok = match object.get("full_unverified") {
        None => true,
        Some(ids) => ids
            .as_array()
            .is_some_and(|ids| ids.len() <= MAX_OBLIGATIONS && ids.iter().all(nonempty_string)),
    };
    let mut base = object.clone();
    base.remove("full_unverified");
    let conditions_ok = base.remove("verification_conditions").is_none_or(|v| {
        v.is_null() || v == "conditions_unavailable" || checkpoint_format::valid_digest(&v)
    });
    let verification_ok = match base.remove("verification_results") {
        None => true,
        Some(Value::Object(results)) => {
            results.len() <= MAX_CONDITIONS * MAX_PHASES
                && results
                    .iter()
                    .all(|(id, result)| !id.is_empty() && nonempty_string(result))
        }
        Some(_) => false,
    };
    if !full_ok
        || !conditions_ok
        || !verification_ok
        || !exact_keys(&base, &REQUEST_KEYS)
        || !(request["parent_workflow"].is_null() || request["parent_workflow"].is_object())
        || !request["fields"].is_object()
        || !(request["parent_fields"].is_null() || request["parent_fields"].is_object())
        || !(request["touched"].is_null() || request["touched"].is_array())
        || !(request["requested"].is_null()
            || request["requested"]
                .as_str()
                .is_some_and(|phase| !phase.is_empty()))
        || !request["carry_over"].is_boolean()
        || !nonempty_string(&request["head"])
        || !(request["parent_sha"].is_null() || request["parent_sha"].is_string())
    {
        return Err("workflow_request_invalid".into());
    }
    checkpoint_format::validate_fields(&request["fields"])
        .map_err(|_| "workflow_request_invalid".to_string())?;
    if !request["parent_fields"].is_null() {
        checkpoint_format::validate_fields(&request["parent_fields"])
            .map_err(|_| "workflow_request_invalid".to_string())?;
    }
    if !request["parent_workflow"].is_null() && !valid_workflow(&request["parent_workflow"]) {
        return Err("workflow_parent_invalid".into());
    }
    Ok(object)
}

fn field_record<'a>(fields: &'a Value, name: &str) -> Option<&'a Map<String, Value>> {
    fields.as_object()?.get(name)?.as_object()
}

fn known(fields: &Value, name: &str) -> bool {
    field_record(fields, name)
        .and_then(|field| field.get("state"))
        .and_then(Value::as_str)
        == Some("known")
}

fn field_items<'a>(fields: &'a Value, name: &str) -> &'a [Value] {
    if !known(fields, name) {
        return &[];
    }
    field_record(fields, name)
        .and_then(|field| field.get("value"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn known_nonempty(fields: &Value, name: &str) -> bool {
    !field_items(fields, name).is_empty()
}

fn evidence_count(fields: &Value) -> u64 {
    u64::try_from(field_items(fields, "evidenceRefs").len()).unwrap_or(u64::MAX)
}

fn baseline<'a>(
    workflow: &'a Value,
    since: Option<&str>,
    parent_fields: &'a Value,
) -> (&'a [Value], u64) {
    if let Some(since) = since {
        if let Some(history) = workflow.get("history").and_then(Value::as_array) {
            for entry in history.iter().rev() {
                if entry.get("left").and_then(Value::as_str) == Some(since) {
                    if let (Some(unresolved), Some(evidence)) = (
                        entry.get("unresolved").and_then(Value::as_array),
                        entry.get("evidence").and_then(Value::as_u64),
                    ) {
                        // Keep the baseline as a count.  The Python source builds
                        // an evidence-sized placeholder vector here; a stored
                        // hostile count must not become an allocation request.
                        return (unresolved, evidence);
                    }
                }
            }
        }
    }
    (
        field_items(parent_fields, "unresolved"),
        evidence_count(parent_fields),
    )
}

fn phase<'a>(spec: &'a Value, name: &str) -> Option<&'a Value> {
    spec["phases"]
        .as_array()?
        .iter()
        .find(|candidate| candidate.get("name").and_then(Value::as_str) == Some(name))
}

/// The declared checks this installed workflow consumes. The native caller
/// resolves them against the current world and task; the phase machine never
/// reads an agent's evidenceRefs as verification authority.
pub fn required_verifications(spec: &Value) -> Vec<String> {
    spec["phases"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|phase| {
            ["enter", "exit"].into_iter().flat_map(move |kind| {
                phase[kind]["required_verifications"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
            })
        })
        .chain(requirement_checks(spec))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn requirement_checks(spec: &Value) -> impl Iterator<Item = String> + '_ {
    spec["requirements"]
        .as_object()
        .into_iter()
        .flat_map(|r| r.values())
        .flat_map(|v| v.as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .map(str::to_owned)
}

fn requirement_results(spec: &Value, results: &Value) -> Value {
    Value::Object(
        spec["requirements"]
            .as_object()
            .into_iter()
            .flat_map(|r| r.iter())
            .map(|(id, checks)| {
                (
                    id.clone(),
                    json!({"checks": checks,
            "results": checks.as_array().into_iter().flatten().filter_map(Value::as_str)
                .map(|check| (check.to_owned(), results[check].clone())).collect::<Map<_, _>>() }),
                )
            })
            .collect(),
    )
}

/// Can this saved task enter (or remain in) its completion phase now, without
/// carrying unfinished obligations? This asks the same native phase adjudicator
/// as save/close; it neither reduces verification history nor skips phases.
/// `pass` means eligible, not that a close was published or a goal was achieved.
/// The name of the spec's terminal phase, when it declares one.
pub fn terminal_phase(spec: &Value) -> Option<String> {
    spec["phases"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|phase| phase["terminal"] == true)
        .and_then(|phase| phase["name"].as_str().map(str::to_owned))
}

pub(crate) fn current_completion(spec: &Value, request: &Value) -> Result<Value, String> {
    validate_spec(spec)?;
    validate_request(request)?;
    let current = request["parent_workflow"]["phase"].as_str();
    let phases = spec["phases"].as_array().ok_or("workflow_spec_invalid")?;
    let index = phases
        .iter()
        .position(|phase| phase["name"].as_str() == current);
    let target = index.and_then(|index| {
        phases[index..]
            .iter()
            .find(|phase| phase["terminal"] == true)
            .and_then(|phase| phase["name"].as_str())
    });
    let Some(target) = target else {
        return Ok(json!({"status":"inconclusive","eligible":null,
            "authority":"native_workflow_adjudicator", "spec":spec["id"],
            "phase":current,"completion_phase":null,
            "blocking":["completion_phase_unavailable"]}));
    };
    let mut query = request.clone();
    query["requested"] = json!(target);
    // A handoff may close a task with obligations; it is not objective completion.
    // This projection explicitly asks the ordinary (non-carry-over) finish gate.
    query["carry_over"] = json!(false);
    let decision = adjudicate(spec, &query)?;
    let report = &decision["report"];
    let eligible = report["terminal"] == true
        && report["phase"] == target
        && report["refused"].is_null()
        && report["blocking"].as_array().is_some_and(Vec::is_empty);
    let mut value = json!({"status":if eligible { "pass" } else { "blocked" },
        "eligible":eligible,"authority":"native_workflow_adjudicator",
        "spec":spec["id"],"phase":current,"completion_phase":target,
        "carry_over":false,"blocking":report["blocking"],"refused":report["refused"],
        "verification_results":report["verification_results"]});
    if spec.get("requirements").is_some() {
        value["conditions_sha256"] = request["verification_conditions"].clone();
        value["requirements"] = requirement_results(spec, &report["verification_results"]);
    }
    Ok(value)
}

/// No selected workflow means no declared completion contract, never a pass.
pub(crate) fn completion_not_selected() -> Value {
    json!({"status":"not_applicable","eligible":null,
        "authority":"native_workflow_adjudicator","blocking":["workflow_not_selected"]})
}

pub(crate) fn completion_unavailable(reason: &str) -> Value {
    json!({"status":"inconclusive","eligible":null,
        "authority":"native_workflow_adjudicator","blocking":[reason]})
}

fn verification_blocking(conditions: &Value, results: &Value) -> Vec<String> {
    conditions["required_verifications"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|id| {
            let reason = results[id].as_str().unwrap_or("not_observed");
            (reason != "pass").then(|| format!("required_verification:{id}:{reason}"))
        })
        .collect()
}

// Keep the Python predicate's independent inputs visible at this pure boundary;
// introducing a stateful context solely to reduce the argument count obscures parity.
#[allow(clippy::too_many_arguments)]
fn blocking(
    spec: &Value,
    phase_name: &str,
    kind: &str,
    fields: &Value,
    parent_fields: &Value,
    touched: &Value,
    carry_over: bool,
    workflow: &Value,
    verification_results: &Value,
) -> Vec<String> {
    let Some(phase) = phase(spec, phase_name) else {
        return vec![format!("unknown_phase:{phase_name}")];
    };
    let conditions = phase
        .get(kind)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut out = verification_blocking(&Value::Object(conditions.clone()), verification_results);
    if kind == "enter" && phase["terminal"] == true {
        out.extend(verification_blocking(
            &json!({"required_verifications":
            requirement_checks(spec).collect::<BTreeSet<_>>()}),
            verification_results,
        ));
        out.sort();
        out.dedup();
    }
    if let Some(names) = conditions.get("known").and_then(Value::as_array) {
        for name in names.iter().filter_map(Value::as_str) {
            if !known(fields, name) {
                out.push(format!("{name}_unknown"));
            }
        }
    }
    if let Some(names) = conditions.get("known_nonempty").and_then(Value::as_array) {
        for name in names.iter().filter_map(Value::as_str) {
            if !known_nonempty(fields, name) {
                out.push(format!("{name}_empty"));
            }
        }
    }
    if let Some(minimum) = conditions.get("evidence_min").and_then(Value::as_u64) {
        if minimum != 0 && evidence_count(fields) < minimum {
            out.push(format!("evidence_below_{minimum}"));
        }
    }
    if let Some(minimum) = conditions.get("touched_min").and_then(Value::as_u64) {
        let count = touched
            .as_array()
            .and_then(|items| u64::try_from(items.len()).ok())
            .unwrap_or(0);
        if minimum != 0 && count < minimum {
            out.push("no_files_touched".into());
        }
    }
    if let Some(closed) = conditions.get("closed_with_evidence") {
        let since = closed
            .as_object()
            .and_then(|condition| condition.get("since"))
            .and_then(Value::as_str);
        let (base_unresolved, base_evidence) = baseline(workflow, since, parent_fields);
        let current = field_items(fields, "unresolved");
        let gone = base_unresolved
            .iter()
            .filter(|item| !current.contains(item))
            .count();
        if gone != 0 && evidence_count(fields) <= base_evidence {
            out.push(format!(
                "{gone}_obligation(s)_closed_since_{}_without_evidence",
                since.unwrap_or("previous")
            ));
        }
    }
    if conditions.get("unresolved_empty_or_carry_over").is_some() && !carry_over {
        if !known(fields, "unresolved") {
            out.push("unresolved_unknown".into());
        } else if known_nonempty(fields, "unresolved") {
            out.push("unresolved_not_empty_use_carry_over".into());
        }
    }
    out
}

fn phase_names(spec: &Value) -> Vec<&str> {
    spec["phases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|phase| phase["name"].as_str())
        .collect()
}

fn advance(
    workflow: &mut Value,
    history: &mut Vec<Value>,
    current: Option<&str>,
    fields: &Value,
    parent_sha: &Value,
    target: &str,
    head: &str,
) -> Result<(), String> {
    if let Some(left) = current {
        let unresolved: Vec<Value> = field_items(fields, "unresolved")
            .iter()
            .take(MAX_OBLIGATIONS)
            .cloned()
            .collect();
        history.push(json!({
            "left": left,
            "from": parent_sha.clone(),
            "unresolved": unresolved,
            "evidence": evidence_count(fields)
        }));
        if history.len() > MAX_HISTORY {
            history.drain(0..history.len() - MAX_HISTORY);
        }
    }
    let object = workflow
        .as_object_mut()
        .ok_or_else(|| "workflow_parent_invalid".to_string())?;
    object.insert("phase".into(), Value::String(target.to_owned()));
    object.insert("entered_head".into(), Value::String(head.to_owned()));
    if !history.is_empty() {
        object.insert("history".into(), Value::Array(history.clone()));
    }
    Ok(())
}

/// Adjudicate one workflow request without publishing or authorizing anything.
///
/// A valid request whose phase transition is blocked still returns `Ok`: the
/// report carries the refusal and the workflow remains in its current phase.
pub fn adjudicate(spec: &Value, request: &Value) -> Result<Value, String> {
    validate_spec(spec)?;
    validate_request(request)?;

    let spec_id = spec["id"].as_str().ok_or("workflow_spec_invalid")?;
    let parent = &request["parent_workflow"];
    if !parent.is_null() && parent["spec"].as_str() != Some(spec_id) {
        return Err("workflow_spec_mismatch".into());
    }
    let fields = &request["fields"];
    let parent_fields = &request["parent_fields"];
    let touched = &request["touched"];
    let requested = request["requested"].as_str();
    let carry_over = request["carry_over"]
        .as_bool()
        .ok_or("workflow_request_invalid")?;
    let head = request["head"].as_str().ok_or("workflow_request_invalid")?;
    let names = phase_names(spec);
    let current = parent
        .get("phase")
        .and_then(Value::as_str)
        .filter(|name| names.contains(name))
        .map(str::to_owned);

    // A changed spec is not authority to erase a persisted workflow. This is
    // deliberately stricter than Python's historical reset-to-no-workflow path.
    if !parent.is_null() && current.is_none() {
        return Ok(json!({"workflow":parent, "report":{
            "spec":spec_id, "phase":parent["phase"], "requested":requested,
            "refused":"workflow_spec_invalid", "blocking":["current_phase_not_in_spec"]
        }}));
    }

    if requested.is_none() && current.is_none() {
        return Ok(json!({"workflow": null, "report": null}));
    }

    let mut workflow = if current.is_some() {
        parent.clone()
    } else {
        json!({"spec": spec_id, "phase": null, "entered_head": null})
    };
    let workflow_object = workflow.as_object_mut().ok_or("workflow_parent_invalid")?;
    workflow_object.insert("spec".into(), Value::String(spec_id.to_owned()));
    workflow_object.remove("carry_over");
    if carry_over {
        workflow_object.insert("carry_over".into(), Value::Bool(true));
    }

    let mut history = workflow_object
        .get("history")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut report = json!({
        "spec": spec_id,
        "phase": current,
        "requested": requested,
        "refused": null,
        "blocking": []
    });
    if let Some(results) = request.get("verification_results") {
        report["verification_results"] = results.clone();
    }

    if requested.is_none() || requested == current.as_deref() {
        // A save without a request keeps the current phase.
    } else if !requested.is_some_and(|target| names.contains(&target)) {
        report["refused"] = Value::String("unknown_phase".into());
    } else {
        let current_index = current
            .as_deref()
            .and_then(|name| names.iter().position(|candidate| *candidate == name));
        let requested_name = requested.ok_or("workflow_request_invalid")?;
        let requested_index = names
            .iter()
            .position(|name| *name == requested_name)
            .ok_or("workflow_spec_invalid")?;
        match current_index {
            Some(index) if requested_index < index => advance(
                &mut workflow,
                &mut history,
                current.as_deref(),
                fields,
                &request["parent_sha"],
                requested_name,
                head,
            )?,
            Some(index) if requested_index == index + 1 => {
                let mut reasons = blocking(
                    spec,
                    names[index],
                    "exit",
                    fields,
                    parent_fields,
                    touched,
                    carry_over,
                    &workflow,
                    &request["verification_results"],
                );
                reasons.extend(blocking(
                    spec,
                    requested_name,
                    "enter",
                    fields,
                    parent_fields,
                    touched,
                    carry_over,
                    &workflow,
                    &request["verification_results"],
                ));
                if phase(spec, requested_name)
                    .and_then(|phase| phase.get("terminal"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    reasons.extend(
                        request["full_unverified"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .map(|id| format!("full_verification_missing:{id}")),
                    );
                }
                if reasons.is_empty() {
                    advance(
                        &mut workflow,
                        &mut history,
                        current.as_deref(),
                        fields,
                        &request["parent_sha"],
                        requested_name,
                        head,
                    )?;
                } else {
                    report["refused"] = Value::String("phase_blocked".into());
                    report["blocking"] =
                        Value::Array(reasons.into_iter().map(Value::String).collect());
                }
            }
            None if requested_index == 0 => {
                let reasons = blocking(
                    spec,
                    requested_name,
                    "enter",
                    fields,
                    parent_fields,
                    touched,
                    carry_over,
                    &workflow,
                    &request["verification_results"],
                );
                if reasons.is_empty() {
                    advance(
                        &mut workflow,
                        &mut history,
                        None,
                        fields,
                        &request["parent_sha"],
                        requested_name,
                        head,
                    )?;
                } else {
                    report["refused"] = Value::String("phase_blocked".into());
                    report["blocking"] =
                        Value::Array(reasons.into_iter().map(Value::String).collect());
                }
            }
            _ => {
                report["refused"] = Value::String("phase_skip".into());
                let next = current_index.map_or(0, |index| index + 1);
                let reason = names
                    .get(next)
                    .map(|name| format!("next_allowed:{name}"))
                    .unwrap_or_else(|| "terminal".into());
                report["blocking"] = json!([reason]);
            }
        }
    }

    let Some(mut actual) = workflow
        .get("phase")
        .and_then(Value::as_str)
        .map(str::to_owned)
    else {
        return Ok(json!({"workflow": null, "report": report}));
    };
    // Repeating a terminal phase or saving/closing while in it must not turn
    // a past pass into current completion. Ordinary nonterminal saves remain
    // possible, including while checks fail or obligations remain open.
    if phase(spec, &actual).is_some_and(|phase| phase["terminal"] == true) {
        let reasons = blocking(
            spec,
            &actual,
            "enter",
            fields,
            parent_fields,
            touched,
            carry_over,
            &workflow,
            &request["verification_results"],
        );
        if !reasons.is_empty() {
            let index = names
                .iter()
                .position(|name| *name == actual)
                .ok_or("workflow_spec_invalid")?;
            let repair = names[..index]
                .iter()
                .rev()
                .find(|name| phase(spec, name).is_some_and(|p| p["terminal"] != true))
                .ok_or("terminal_invalidated_no_nonterminal_phase")?;
            // Preserve the newly recorded responsibility by returning to an
            // existing repair phase. Keeping a terminal phase/closed marker
            // would turn an unsuccessful repeated finish into false success.
            report["from"] = json!(actual);
            advance(
                &mut workflow,
                &mut history,
                Some(&actual),
                fields,
                &request["parent_sha"],
                repair,
                head,
            )?;
            actual = (*repair).to_owned();
            report["refused"] = json!("phase_blocked");
            report["blocking"] = json!(reasons);
        }
    }
    report["phase"] = Value::String(actual.to_owned());
    let index = names
        .iter()
        .position(|name| *name == actual)
        .ok_or("workflow_spec_invalid")?;
    report["can_advance_to"] = names
        .get(index + 1)
        .map(|name| json!([name]))
        .unwrap_or_else(|| json!([]));
    report["terminal"] = Value::Bool(
        phase(spec, &actual)
            .and_then(|phase| phase.get("terminal"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
    );
    Ok(json!({"workflow": workflow, "report": report}))
}

fn metadata(path: &Path) -> Result<Option<fs::Metadata>, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("workflow_path_unreadable".into()),
    }
}

fn safe_directory(path: &Path) -> Result<Option<PathBuf>, String> {
    let Some(metadata) = metadata(path)? else {
        return Ok(None);
    };
    if metadata.file_type().is_symlink() {
        return Err("workflow_parent_symlink".into());
    }
    if !metadata.is_dir() {
        return Err("workflow_parent_not_directory".into());
    }
    fs::canonicalize(path)
        .map(Some)
        .map_err(|_| "workflow_path_unreadable".into())
}

fn read_bounded_regular(path: &Path, maximum: u64) -> Result<Option<Vec<u8>>, String> {
    let Some(metadata) = metadata(path)? else {
        return Ok(None);
    };
    if metadata.file_type().is_symlink() {
        return Err("workflow_file_symlink".into());
    }
    if !metadata.is_file() {
        return Err("workflow_file_not_regular".into());
    }
    if metadata.len() > maximum {
        return Err("workflow_file_too_large".into());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = options
        .open(path)
        .map_err(|_| "workflow_file_unreadable".to_string())?;
    let opened = file
        .metadata()
        .map_err(|_| "workflow_file_unreadable".to_string())?;
    if !opened.is_file() {
        return Err("workflow_file_not_regular".into());
    }
    #[cfg(unix)]
    if opened.dev() != metadata.dev() || opened.ino() != metadata.ino() {
        return Err("workflow_file_changed".into());
    }
    let mut bytes = Vec::new();
    file.take(maximum + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "workflow_file_unreadable".to_string())?;
    if bytes.len() as u64 > maximum {
        return Err("workflow_file_too_large".into());
    }
    Ok(Some(bytes))
}

fn candidate_id(spec_id: &str) -> Option<String> {
    if spec_id.is_empty()
        || !spec_id.contains('/')
        || spec_id.contains("..")
        || spec_id.contains(['\\', '\0'])
        || spec_id.starts_with('/')
    {
        return None;
    }
    Some(format!("{}.json", spec_id.replace('/', "-")))
}

/// Load a validated bundled workflow spec by id.
///
/// Absence, an invalid id, invalid JSON, duplicate keys, or an invalid spec is
/// `Ok(None)`, matching the save path's `workflow_spec_invalid` refusal.  I/O
/// boundary violations (oversize, symlink, non-regular file, or linked parent)
/// are explicit errors and never trigger a fallback to another file.
pub fn load_spec(prefix: &Path, spec_id: &str) -> Result<Option<Value>, String> {
    Ok(load_spec_bound(prefix, spec_id)?.map(|(spec, _)| spec))
}

/// The digest covers the exact bytes parsed and validated by the sole loader.
pub fn load_spec_bound(prefix: &Path, spec_id: &str) -> Result<Option<(Value, String)>, String> {
    let Some(file_name) = candidate_id(spec_id) else {
        return Ok(None);
    };
    let Some(root) = safe_directory(prefix)? else {
        return Ok(None);
    };
    let Some(bin) = safe_directory(&root.join("bin"))? else {
        return Ok(None);
    };
    if !bin.starts_with(&root) {
        return Err("workflow_path_escape".into());
    }
    let Some(directory) = safe_directory(&bin.join("workflows"))? else {
        return Ok(None);
    };
    if !directory.starts_with(&root) || directory.parent() != Some(bin.as_path()) {
        return Err("workflow_path_escape".into());
    }
    let path = directory.join(file_name);
    let Some(bytes) = read_bounded_regular(&path, MAX_SPEC_BYTES)? else {
        return Ok(None);
    };
    let canonical = fs::canonicalize(&path).map_err(|_| "workflow_path_unreadable")?;
    if canonical.parent() != Some(directory.as_path()) {
        return Err("workflow_path_escape".into());
    }
    let Ok(spec) = checkpoint_format::parse_exact(&bytes) else {
        return Ok(None);
    };
    if validate_spec(&spec).is_err() || spec["id"].as_str() != Some(spec_id) {
        return Ok(None);
    }
    Ok(Some((spec, checkpoint_format::digest(&bytes))))
}

/// Select `<workspace>/cord-workflow.json`, defaulting only when it is absent.
/// Invalid, duplicate-key, symlink, non-regular, or malformed config is an
/// explicit invalid selection (`Ok(None)`), never the default workflow.
pub fn spec_id(workspace: &Path) -> Result<Option<String>, String> {
    let path = workspace.join(SELECT_FILE);
    let Some(metadata) = metadata(&path)? else {
        return Ok(Some(DEFAULT_SPEC.into()));
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Ok(None);
    }
    if metadata.len() > MAX_CONFIG_BYTES {
        return Ok(None);
    }
    let bytes = match read_bounded_regular(&path, MAX_CONFIG_BYTES) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(Some(DEFAULT_SPEC.into())),
        Err(error) if error == "workflow_file_too_large" => return Ok(None),
        Err(error) if error == "workflow_file_symlink" => return Ok(None),
        Err(error) if error == "workflow_file_not_regular" => return Ok(None),
        Err(error) => return Err(error),
    };
    let Ok(config) = checkpoint_format::parse_exact(&bytes) else {
        return Ok(None);
    };
    Ok(config
        .as_object()
        .and_then(|object| object.get("spec"))
        .and_then(Value::as_str)
        .filter(|candidate| !candidate.is_empty())
        .map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> Value {
        json!({"kind": "cord-workflow-spec", "id": "t/v0", "phases": [
            {"name": "verify", "exit": {}},
            {"name": "finish", "terminal": true, "enter": {}}
        ]})
    }

    fn request(requested: &str, full: Option<Value>) -> Value {
        let known = |value: Value| json!({"state": "known", "value": value});
        let fields = json!({"objective": known(json!("o")), "constraints": known(json!([])),
            "stage": known(json!("s")), "unresolved": known(json!([])),
            "evidenceRefs": known(json!([])), "next": known(json!("n"))});
        let mut request = json!({"parent_workflow": {"spec": "t/v0", "phase": "verify", "entered_head": "h"},
            "fields": fields, "parent_fields": null, "touched": null, "requested": requested,
            "carry_over": false, "head": "h", "parent_sha": null});
        if let Some(full) = full {
            request["full_unverified"] = full;
        }
        request
    }

    #[test]
    fn a_terminal_phase_needs_every_declared_full_verification() {
        let blocked = adjudicate(&spec(), &request("finish", Some(json!(["all"])))).unwrap();
        assert_eq!(blocked["report"]["refused"], "phase_blocked");
        assert_eq!(
            blocked["report"]["blocking"],
            json!(["full_verification_missing:all"])
        );
        assert_eq!(blocked["workflow"]["phase"], "verify");
        let open = adjudicate(&spec(), &request("finish", None)).unwrap();
        assert_eq!(open["workflow"]["phase"], "finish");
        assert!(adjudicate(&spec(), &request("finish", Some(json!([""])))).is_err());
        assert!(adjudicate(&spec(), &request("finish", Some(json!("all")))).is_err());
    }

    #[test]
    fn explicit_check_is_not_replaced_by_local_evidence_or_omitted_results() {
        let mut spec = spec();
        spec["phases"][1]["enter"]["required_verifications"] = json!(["overall"]);
        let mut req = request("finish", None);
        req["fields"]["evidenceRefs"]["value"] = json!([{"locator":"echo local-pass"}]);
        for results in [
            Value::Null,
            json!({"other":"pass"}),
            json!({"overall":"verification_failed"}),
        ] {
            if !results.is_null() {
                req["verification_results"] = results;
            }
            let reply = adjudicate(&spec, &req).unwrap();
            assert_eq!(reply["workflow"]["phase"], "verify");
            assert_eq!(reply["report"]["refused"], "phase_blocked");
        }
        req["verification_results"] = json!({"overall":"pass"});
        let done = adjudicate(&spec, &req).unwrap();
        assert_eq!(done["workflow"]["phase"], "finish");
        req["parent_workflow"] = done["workflow"].clone();
        req["verification_results"] = json!({"overall":"current_receipt_missing"});
        assert_eq!(
            adjudicate(&spec, &req).unwrap()["report"]["refused"],
            "phase_blocked"
        );
    }

    #[test]
    fn unmet_overall_condition_keeps_exploration_and_replanning_open() {
        let mut spec = spec();
        spec["phases"][1]["enter"]["required_verifications"] = json!(["overall"]);
        let mut req = request("verify", None);
        req["requested"] = Value::Null;
        req["fields"]["unresolved"]["value"] = json!(["restore old behavior"]);
        req["verification_results"] = json!({"overall":"verification_failed"});
        let saved = adjudicate(&spec, &req).unwrap();
        assert!(saved["report"]["refused"].is_null());
        assert_eq!(saved["workflow"]["phase"], "verify");
        req["parent_workflow"]["phase"] = json!("finish");
        req["requested"] = json!("verify");
        let replan = adjudicate(&spec, &req).unwrap();
        assert!(replan["report"]["refused"].is_null());
        assert_eq!(replan["workflow"]["phase"], "verify");
    }

    #[test]
    fn repeated_terminal_rechecks_open_obligations_despite_current_pass() {
        let mut spec = spec();
        spec["phases"][1]["enter"] = json!({"required_verifications":["overall"],
            "unresolved_empty_or_carry_over":true});
        let mut req = request("finish", None);
        req["verification_results"] = json!({"overall":"pass"});
        let finished = adjudicate(&spec, &req).unwrap();
        req["parent_workflow"] = finished["workflow"].clone();
        req["fields"]["unresolved"]["value"] = json!(["new responsibility"]);
        let reopened = adjudicate(&spec, &req).unwrap();
        assert_eq!(reopened["workflow"]["phase"], "verify");
        assert_eq!(reopened["report"]["from"], "finish");
        assert_eq!(reopened["report"]["requested"], "finish");
        assert_eq!(reopened["report"]["refused"], "phase_blocked");
        assert_eq!(reopened["report"]["terminal"], false);
        assert_eq!(
            reopened["report"]["blocking"],
            json!(["unresolved_not_empty_use_carry_over"])
        );
        req["carry_over"] = json!(true);
        assert_eq!(
            adjudicate(&spec, &req).unwrap()["workflow"]["phase"],
            "finish"
        );
    }

    #[test]
    fn existing_coding_workflow_still_finishes_with_satisfied_conditions() {
        let spec: Value =
            serde_json::from_str(include_str!("../../bin/workflows/coding-v0.json")).unwrap();
        let mut req = request("finish", None);
        req["parent_workflow"]["spec"] = json!("coding/v0");
        req["fields"]["evidenceRefs"]["value"] = json!([{"locator":"reviewed-proof"}]);
        let reply = adjudicate(&spec, &req).unwrap();
        assert_eq!(reply["workflow"]["phase"], "finish");
        assert!(reply["report"]["refused"].is_null());
    }

    #[test]
    fn completion_projection_reuses_adjudication_without_skipping_phases_or_carrying_obligations() {
        let mut spec = spec();
        spec["phases"][1]["enter"] = json!({"required_verifications":["overall", "other"],
            "unresolved_empty_or_carry_over":true});
        let mut req = request("finish", None);
        for (results, expected) in [
            (json!({"overall":"pass","other":"pass"}), true),
            (
                json!({"overall":"verification_failed","other":"pass"}),
                false,
            ),
            (
                json!({"overall":"current_receipt_missing","other":"pass"}),
                false,
            ),
            (
                json!({"overall":"verification_pending","other":"pass"}),
                false,
            ),
            (
                json!({"overall":"declaration_unavailable","other":"pass"}),
                false,
            ),
            (json!({"overall":"pass"}), false),
        ] {
            req["verification_results"] = results;
            let original = req.clone();
            let view = current_completion(&spec, &req).unwrap();
            assert_eq!(view["eligible"], expected);
            assert_eq!(
                req, original,
                "read-only projection must not mutate the task"
            );
            assert_eq!(
                view["blocking"],
                adjudicate(&spec, &req).unwrap()["report"]["blocking"]
            );
        }
        req["verification_results"] = json!({"overall":"pass","other":"pass"});
        req["fields"]["unresolved"]["value"] = json!(["remaining responsibility"]);
        req["carry_over"] = json!(true);
        assert_eq!(adjudicate(&spec, &req).unwrap()["report"]["terminal"], true);
        assert_eq!(
            current_completion(&spec, &req).unwrap()["eligible"],
            false,
            "carry-over is a handoff, not objective completion"
        );
        req["fields"]["unresolved"]["value"] = json!([]);
        spec["phases"]
            .as_array_mut()
            .unwrap()
            .insert(1, json!({"name":"review","enter":{},"exit":{}}));
        let view = current_completion(&spec, &req).unwrap();
        assert_eq!(view["eligible"], false);
        assert_eq!(view["refused"], "phase_skip");
        assert_eq!(view["blocking"], json!(["next_allowed:review"]));
    }
}
