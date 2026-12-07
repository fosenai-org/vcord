//! Native verification observations in the existing session journal.
//! These prove a past execution, not a task's success or current code validity.
use crate::{session, work_selection::Selection};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

pub const SCHEMA: &str = "cord-verification/v1";
const SOURCE: &str = "cord_mcp";
const FACTS: [&str; 17] = [
    "execution_interval",
    "command",
    "exit_code",
    "output_sha256",
    "tier",
    "ran_at",
    "result",
    "timed_out",
    "pipefail",
    "id",
    "duration_ms",
    "cancelled",
    "signal",
    "basis",
    "verification_request_id",
    "conditions_sha256",
    "conditions_window",
];

pub fn is_unassigned_source(meta: &Map<String, Value>) -> bool {
    meta.get("host").and_then(Value::as_str) == Some(SOURCE)
        && meta.get("source").and_then(Value::as_str) == Some(SOURCE)
}

pub fn is_unassigned(event: &Value) -> bool {
    event.get("attribution_error").is_some()
        || event["attribution"] == "unassigned"
        || ((event.get("cord_verification").is_some()
            || event["kind"] == "verification_observation")
            && !matches!(Selection::from_value(event), Ok(Selection::Work(_)))
            && !is_bound_default_observation(event))
}

// A resolved host reference retains the default storage selector. Its
// canonical task is checked against the native receipt, not inferred from cwd.
fn is_bound_default_observation(event: &Value) -> bool {
    event["kind"] == "verification_observation"
        && event["reference_status"] == "resolved"
        && event.get("work_id").is_none()
        && event["task_id"].as_str().is_some_and(|id| {
            matches!(Selection::parse(Some(id)), Ok(Selection::Work(_)))
                && event["verification_receipt"]["recording"]["work_id"].as_str() == Some(id)
        })
}

pub fn is_native(event: &Value) -> bool {
    event["kind"] == "tool"
        && event["cord_verification"]["schema"] == SCHEMA
        && event["cord_verification"]["source"] == SOURCE
        && (event["cord_verification"]["attribution"] == "unassigned"
            || (event["cord_verification"]["attribution"] == "explicit"
                && matches!(Selection::from_value(event), Ok(Selection::Work(_)))))
}

pub fn is_execution(event: &Value) -> bool {
    let v = &event["cord_verification"];
    is_native(event)
        && v["role"] == "execution"
        && v["observation_id"].is_string()
        && v["execution_id"] == v["observation_id"]
        && event["duration_ms"].is_u64()
        && event["duration_ms"] == v["receipt_duration_ms"]
}

pub(crate) fn digest(value: &Value) -> String {
    format!("sha256:{:x}", Sha256::digest(value.to_string().as_bytes()))
}

pub fn event_reference(sid: &str, event: &Value) -> Value {
    json!({"session":sid,"observation_id":event["cord_verification"]["observation_id"],"sha256":digest(event)})
}

pub(crate) fn world(workspace: &Path) -> Result<PathBuf, String> {
    let cwd = std::fs::canonicalize(workspace).map_err(|e| e.to_string())?;
    Ok(crate::git_basis::observe_scope(&cwd)
        .map(|scope| scope.workspace().to_owned())
        .unwrap_or(cwd))
}

/// The original execution a recorded `reuse` event points at, checked through
/// the same reference resolution as receipts: the execution source must exist
/// in this world, its digest and identity must match, it must be an execution,
/// and every fact the reuse copied (except its own zero duration) must equal the
/// execution's. A reuse is evidence that a valid run exists; it is not a run.
pub(crate) fn reused_origin(
    prefix: &Path,
    workspace: &Path,
    reuse: &Value,
) -> Result<Value, String> {
    let v = &reuse["cord_verification"];
    if !is_native(reuse) || v["role"] != "reuse" {
        return Err("not a native reuse".into());
    }
    let world = world(workspace)?;
    let world = world
        .to_str()
        .ok_or("verification workspace is not UTF-8")?;
    let original = read_reference(prefix, world, &v["execution_ref"])?;
    if !is_execution(&original)
        || original["cord_verification"]["execution_id"] != v["execution_id"]
    {
        return Err("verification reuse origin differs".into());
    }
    let facts = event_facts(&original);
    if FACTS
        .iter()
        .filter(|key| **key != "duration_ms")
        .any(|key| facts[*key] != reuse[*key])
    {
        return Err("verification reuse facts differ from the execution".into());
    }
    Ok(original)
}

pub(crate) fn source_id() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|e| format!("native observation identity: {e}"))?;
    Ok(format!(
        "mcp-{}",
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    ))
}

pub(crate) fn read_reference(
    prefix: &Path,
    workspace: &str,
    reference: &Value,
) -> Result<Value, String> {
    let sid = reference["session"]
        .as_str()
        .ok_or("verification source missing")?;
    if sid.len() != 36
        || !sid.starts_with("mcp-")
        || !sid[4..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || reference["observation_id"] != sid
    {
        return Err("verification source identity invalid".into());
    }
    let source = session::read(prefix, sid)?;
    if !source["meta"].as_object().is_some_and(is_unassigned_source)
        || source["meta"]["workspace"] != workspace
    {
        return Err("verification source or world mismatch".into());
    }
    let events = source["events"]
        .as_array()
        .ok_or("verification source missing")?;
    let mut matches = events
        .iter()
        .filter(|e| e["cord_verification"]["observation_id"] == sid);
    let event = matches.next().ok_or("verification observation missing")?;
    if matches.next().is_some() || !is_native(event) || reference["sha256"] != digest(event) {
        return Err("verification event digest or identity mismatch".into());
    }
    Ok(event.clone())
}

/// Digest of a receipt's facts (the FACTS keys, absent ones as null). The
/// receipt carries it as `facts_sha256`, so a projection that drops some facts
/// (compact MCP detail) still resolves to exactly this native event.
pub fn facts_digest(receipt: &Value) -> String {
    let mut facts = Map::new();
    for key in FACTS {
        facts.insert(key.into(), receipt[key].clone());
    }
    digest(&Value::Object(facts))
}

/// The native event's facts in receipt form (a reuse records duration 0 and
/// keeps the receipt's own duration in `receipt_duration_ms`).
pub(crate) fn event_facts(event: &Value) -> Value {
    let mut facts = Map::new();
    for key in FACTS {
        let actual = if key == "duration_ms" {
            &event["cord_verification"]["receipt_duration_ms"]
        } else {
            &event[key]
        };
        facts.insert(key.into(), actual.clone());
    }
    Value::Object(facts)
}

fn same_facts(event: &Value, receipt: &Value) -> bool {
    let facts = event_facts(event);
    // Every fact the receipt states must be the event's; with a facts digest
    // (projected receipts drop facts) the digest must be the event's too.
    if FACTS.iter().any(|key| {
        receipt
            .get(*key)
            .is_some_and(|stated| facts[*key] != *stated)
    }) {
        return false;
    }
    match receipt.get("facts_sha256") {
        Some(stated) => stated.as_str() == Some(facts_digest(&facts).as_str()),
        None => FACTS.iter().all(|key| facts[*key] == receipt[*key]),
    }
}

/// Resolve exact native provenance. A real reference cannot bless altered
/// receipt facts; output_tail is excluded because MCP text truncates it.
pub fn resolve(prefix: &Path, workspace: &str, receipt: &Value) -> Result<Value, String> {
    let _timing = crate::timing::span("verification.resolve");
    let world = world(Path::new(workspace))?;
    let workspace = world
        .to_str()
        .ok_or("verification workspace is not UTF-8")?;
    let recording = &receipt["recording"];
    if recording["schema"] != SCHEMA
        || recording["source"] != SOURCE
        || recording["status"] != "recorded"
    {
        return Err("verification recording unavailable or unsupported".into());
    }
    let event = read_reference(prefix, workspace, &recording["event_ref"])?;
    let v = &event["cord_verification"];
    if v["observation_id"] != recording["observation_id"]
        || v["execution_id"] != recording["execution_id"]
        || !same_facts(&event, receipt)
        || event.get("work_id") != recording.get("work_id")
    {
        return Err("verification receipt differs from native observation".into());
    }
    if v["role"] == "reuse" && receipt["reused"] == true && event["duration_ms"] == 0 {
        let execution = read_reference(prefix, workspace, &v["execution_ref"])?;
        if !is_execution(&execution)
            || !same_facts(&execution, receipt)
            || execution["cord_verification"]["execution_id"] != v["execution_id"]
        {
            return Err("verification reuse origin differs".into());
        }
    } else if !is_execution(&event) || receipt["reused"] == true {
        return Err("verification execution identity unknown".into());
    }
    Ok(event)
}

/// Each call has a short native source lifecycle, independent of host/task
/// identities. Failure never changes the actual verification result.
pub fn record(prefix: &Path, workspace: &Path, receipt: &mut Value, now: &str) {
    record_for_work(prefix, workspace, receipt, now, Selection::Default)
}

pub fn record_for_work(
    prefix: &Path,
    workspace: &Path,
    receipt: &mut Value,
    now: &str,
    work: Selection<'_>,
) {
    let mut recording = json!({"schema":SCHEMA,"source":SOURCE,"status":"failed",
        "observation_id":null,"execution_id":null,"event_ref":null});
    let result = (|| -> Result<(), String> {
        let execution_cwd = std::fs::canonicalize(workspace).map_err(|e| e.to_string())?;
        let world = world(&execution_cwd)?;
        let workspace = world
            .to_str()
            .ok_or("verification workspace is not UTF-8")?;
        let attempt = receipt
            .as_object_mut()
            .and_then(|r| r.remove("_execution_id"));
        let sid = match &attempt {
            Some(Value::String(id)) => id.clone(),
            _ => source_id()?,
        };
        let reused = receipt["reused"] == true;
        // Cache entries hold fresh receipts only. Old/unrecorded cache entries
        // do not gain an invented execution just because reuse was observed.
        let mut original = receipt.clone();
        original
            .as_object_mut()
            .ok_or("verification receipt is not an object")?
            .remove("reused");
        let origin = if reused {
            resolve(prefix, workspace, &original).ok()
        } else {
            None
        };
        let execution_id = if reused {
            origin
                .as_ref()
                .map(|e| e["cord_verification"]["execution_id"].clone())
                .unwrap_or(Value::Null)
        } else {
            json!(sid)
        };
        let execution_ref = if origin.is_some() {
            original["recording"]["event_ref"].clone()
        } else {
            Value::Null
        };
        let mut event = json!({"kind":"tool","name":"mcp__cord-memory__verify","ts":now,
            "verified_by":"cord","output_tail":receipt["output_tail"],"execution_cwd":execution_cwd,
            "cord_verification":{"schema":SCHEMA,"source":SOURCE,"attribution":"unassigned",
                "role":if reused {"reuse"} else {"execution"},"observation_id":sid,
                "execution_id":execution_id,"execution_ref":execution_ref,
                "receipt_duration_ms":receipt["duration_ms"]}});
        for key in FACTS {
            event[key] = receipt[key].clone();
        }
        if reused {
            event["duration_ms"] = json!(0);
        }
        if let Some(id) = work.id() {
            event["work_id"] = json!(id);
            event["cord_verification"]["attribution"] = json!("explicit");
            recording["work_id"] = json!(id);
        }
        event["request_sha256"] = json!(digest(&event));
        event["request_id"] = json!(format!("verification:{sid}"));
        recording["observation_id"] = json!(sid);
        recording["execution_id"] = execution_id;
        let opened = if attempt.is_some() {
            json!(sid)
        } else {
            session::open(prefix, &sid, workspace, SOURCE, Some(SOURCE), now)?
        };
        if !opened.is_string() {
            return Err("native verification source was not opened".into());
        }
        let written = session::record(prefix, &sid, &event, now);
        // Even an append failure attempts to close this source. A failed end
        // remains visible and never permits task auto-publication.
        let ended = session::end(prefix, &sid, "stopped", now);
        if written? != true {
            return Err("native verification event was not accepted".into());
        }
        if ended? != true {
            return Err("native verification source was not ended".into());
        }
        recording["event_ref"] = event_reference(&sid, &event);
        recording["status"] = json!("recorded");
        Ok(())
    })();
    if let Err(error) = result {
        recording["error"] = json!(error);
    }
    receipt["facts_sha256"] = json!(facts_digest(receipt));
    receipt["recording"] = recording;
}
