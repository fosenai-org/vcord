//! Bounded persistence for the existing `sessions/<safe-id>` object.
//!
//! Valid, standard-JSON records follow `bin/lib/plg-session.py`: the first
//! open retains `events: 0`, re-entry appends a start and increments the
//! counter, event timestamps use set-default semantics, and malformed JSONL
//! lines are ignored while reading.  This module deliberately tightens only
//! failure and malformed-input behavior: store I/O errors, non-object metadata,
//! non-`u64` event counters, non-object recorded events, and symlinked session
//! paths return `Err`.  Missing sessions remain fail-quiet (`null`, `false`, or
//! an empty array).  A future host boundary may turn these errors into a quiet
//! host result; this internal candidate does not turn an unknown write into a
//! false success and is not a canonical store migration. In particular,
//! `record` refuses a session directory with no metadata instead of appending
//! an uncounted event. `end` and `sweep_killed` append their event before the
//! atomic metadata replacement, so a failed replacement is reported as an
//! error rather than making a later retry look successfully ended; because the
//! two files are not transactional, such a failure can leave an extra JSONL
//! event for a retry to encounter.
//! A non-empty JSONL file whose last byte is not `\n` gets one separating
//! newline before the next event. This intentionally narrows Python's behavior:
//! the corrupt tail remains untouched and unreadable, but it can no longer
//! absorb a newly accepted event into the same invalid line.
//!
//! Metadata replacement uses a unique same-directory temporary file and keeps
//! the previous file mode when one exists. New metadata/event files use `0600`,
//! intentionally stronger than Python's `0666 & umask`; compatibility here is
//! normal JSON value behavior, not byte-for-byte or default-mode parity.
//! Initial open/recovery publication is serialized by a per-session flock, but
//! later event/metadata updates remain non-transactional and broader concurrent
//! session mutation is not proven. Before production admission, every
//! sweep consumer must consume `SweepError::marked` even when the sweep fails,
//! before retry or dispatch; this candidate does not wire such a consumer.
//! There are intentionally no lifecycle ledgers, pointers, capsules, or
//! dispatch hooks here.

use crate::work_selection::Selection;
use serde_json::{Map, Number, Value};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

mod active_index;
mod catalog;
mod contribution;
mod coverage;
mod file_fold;
mod journal;
pub(crate) mod query_budget;
pub(crate) mod registration;

pub fn registration_refusal_diagnosis() -> Option<Value> {
    registration::refusal_diagnosis()
}

/// The agent's next step after a registration refusal that has one.
pub fn registration_refusal_next(reason: &str) -> Option<&'static str> {
    registration::refusal_next(reason)
}

#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};

const SCHEMA: &str = "cord-plg-session/v1";
const DEFAULT_FILE_MODE: u32 = 0o600;
const PRIVATE_DIR_MODE: u32 = 0o700;

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
thread_local! { static CRASH_AFTER_SOURCE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

fn unique_generation() -> String {
    format!(
        "{}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    )
}

/// Rebuildable caches are checksum-enveloped, never a second source ledger.
fn read_cache(path: &Path) -> Result<Option<Value>, String> {
    read_cache_within(path, None)
}

fn read_cache_within(path: &Path, budget: Option<&SourceBudget>) -> Result<Option<Value>, String> {
    use sha2::{Digest, Sha256};
    crate::timing::count("session.cache_read_calls", 1);
    let Some(metadata) = ensure_regular_or_missing(path, "session cache")? else {
        return Ok(None);
    };
    if metadata.len() > 8 * 1024 * 1024 {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    let file = open_read_no_follow(path, "session cache")?;
    let before = journal::stamp(&file)?;
    let mut reader = source_reader(file, budget)?;
    reader
        .by_ref()
        .take(8 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    crate::timing::count("session.cache_bytes", bytes.len() as u64);
    if (budget.is_some() || query_budget::active())
        && (reader.limit() != 0
            || journal::stamp(reader.get_ref())? != before
            || journal::stamp(&open_read_no_follow(path, "session cache")?)? != before)
    {
        return Ok(None);
    }
    crate::timing::count("session.cache_decodes", 1);
    let Ok(envelope) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(None);
    };
    let Some(value) = envelope.get("value") else {
        return Ok(None);
    };
    let digest = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(value).map_err(|e| e.to_string())?)
    );
    if envelope.get("sha256").and_then(Value::as_str) != Some(&digest) {
        return Ok(None);
    }
    Ok(Some(value.clone()))
}

fn write_cache(path: &Path, value: &Value) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    let digest = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(value).map_err(|e| e.to_string())?)
    );
    let envelope = serde_json::json!({"sha256":digest,"value":value});
    atomic_json(path, &envelope)
}

fn atomic_json(path: &Path, value: &Value) -> Result<(), String> {
    let directory = path.parent().ok_or("cache path has no parent")?;
    ensure_regular_or_missing(path, "session JSON")?;
    let temporary = directory.join(format!(".cache-tmp-{}", unique_generation()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        options.mode(DEFAULT_FILE_MODE);
        set_no_follow(&mut options);
    }
    let result = (|| {
        let mut file = options.open(&temporary).map_err(|e| e.to_string())?;
        file.write_all(&serde_json::to_vec(value).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        // Rebuildable projection: atomic visibility, not power-loss durability.
        ensure_regular_or_missing(path, "session JSON")?;
        fs::rename(&temporary, path).map_err(|e| e.to_string())?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(unix)]
struct SessionLock {
    file: File,
}

#[cfg(unix)]
impl Drop for SessionLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

/// A sweep failure that preserves every session completed before the error.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SweepError {
    pub message: String,
    pub marked: Vec<String>,
    /// As in `Swept`: what the sweep left for a later start.
    pub busy: Vec<String>,
    pub cut: bool,
}

impl std::fmt::Display for SweepError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for SweepError {}

/// Accept the file-session prefix; refuse any trace of the retired
/// SQLite store, which is refused and never read as file sessions.
#[cfg(unix)]
pub fn ensure_file_store(prefix: &Path) -> Result<(), String> {
    let _timing = crate::timing::span("session.ensure_store");
    crate::session_sqlite::ensure_file_store(prefix)
}

/// Start a session or re-enter its existing managed object.
pub fn open(
    prefix: &Path,
    sid: &str,
    workspace: &str,
    host: &str,
    source: Option<&str>,
    now: &str,
) -> Result<Value, String> {
    open_with_creation(prefix, sid, workspace, host, source, now).map(|(path, _)| path)
}

/// Creation is determined while holding the session lock, even for racing openings.
pub(crate) fn open_with_creation(
    prefix: &Path,
    sid: &str,
    workspace: &str,
    host: &str,
    source: Option<&str>,
    now: &str,
) -> Result<(Value, bool), String> {
    open_mode(prefix, sid, workspace, host, source, now, false)
}

/// The verification submitter opens its deterministic source once. A retry
/// must not reopen a completed execution or append another start event.
pub(crate) fn open_once(
    prefix: &Path,
    sid: &str,
    workspace: &str,
    now: &str,
) -> Result<Value, String> {
    open_mode(
        prefix,
        sid,
        workspace,
        "cord_mcp",
        Some("cord_mcp"),
        now,
        true,
    )
    .map(|(path, _)| path)
}
/// Whether anything has been written to an existing session directory, read
/// under the session lock: an opener takes that lock before its first write
/// and keeps it to its metadata, so the answer is never taken between the two.
/// False is a directory nobody has written to yet (or none at all).
pub(crate) fn opened(prefix: &Path, sid: &str) -> Result<bool, String> {
    let Some(directory) = existing_session_dir(prefix, sid)? else {
        return Ok(false);
    };
    let _lock = acquire_session_lock(&directory)?;
    Ok(
        ensure_regular_or_missing(&directory.join("events.jsonl"), "session events")?.is_some()
            || read_meta(&directory)?.is_some(),
    )
}
fn open_mode(
    prefix: &Path,
    sid: &str,
    workspace: &str,
    host: &str,
    source: Option<&str>,
    now: &str,
    once: bool,
) -> Result<(Value, bool), String> {
    #[cfg(unix)]
    ensure_file_store(prefix)?;
    let Some(safe) = safe_id(sid)? else {
        return Ok((Value::Null, false));
    };
    ensure_prefix(prefix)?;
    active_index::invalidate(prefix, &safe)?;
    let directory = create_session_dir(prefix, &safe)?;
    let _lock = acquire_session_lock(&directory)?;
    ensure_regular_or_missing(&directory.join("events.jsonl"), "session events")?;

    let existing = read_meta(&directory)?;
    let created = existing.is_none();
    match existing {
        None => {
            let source = nonempty_or(source, "startup");
            let mut meta = Map::new();
            meta.insert("schema".into(), Value::String(SCHEMA.into()));
            meta.insert("session_id".into(), Value::String(safe));
            meta.insert("host".into(), Value::String(host.into()));
            meta.insert("workspace".into(), Value::String(workspace.into()));
            meta.insert("started".into(), Value::String(now.into()));
            meta.insert("source".into(), Value::String(source.into()));
            meta.insert("events".into(), Value::Number(Number::from(0)));
            let mut event = Map::new();
            event.insert("kind".into(), Value::String("start".into()));
            event.insert("source".into(), Value::String(source.into()));
            event.insert("workspace".into(), Value::String(workspace.into()));
            event.insert("_cord_session".into(), Value::Object(meta.clone()));
            append_event(&directory, event, now)?;
            write_meta(&directory, &meta)?;
        }
        Some(mut meta) => {
            if once {
                if meta.get("workspace").and_then(Value::as_str) != Some(workspace)
                    || meta.get("source").and_then(Value::as_str) != Some("cord_mcp")
                    || meta.get("host").and_then(Value::as_str) != Some("cord_mcp")
                {
                    return Err("verification source identity conflict".into());
                }
                return Ok((path_value(&directory)?, false));
            }
            let source = nonempty_or(source, "reenter");
            let different_workspace =
                meta.get("workspace") != Some(&Value::String(workspace.into()));

            let mut event = Map::new();
            event.insert("kind".into(), Value::String("start".into()));
            event.insert("source".into(), Value::String(source.into()));
            event.insert("workspace".into(), Value::String(workspace.into()));
            if different_workspace {
                event.insert("note".into(), Value::String("different workspace".into()));
            }
            append_event(&directory, event, now)?;

            increment_events(&mut meta)?;
            meta.remove("ended");
            meta.remove("end_kind");
            write_meta(&directory, &meta)?;
        }
    }

    active_index::update(
        prefix,
        sid,
        &read_meta(&directory)?.unwrap_or_default(),
        true,
    )?;
    Ok((path_value(&directory)?, created))
}

/// Create the session object at the first observed hook when SessionStart was
/// genuinely missed.  This is not a synthetic start: metadata and history use
/// explicit recovery fields. Initial publication shares the same lock as
/// `open`; a session created by a concurrent winner is returned unchanged,
/// while history without metadata remains a refused partial state.
pub fn recover(
    prefix: &Path,
    sid: &str,
    workspace: &str,
    host: &str,
    origin: &str,
    now: &str,
) -> Result<Value, String> {
    #[cfg(unix)]
    ensure_file_store(prefix)?;
    if origin.is_empty() {
        return Err("recovered session origin must not be empty".into());
    }
    let Some(safe) = safe_id(sid)? else {
        return Ok(Value::Null);
    };
    ensure_prefix(prefix)?;
    active_index::invalidate(prefix, &safe)?;
    let directory = create_session_dir(prefix, &safe)?;
    let _lock = acquire_session_lock(&directory)?;
    if read_meta(&directory)?.is_some() {
        active_index::update(
            prefix,
            sid,
            &read_meta(&directory)?.unwrap_or_default(),
            true,
        )?;
        return path_value(&directory);
    }
    let events_path = directory.join("events.jsonl");
    if ensure_regular_or_missing(&events_path, "session events")?.is_some() {
        return Err("session history exists without recoverable metadata".into());
    }

    let mut meta = Map::new();
    meta.insert("schema".into(), Value::String(SCHEMA.into()));
    meta.insert("session_id".into(), Value::String(safe));
    meta.insert("host".into(), Value::String(host.into()));
    meta.insert("workspace".into(), Value::String(workspace.into()));
    meta.insert(
        "source".into(),
        Value::String(format!("recovered:{origin}")),
    );
    meta.insert("recovered_origin".into(), Value::String(origin.into()));
    meta.insert("recovered_at".into(), Value::String(now.into()));
    meta.insert("events".into(), Value::Number(Number::from(0)));
    let mut event = Map::new();
    event.insert("kind".into(), Value::String("recovered".into()));
    event.insert("origin".into(), Value::String(origin.into()));
    event.insert("workspace".into(), Value::String(workspace.into()));
    event.insert("_cord_session".into(), Value::Object(meta.clone()));
    append_event(&directory, event, now)?;
    write_meta(&directory, &meta)?;
    active_index::update(prefix, sid, &meta, true)?;
    path_value(&directory)
}

/// Append one event and advance the session's metadata counter.
pub fn record(prefix: &Path, sid: &str, event: &Value, now: &str) -> Result<Value, String> {
    let _timing = crate::timing::span("session.record");
    record_with_receipt(prefix, sid, event, now, None)
}

pub(crate) fn record_with_receipt(
    prefix: &Path,
    sid: &str,
    event: &Value,
    now: &str,
    receipt: Option<&str>,
) -> Result<Value, String> {
    record_mode(prefix, sid, event, now, receipt, false)
}
/// Atomic insert of a bounded control event in the existing source journal.
/// False means the identical request was already committed. Never evict the
/// deduplication identity: these execution sources contain only a few events.
pub(crate) fn record_once(
    prefix: &Path,
    sid: &str,
    event: &Value,
    now: &str,
) -> Result<Value, String> {
    record_mode(prefix, sid, event, now, None, true)
}
fn record_mode(
    prefix: &Path,
    sid: &str,
    event: &Value,
    now: &str,
    receipt: Option<&str>,
    once: bool,
) -> Result<Value, String> {
    #[cfg(unix)]
    ensure_file_store(prefix)?;
    let Some(directory) = existing_session_dir(prefix, sid)? else {
        return Ok(Value::Bool(false));
    };
    let _lock = acquire_session_lock(&directory)?;
    ensure_regular_or_missing(&directory.join("events.jsonl"), "session events")?;
    let mut meta = read_meta(&directory)?
        .ok_or_else(|| "session metadata is missing; refusing an uncounted event".to_string())?;
    let mut event = event
        .as_object()
        .cloned()
        .ok_or_else(|| "session event must be a JSON object".to_string())?;
    event.remove("_cord_session");
    event.insert("_cord_counted".into(), Value::Bool(true));

    let before = journal::validate(&directory, false)?;
    // A host retry of an accepted request is accepted once: the same
    // request_id with the same request is already recorded; with a different
    // request it is a conflict. Retries follow at once, so only the recent
    // tail of the log is searched (bounded work on every tool event).
    if let Some(id) = event.get("request_id").and_then(Value::as_str) {
        let previous = if once {
            read_events_mode(&directory, true)?
                .into_iter()
                .find(|e| e["request_id"] == id)
        } else {
            recent_request(&directory, id)?
        };
        if let Some(previous) = previous {
            if previous.get("request_sha256") == event.get("request_sha256") {
                return Ok(Value::Bool(!once));
            }
            return Err("session request_id conflicts with a different event".into());
        }
    }
    let confirms_save = event.get("kind").and_then(Value::as_str) == Some("tool")
        && event.get("save") == Some(&Value::Bool(true))
        && receipt.is_some_and(|sha| {
            meta.get("_cord_folded_checkpoint").and_then(Value::as_str) == Some(sha)
                && meta.get("_cord_folded_bytes").and_then(Value::as_u64) == Some(before.length)
        });

    // Native lifecycle facts already have an origin and no active-index entry.
    // The guarded source append remains authoritative; read_meta rebuilds its cursor.
    if meta.get("host").and_then(Value::as_str) == Some("cord_mcp")
        && meta.get("source").and_then(Value::as_str) == Some("cord_mcp")
        && event.get("kind").and_then(Value::as_str) == Some("verification_lifecycle")
        && event.get("schema").and_then(Value::as_str) == Some("cord-execution-lifecycle/v1")
    {
        append_event(&directory, event, now)?;
        return Ok(Value::Bool(true));
    }

    increment_events(&mut meta)?;
    active_index::invalidate(prefix, sid)?;
    append_event(&directory, event, now)?;
    if confirms_save {
        meta.insert(
            "_cord_folded_bytes".into(),
            Value::from(journal::validate(&directory, false)?.length),
        );
        meta.remove("_cord_folded_checkpoint");
    }
    write_meta(&directory, &meta)?;
    active_index::update(prefix, sid, &meta, true)?;
    Ok(Value::Bool(true))
}

/// End a session. A matching completed end is idempotent.
/// Reopen an ended session because the host has shown it is alive (a new
/// event arrived). "Ended" is a folding hint inferred from Stop (which Claude
/// Code fires at the end of every turn) or from another session starting in
/// the same workspace; it must never make the store drop a real event.
/// Returns false when the session is missing or already open.
pub fn reopen(prefix: &Path, sid: &str, now: &str) -> Result<Value, String> {
    #[cfg(unix)]
    ensure_file_store(prefix)?;
    let Some(directory) = existing_session_dir(prefix, sid)? else {
        return Ok(Value::Bool(false));
    };
    let _lock = acquire_session_lock(&directory)?;
    ensure_regular_or_missing(&directory.join("events.jsonl"), "session events")?;
    let mut meta = read_meta(&directory)?.unwrap_or_default();
    if !meta.get("ended").is_some_and(python_truthy) {
        return Ok(Value::Bool(false));
    }
    let mut event = Map::new();
    event.insert("kind".into(), Value::String("reopened".into()));
    if let Some(kind) = meta.get("end_kind") {
        event.insert("previous_end_kind".into(), kind.clone());
    }
    active_index::invalidate(prefix, sid)?;
    append_event(&directory, event, now)?;
    meta.remove("ended");
    meta.remove("end_kind");
    write_meta(&directory, &meta)?;
    active_index::update(prefix, sid, &meta, true)?;
    Ok(Value::Bool(true))
}

pub fn end(prefix: &Path, sid: &str, kind: &str, now: &str) -> Result<Value, String> {
    #[cfg(unix)]
    ensure_file_store(prefix)?;
    let Some(directory) = existing_session_dir(prefix, sid)? else {
        return Ok(Value::Bool(false));
    };
    let _lock = acquire_session_lock(&directory)?;
    ensure_regular_or_missing(&directory.join("events.jsonl"), "session events")?;
    let mut meta = read_meta(&directory)?.unwrap_or_default();
    if meta.get("ended").is_some_and(python_truthy)
        && meta.get("end_kind") == Some(&Value::String(kind.into()))
    {
        return Ok(Value::Bool(true));
    }

    let mut event = Map::new();
    event.insert("kind".into(), Value::String("ended".into()));
    event.insert("end_kind".into(), Value::String(kind.into()));

    // Event first: if metadata replacement fails, this call is an error and a
    // retry cannot mistake the session for a successfully completed end.
    active_index::invalidate(prefix, sid)?;
    append_event(&directory, event, now)?;
    meta.insert("ended".into(), Value::String(now.into()));
    meta.insert("end_kind".into(), Value::String(kind.into()));
    write_meta(&directory, &meta)?;
    active_index::update(prefix, sid, &meta, true)?;
    Ok(Value::Bool(true))
}

/// Report-provision journals track a consumer range, not an execution session.
/// They remain readable for replay but must never enter cost or fold accounting.
pub(crate) fn is_report_scope(meta: &Map<String, Value>) -> bool {
    meta.get("host").and_then(Value::as_str) == Some("cord_mcp")
        && meta.get("source").and_then(Value::as_str) == Some("mcp-connection")
}

fn source_matches_work(
    directory: &Path,
    work: Selection<'_>,
    exclusive: bool,
) -> Result<bool, String> {
    let events = read_events(directory)?;
    Ok(events_match_work(&events, work, exclusive))
}

pub(crate) fn events_match_work(events: &[Value], work: Selection<'_>, exclusive: bool) -> bool {
    events_match_task(events, work == Selection::Default, exclusive, |e| {
        work.event_matches(e)
    })
}

pub(crate) fn events_match_task(
    events: &[Value],
    empty_default: bool,
    exclusive: bool,
    matches: impl Fn(&Value) -> bool,
) -> bool {
    let facts: Vec<_> = events
        .iter()
        .filter(|e| {
            matches!(
                e["kind"].as_str(),
                Some(
                    "tool"
                        | "prompt"
                        | "host_notification"
                        | "compact"
                        | "work_selected"
                        | "verification_observation"
                        | "verification_lifecycle"
                )
            )
        })
        .collect();
    if facts.is_empty() {
        return empty_default;
    }
    if exclusive {
        facts.iter().all(|e| matches(e))
    } else {
        facts.iter().any(|e| matches(e))
    }
}

fn work_coverage(
    directory: &Path,
    work: Selection<'_>,
    source: &journal::Validated,
    value: Option<(u64, Option<&str>)>,
) -> Result<Option<u64>, String> {
    let Some(id) = work.id() else {
        return Ok(None);
    };
    let root = directory.join(format!(".file-fold-v1-{id}"));
    create_private_directory(&root, "work fold cache")?;
    let path = root.join("coverage.json");
    let mut cache = read_cache(&path)?
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let same_generation =
        cache.get("generation").and_then(Value::as_str) == Some(&source.generation);
    // Another generation means the source was validated anew. For the same
    // file that is a change in place and the progress is dropped, as before.
    // When the source is another file (a copied, restored or moved store)
    // the content proof decides, as it does for the default task.
    if cache.get("work_id").and_then(Value::as_str) != Some(id)
        || (!same_generation && !coverage::relocated(&cache, &source.stamp))
    {
        cache.clear();
    }
    coverage::validate(directory, &mut cache, &source.stamp)?;
    if !same_generation && value.is_none() && cache.contains_key("_cord_folded_bytes") {
        // Confirmed by its proof under the new stamp: it belongs to this
        // generation now. Every caller holds the session lock. Best effort:
        // what is not stored is confirmed again on the next read.
        cache.insert(
            "generation".into(),
            Value::String(source.generation.clone()),
        );
        let stored = coverage::seal(directory, &mut cache, &source.stamp)
            .and_then(|()| write_cache(&path, &Value::Object(cache.clone())));
        if stored.is_err() {
            crate::timing::count("session.coverage_restamp_failures", 1);
        }
    }
    if let Some((length, checkpoint)) = value {
        cache.insert(
            "generation".into(),
            Value::String(source.generation.clone()),
        );
        cache.insert("work_id".into(), Value::String(id.into()));
        cache.insert("_cord_folded_bytes".into(), Value::from(length));
        if let Some(digest) = checkpoint {
            cache.insert(
                "_cord_folded_checkpoint".into(),
                Value::String(digest.into()),
            );
        }
        coverage::seal(directory, &mut cache, &source.stamp)?;
        write_cache(&path, &Value::Object(cache.clone()))?;
    }
    Ok(cache.get("_cord_folded_bytes").and_then(Value::as_u64))
}

/// Mark every other open session for this workspace as killed.
pub fn sweep_killed(
    prefix: &Path,
    workspace: &str,
    current: &str,
    now: &str,
) -> Result<Value, SweepError> {
    sweep_killed_for_work(prefix, workspace, current, now, Selection::Default)
}

pub fn sweep_killed_for_work(
    prefix: &Path,
    workspace: &str,
    current: &str,
    now: &str,
    work: Selection<'_>,
) -> Result<Value, SweepError> {
    sweep(prefix, workspace, current, now, work, None)
        .map(|swept| Value::Array(swept.marked.into_iter().map(Value::String).collect()))
}

/// What one session start may spend recovering other sessions. Past the
/// deadline no further session is visited or folded; the one already started
/// finishes. What is cut short stays a candidate, events intact, for a later
/// start.
pub struct RecoveryBudget {
    sweep_deadline: std::time::Instant,
    deadline: std::time::Instant,
    rotation: u64,
}

impl RecoveryBudget {
    /// `rotation_key` (the starting session) picks where this start enters
    /// the candidate order, so a slow or failing session at the front cannot
    /// keep every later start from reaching the others.
    pub fn new(
        started: std::time::Instant,
        limit: std::time::Duration,
        rotation_key: &str,
    ) -> Self {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        rotation_key.hash(&mut hasher);
        Self {
            // The sweep may use only half: a sweep of many candidates must
            // not leave the start no time to fold what it marked.
            sweep_deadline: started + limit / 2,
            deadline: started + limit,
            rotation: hasher.finish(),
        }
    }

    pub fn spent(&self) -> bool {
        std::time::Instant::now() >= self.deadline
    }

    fn sweep_spent(&self) -> bool {
        std::time::Instant::now() >= self.sweep_deadline
    }

    fn rotate<T>(&self, items: &mut [T]) {
        if !items.is_empty() {
            items.rotate_left((self.rotation % items.len() as u64) as usize);
        }
    }
}

/// A budgeted sweep: sessions to fold now, sessions another process held,
/// and whether the budget ran out before every candidate was checked. What it
/// did not check is not counted: counting would be more scanning.
pub struct Swept {
    pub marked: Vec<String>,
    pub busy: Vec<String>,
    pub cut: bool,
}

pub fn sweep_within(
    prefix: &Path,
    workspace: &str,
    current: &str,
    now: &str,
    work: Selection<'_>,
    budget: &RecoveryBudget,
) -> Result<Swept, SweepError> {
    sweep(prefix, workspace, current, now, work, Some(budget))
}

/// A session of this workspace, read without its lock: only to say whether a
/// start left something here unchecked, never to decide anything about it.
pub fn in_workspace(prefix: &Path, workspace: &str, sid: &str) -> bool {
    let Ok(Some(directory)) = existing_session_dir(prefix, sid) else {
        return false;
    };
    matches!(read_meta(&directory), Ok(Some(meta))
        if meta.get("workspace") == Some(&Value::String(workspace.into())))
}

fn sweep(
    prefix: &Path,
    workspace: &str,
    current: &str,
    now: &str,
    work: Selection<'_>,
    budget: Option<&RecoveryBudget>,
) -> Result<Swept, SweepError> {
    #[cfg(unix)]
    ensure_file_store(prefix).map_err(|message| SweepError {
        message,
        marked: Vec::new(),
        busy: Vec::new(),
        cut: false,
    })?;
    let mut marked = Vec::new();
    let mut busy = Vec::new();
    let mut cut = false;
    // A budgeted sweep goes on past a session it cannot read, so a bad session
    // early in this start's order does not keep it from the others.
    let mut first_error = None;
    let result = (|| -> Result<(), String> {
        let current = safe_id(current)?;
        let mut candidates = active_index::candidates(prefix)?;
        if let Some(budget) = budget {
            budget.rotate(&mut candidates);
        }
        for (name, directory) in candidates {
            if current.as_deref() == Some(name.as_str()) {
                continue;
            }
            if budget.is_some_and(RecoveryBudget::sweep_spent) {
                cut = true;
                break;
            }
            match sweep_one(
                prefix,
                workspace,
                now,
                work,
                current.as_deref(),
                &name,
                &directory,
                budget.is_some(),
            ) {
                Ok(Visit::Marked) => marked.push(name),
                Ok(Visit::Busy) => busy.push(name),
                Ok(Visit::Skipped) => {}
                Err(error) if budget.is_some() => {
                    first_error.get_or_insert(error);
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    })();

    match result.and_then(|()| first_error.map_or(Ok(()), Err)) {
        Ok(()) => Ok(Swept { marked, busy, cut }),
        Err(message) => Err(SweepError {
            message,
            marked,
            busy,
            cut,
        }),
    }
}

enum Visit {
    Marked,
    Busy,
    Skipped,
}

#[allow(clippy::too_many_arguments)]
fn sweep_one(
    prefix: &Path,
    workspace: &str,
    now: &str,
    work: Selection<'_>,
    current: Option<&str>,
    name: &str,
    directory: &Path,
    without_waiting: bool,
) -> Result<Visit, String> {
    let _lock = if without_waiting {
        match try_session_lock(directory) {
            Ok(lock) => lock,
            Err(error) if is_lock_busy(&error) => return Ok(Visit::Busy),
            Err(error) => return Err(error),
        }
    } else {
        acquire_session_lock(directory)?
    };
    let Some(mut meta) = read_meta(directory)? else {
        return Ok(Visit::Skipped);
    };
    // Before any reason to skip it: a session this start leaves alone
    // (another task's, or of two tasks) is read by every later start.
    settle_coverage(prefix, name, directory, &meta);
    if is_report_scope(&meta) || crate::verification_events::is_unassigned_source(&meta) {
        return Ok(Visit::Skipped);
    }
    // The metadata check first: another workspace's events are not read.
    if meta.get("workspace") != Some(&Value::String(workspace.into())) {
        return Ok(Visit::Skipped);
    }
    if !source_matches_work(directory, work, true)? {
        return Ok(Visit::Skipped);
    }
    if meta.get("ended").is_some_and(python_truthy) {
        // Ended but not yet folded/published is still work, not cold.
        return Ok(Visit::Marked);
    }
    ensure_regular_or_missing(&directory.join("events.jsonl"), "session events")?;

    let mut event = Map::new();
    event.insert("kind".into(), Value::String("ended".into()));
    event.insert("end_kind".into(), Value::String("killed".into()));
    event.insert(
        "noticed_by".into(),
        current
            .map(|id| Value::String(id.into()))
            .unwrap_or(Value::Null),
    );
    active_index::invalidate(prefix, name)?;
    append_event(directory, event, now)?;
    meta.insert("ended".into(), Value::String(now.into()));
    meta.insert("end_kind".into(), Value::String("killed".into()));
    write_meta(directory, &meta)?;
    active_index::update(prefix, name, &meta, true)?;
    Ok(Visit::Marked)
}

/// Read a session and all valid JSONL values. Invalid JSONL lines are skipped.
pub fn read(prefix: &Path, sid: &str) -> Result<Value, String> {
    let _timing = crate::timing::span("session.read");
    read_mode(prefix, sid, false)
}

/// Feedback must not turn an unreadable or incomplete source into an empty count.
/// The legacy reader keeps its historical tolerance; both use the same safe open.
pub(crate) fn read_for_feedback(prefix: &Path, sid: &str) -> Result<Value, String> {
    let _timing = crate::timing::span("session.read_for_feedback");
    read_mode(prefix, sid, true)
}

/// Presentation-only events, after report_sessions_for has validated metadata
/// and workspace membership. Do not read metadata twice: a stale legacy fold
/// hint would invalidate the source generation again. Authorization and managed
/// execution use read_for_feedback and still parse authoritative source bytes.
pub(crate) fn read_report_inputs(prefix: &Path, sid: &str) -> Result<Value, String> {
    crate::timing::count("session.report_input_calls", 1);
    let result = (|| {
        ensure_file_store(prefix)?;
        let directory = existing_session_dir(prefix, sid)?.ok_or("report session missing")?;
        let (events, token) = contribution::read_view(&directory)?;
        let mut result =
            serde_json::json!({"events_locator":path_value(&directory.join("events.jsonl"))?});
        result["events"] = Value::Array(events);
        if let Some(token) = token {
            result["_cord_report_view"] = token;
        }
        Ok(result)
    })();
    if result.is_err() {
        let _ = catalog::invalidate(prefix);
    }
    result
}

pub(crate) fn report_classifications(
    prefix: &Path,
    sid: &str,
    events: &[Value],
    rules: &[crate::derive::Rule],
    digest: &str,
    source: Option<&Value>,
) -> Result<Vec<Value>, String> {
    let dir = existing_session_dir(prefix, sid)?.ok_or("report session missing")?;
    contribution::classifications(&dir, events, rules, digest, source)
}

fn read_mode(prefix: &Path, sid: &str, strict: bool) -> Result<Value, String> {
    #[cfg(unix)]
    ensure_file_store(prefix)?;
    let Some(directory) = existing_session_dir(prefix, sid)? else {
        return if strict {
            Err(format!("feedback session missing: {sid}"))
        } else {
            Ok(Value::Null)
        };
    };
    let meta = read_meta(&directory)?
        .map(|mut meta| {
            coverage::clear(&mut meta);
            Value::Object(meta)
        })
        .unwrap_or_else(|| Value::Object(Map::new()));
    let events = read_events_mode(&directory, strict)?;
    let mut session = Map::new();
    if strict {
        session.insert(
            "events_locator".into(),
            path_value(&directory.join("events.jsonl"))?,
        );
    }
    session.insert("meta".into(), meta);
    session.insert("events".into(), Value::Array(events));
    Ok(Value::Object(session))
}

/// Store the coverage a locked read just settled, when the stored metadata
/// still says otherwise: coverage confirmed by its proof under another stamp
/// is stored with the current one, and coverage dropped because the same file
/// was changed in place is stored as dropped. Until then every read of the
/// session hashes its prefix or reads its source whole again, and each whole
/// read is another generation. The caller holds the session lock. Best
/// effort: a session directory that cannot be written must not fail a caller
/// that otherwise only reads it; what is not stored is settled again on the
/// next read.
fn settle_coverage(prefix: &Path, sid: &str, directory: &Path, meta: &Map<String, Value>) {
    if !coverage::stale_on_disk(directory, meta) {
        return;
    }
    let stored = active_index::invalidate(prefix, sid)
        .and_then(|()| write_meta(directory, meta))
        .and_then(|()| active_index::update(prefix, sid, meta, false));
    crate::timing::count(
        if stored.is_ok() {
            "session.coverage_settled"
        } else {
            "session.coverage_restamp_failures"
        },
        1,
    );
}

/// A declared save has no host session ID. Only an unambiguous live session
/// may be associated with it. Capture before publication, never infer coverage
/// from a later host receipt or acknowledge concurrently appended work.
pub(crate) struct FileCoverage {
    work_id: Option<String>,
    sid: String,
    generation: String,
    length: u64,
}

/// What a declared save may acknowledge once it is published.
pub(crate) enum Declared {
    Captured(FileCoverage),
    /// A session that may be this save's own was held past the wait, so which
    /// one is unknown. The save still publishes; its facts stay pending.
    Unconfirmed(String),
}

#[cfg(test)]
pub(crate) fn capture_declared(
    prefix: &Path,
    workspace: &Path,
) -> Result<Option<Declared>, String> {
    capture_declared_for_work(prefix, workspace, Selection::Default)
}

/// Fixed when the session is created, so it holds without the lock.
fn never_declared_here(meta: &Map<String, Value>, workspace: &str) -> bool {
    meta.get("workspace").and_then(Value::as_str) != Some(workspace)
        || is_report_scope(meta)
        || crate::verification_events::is_unassigned_source(meta)
}

fn outside_declared_scope(meta: &Map<String, Value>, workspace: &str) -> bool {
    never_declared_here(meta, workspace) || meta.get("ended").is_some_and(python_truthy)
}

/// A fact of another task is already in the log, and every fact must be this
/// task's, so no later append makes the session this save's. An ended session
/// or one without task facts yet can still become it (reopen, a first event
/// under its lock): those are locked.
fn records_another_task(directory: &Path, work: Selection<'_>) -> bool {
    read_events(directory)
        .is_ok_and(|events| !events_match_task(&events, true, true, |e| work.event_matches(e)))
}

pub(crate) fn capture_declared_for_work(
    prefix: &Path,
    workspace: &Path,
    work: Selection<'_>,
) -> Result<Option<Declared>, String> {
    ensure_file_store(prefix)?;
    if checked_metadata(&prefix.join("sessions"), "sessions root")?.is_none() {
        return Ok(None);
    }
    let workspace = fs::canonicalize(workspace).map_err(|e| e.to_string())?;
    let workspace = workspace.to_str().ok_or("workspace not UTF-8")?;
    let mut found = None;
    for (sid, directory) in active_index::candidates(prefix)? {
        // Another task's window may hold its session for seconds (its Stop
        // autosave). Pass over, without the lock, only what cannot become
        // this save's; admission is rechecked under the lock. Unlocked, the
        // read never writes, and a read that fails (an append in flight) is
        // retried under the lock, where a damaged session still refuses.
        match read_meta_mode(&directory, false) {
            Ok(None) => continue,
            Ok(Some(candidate))
                if never_declared_here(&candidate, workspace)
                    || records_another_task(&directory, work) =>
            {
                continue
            }
            Ok(Some(_)) | Err(_) => {}
        }
        let _lock = match acquire_session_lock(&directory) {
            Ok(lock) => lock,
            Err(error) if error.starts_with(SESSION_LOCK_TIMEOUT) => {
                return Ok(Some(Declared::Unconfirmed(format!(
                    "{SESSION_LOCK_TIMEOUT}: session {sid} was being written; \
                     its facts are left for a later fold"
                ))));
            }
            Err(error) => return Err(error),
        };
        let Some(meta) = read_meta(&directory)? else {
            continue;
        };
        settle_coverage(prefix, &sid, &directory, &meta);
        if outside_declared_scope(&meta, workspace) {
            continue;
        }
        if !source_matches_work(&directory, work, true)? {
            continue;
        }
        if found.is_some() {
            return Ok(None);
        }
        let source = journal::validate(&directory, false)?;
        found = Some(Declared::Captured(FileCoverage {
            work_id: work.id().map(str::to_owned),
            sid,
            generation: source.generation,
            length: source.length,
        }));
    }
    Ok(found)
}

pub(crate) fn acknowledge_declared(prefix: &Path, declared: Option<Declared>, result: &mut Value) {
    let Some(declared) = declared else { return };
    // Called only after the internal publisher returned Ok. Its raw result
    // has no public `result: pass` envelope (the CLI adds that afterward).
    if result.get("result").is_some_and(|state| state != "pass")
        || !crate::checkpoint_format::valid_digest(&result["capsule_sha256"])
    {
        return;
    }
    let capture = match declared {
        Declared::Captured(capture) => capture,
        Declared::Unconfirmed(reason) => {
            result["session_coverage"] =
                serde_json::json!({"result":"inconclusive","reason":reason});
            return;
        }
    };
    let acknowledge = || -> Result<(), String> {
        let digest = result["capsule_sha256"]
            .as_str()
            .ok_or("save digest missing")?;
        let directory = existing_session_dir(prefix, &capture.sid)?.ok_or("session missing")?;
        let _lock = acquire_session_lock(&directory)?;
        let mut meta = read_meta(&directory)?.ok_or("metadata missing")?;
        let source = journal::validate(&directory, false)?;
        if source.generation != capture.generation || source.length < capture.length {
            return Err("session changed generation during declared save".into());
        }
        if let Some(id) = &capture.work_id {
            work_coverage(
                &directory,
                Selection::Work(id),
                &source,
                Some((capture.length, Some(digest))),
            )?;
            return Ok(());
        }
        if !source_matches_work(&directory, Selection::Default, true)? {
            return Ok(());
        }
        // Do not move an already newer coverage point backward.
        if meta
            .get("_cord_folded_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            <= capture.length
        {
            active_index::invalidate(prefix, &capture.sid)?;
            meta.insert("_cord_folded_bytes".into(), Value::from(capture.length));
            meta.insert(
                "_cord_folded_checkpoint".into(),
                Value::String(digest.into()),
            );
            write_meta(&directory, &meta)?;
            active_index::update(prefix, &capture.sid, &meta, false)?;
        }
        Ok(())
    };
    if let Err(error) = acknowledge() {
        // The checkpoint is already committed. Keep pending facts and report
        // the narrower coverage failure; don't misreport the save as undone.
        result["session_coverage"] = serde_json::json!({"result":"inconclusive","reason":error});
    }
}

/// One session lock binds the source projection to its successful publication.
/// A failed publisher leaves the session pending. The folded marker is merely
/// a discovery cache; losing it replays source, never deletes an obligation.
#[cfg(test)]
pub(crate) fn with_file_projection<F>(
    prefix: &Path,
    sid: &str,
    workspace: &str,
    rules: &[crate::derive::Rule],
    digest: &str,
    publish: F,
) -> Result<Value, String>
where
    F: FnOnce(&Value, u64) -> Result<Value, String>,
{
    with_file_projection_for_work(
        prefix,
        sid,
        workspace,
        rules,
        digest,
        publish,
        Selection::Default,
        Fold::Always,
    )
}

pub(crate) fn with_file_projection_for_work<F>(
    prefix: &Path,
    sid: &str,
    workspace: &str,
    rules: &[crate::derive::Rule],
    digest: &str,
    publish: F,
    work: Selection<'_>,
    fold: Fold,
) -> Result<Value, String>
where
    F: FnOnce(&Value, u64) -> Result<Value, String>,
{
    let directory = existing_session_dir(prefix, sid)?.ok_or("session_not_found")?;
    let _lock = match fold {
        Fold::Always => acquire_session_lock(&directory)?,
        Fold::IfPending => try_session_lock(&directory)?,
    };
    let mut meta = read_meta(&directory)?.unwrap_or_default();
    settle_coverage(prefix, sid, &directory, &meta);
    if is_report_scope(&meta) {
        return Err("report scope is not an execution session".into());
    }
    if crate::verification_events::is_unassigned_source(&meta) {
        return Err("native verification source has no task attribution".into());
    }
    if meta.get("workspace").and_then(Value::as_str) != Some(workspace) {
        return Err("session_workspace_mismatch".into());
    }
    if meta.get("session_id").and_then(Value::as_str) != Some(sid) {
        return Err("session_id_mismatch".into());
    }
    if work == Selection::Default && !source_matches_work(&directory, work, true)? {
        return Err("task_selection_required".into());
    }
    if work.id().is_some() && !source_matches_work(&directory, work, false)? {
        return Err("session_work_mismatch".into());
    }
    let source = journal::validate(&directory, false)?;
    let view = file_fold::project_for_work(&directory, &meta, rules, digest, &source, work)?;
    if fold == Fold::IfPending && !has_unpublished_facts(&directory, &meta, &view, &source, work)? {
        // Another start published it after this one counted it.
        return Err(FOLD_ALREADY_PUBLISHED.into());
    }
    let mut result = publish(&view.facts, view.changed_count)?;
    if work.id().is_some() {
        if let Err(error) = work_coverage(
            &directory,
            work,
            &source,
            Some((source.length, result["capsule_sha256"].as_str())),
        ) {
            result["session_coverage"] =
                serde_json::json!({"result":"inconclusive","reason":error});
        }
        return Ok(result);
    }
    // A mixed source remains discoverable; default publication never covers explicit work.
    if !source_matches_work(&directory, work, true)? {
        return Ok(result);
    }
    active_index::invalidate(prefix, sid)?;
    meta.insert("_cord_folded_bytes".into(), Value::from(source.length));
    meta.remove("_cord_folded_checkpoint");
    write_meta(&directory, &meta)?;
    active_index::update(prefix, sid, &meta, false)?;
    Ok(result)
}

#[cfg(test)]
pub(crate) fn file_tool_count(
    prefix: &Path,
    sid: &str,
    workspace: &str,
    rules: &[crate::derive::Rule],
    digest: &str,
) -> Result<u64, String> {
    file_tool_count_for_work(prefix, sid, workspace, rules, digest, Selection::Default)
}

pub(crate) fn file_tool_count_for_work(
    prefix: &Path,
    sid: &str,
    workspace: &str,
    rules: &[crate::derive::Rule],
    digest: &str,
    work: Selection<'_>,
) -> Result<u64, String> {
    let directory = existing_session_dir(prefix, sid)?.ok_or("session_not_found")?;
    let _lock = try_session_lock(&directory)?;
    let mut meta = read_meta(&directory)?.ok_or("session metadata missing")?;
    settle_coverage(prefix, sid, &directory, &meta);
    if meta.get("workspace").and_then(Value::as_str) != Some(workspace)
        || meta.get("session_id").and_then(Value::as_str) != Some(sid)
    {
        return Err("session identity mismatch".into());
    }
    let source = journal::validate(&directory, false)?;
    let view = file_fold::project_for_work(&directory, &meta, rules, digest, &source, work)?;
    if !has_unpublished_facts(&directory, &meta, &view, &source, work)? {
        if work.id().is_some() || !source_matches_work(&directory, work, true)? {
            return Ok(0);
        }
        active_index::invalidate(prefix, sid)?;
        meta.insert("_cord_folded_bytes".into(), Value::from(source.length));
        write_meta(&directory, &meta)?;
        active_index::update(prefix, sid, &meta, false)?;
        return Ok(0);
    }
    view.facts["tool_calls"]
        .as_u64()
        .ok_or_else(|| "fold count invalid".into())
}

/// How a fold publishes: always (the session's own saves), or only while the
/// session still has facts no checkpoint covers (recovery of another
/// session, decided again under its lock).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fold {
    Always,
    IfPending,
}

pub(crate) const FOLD_ALREADY_PUBLISHED: &str = "fold_already_published";

/// Tool facts after the published coverage. Coverage is about accepted facts,
/// not the mere presence of bytes: a lifecycle-only suffix must not resurrect
/// a previously published session. The caller holds the session lock.
fn has_unpublished_facts(
    directory: &Path,
    meta: &Map<String, Value>,
    view: &file_fold::Projection,
    source: &journal::Validated,
    work: Selection<'_>,
) -> Result<bool, String> {
    let count = view.facts["tool_calls"]
        .as_u64()
        .ok_or("fold count invalid")?;
    let covered = if work.id().is_some() {
        work_coverage(directory, work, source, None)?
    } else {
        meta.get("_cord_folded_bytes").and_then(Value::as_u64)
    };
    let lifecycle_only = if let Some(offset) = covered.filter(|n| *n <= source.length) {
        let mut file = open_read_no_follow(&directory.join("events.jsonl"), "session events")?;
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| e.to_string())?;
        let mut no_facts = true;
        for line in BufReader::new(file).lines() {
            let line = line.map_err(|e| e.to_string())?;
            if let Ok(event) = serde_json::from_str::<Value>(&line) {
                if work.event_matches(&event)
                    && (event.get("kind").and_then(Value::as_str) == Some("tool")
                        || (event["kind"] == "ended" && event["end_kind"] == "killed"))
                {
                    no_facts = false;
                    break;
                }
            }
        }
        no_facts
    } else {
        false
    };
    Ok(count != 0 && !lifecycle_only)
}

/// Explicit full audit; never claimed by the cheap stat-stamp fast path.
pub fn audit_file(prefix: &Path, sid: &str) -> Result<Value, String> {
    ensure_file_store(prefix)?;
    let directory = existing_session_dir(prefix, sid)?.ok_or("session_not_found")?;
    let _lock = acquire_session_lock(&directory)?;
    catalog::invalidate(prefix)?;
    let source = journal::validate(&directory, true)?;
    let meta = read_meta(&directory)?.ok_or("session metadata and origin missing")?;
    if meta.get("session_id").and_then(Value::as_str) != Some(sid) {
        return Err("session_id_mismatch".into());
    }
    let events = read_events(&directory)?;
    Ok(serde_json::json!({"result":"pass","session_id":sid,
        "bytes_checked":source.read_bytes,"events":events.len(),
        "scope":"file source UTF-8 and readable JSON records; malformed JSON lines retained and ignored"}))
}

/// Fold a file session without materializing raw history. Keep reading through
/// EOF before returning facts: late UTF-8/IO errors must prevent publication.
/// This deliberately remains a full scan until durable validation progress has
/// an explicit invalidation protocol; it is not a claim of O(delta) disk IO.
#[cfg(test)]
pub(crate) fn fold_file(
    prefix: &Path,
    sid: &str,
    workspace: &str,
    rules: &[crate::derive::Rule],
) -> Result<Value, String> {
    let directory = existing_session_dir(prefix, sid)?.ok_or("session_not_found")?;
    let meta = read_meta(&directory)?.unwrap_or_default();
    if meta.get("workspace").and_then(Value::as_str) != Some(workspace) {
        return Err("session_workspace_mismatch".into());
    }
    if meta.get("session_id").and_then(Value::as_str) != Some(sid) {
        return Err("session_id_mismatch".into());
    }
    let path = directory.join("events.jsonl");
    let mut fold = crate::derive::SessionFold::default();
    if ensure_regular_or_missing(&path, "session events")?.is_some() {
        let file = open_read_no_follow(&path, "session events")?;
        fold_lines(BufReader::new(file), rules, &mut fold)?;
    }
    fold.finish(&meta)
}

#[cfg(test)]
fn fold_lines(
    reader: impl BufRead,
    rules: &[crate::derive::Rule],
    fold: &mut crate::derive::SessionFold,
) -> Result<(), String> {
    for line in reader.lines() {
        let line = line.map_err(|error| format!("cannot read session events: {error}"))?;
        // Match read_events: malformed JSON lines are preserved in the source
        // but ignored as facts. Valid non-object JSON still fails derivation.
        if let Ok(event) = serde_json::from_str(&line) {
            fold.apply(&event, rules, None)?;
        }
    }
    Ok(())
}

/// Admission is deliberately not a session: it cannot be passed to derive.
/// All event bytes are still read for UTF-8/IO errors, but only the first valid
/// JSON value is needed to validate a recovered session's origin.
pub(crate) struct Admission {
    pub meta: Map<String, Value>,
    pub first_event: Option<Value>,
}

pub(crate) fn read_admission(prefix: &Path, sid: &str) -> Result<Option<Admission>, String> {
    admission(prefix, sid, false)
}

/// For recovery: a session another process holds is busy, not waited for.
pub(crate) fn read_admission_now(prefix: &Path, sid: &str) -> Result<Option<Admission>, String> {
    admission(prefix, sid, true)
}

fn admission(prefix: &Path, sid: &str, now: bool) -> Result<Option<Admission>, String> {
    #[cfg(unix)]
    ensure_file_store(prefix)?;
    let Some(directory) = existing_session_dir(prefix, sid)? else {
        return Ok(None);
    };
    let _lock = if now {
        try_session_lock(&directory)?
    } else {
        acquire_session_lock(&directory)?
    };
    let meta = read_meta(&directory)?.unwrap_or_default();
    let first_event = journal::validate(&directory, false)?.first_event;
    Ok(Some(Admission { meta, first_event }))
}

#[cfg(test)]
fn first_event_checked(mut reader: impl BufRead) -> std::io::Result<Option<Value>> {
    let mut first = None;
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Ok(first);
        }
        if first.is_none() {
            // Some(Value::Null) must occupy the first slot just like any value.
            first = serde_json::from_str(&line).ok();
        }
        // Do not return early: errors after a valid first event still refuse.
    }
}

/// Return metadata for this workspace in sorted session-directory order.
pub fn sessions_for(prefix: &Path, workspace: &str) -> Result<Value, String> {
    let _timing = crate::timing::span("session.sessions_for");
    #[cfg(unix)]
    ensure_file_store(prefix)?;
    catalog::sessions_for(prefix, workspace)
}

pub(crate) fn report_sessions_for(
    prefix: &Path,
    workspace: &str,
    work: Selection<'_>,
) -> Result<Value, String> {
    let _timing = crate::timing::span("session.sessions_for");
    ensure_file_store(prefix)?;
    catalog::sessions_for_mode(prefix, workspace, work.id())
}

pub(crate) fn unassigned_summary(prefix: &Path, workspace: &str) -> Result<Value, String> {
    ensure_file_store(prefix)?;
    query_budget::run(|| catalog::unassigned_summary(prefix, workspace))
}

/// Step 4d: native Cord verify executions attributed to `work` in this
/// workspace (unassigned ones belong to no task and are left out).
pub fn native_executions_for_work(
    prefix: &Path,
    workspace: &str,
    work: Selection<'_>,
) -> Result<Vec<Value>, String> {
    let event_id = crate::work_selection::event_task_id(prefix, Path::new(workspace), work);
    let Some(id) = event_id.as_deref() else {
        return Ok(Vec::new());
    };
    let work = Selection::Work(id);
    let mut out = Vec::new();
    for meta in sessions_for(prefix, workspace)?
        .as_array()
        .cloned()
        .unwrap_or_default()
    {
        if !meta
            .as_object()
            .is_some_and(crate::verification_events::is_unassigned_source)
        {
            continue;
        }
        let Some(sid) = meta["session_id"].as_str() else {
            continue;
        };
        for ev in read(prefix, sid)?["events"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if crate::verification_events::is_execution(ev) && work.event_matches(ev) {
                out.push(ev.clone());
            }
        }
    }
    Ok(out)
}

/// Return the latest open session, retaining sorted-id order for start ties.
pub fn latest_open(prefix: &Path, workspace: &str) -> Result<Value, String> {
    latest_open_for_work(prefix, workspace, Selection::Default)
}

/// P-R: recorded prompts of this workspace's sessions, newest first, for a
/// refusal that offers source candidates. Reads only session files; the
/// agent still chooses, so this is not an attribution of any obligation.
pub fn recent_prompts_for_workspace(
    prefix: &Path,
    workspace: &str,
    limit: usize,
) -> Result<Vec<Value>, String> {
    #[cfg(unix)]
    ensure_file_store(prefix)?;
    let mut prompts = Vec::new();
    for (_, directory) in active_index::candidates(prefix)? {
        let Some(meta) = read_meta(&directory)? else {
            continue;
        };
        if meta.get("workspace").and_then(Value::as_str) != Some(workspace) {
            continue;
        }
        let sid = meta
            .get("session_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        for ev in read_events(&directory)? {
            if ev["kind"] == "prompt" && crate::prompt_source::of_event(&ev).instruction() {
                let first_line: String = ev["text"]
                    .as_str()
                    .unwrap_or("")
                    .lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(80)
                    .collect();
                prompts.push(serde_json::json!({"session": sid, "sha256": ev["sha256"], "ts": ev["ts"], "first_line": first_line}));
            }
        }
    }
    prompts.sort_by(|a, b| b["ts"].as_str().cmp(&a["ts"].as_str()));
    prompts.truncate(limit);
    Ok(prompts)
}

/// Which recorded prompts are this task's: an explicit task's own, or the
/// default task's (no work_id); an unassigned prompt is no one's. A prompt is
/// this task's by its storage attribution, and, when it carries the task's
/// stable id (C package), that id must be this task's: a prompt recorded for
/// task A is never the default task's words. The stable id is computed once,
/// lazily.
struct TaskWords<'a> {
    prefix: &'a Path,
    workspace: &'a str,
    work: Option<&'a str>,
    stable: Option<Option<String>>,
}

impl<'a> TaskWords<'a> {
    fn new(prefix: &'a Path, workspace: &'a str, work: Option<&'a str>) -> Self {
        TaskWords {
            prefix,
            workspace,
            work,
            stable: None,
        }
    }

    fn stable_id(&mut self) -> Option<String> {
        let (prefix, workspace, work) = (self.prefix, self.workspace, self.work);
        self.stable
            .get_or_insert_with(|| {
                crate::work_selection::event_task_id(
                    prefix,
                    Path::new(workspace),
                    Selection::parse(work).unwrap_or(Selection::Default),
                )
            })
            .clone()
    }

    fn owns(&mut self, ev: &Value) -> bool {
        if !matches!(ev["kind"].as_str(), Some("prompt" | "host_notification"))
            || ev["attribution"] == "unassigned"
        {
            return false;
        }
        let storage_ours = ev["work_id"].as_str() == self.work;
        match ev["task_id"].as_str() {
            Some(tid) => storage_ours && self.stable_id().as_deref() == Some(tid),
            None => {
                storage_ours
                    || ev["work_id"]
                        .as_str()
                        .is_some_and(|id| self.stable_id().as_deref() == Some(id))
            }
        }
    }
}

/// One recorded prompt: (digest, text, quotable, authorizes, recorded time,
/// session id, physical line in that session's log).
pub type RecordedPrompt = (String, String, bool, bool, String, String, u64);

/// The task's recorded prompts in this workspace as `RecordedPrompt`s,
/// oldest first; `work` is the explicit
/// task, or None for the default task. Every record keeps its place, so an
/// older relation's source can still be found and ordered (W5 S0); only
/// instructions are quotable, and only the user's own complete,
/// digest-checked text authorizes.
pub fn prompt_texts_for_workspace(
    prefix: &Path,
    workspace: &str,
    work: Option<&str>,
) -> Result<Vec<RecordedPrompt>, String> {
    #[cfg(unix)]
    ensure_file_store(prefix)?;
    let mut prompts = Vec::new();
    let mut task = TaskWords::new(prefix, workspace, work);
    for (_, directory) in active_index::candidates(prefix)? {
        let Some(meta) = read_meta(&directory)? else {
            continue;
        };
        if meta.get("workspace").and_then(Value::as_str) != Some(workspace) {
            continue;
        }
        let sid = meta
            .get("session_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        for (line, ev) in read_events_numbered(&directory, false, false)? {
            if !task.owns(&ev) {
                continue;
            }
            let source = crate::prompt_source::of_event(&ev);
            if let (Some(sha), Some(text)) = (ev["sha256"].as_str(), ev["text"].as_str()) {
                let ts = ev["ts"].as_str().unwrap_or("").to_owned();
                prompts.push((
                    sha.to_owned(),
                    text.to_owned(),
                    source.instruction(),
                    source.authorizes(),
                    ts,
                    sid.clone(),
                    line,
                ));
            }
        }
    }
    // Oldest first across sessions (stable: a session's own order is kept).
    prompts.sort_by(|a, b| a.4.cmp(&b.4));
    Ok(prompts)
}

/// W5 §33.5: the task's recorded instruction with a given digest when it is
/// outside the active candidates, which leave out a session that ended and
/// was folded. Read only when a revoke, confirm or approve must place one
/// specific source it did not find; it walks every session directory of the
/// prefix once and changes nothing: the active index keeps its meaning and
/// the folded session is not reopened. Each match is checked as any record
/// is (this workspace, this task's attribution, digest of the stored text);
/// the caller decides what a missing, repeated or non-authorizing record means.
pub struct SourceLocator<'a> {
    prefix: &'a Path,
    workspace: &'a str,
    work: Option<&'a str>,
    budget: SourceBudget,
    sources: RefCell<HashMap<String, Result<SourceView, String>>>,
    located:
        std::cell::OnceCell<Result<HashMap<String, Vec<crate::task_structure::Located>>, String>>,
    registered: std::cell::OnceCell<Result<Option<RegisteredSources>, String>>,
    strict_revisions: std::cell::OnceCell<HashMap<String, u64>>,
    /// (head, observed capsule) -> its revision on that chain, if it is on it.
    chain_revisions: RefCell<HashMap<(String, String), Option<u64>>>,
}

impl SourceLocator<'_> {
    /// The history of the task whose selected capsule is `head`, from its
    /// facts. They answer without reading the originals; `None` means they
    /// cannot answer in full and the chain is read strictly. Each fact file
    /// is reserved from this request's budget before it is read: a refusal
    /// fails the request here, and what the facts cost before a `None`
    /// stays spent for the strict read.
    fn history_from_facts(
        &self,
        head: &str,
        work: Selection<'_>,
    ) -> Result<Option<crate::task_structure::History>, String> {
        let past =
            crate::checkpoint_store::generation::history_past(self.prefix, head, work, &|bytes| {
                self.budget.reserve(bytes)
            })?;
        Ok(past.map(|past| crate::task_structure::History {
            consumed: past.consumed,
            revoked: past.revoked,
            revisions: Default::default(),
            facts_head: Some(head.to_owned()),
        }))
    }

    /// Whether `observed` is on the chain under `head`, and its structure
    /// revision. Answered once per capsule in a request: the fact reads are
    /// reserved from the request's budget before they are made, and a
    /// capsule observed again costs nothing more.
    fn revision_on_chain(&self, head: &str, observed: &str) -> Result<Option<u64>, String> {
        use crate::checkpoint_store::generation::{revision_on_chain, Unanswered};
        let key = (head.to_owned(), observed.to_owned());
        if let Some(known) = self.chain_revisions.borrow().get(&key) {
            return Ok(*known);
        }
        let revision = match revision_on_chain(self.prefix, head, observed, &|bytes| {
            self.budget.reserve(bytes)
        }) {
            Ok(revision) => revision,
            // Over budget is the request's refusal, never a reason to
            // read the whole chain instead.
            Err(Unanswered::OverBudget(refusal)) => return Err(refusal),
            // The facts cannot tell (a missing or changed fact):
            // membership comes from the strict chain read.
            Err(Unanswered::Unknown) => {
                crate::timing::count("history.revision_fallbacks", 1);
                self.strict_revisions(head)?.get(observed).copied()
            }
        };
        self.chain_revisions.borrow_mut().insert(key, revision);
        Ok(revision)
    }

    /// The membership and revision table of the chain under `head`, read
    /// strictly once per request when the history facts cannot answer.
    fn strict_revisions(
        &self,
        head: &str,
    ) -> Result<&std::collections::HashMap<String, u64>, String> {
        if self.strict_revisions.get().is_none() {
            let chain = crate::checkpoint_store::read_task_chain_within(
                self.prefix,
                head,
                crate::task_structure::HISTORY_MAX,
                self.budget.remaining.get(),
            )?;
            self.budget.reserve(chain.read_bytes)?;
            let table = chain
                .nodes
                .iter()
                .map(|(digest, capsule)| {
                    (
                        digest.clone(),
                        capsule["structure"]["revision"].as_u64().unwrap_or(0),
                    )
                })
                .collect();
            let _ = self.strict_revisions.set(table);
        }
        self.strict_revisions
            .get()
            .ok_or_else(|| "task_history_unavailable".to_string())
    }
}

struct RegisteredSources {
    members: crate::checkpoint_store::repo_task::membership::Members,
    chain: Vec<(String, Value)>,
    bytes: u64,
}

/// Per authorization request, never persisted. Reservations are made before
/// reading, including metadata validation and coverage reads; failed reads
/// never refund a reservation. History and source lookup share this budget.
struct SourceBudget {
    remaining: Cell<u64>,
    entries: Cell<usize>,
}
impl SourceBudget {
    fn reserve(&self, bytes: u64) -> Result<(), String> {
        let left = self
            .remaining
            .get()
            .checked_sub(bytes)
            .ok_or("structure_source_incomplete:byte_limit")?;
        self.remaining.set(left);
        Ok(())
    }
    fn entry(&self) -> Result<(), String> {
        let left = self
            .entries
            .get()
            .checked_sub(1)
            .ok_or("structure_source_incomplete:entry_limit")?;
        self.entries.set(left);
        Ok(())
    }
}
#[derive(Clone)]
struct SourceView {
    meta: Option<Map<String, Value>>,
    events: Rc<Vec<(u64, Value)>>,
}

fn source_reader(file: File, budget: Option<&SourceBudget>) -> Result<std::io::Take<File>, String> {
    let limit = if budget.is_some() || query_budget::active() {
        let length = file.metadata().map_err(|e| e.to_string())?.len();
        if let Some(b) = budget {
            b.reserve(length)?;
        }
        query_budget::reserve(length)?;
        length
    } else {
        u64::MAX
    };
    Ok(file.take(limit))
}

// Test-only scoped allowance for exercising the installed save coordinator.
// No environment variable or production configuration changes the limit.
#[cfg(test)]
thread_local! {
    static TEST_SOURCE_BYTES: Cell<Option<u64>> = const { Cell::new(None) };
}
#[cfg(test)]
pub(crate) fn with_test_source_budget<T>(bytes: u64, run: impl FnOnce() -> T) -> T {
    struct Restore(Option<u64>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_SOURCE_BYTES.with(|b| b.set(self.0));
        }
    }
    let _restore = Restore(TEST_SOURCE_BYTES.with(|b| b.replace(Some(bytes))));
    run()
}

impl<'a> SourceLocator<'a> {
    pub fn new(prefix: &'a Path, workspace: &'a str, work: Option<&'a str>) -> Self {
        let remaining = crate::task_structure::HISTORY_MAX_BYTES;
        #[cfg(test)]
        let remaining = TEST_SOURCE_BYTES.with(|b| b.get().unwrap_or(remaining));
        SourceLocator {
            prefix,
            workspace,
            work,
            budget: SourceBudget {
                remaining: Cell::new(remaining),
                entries: Cell::new(16384),
            },
            sources: RefCell::new(HashMap::new()),
            located: std::cell::OnceCell::new(),
            registered: std::cell::OnceCell::new(),
            strict_revisions: std::cell::OnceCell::new(),
            chain_revisions: Default::default(),
        }
    }
}

impl SourceLocator<'_> {
    fn registered(&self) -> Result<Option<&RegisteredSources>, String> {
        self.registered
            .get_or_init(|| {
                let work = Selection::parse(self.work)?;
                if work == Selection::Default {
                    return Ok(None);
                }
                let scope = crate::git_basis::observe_scope(Path::new(self.workspace))?;
                let Some(snapshot) = crate::checkpoint_store::read_selected_for_scope_for_work(
                    self.prefix,
                    scope.stable(),
                    work,
                )?
                else {
                    return Ok(None);
                };
                if snapshot["capsule"].get("task_address").is_none() {
                    return Ok(None);
                }
                let chain = crate::checkpoint_store::read_task_chain_within(
                    self.prefix,
                    snapshot["digest"]
                        .as_str()
                        .ok_or("task_context_lineage_invalid")?,
                    crate::task_structure::HISTORY_MAX,
                    self.budget.remaining.get(),
                )?;
                self.budget.reserve(chain.read_bytes)?;
                let members = crate::checkpoint_store::repo_task::membership::Members::from_chain(
                    self.prefix,
                    &chain.nodes,
                    scope.stable(),
                )?
                .ok_or("task_registration_address_required")?;
                Ok(Some(RegisteredSources {
                    members,
                    chain: chain.nodes,
                    bytes: chain.read_bytes,
                }))
            })
            .as_ref()
            .map(|r| r.as_ref())
            .map_err(Clone::clone)
    }

    fn includes_workspace(&self, workspace: &str) -> Result<bool, String> {
        Ok(self.registered()?.map_or(workspace == self.workspace, |r| {
            r.members.contains(workspace)
        }))
    }

    fn owns(
        &self,
        workspace: &str,
        event: &Value,
        legacy: &mut TaskWords<'_>,
    ) -> Result<bool, String> {
        Ok(self.registered()?.map_or_else(
            || legacy.owns(event),
            |r| {
                matches!(event["kind"].as_str(), Some("prompt" | "host_notification"))
                    && r.members.matches(workspace, event)
            },
        ))
    }

    /// Registered tasks use exact verified locations and original rows. The
    /// same locator owns the chain and byte budget later used by W5 history.
    pub(crate) fn prompts(&self) -> Result<Vec<RecordedPrompt>, String> {
        let Some(registered) = self.registered()? else {
            return prompt_texts_for_workspace(self.prefix, self.workspace, self.work);
        };
        let mut prompts: Vec<RecordedPrompt> = Vec::new();
        for workspace in registered.members.workspaces() {
            for meta in
                query_budget::from_source(&self.budget, || sessions_for(self.prefix, workspace))?
                    .as_array()
                    .into_iter()
                    .flatten()
            {
                let sid = meta["session_id"]
                    .as_str()
                    .ok_or("session metadata missing")?;
                let directory = existing_session_dir(self.prefix, sid)?.ok_or("session missing")?;
                let source = self.source(sid, &directory)?;
                for (line, event) in source.events.iter() {
                    if !matches!(event["kind"].as_str(), Some("prompt" | "host_notification"))
                        || !registered.members.matches(workspace, event)
                    {
                        continue;
                    }
                    if let (Some(sha), Some(text)) =
                        (event["sha256"].as_str(), event["text"].as_str())
                    {
                        let verdict = crate::prompt_source::of_event(event);
                        prompts.push((
                            sha.into(),
                            text.into(),
                            verdict.instruction(),
                            verdict.authorizes(),
                            event["ts"].as_str().unwrap_or_default().into(),
                            sid.into(),
                            *line,
                        ));
                    }
                }
            }
        }
        prompts.sort_by(|a, b| a.4.cmp(&b.4));
        Ok(prompts)
    }

    /// Strict, complete read of one session's log with physical lines; a
    /// session that is not this workspace's is an error, never silently empty.
    fn source(&self, session: &str, directory: &Path) -> Result<SourceView, String> {
        if let Some(cached) = self.sources.borrow().get(session) {
            return cached.clone();
        }
        let result = (|| {
            self.budget.entry()?;
            let path = directory.join("events.jsonl");
            let before = if ensure_regular_or_missing(&path, "session events")?.is_some() {
                Some(journal::stamp(&open_read_no_follow(
                    &path,
                    "session events",
                )?)?)
            } else {
                None
            };
            let meta = read_meta_within(directory, false, Some(&self.budget))?;
            let ours = match meta.as_ref() {
                Some(m) => {
                    self.includes_workspace(
                        m.get("workspace")
                            .and_then(Value::as_str)
                            .unwrap_or_default(),
                    )? && !is_report_scope(m)
                        && !crate::verification_events::is_unassigned_source(m)
                }
                None => false,
            };
            let events = if ours {
                read_events_numbered_within(directory, true, true, Some(&self.budget))?
            } else {
                Vec::new()
            };
            let after = if ensure_regular_or_missing(&path, "session events")?.is_some() {
                Some(journal::stamp(&open_read_no_follow(
                    &path,
                    "session events",
                )?)?)
            } else {
                None
            };
            if before != after {
                return Err("session events changed between metadata and source lookup".into());
            }
            Ok(SourceView {
                meta,
                events: Rc::new(events),
            })
        })();
        self.sources
            .borrow_mut()
            .insert(session.into(), result.clone());
        result
    }

    fn session_events(&self, session: &str) -> Result<Rc<Vec<(u64, Value)>>, String> {
        let directory = existing_session_dir(self.prefix, session)?
            .ok_or_else(|| format!("session missing: {session}"))?;
        let view = self.source(session, &directory)?;
        let meta = view.meta.ok_or("session metadata missing")?;
        if !self.includes_workspace(
            meta.get("workspace")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        )? {
            return Err("session belongs to another workspace".into());
        }
        Ok(view.events)
    }

    /// Does the verified capsule `digest` belong to this task and hold the
    /// proposal `relation_id` with identity `identity`.
    fn capsule_holds(
        &self,
        context: &crate::work_selection::TaskContext,
        digest: &str,
        relation_id: &str,
        identity: &str,
    ) -> bool {
        // Reject irrelevant old observations before traversing membership.
        // Identity equality is only a filter, never sufficient authorization.
        let Ok(cap) = crate::checkpoint_store::read_verified_digest(self.prefix, digest) else {
            return false;
        };
        let task = crate::task_structure::TaskIdentity {
            work_id: context.work_id.clone(),
            generation: context.generation.clone(),
        };
        crate::task_structure::proposal_identity(&cap["structure"], &task, relation_id).as_deref()
            == Some(identity)
            // Authorization: an incomplete walk does not establish the capsule
            // (refused), and the reason is counted so it is never silent.
            && match context.observed_capsule(self.prefix, digest) {
                Ok(found) => found.is_some(),
                Err(_) => {
                    crate::timing::count("structure.observed_unavailable", 1);
                    false
                }
            }
    }

    fn anchor_attributed(
        &self,
        session: &str,
        event: &Value,
        task: &crate::work_selection::TaskContext,
    ) -> bool {
        if let Ok(Some(registered)) = self.registered() {
            let sources = self.sources.borrow();
            let Some(Ok(source)) = sources.get(session) else {
                return false;
            };
            let workspace = source
                .meta
                .as_ref()
                .and_then(|m| m.get("workspace"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            registered.members.matches(workspace, event)
                && event["observed_work_id"]
                    .as_str()
                    .is_none_or(|id| id == task.work_id)
        } else {
            anchor_attributed(event, self.work, &task.work_id)
        }
    }

    fn task_identity(&self) -> Option<crate::task_structure::TaskIdentity> {
        let context = crate::work_selection::TaskContext::select(
            self.prefix,
            Path::new(self.workspace),
            self.work,
        )
        .ok()?;
        Some(crate::task_structure::TaskIdentity {
            work_id: context.work_id,
            generation: context.generation,
        })
    }
}

/// A session record that proves a published capsule was observed: a save the
/// hook verified as accepted, or a start whose successful selection the hook
/// recorded (W5 §38.2). The digest it observed, or None.
fn observed_capsule(event: &Value) -> Option<&str> {
    if event["kind"] != "tool" {
        return None;
    }
    if event["save_accepted"] == true {
        return event["capsule_sha256"].as_str();
    }
    if event["start_accepted"] == true {
        return event["observed_capsule_sha256"].as_str();
    }
    None
}

fn anchor_attributed(event: &Value, work: Option<&str>, canonical: &str) -> bool {
    Selection::parse(work).is_ok_and(|w| w.event_matches(event))
        && event["attribution"] != "unassigned"
        && event["task_id"].as_str().is_none_or(|id| id == canonical)
        && event["observed_work_id"]
            .as_str()
            .is_none_or(|id| id == canonical)
}

fn provided_in(
    events: &[(u64, Value)],
    line: u64,
    relation: &str,
    digest: &str,
    attributed: impl Fn(&Value) -> bool,
    holds: impl Fn(&str) -> bool,
) -> bool {
    events
        .iter()
        .take_while(|(at, _)| *at < line)
        .any(|(_, ev)| {
            attributed(ev)
                && ((ev["kind"] == "proposal_provided"
                    && ev["relation"] == relation
                    && ev["identity"] == digest)
                    || observed_capsule(ev).is_some_and(&holds))
        })
}

/// SR-6b-2a: where one stretch of displays ends: a user instruction or a
/// host notification. The display hook and the approval window use this one.
pub(crate) fn display_boundary(event: &Value) -> bool {
    matches!(event["kind"].as_str(), Some("prompt" | "host_notification"))
}

/// SR-6b-2a: can two display records be of one message? The display hook and
/// the approval window use this one rule. Two known turn ids that differ are
/// two messages. Otherwise two records that both name their message are
/// compared by that name, and a turn id one of them lacks does not split
/// them; a record that does not name its message cannot be told apart from
/// another display of the same stretch (`same_stretch`: no instruction or
/// notification between them).
pub(crate) fn may_share_message(a: &Value, b: &Value, same_stretch: bool) -> bool {
    let (a_turn, b_turn) = (&a["turn_id"], &b["turn_id"]);
    if !a_turn.is_null() && !b_turn.is_null() && a_turn != b_turn {
        return false;
    }
    let (a_id, b_id) = (&a["message_id"], &b["message_id"]);
    if a_id.is_null() || b_id.is_null() {
        same_stretch
    } else {
        a_id == b_id
    }
}

fn provision_in(
    events: &[(u64, Value)],
    line: u64,
    attributed: impl Fn(&Value) -> bool,
    unbound_here: impl Fn(&Value) -> bool,
) -> Option<crate::task_structure::Provision> {
    let seen: Vec<&(u64, Value)> = events.iter().take_while(|(at, _)| *at < line).collect();
    let boundary = display_boundary;
    let mut latest = None;
    for (i, (at, ev)) in seen.iter().map(|p| (&p.0, &p.1)).enumerate() {
        match ev["kind"].as_str() {
            Some("proposal_provided" | "proposal_ambiguous") if attributed(ev) => {
                // A settlement marker or a retired registration line shown in
                // the same message, in whatever order the records landed, makes
                // the whole message ambiguous.
                // `may_share_message` says which records may be of one
                // message; the stretch is this proposal's own.
                let from = seen[..i]
                    .iter()
                    .rposition(|p| boundary(&p.1))
                    .map_or(0, |n| n + 1);
                let to = seen[i..]
                    .iter()
                    .position(|p| boundary(&p.1))
                    .map_or(seen.len(), |n| i + n);
                let beside = seen.iter().enumerate().any(|(j, p)| {
                    let o = &p.1;
                    attributed(o)
                        && (o["kind"]
                            .as_str()
                            .is_some_and(|k| k.starts_with("settlement_"))
                            || registration::retired_registration_record(o))
                        && may_share_message(ev, o, (from..to).contains(&j))
                });
                let ambiguous = ev["kind"] == "proposal_ambiguous" || beside;
                latest = Some(crate::task_structure::Provision {
                    relation: if ambiguous {
                        None
                    } else {
                        ev["relation"].as_str().map(str::to_owned)
                    },
                    identity: if ambiguous {
                        None
                    } else {
                        ev["identity"].as_str().map(str::to_owned)
                    },
                    line: *at,
                    ambiguous,
                });
            }
            // SR-6b-2a: a settlement display (a preview, an ambiguous or an
            // incomplete one) never opens a window, and no earlier proposal's
            // window reaches across it.
            Some(
                "settlement_provided"
                | "settlement_ambiguous"
                | "settlement_incomplete"
                | "settlement_not_provided",
            ) if attributed(ev) => latest = None,
            // A marker displayed while the session's binding could not be
            // used was shown to the user and belongs to no task. Whatever
            // this session had open for the task it was bound to is shown
            // again before it is approved.
            Some("display_unbound") if unbound_here(ev) => latest = None,
            _ if boundary(ev) => latest = None,
            _ => {}
        }
    }
    latest
}

/// SR-6b-2b: is this a settlement group shown for consent? A preview (the
/// earlier version's display, another digest domain) is never one: nothing
/// shown or said during a preview can be agreed to after an upgrade.
fn consent_shown(event: &Value) -> bool {
    event["kind"] == "settlement_provided"
        && event["stage"] == "consent"
        && event["rule"] == crate::task_structure::SETTLE_RULE
}

/// Any record a display leaves for a proposal or a settlement group.
fn display_record(event: &Value) -> bool {
    event["kind"]
        .as_str()
        .is_some_and(|k| k.starts_with("settlement_") || k.starts_with("proposal_"))
}

/// SR-6b-2b: the latest display before `line` when it is a settlement group
/// shown for consent and nothing came between them: another display of
/// either kind, an instruction, a notification, or a marker shown while the
/// binding could not be used. The message it was shown in is ambiguous when
/// any other display record may be of that message (`may_share_message`),
/// in whatever order the records landed.
fn settlement_in(
    events: &[(u64, Value)],
    line: u64,
    attributed: impl Fn(&Value) -> bool,
    unbound_here: impl Fn(&Value) -> bool,
) -> Option<crate::task_structure::SettlementProvision> {
    let seen: Vec<&(u64, Value)> = events.iter().take_while(|(at, _)| *at < line).collect();
    let mut latest = None;
    for (i, (at, ev)) in seen.iter().map(|p| (&p.0, &p.1)).enumerate() {
        if consent_shown(ev) && attributed(ev) {
            let from = seen[..i]
                .iter()
                .rposition(|p| display_boundary(&p.1))
                .map_or(0, |n| n + 1);
            let to = seen[i..]
                .iter()
                .position(|p| display_boundary(&p.1))
                .map_or(seen.len(), |n| i + n);
            let beside = seen.iter().enumerate().any(|(j, p)| {
                let o = &p.1;
                j != i
                    && attributed(o)
                    && display_record(o)
                    // The same group shown again in the same message is that
                    // message, not another marker beside it.
                    && !(consent_shown(o) && o["identity"] == ev["identity"])
                    && may_share_message(ev, o, (from..to).contains(&j))
            });
            latest = Some(crate::task_structure::SettlementProvision {
                instance: (!beside).then(|| ev["instance"].clone()),
                identity: if beside {
                    None
                } else {
                    ev["identity"].as_str().map(str::to_owned)
                },
                line: *at,
                ambiguous: beside,
            });
        } else if (display_record(ev) && attributed(ev))
            || (ev["kind"] == "display_unbound" && unbound_here(ev))
            || display_boundary(ev)
        {
            latest = None;
        }
    }
    latest
}

/// SR-6b-2b: was the group `instance` with identity `digest` shown for
/// consent before `line`, in a message nothing else makes ambiguous. The
/// anchor of the exact command: it may be any earlier message of the session.
fn settlement_shown_in(
    events: &[(u64, Value)],
    line: u64,
    instance: &Value,
    digest: &str,
    attributed: impl Fn(&Value) -> bool,
) -> bool {
    settlement_shown_matching(events, line, instance, digest, attributed, |_| true)
}

fn settlement_shown_matching(
    events: &[(u64, Value)],
    line: u64,
    instance: &Value,
    digest: &str,
    attributed: impl Fn(&Value) -> bool,
    matches: impl Fn(&Value) -> bool,
) -> bool {
    let seen: Vec<&(u64, Value)> = events.iter().take_while(|(at, _)| *at < line).collect();
    seen.iter().enumerate().any(|(i, p)| {
        let ev = &p.1;
        if !(consent_shown(ev)
            && attributed(ev)
            && ev["instance"] == *instance
            && ev["identity"] == digest
            && matches(ev))
        {
            return false;
        }
        let from = seen[..i]
            .iter()
            .rposition(|q| display_boundary(&q.1))
            .map_or(0, |n| n + 1);
        let to = seen[i..]
            .iter()
            .position(|q| display_boundary(&q.1))
            .map_or(seen.len(), |n| i + n);
        !seen.iter().enumerate().any(|(j, q)| {
            let o = &q.1;
            j != i
                && attributed(o)
                && display_record(o)
                && !(consent_shown(o) && o["identity"] == ev["identity"])
                && may_share_message(ev, o, (from..to).contains(&j))
        })
    })
}

/// SR-6b-2a: the settlement proposal pending in `structure`, for a details
/// read. `provision` is about the caller's own session: a details read (CLI
/// or MCP) has no session the host vouches for, so it is `no_session`, and a
/// session id the agent supplies is never taken as one. `window` is the
/// natural approval window: this version only previews, so it is closed.
/// `recorded_elsewhere` is navigation, read from the sessions the task's
/// recorded instructions name (nothing is stored for it): per session the
/// latest record of this very proposal (`provided` with its stage,
/// `incomplete`, `ambiguous`), and how many sessions could not be read. It
/// says where a record is; an empty list is not "never shown" (a session
/// without a recorded instruction is not looked in), and none of it says the
/// caller was shown anything.
pub fn settlement_view(
    prefix: &Path,
    workspace: &str,
    work: Option<&str>,
    structure: &Value,
) -> Value {
    let Ok(context) =
        crate::work_selection::TaskContext::select(prefix, Path::new(workspace), work)
    else {
        return Value::Null;
    };
    let task = crate::task_structure::TaskIdentity {
        work_id: context.work_id.clone(),
        generation: context.generation.clone(),
    };
    let Some(group) = crate::task_structure::settle_group(structure, &task) else {
        return Value::Null;
    };
    let members: Vec<&str> = group
        .members
        .iter()
        .filter_map(|r| r["id"].as_str())
        .collect();
    let locator = SourceLocator::new(prefix, workspace, work);
    let elsewhere = match locator.prompts() {
        Err(reason) => serde_json::json!({"state": "unverifiable", "reason": reason}),
        Ok(prompts) => {
            let mut sessions: Vec<&str> = Vec::new();
            for (_, _, _, _, _, session, _) in &prompts {
                if !sessions.contains(&session.as_str()) {
                    sessions.push(session);
                }
            }
            let mut unreadable = 0;
            let mut records: Vec<Value> = Vec::new();
            for session in &sessions {
                let Ok(events) = locator.session_events(session) else {
                    unreadable += 1;
                    continue;
                };
                let mut latest: Option<Value> = None;
                for (line, ev) in events.iter() {
                    if ev["task_id"] != context.work_id.as_str() {
                        continue;
                    }
                    let state = match ev["kind"].as_str() {
                        Some("settlement_provided") if ev["instance"] == group.instance => {
                            "provided"
                        }
                        Some("settlement_incomplete") if ev["instance"] == group.instance => {
                            "incomplete"
                        }
                        Some("settlement_ambiguous")
                            if ev["groups"]
                                .as_array()
                                .is_some_and(|g| g.iter().any(|l| l == group.label.as_str())) =>
                        {
                            "ambiguous"
                        }
                        _ => continue,
                    };
                    let mut found =
                        serde_json::json!({"state": state, "session": session, "line": line});
                    if state == "provided" {
                        // A record without a stage is never read as consent.
                        found["stage"] =
                            serde_json::json!(ev["stage"].as_str().unwrap_or("unknown"));
                    }
                    latest = Some(found);
                }
                records.extend(latest);
            }
            serde_json::json!({"state": if unreadable > 0 { "unverifiable" } else { "read" },
                "records": records, "sessions_read": sessions.len() - unreadable,
                "sessions_unreadable": unreadable})
        }
    };
    // What the agent needs to get the group agreed: the line to show the
    // user, and the change to save with the user's own words once they have
    // agreed. The identity is the group's as the report has its bases now.
    let identity = Selection::parse(work).ok().and_then(|selected| {
        let frame = crate::task_report::work_views(prefix, Path::new(workspace), selected).1;
        crate::task_structure::settlement_identity(
            structure,
            &task,
            &group,
            crate::task_structure::SETTLE_RULE,
            &|id| {
                crate::task_structure::backing_basis(
                    frame["requirements_backing"]["items"]
                        .as_array()
                        .and_then(|items| items.iter().find(|i| i["relation"] == id)),
                )
            },
        )
    });
    serde_json::json!({"group": group.label, "instance": group.instance, "members": members,
        "whole": group.whole, "stage": "consent", "identity": identity,
        "show": format!("Cord settlement: {}", group.label),
        "agree": identity.as_ref().map(|d| serde_json::json!({"op": "settle", "group": d,
            "quote": "<the user's own agreeing message, whole>"})),
        "withdraw": {"op": "settle_retract"},
        "provision": {"state": "no_session", "window": "closed"},
        "recorded_elsewhere": elsewhere})
}

impl crate::task_structure::SourceLookup for SourceLocator<'_> {
    fn task(&self) -> Option<crate::task_structure::TaskIdentity> {
        self.task_identity()
    }

    fn provided_before(
        &self,
        session: &str,
        line: u64,
        relation_id: &str,
        digest: &str,
    ) -> Result<bool, String> {
        let context = crate::work_selection::TaskContext::select(
            self.prefix,
            Path::new(self.workspace),
            self.work,
        )?;
        Ok(provided_in(
            &self.session_events(session)?,
            line,
            relation_id,
            digest,
            |ev| self.anchor_attributed(session, ev, &context),
            |observed| self.capsule_holds(&context, observed, relation_id, digest),
        ))
    }

    fn provision_before(
        &self,
        session: &str,
        line: u64,
    ) -> Result<Option<crate::task_structure::Provision>, String> {
        let context = crate::work_selection::TaskContext::select(
            self.prefix,
            Path::new(self.workspace),
            self.work,
        )?;
        Ok(provision_in(
            &self.session_events(session)?,
            line,
            |ev| self.anchor_attributed(session, ev, &context),
            // The binding named a task: only that task's window closes. A
            // record that could not name one closes the session's.
            |ev| {
                ev["bound_task"]
                    .as_str()
                    .is_none_or(|id| id == context.work_id)
            },
        ))
    }

    fn settlement_before(
        &self,
        session: &str,
        line: u64,
    ) -> Result<Option<crate::task_structure::SettlementProvision>, String> {
        let context = crate::work_selection::TaskContext::select(
            self.prefix,
            Path::new(self.workspace),
            self.work,
        )?;
        Ok(settlement_in(
            &self.session_events(session)?,
            line,
            |ev| self.anchor_attributed(session, ev, &context),
            |ev| {
                ev["bound_task"]
                    .as_str()
                    .is_none_or(|id| id == context.work_id)
            },
        ))
    }

    fn settlement_provided_before(
        &self,
        session: &str,
        line: u64,
        instance: &Value,
        digest: &str,
    ) -> Result<bool, String> {
        let context = crate::work_selection::TaskContext::select(
            self.prefix,
            Path::new(self.workspace),
            self.work,
        )?;
        Ok(settlement_shown_in(
            &self.session_events(session)?,
            line,
            instance,
            digest,
            |ev| self.anchor_attributed(session, ev, &context),
        ))
    }

    /// The state of the requirement's recorded backing as the report has it
    /// now: the same reading the display identified the group by.
    fn backing_now(&self, relation_id: &str) -> Value {
        let Ok(work) = Selection::parse(self.work) else {
            return crate::task_structure::backing_basis(None);
        };
        let frame = crate::task_report::work_views(self.prefix, Path::new(self.workspace), work).1;
        crate::task_structure::backing_basis(
            frame["requirements_backing"]["items"]
                .as_array()
                .and_then(|items| items.iter().find(|i| i["relation"] == relation_id)),
        )
    }

    /// W5 step 5: the complete primary history of the selected task, read
    /// strictly from its anchor to its root (`read_task_chain`: a cycle, a
    /// damaged or missing node, the node or byte limit all err, never a
    /// shortened history). Fork/adopt and a fresh generation end the task;
    /// another selection on the primary chain is an error. Read once per change set.
    fn history(&self) -> Result<crate::task_structure::History, String> {
        let context = crate::work_selection::TaskContext::select(
            self.prefix,
            Path::new(self.workspace),
            self.work,
        )?;
        let work = Selection::parse(self.work)?;
        let registered = self.registered()?;
        if registered.is_none() {
            if let Some(history) = self.history_from_facts(context.anchor_digest(), work)? {
                return Ok(history);
            }
            crate::timing::count("history.fact_fallbacks", 1);
        }
        let (chain, bytes) = if let Some(r) = registered {
            (r.chain.clone(), r.bytes)
        } else {
            let chain = crate::checkpoint_store::read_task_chain_within(
                self.prefix,
                context.anchor_digest(),
                crate::task_structure::HISTORY_MAX,
                self.budget.remaining.get(),
            )?;
            self.budget.reserve(chain.read_bytes)?;
            (chain.nodes, chain.read_bytes)
        };
        let mut history = crate::task_structure::History::default();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        for (digest, capsule) in &chain {
            // A primary edge never changes selection; one that does is not a
            // root of this task, it is an unreadable history.
            if registered.is_none() && Selection::from_value(capsule).ok() != Some(work) {
                return Err("task_history_unavailable:selection_mismatch".into());
            }
            history.revisions.insert(
                digest.clone(),
                capsule["structure"]["revision"].as_u64().unwrap_or(0),
            );
            for relation in capsule["structure"]["relations"]
                .as_array()
                .into_iter()
                .flatten()
            {
                // Words are used once: as a confirmation, or as the consent
                // that settled a group (`consumed_sources`).
                for key in crate::task_structure::consumed_sources(relation)
                    .into_iter()
                    .filter_map(crate::task_structure::consumed_key)
                {
                    if !history.consumed.contains(&key) {
                        history.consumed.push(key);
                    }
                }
                if relation["accepted"] == "revoked" {
                    let id = relation["id"].as_str().unwrap_or("").to_owned();
                    if seen.insert(id) {
                        history.revoked.push(relation.clone());
                    }
                }
            }
        }
        crate::timing::count("structure.history_nodes", chain.len() as u64);
        crate::timing::count("structure.history_bytes", bytes);
        if registered.is_none() {
            // The chain is verified to its root: keep what it implies.
            crate::checkpoint_store::generation::history_settle(self.prefix, &chain);
        }
        Ok(history)
    }

    /// W5 step 5: the highest structure revision `session` had observed
    /// before `line` through a verified save or start of this task's capsule.
    /// Membership and revision come from the chain this change set already
    /// read (`History::revisions`): no second walk per receipt.
    fn observed_revision_before(
        &self,
        session: &str,
        line: u64,
        chain: &crate::task_structure::History,
    ) -> Result<Option<u64>, String> {
        let context = crate::work_selection::TaskContext::select(
            self.prefix,
            Path::new(self.workspace),
            self.work,
        )?;
        let mut highest = None;
        for (at, ev) in self.session_events(session)?.iter() {
            if *at >= line {
                break;
            }
            if !self.anchor_attributed(session, &ev, &context) {
                continue;
            }
            let Some(observed) = observed_capsule(&ev) else {
                continue;
            };
            let revision = match &chain.facts_head {
                None => chain.revisions.get(observed).copied(),
                Some(head) => self.revision_on_chain(head, observed)?,
            };
            if let Some(revision) = revision {
                if highest.is_none_or(|h| revision > h) {
                    highest = Some(revision);
                }
            }
        }
        Ok(highest)
    }

    fn locate(&self, prompt_sha256: &str) -> Result<Vec<crate::task_structure::Located>, String> {
        // One complete source view per request, including negative results.
        // Never let a later lookup reuse a partially scanned inventory.
        let index =
            self.located
                .get_or_init(|| {
                    #[cfg(unix)]
                    ensure_file_store(self.prefix)?;
                    let mut task = TaskWords::new(self.prefix, self.workspace, self.work);
                    let mut found: HashMap<String, Vec<crate::task_structure::Located>> =
                        HashMap::new();
                    for (session, directory) in
                        session_directories_within(self.prefix, Some(&self.budget))?
                    {
                        let view = self.source(&session, &directory)?;
                        let Some(meta) = view.meta else {
                            continue;
                        };
                        let workspace = meta
                            .get("workspace")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        if !self.includes_workspace(workspace)?
                            || is_report_scope(&meta)
                            || crate::verification_events::is_unassigned_source(&meta)
                        {
                            continue;
                        }
                        for (line, ev) in view.events.iter() {
                            if !self.owns(workspace, ev, &mut task)? {
                                continue;
                            }
                            let Some(sha) = ev["sha256"].as_str() else {
                                continue;
                            };
                            let source = crate::prompt_source::of_event(ev);
                            found.entry(sha.into()).or_default().push(
                                crate::task_structure::Located {
                                    ts: ev["ts"].as_str().unwrap_or("").to_owned(),
                                    authorizes: source.authorizes(),
                                    class: source.class.as_str(),
                                    complete: source.complete,
                                    session: session.clone(),
                                    line: *line,
                                },
                            );
                        }
                    }
                    Ok(found)
                })
                .as_ref()
                .map_err(Clone::clone)?;
        Ok(index.get(prompt_sha256).cloned().unwrap_or_default())
    }
}

/// One immutable, per-request source view. This is not an authorization cache:
/// audit always reads original logs, including folded sessions, without writes.
pub(crate) struct AuditSources {
    records: Vec<(String, crate::structure_audit::Instruction)>,
    incomplete: Vec<Value>,
    coverage: Value,
}

impl crate::structure_audit::Instructions for AuditSources {
    fn records(&self, sha: &str) -> Result<Vec<crate::structure_audit::Instruction>, String> {
        if !self.incomplete.is_empty() {
            return Err("source_unreadable".into());
        }
        Ok(self
            .records
            .iter()
            .filter(|(key, _)| key == sha)
            .map(|(_, v)| v.clone())
            .collect())
    }
    fn incomplete(&self) -> Vec<Value> {
        self.incomplete.clone()
    }
    fn coverage(&self) -> Value {
        self.coverage.clone()
    }
}

// File identities detect concurrent publication; the audit itself reads and
// checks source text. These stamps never authorize a relation.
fn audit_stamps(dirs: &[(String, PathBuf)]) -> Value {
    let rows: Vec<Value> = dirs
        .iter()
        .map(|(sid, dir)| {
            let files: Vec<Value> = ["meta.json", "events.jsonl", ".source-origin-v1"]
                .iter()
                .map(|name| {
                    let stamp = open_read_no_follow(&dir.join(name), "audit source")
                        .and_then(|file| journal::stamp(&file))
                        .unwrap_or(Value::Null);
                    serde_json::json!([name, stamp])
                })
                .collect();
            serde_json::json!([sid, files])
        })
        .collect();
    Value::Array(rows)
}

pub(crate) fn audit_sources(
    prefix: &Path,
    context: &crate::work_selection::TaskContext,
) -> AuditSources {
    use serde_json::json;
    let mut view = AuditSources {
        records: Vec::new(),
        incomplete: Vec::new(),
        coverage: Value::Null,
    };
    let dirs = match ensure_file_store(prefix).and_then(|_| session_directories(prefix)) {
        Ok(dirs) => dirs,
        Err(_) => {
            view.incomplete
                .push(json!({"session": null, "reason":"session_directory_unreadable"}));
            return view;
        }
    };
    let before = audit_stamps(&dirs);
    let members = (|| {
        let snapshot = context.snapshot(prefix)?;
        if snapshot["capsule"].get("task_address").is_none() {
            return Ok(None);
        }
        let chain = crate::checkpoint_store::read_task_chain_within(
            prefix,
            context.anchor_digest(),
            crate::task_structure::HISTORY_MAX,
            crate::task_structure::HISTORY_MAX_BYTES,
        )?;
        let scope = crate::git_basis::observe_scope(&context.workspace)?;
        crate::checkpoint_store::repo_task::membership::Members::from_chain(
            prefix,
            &chain.nodes,
            scope.stable(),
        )
    })();
    let members = match members {
        Ok(m) => m,
        Err(reason) => {
            view.incomplete
                .push(json!({"session":null,"reason":reason}));
            return view;
        }
    };
    let workspace = context.workspace.to_string_lossy();
    let mut task = TaskWords::new(prefix, &workspace, context.storage_work_id.as_deref());
    // Reuse the caller's frozen identity; don't reselect or populate generation.
    task.stable = Some(Some(context.work_id.clone()));
    for (sid, directory) in &dirs {
        let meta = match read_meta_mode(directory, false) {
            Ok(Some(meta)) => meta,
            Ok(None) => continue,
            Err(_) => {
                view.incomplete
                    .push(json!({"session":sid,"reason":"session_metadata_unreadable"}));
                continue;
            }
        };
        let location = meta
            .get("workspace")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !members
            .as_ref()
            .map_or(location == workspace.as_ref(), |m| m.contains(location))
            || is_report_scope(&meta)
            || crate::verification_events::is_unassigned_source(&meta)
        {
            continue;
        }
        let events = match read_events_numbered(directory, true, true) {
            Ok(events) => events,
            Err(error) => {
                let line = error
                    .rsplit_once(" line ")
                    .and_then(|(_, s)| s.split(|c: char| !c.is_ascii_digit()).next())
                    .and_then(|s| s.parse::<u64>().ok());
                view.incomplete
                    .push(json!({"session":sid,"reason":"session_log_unreadable","line":line}));
                continue;
            }
        };
        for (line, ev) in events {
            let owns = members.as_ref().map_or_else(
                || task.owns(&ev),
                |m| {
                    matches!(ev["kind"].as_str(), Some("prompt" | "host_notification"))
                        && m.matches(location, &ev)
                },
            );
            if !owns {
                continue;
            }
            let Some(sha) = ev["sha256"].as_str() else {
                continue;
            };
            let source = crate::prompt_source::of_event(&ev);
            view.records.push((
                sha.to_owned(),
                crate::structure_audit::Instruction {
                    text: ev["text"].as_str().unwrap_or("").to_owned(),
                    class: source.class.as_str().to_owned(),
                    complete: source.complete,
                    ts: ev["ts"].as_str().unwrap_or("").to_owned(),
                    session: sid.clone(),
                    line,
                },
            ));
        }
    }
    let after = session_directories(prefix).map(|dirs| audit_stamps(&dirs));
    if after.as_ref().ok() != Some(&before) {
        view.incomplete
            .push(json!({"session":null,"reason":"source_changed_during_audit"}));
    }
    view.coverage = json!(crate::checkpoint_format::digest(
        before.to_string().as_bytes()
    ));
    view
}

pub fn latest_open_for_work(
    prefix: &Path,
    workspace: &str,
    work: Selection<'_>,
) -> Result<Value, String> {
    #[cfg(unix)]
    ensure_file_store(prefix)?;
    let mut candidates = Vec::new();
    for (_, directory) in active_index::candidates(prefix)? {
        if let Some(meta) = read_meta(&directory)? {
            if meta.get("workspace").and_then(Value::as_str) == Some(workspace)
                && !is_report_scope(&meta)
                && !crate::verification_events::is_unassigned_source(&meta)
                && source_matches_work(&directory, work, false)?
            {
                candidates.push(Value::Object(meta));
            }
        }
    }
    let metadata = Value::Array(candidates);
    let entries = metadata
        .as_array()
        .expect("sessions_for always returns an array");
    let mut best: Option<(&Map<String, Value>, &str)> = None;
    for value in entries {
        let meta = value
            .as_object()
            .expect("sessions_for only returns metadata objects");
        if meta.get("ended").is_some_and(python_truthy) {
            continue;
        }
        let started = optional_string(meta, "started")?;
        let ordering_time = if started.is_empty() {
            optional_string(meta, "recovered_at")?
        } else {
            started
        };
        if best.is_none_or(|(_, previous)| ordering_time > previous) {
            best = Some((meta, ordering_time));
        }
    }
    let Some((meta, _)) = best else {
        return Ok(Value::Null);
    };
    let sid = meta
        .get("session_id")
        .and_then(Value::as_str)
        .ok_or_else(|| "latest open session metadata needs a string session_id".to_string())?;
    Ok(Value::String(sid.into()))
}

fn safe_id(sid: &str) -> Result<Option<String>, String> {
    let safe: String = sid
        .chars()
        .take(80)
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if safe.is_empty() {
        return Ok(None);
    }
    if safe == "." || safe == ".." || safe == ".active-index" {
        return Err(format!("unsafe session id {safe:?}"));
    }
    Ok(Some(safe))
}

fn nonempty_or<'a>(value: Option<&'a str>, fallback: &'a str) -> &'a str {
    value.filter(|value| !value.is_empty()).unwrap_or(fallback)
}

fn python_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64() != Some(0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}

fn optional_string<'a>(meta: &'a Map<String, Value>, field: &str) -> Result<&'a str, String> {
    match meta.get(field) {
        None | Some(Value::Null) => Ok(""),
        Some(Value::String(value)) => Ok(value),
        Some(_) => Err(format!("session metadata field {field:?} must be a string")),
    }
}

fn increment_events(meta: &mut Map<String, Value>) -> Result<(), String> {
    let current = match meta.get("events") {
        None => 0,
        Some(Value::Number(value)) => value.as_u64().ok_or_else(|| {
            "session metadata field \"events\" must be a non-negative integer".to_string()
        })?,
        Some(_) => {
            return Err("session metadata field \"events\" must be a non-negative integer".into())
        }
    };
    let next = current
        .checked_add(1)
        .ok_or_else(|| "session event counter overflow".to_string())?;
    meta.insert("events".into(), Value::Number(Number::from(next)));
    Ok(())
}

fn validate_meta(value: Value, path: &Path) -> Result<Map<String, Value>, String> {
    let meta = value
        .as_object()
        .cloned()
        .ok_or_else(|| format!("session metadata is not an object: {}", path.display()))?;
    if let Some(events) = meta.get("events") {
        if !matches!(events, Value::Number(number) if number.as_u64().is_some()) {
            return Err(format!(
                "session metadata field \"events\" must be a non-negative integer: {}",
                path.display()
            ));
        }
    }
    Ok(meta)
}

fn path_value(path: &Path) -> Result<Value, String> {
    path.to_str()
        .map(|path| Value::String(path.into()))
        .ok_or_else(|| format!("session path is not UTF-8: {}", path.display()))
}

fn sessions_root(prefix: &Path) -> PathBuf {
    prefix.join("sessions")
}

fn create_session_dir(prefix: &Path, safe: &str) -> Result<PathBuf, String> {
    ensure_prefix(prefix)?;
    active_index::create_directory(prefix, safe)
}

pub(crate) const SESSION_LOCK_TIMEOUT: &str = "session_lock_timeout";
/// Another process holds the session: recovery leaves it for later.
pub(crate) const SESSION_LOCK_BUSY: &str = "session_lock_busy";

pub(crate) fn is_lock_busy(error: &str) -> bool {
    error.split_once(": ").map(|(code, _)| code) == Some(SESSION_LOCK_BUSY)
}

#[cfg(unix)]
fn acquire_session_lock(directory: &Path) -> Result<SessionLock, String> {
    lock_session(directory, SESSION_LOCK_WAIT)
}

/// Recovery of another session never waits for its holder: the holder is
/// writing it now, and a later start finds it again.
#[cfg(unix)]
fn try_session_lock(directory: &Path) -> Result<SessionLock, String> {
    lock_session(directory, std::time::Duration::ZERO)
}

#[cfg(unix)]
fn lock_session(directory: &Path, wait: std::time::Duration) -> Result<SessionLock, String> {
    let path = directory.join(".session-v1.lock");
    ensure_regular_or_missing(&path, "session lock")?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    options.mode(DEFAULT_FILE_MODE);
    set_no_follow(&mut options);
    let file = options
        .open(&path)
        .map_err(|error| format!("cannot open session lock {}: {error}", path.display()))?;
    set_file_mode(&file, DEFAULT_FILE_MODE, &path)?;
    // Hosts fire hooks for parallel tool calls at once, so two hooks of one
    // session routinely contend for a few milliseconds (hundreds under a loaded
    // machine, as the parallel-hook control showed). Wait a bounded time
    // for the holder (never indefinitely for another startup/recovery); past
    // the budget, contention is an explicit refusal, never a second writer.
    let started = std::time::Instant::now();
    let mut pause = std::time::Duration::from_millis(1);
    loop {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(SessionLock { file });
        }
        let error = std::io::Error::last_os_error();
        let busy = error.kind() == std::io::ErrorKind::WouldBlock
            || error.raw_os_error() == Some(libc::EAGAIN);
        if !busy {
            return Err(format!("cannot lock session {}: {error}", path.display()));
        }
        if wait.is_zero() {
            return Err(format!(
                "{SESSION_LOCK_BUSY}: cannot lock session {}: {error}",
                path.display()
            ));
        }
        if started.elapsed() >= wait {
            return Err(format!(
                "{SESSION_LOCK_TIMEOUT}: cannot lock session {}: {error}",
                path.display()
            ));
        }
        std::thread::sleep(pause.min(wait.saturating_sub(started.elapsed())));
        pause = (pause * 2).min(std::time::Duration::from_millis(8));
    }
}

/// How long one session writer waits for another before refusing. Bounded so
/// a hook never hangs on a stuck holder; long enough for a sibling hook's
/// append, which takes milliseconds.
const SESSION_LOCK_WAIT: std::time::Duration = std::time::Duration::from_millis(200);

#[cfg(not(unix))]
fn acquire_session_lock(_directory: &Path) -> Result<(), String> {
    Err("session recovery locking is unsupported on this platform".into())
}

#[cfg(not(unix))]
fn try_session_lock(_directory: &Path) -> Result<(), String> {
    Err("session recovery locking is unsupported on this platform".into())
}

fn existing_session_dir(prefix: &Path, sid: &str) -> Result<Option<PathBuf>, String> {
    let Some(safe) = safe_id(sid)? else {
        return Ok(None);
    };
    let root = sessions_root(prefix);
    if checked_directory(&root, "sessions root")?.is_none() {
        return Ok(None);
    }
    let directory = root.join(safe);
    if checked_directory(&directory, "session directory")?.is_none() {
        return Ok(None);
    }
    Ok(Some(directory))
}

fn session_directories(prefix: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    session_directories_within(prefix, None)
}
fn session_directories_within(
    prefix: &Path,
    budget: Option<&SourceBudget>,
) -> Result<Vec<(String, PathBuf)>, String> {
    let root = sessions_root(prefix);
    if checked_directory(&root, "sessions root")?.is_none() {
        return Ok(Vec::new());
    }
    let entries = fs::read_dir(&root)
        .map_err(|error| format!("cannot list sessions root {}: {error}", root.display()))?;
    let mut directories = Vec::new();
    for entry in entries {
        query_budget::entry()?;
        if let Some(b) = budget {
            b.entry()?;
        }
        let entry = entry.map_err(|error| {
            format!(
                "cannot read an entry in sessions root {}: {error}",
                root.display()
            )
        })?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| format!("session directory name is not UTF-8: {}", root.display()))?;
        let path = entry.path();
        if name == ".active-index" {
            continue;
        }
        if checked_metadata(&path, "session directory")?.is_some_and(|metadata| metadata.is_dir()) {
            crate::timing::count("session.dirs_enumerated", 1);
            directories.push((name, path));
        }
    }
    directories.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(directories)
}

fn ensure_prefix(prefix: &Path) -> Result<(), String> {
    match fs::metadata(prefix) {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(format!(
            "session prefix is not a directory: {}",
            prefix.display()
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            builder.mode(PRIVATE_DIR_MODE);
            builder.create(prefix).map_err(|error| {
                format!("cannot create session prefix {}: {error}", prefix.display())
            })?;
            set_private_directory_mode(prefix)
        }
        Err(error) => Err(format!(
            "cannot inspect session prefix {}: {error}",
            prefix.display()
        )),
    }
}

fn create_private_directory(path: &Path, label: &str) -> Result<(), String> {
    if checked_directory(path, label)?.is_some() {
        return Ok(());
    }
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    builder.mode(PRIVATE_DIR_MODE);
    match builder.create(path) {
        Ok(()) => set_private_directory_mode(path),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            checked_directory(path, label)?.ok_or_else(|| {
                format!(
                    "{label} disappeared while being created: {}",
                    path.display()
                )
            })?;
            Ok(())
        }
        Err(error) => Err(format!("cannot create {label} {}: {error}", path.display())),
    }
}

#[cfg(unix)]
fn set_private_directory_mode(path: &Path) -> Result<(), String> {
    fs::set_permissions(path, fs::Permissions::from_mode(PRIVATE_DIR_MODE)).map_err(|error| {
        format!(
            "cannot set private directory mode on {}: {error}",
            path.display()
        )
    })
}

#[cfg(not(unix))]
fn set_private_directory_mode(_path: &Path) -> Result<(), String> {
    Ok(())
}

fn checked_directory(path: &Path, label: &str) -> Result<Option<Metadata>, String> {
    match checked_metadata(path, label)? {
        None => Ok(None),
        Some(metadata) if metadata.is_dir() => Ok(Some(metadata)),
        Some(_) => Err(format!("{label} is not a directory: {}", path.display())),
    }
}

fn ensure_regular_or_missing(path: &Path, label: &str) -> Result<Option<Metadata>, String> {
    match checked_metadata(path, label)? {
        None => Ok(None),
        Some(metadata) if metadata.is_file() => Ok(Some(metadata)),
        Some(_) => Err(format!("{label} is not a regular file: {}", path.display())),
    }
}

fn checked_metadata(path: &Path, label: &str) -> Result<Option<Metadata>, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err(format!("{label} must not be a symlink: {}", path.display()))
        }
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!(
            "cannot inspect {label} {}: {error}",
            path.display()
        )),
    }
}

fn read_meta(directory: &Path) -> Result<Option<Map<String, Value>>, String> {
    read_meta_mode(directory, true)
}

fn read_meta_mode(directory: &Path, publish: bool) -> Result<Option<Map<String, Value>>, String> {
    read_meta_within(directory, publish, None)
}
fn read_meta_within(
    directory: &Path,
    publish: bool,
    budget: Option<&SourceBudget>,
) -> Result<Option<Map<String, Value>>, String> {
    crate::timing::count("session.meta_reads", 1);
    let path = directory.join("meta.json");
    if ensure_regular_or_missing(&path, "session metadata")?.is_none() {
        let source = journal::validate_within(directory, false, publish, budget)?;
        if source.length > 0 && source.metadata.is_none() {
            return Err("session history exists without recoverable origin".into());
        }
        return Ok(source.metadata);
    }
    let file = open_read_no_follow(&path, "session metadata")?;
    let before = journal::stamp(&file)?;
    let mut file = source_reader(file, budget)?;
    let mut contents = String::new();
    file.read_to_string(&mut contents)
        .map_err(|error| format!("cannot read session metadata {}: {error}", path.display()))?;
    if (budget.is_some() || query_budget::active())
        && (file.limit() != 0
            || journal::stamp(file.get_ref())? != before
            || journal::stamp(&open_read_no_follow(&path, "session metadata")?)? != before)
    {
        return Err("session metadata changed during source lookup".into());
    }
    let value = serde_json::from_str(&contents)
        .map_err(|error| format!("invalid session metadata JSON {}: {error}", path.display()))?;
    let mut meta = validate_meta(value, &path)?;
    let cursor = meta.remove("_cord_cursor");
    let generation = meta.remove("_cord_generation");
    let mut source = journal::validate_within(directory, false, publish, budget)?;
    if coverage::validate_within(directory, &mut meta, &source.stamp, budget)? {
        source = journal::validate_within(directory, true, publish, budget)?;
    }
    if (cursor.is_some() || generation.is_some()) && source.metadata.is_none() {
        return Err("session source origin missing; refusing metadata fallback".into());
    }
    if let Some(mut authoritative) = source.metadata {
        for field in [
            "session_id",
            "workspace",
            "host",
            "source",
            "started",
            "recovered_origin",
            "recovered_at",
        ] {
            if meta.get(field) != authoritative.get(field) {
                return Err(format!(
                    "session metadata {field} disagrees with source origin"
                ));
            }
        }
        if cursor.as_ref().and_then(Value::as_u64) != Some(source.length)
            || generation.as_ref().and_then(Value::as_str) != Some(&source.generation)
        {
            // A source append committed before its metadata projection. Rebuild
            // the projection from the same log, never undo an accepted event.
            // A compatibility writer can preserve acknowledged coverage only
            // when it bound that cache to these exact source bytes/stat stamp.
            if meta.get("_cord_coverage_stamp") == Some(&source.stamp)
                && meta
                    .get("_cord_folded_bytes")
                    .and_then(Value::as_u64)
                    .is_some_and(|n| n <= source.length)
            {
                for key in coverage::KEYS {
                    if let Some(value) = meta.get(key) {
                        authoritative.insert(key.into(), value.clone());
                    }
                }
            }
            return Ok(Some(authoritative));
        }
        let mut comparable = meta.clone();
        coverage::clear(&mut comparable);
        if comparable != authoritative {
            return Err("session metadata disagrees with source at the same cursor".into());
        }
    }
    Ok(Some(meta))
}

fn read_events(directory: &Path) -> Result<Vec<Value>, String> {
    read_events_mode(directory, false)
}

fn read_events_mode(directory: &Path, strict: bool) -> Result<Vec<Value>, String> {
    read_events_checked(directory, strict, false)
}

// Source uniqueness is an authorization claim: every complete record must
// be readable, including the final newline. Other readers keep their policy.
fn read_events_checked(
    directory: &Path,
    strict: bool,
    complete: bool,
) -> Result<Vec<Value>, String> {
    Ok(read_events_numbered(directory, strict, complete)?
        .into_iter()
        .map(|(_, e)| e)
        .collect())
}

/// As `read_events_checked`, each event with its physical line (1-based) in
/// the log: the locator a source or an anchor is cited by (W5 §33.3).
fn read_events_numbered(
    directory: &Path,
    strict: bool,
    complete: bool,
) -> Result<Vec<(u64, Value)>, String> {
    read_events_numbered_within(directory, strict, complete, None)
}
fn read_events_numbered_within(
    directory: &Path,
    strict: bool,
    complete: bool,
    budget: Option<&SourceBudget>,
) -> Result<Vec<(u64, Value)>, String> {
    let mut events = Vec::new();
    visit_events(directory, strict, complete, budget, |line, event| {
        events.push((line, event));
    })?;
    Ok(events)
}

pub(crate) fn has_binding_record(prefix: &Path, sid: &str) -> Result<bool, String> {
    has_binding_history(prefix, sid, false)
}

/// A receipt can stand in for a missing first instruction only until the
/// session has actually recorded a user prompt.
pub(crate) fn has_binding_or_prompt(prefix: &Path, sid: &str) -> Result<bool, String> {
    has_binding_history(prefix, sid, true)
}

fn has_binding_history(prefix: &Path, sid: &str, include_prompt: bool) -> Result<bool, String> {
    let Some(directory) = existing_session_dir(prefix, sid)? else {
        return Ok(false);
    };
    query_budget::run(|| {
        let mut found = false;
        visit_events(&directory, true, true, None, |_, event| {
            let named_start = event["kind"] == "tool"
                && event["start_accepted"] == true
                && event["work_id"].is_string()
                && event["observed_work_id"] == event["work_id"];
            found |= event["kind"] == "task_bound"
                || named_start
                || (include_prompt && event["kind"] == "prompt");
        })?;
        Ok(found)
    })
}

fn visit_events(
    directory: &Path,
    strict: bool,
    complete: bool,
    budget: Option<&SourceBudget>,
    mut visit: impl FnMut(u64, Value),
) -> Result<(), String> {
    let path = directory.join("events.jsonl");
    if ensure_regular_or_missing(&path, "session events")?.is_none() {
        return if strict {
            Err(format!(
                "feedback session events missing: {}",
                path.display()
            ))
        } else {
            Ok(())
        };
    }
    let file = open_read_no_follow(&path, "session events")?;
    let before = journal::stamp(&file)?;
    let mut reader = journal::SourceRead::new_within(file, path.clone(), before, budget)?;
    let mut raw = String::new();
    let mut index = 0;
    loop {
        raw.clear();
        let bytes = reader
            .read_line(&mut raw)
            .map_err(|error| format!("cannot read session events {}: {error}", path.display()))?;
        if bytes == 0 {
            break;
        }
        index += 1;
        crate::timing::count("session.events_bytes", bytes as u64);
        if complete && !raw.ends_with('\n') {
            return Err(format!(
                "session events {} line {index} is incomplete",
                path.display()
            ));
        }
        let line = raw
            .strip_suffix('\n')
            .map(|s| s.strip_suffix('\r').unwrap_or(s))
            .unwrap_or(&raw);
        if strict {
            let value =
                crate::checkpoint_format::parse_exact(line.as_bytes()).map_err(|error| {
                    format!("session events {} line {}: {error}", path.display(), index)
                })?;
            if !value.is_object() {
                return Err(format!(
                    "session events {} line {} is not an object",
                    path.display(),
                    index
                ));
            }
            visit(index, journal::public_event(value));
        } else if let Ok(value) = serde_json::from_str(line) {
            visit(index, journal::public_event(value));
        }
    }
    reader.verify("session_source_changed_during_query")
}

/// How much of the end of a session log a retry is looked for in.
const RECENT_REQUEST_BYTES: u64 = 1024 * 1024;

/// The newest event in the recent tail of the log carrying `request_id`.
fn recent_request(directory: &Path, request_id: &str) -> Result<Option<Value>, String> {
    let path = directory.join("events.jsonl");
    let mut file = match File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "cannot read session events {}: {error}",
                path.display()
            ))
        }
    };
    let length = file
        .metadata()
        .map_err(|error| format!("cannot inspect session events {}: {error}", path.display()))?
        .len();
    let start = length.saturating_sub(RECENT_REQUEST_BYTES);
    file.seek(SeekFrom::Start(start))
        .map_err(|error| format!("cannot read session events {}: {error}", path.display()))?;
    let mut tail = Vec::new();
    file.take(RECENT_REQUEST_BYTES)
        .read_to_end(&mut tail)
        .map_err(|error| format!("cannot read session events {}: {error}", path.display()))?;
    let mut lines: Vec<&[u8]> = tail.split(|byte| *byte == b'\n').collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0); // a partial first line
    }
    let needle = serde_json::to_string(request_id).map_err(|error| error.to_string())?;
    for line in lines.into_iter().rev() {
        // Cheap prefilter before parsing: only lines naming this id.
        if !line
            .windows(needle.len())
            .any(|window| window == needle.as_bytes())
        {
            continue;
        }
        if let Ok(value) = serde_json::from_slice::<Value>(line) {
            if value.get("request_id").and_then(Value::as_str) == Some(request_id) {
                return Ok(Some(value));
            }
        }
    }
    Ok(None)
}

fn append_event(directory: &Path, mut event: Map<String, Value>, now: &str) -> Result<(), String> {
    let validated = journal::validate(directory, false)?;
    event
        .entry("ts")
        .or_insert_with(|| Value::String(now.into()));
    let event = Value::Object(event);
    if event.get("_cord_session").is_some() {
        journal::validate_origin(directory, &event)?;
    }
    let mut bytes = serde_json::to_vec(&event)
        .map_err(|error| format!("cannot encode session event: {error}"))?;
    bytes.push(b'\n');

    let path = directory.join("events.jsonl");
    ensure_regular_or_missing(&path, "session events")?;
    let mut options = OpenOptions::new();
    options.read(true).append(true).create(true);
    #[cfg(unix)]
    {
        options.mode(DEFAULT_FILE_MODE);
        set_no_follow(&mut options);
    }
    let mut file = options
        .open(&path)
        .map_err(|error| format!("cannot append session event {}: {error}", path.display()))?;
    journal::guard_append(&validated, &file)?;
    let length = file
        .metadata()
        .map_err(|error| format!("cannot inspect session events {}: {error}", path.display()))?
        .len();
    if length > 0 {
        file.seek(SeekFrom::End(-1)).map_err(|error| {
            format!(
                "cannot inspect session event boundary {}: {error}",
                path.display()
            )
        })?;
        let mut last = [0_u8; 1];
        file.read_exact(&mut last).map_err(|error| {
            format!(
                "cannot inspect session event boundary {}: {error}",
                path.display()
            )
        })?;
        if last[0] != b'\n' {
            file.write_all(b"\n").map_err(|error| {
                format!(
                    "cannot restore session event boundary {}: {error}",
                    path.display()
                )
            })?;
        }
    }
    file.write_all(&bytes)
        .map_err(|error| format!("cannot append session event {}: {error}", path.display()))?;
    // write_all has reached the OS before metadata/cache publication. This
    // boundary supports process restart, not machine power-loss recovery.
    #[cfg(test)]
    CRASH_AFTER_SOURCE.with(|crash| {
        if crash.get() {
            std::process::exit(73);
        }
    });
    contribution::appended(directory, &validated, &event, &file);
    journal::finish_append(directory, validated, &event, &file)
}

fn write_meta(directory: &Path, meta: &Map<String, Value>) -> Result<(), String> {
    let path = directory.join("meta.json");
    let existing = ensure_regular_or_missing(&path, "session metadata")?;
    let mode = existing
        .as_ref()
        .map(existing_file_mode)
        .unwrap_or(DEFAULT_FILE_MODE);
    let mut stored = meta.clone();
    let source = journal::validate(directory, false)?;
    coverage::seal(directory, &mut stored, &source.stamp)?;
    if source.metadata.is_some() {
        stored.insert("_cord_cursor".into(), Value::from(source.length));
        stored.insert("_cord_generation".into(), Value::from(source.generation));
    }
    let bytes = serde_json::to_vec(&Value::Object(stored))
        .map_err(|error| format!("cannot encode session metadata: {error}"))?;

    let mut last_collision = None;
    for _ in 0..16 {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let temp = directory.join(format!(
            ".meta.json.tmp.{}.{}",
            std::process::id(),
            sequence
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            options.mode(mode);
            set_no_follow(&mut options);
        }
        let mut file = match options.open(&temp) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                last_collision = Some(error);
                continue;
            }
            Err(error) => {
                return Err(format!(
                    "cannot create metadata temporary file {}: {error}",
                    temp.display()
                ))
            }
        };

        let result = (|| {
            set_file_mode(&file, mode, &temp)?;
            file.write_all(&bytes).map_err(|error| {
                format!(
                    "cannot write metadata temporary file {}: {error}",
                    temp.display()
                )
            })?;
            drop(file);

            // Refuse a destination that changed into a symlink. `rename` would
            // replace that link rather than follow it, but silently accepting
            // such a path is the Python overwrite behavior this port excludes.
            ensure_regular_or_missing(&path, "session metadata")?;
            fs::rename(&temp, &path).map_err(|error| {
                format!(
                    "cannot atomically replace session metadata {}: {error}",
                    path.display()
                )
            })?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        return result;
    }
    Err(format!(
        "cannot allocate a unique metadata temporary file in {}: {}",
        directory.display(),
        last_collision
            .map(|error| error.to_string())
            .unwrap_or_else(|| "temporary name collisions".into())
    ))
}

#[cfg(unix)]
fn existing_file_mode(metadata: &Metadata) -> u32 {
    metadata.permissions().mode() & 0o7777
}

#[cfg(not(unix))]
fn existing_file_mode(_metadata: &Metadata) -> u32 {
    DEFAULT_FILE_MODE
}

#[cfg(unix)]
fn set_file_mode(file: &File, mode: u32, path: &Path) -> Result<(), String> {
    file.set_permissions(fs::Permissions::from_mode(mode))
        .map_err(|error| format!("cannot set metadata mode on {}: {error}", path.display()))
}

#[cfg(not(unix))]
fn set_file_mode(_file: &File, _mode: u32, _path: &Path) -> Result<(), String> {
    Ok(())
}

fn open_read_no_follow(path: &Path, label: &str) -> Result<File, String> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    set_no_follow(&mut options);
    options
        .open(path)
        .map_err(|error| format!("cannot open {label} {}: {error}", path.display()))
}

#[cfg(unix)]
fn set_no_follow(options: &mut OpenOptions) {
    options.custom_flags(libc::O_NOFOLLOW);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    pub(super) struct TestDirectory(PathBuf);

    impl TestDirectory {
        pub(super) fn new(name: &str) -> Self {
            let sequence = TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "cord-plg-session-{name}-{}-{sequence}",
                std::process::id()
            ));
            fs::create_dir(&path).expect("create isolated test prefix");
            Self(path)
        }

        pub(super) fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn meta(prefix: &Path, sid: &str) -> Map<String, Value> {
        read_meta(&prefix.join("sessions").join(sid))
            .expect("read metadata")
            .expect("metadata exists")
    }

    #[test]
    fn authorization_sources_share_a_bounded_request_view() {
        use crate::task_structure::SourceLookup;
        let temp = TestDirectory::new("authorization-source-budget");
        open(temp.path(), "s", "/workspace", "test", None, "now").unwrap();
        let text = "Keep the API stable.";
        let sha = crate::checkpoint_format::digest(text.as_bytes());
        record(
            temp.path(),
            "s",
            &json!({"kind":"prompt", "text":text, "sha256":sha}),
            "now",
        )
        .unwrap();
        let locator = SourceLocator::new(temp.path(), "/workspace", None);
        let records = locator.locate(&sha).unwrap();
        assert_eq!(records.len(), 1);
        assert!(records[0].authorizes);
        let bytes = locator.budget.remaining.get();
        let entries = locator.budget.entries.get();
        assert!(locator.locate("sha256:absent").unwrap().is_empty());
        let a = locator.session_events("s").unwrap();
        let b = locator.session_events("s").unwrap();
        assert!(Rc::ptr_eq(&a, &b));
        assert_eq!(locator.budget.remaining.get(), bytes);
        assert_eq!(locator.budget.entries.get(), entries);
        // Another request rereads the original, including a broken suffix.
        OpenOptions::new()
            .append(true)
            .open(temp.path().join("sessions/s/events.jsonl"))
            .unwrap()
            .write_all(b"broken\n")
            .unwrap();
        let next = SourceLocator::new(temp.path(), "/workspace", None);
        assert!(next.locate(&sha).is_err());
        assert!(next.locate("sha256:absent").is_err()); // not a partial negative
    }

    #[test]
    fn authorization_source_budget_refuses_before_oversized_reads() {
        use crate::task_structure::SourceLookup;
        let temp = TestDirectory::new("authorization-source-limits");
        open(temp.path(), "s", "/workspace", "test", None, "now").unwrap();
        let locator = SourceLocator::new(temp.path(), "/workspace", None);
        locator.budget.remaining.set(1);
        assert_eq!(
            locator.session_events("s").err().unwrap(),
            "structure_source_incomplete:byte_limit"
        );
        assert_eq!(locator.budget.remaining.get(), 1);
        let locator = SourceLocator::new(temp.path(), "/workspace", None);
        locator.budget.entries.set(0);
        assert_eq!(
            locator.locate("absent").unwrap_err(),
            "structure_source_incomplete:entry_limit"
        );
        assert!(locator.sources.borrow().is_empty());
        // An individual log cannot consume a byte beyond the remaining cap.
        let budget = SourceBudget {
            remaining: Cell::new(1),
            entries: Cell::new(1),
        };
        assert_eq!(
            read_events_numbered_within(&temp.path().join("sessions/s"), true, true, Some(&budget))
                .unwrap_err(),
            "structure_source_incomplete:byte_limit"
        );
        assert_eq!(budget.remaining.get(), 1);
    }

    #[test]
    fn proposal_withdrawal_final_check_shares_real_source_budget() {
        use crate::checkpoint_store::generation::test_settled_chain;
        use crate::task_structure::{self, History, Located, SourceLookup, UserWords};
        // Select a small real settled chain explicitly, so the test can set a
        // request's byte allowance without adding a production environment knob.
        struct Lookup<'a> {
            locator: SourceLocator<'a>,
            head: &'a str,
            histories: Cell<usize>,
            locations: Cell<usize>,
        }
        impl SourceLookup for Lookup<'_> {
            fn history(&self) -> Result<History, String> {
                self.histories.set(self.histories.get() + 1);
                self.locator
                    .history_from_facts(self.head, Selection::Default)?
                    .ok_or_else(|| "fixture_history_missing".into())
            }
            fn locate(&self, sha: &str) -> Result<Vec<Located>, String> {
                self.locations.set(self.locations.get() + 1);
                self.locator.locate(sha)
            }
        }
        let (prefix, chain) = test_settled_chain(3);
        let head = &chain[0].0;
        let text = "Do not modify anything under tests/.";
        let instruction = format!("> quoted heading\n{text}");
        let lift_text = "lift r1.1";
        open(
            &prefix,
            "s",
            "/workspace",
            "test",
            None,
            "2026-01-01T00:00:00Z",
        )
        .unwrap();
        let mut prompts = Vec::new();
        for (i, raw) in [instruction.as_str(), lift_text].iter().enumerate() {
            let sha = crate::checkpoint_format::digest(raw.as_bytes());
            let ts = format!("2026-01-01T00:00:0{}Z", i + 1);
            record(
                &prefix,
                "s",
                &json!({"kind":"prompt","text":raw,"sha256":sha}),
                &ts,
            )
            .unwrap();
            let events =
                read_events_numbered_within(&prefix.join("sessions/s"), true, true, None).unwrap();
            let line = events.iter().find(|(_, e)| e["sha256"] == sha).unwrap().0;
            prompts.push((sha, raw.to_string(), true, true, ts, "s".to_owned(), line));
        }
        // Legacy source without session/line: the final check really has to
        // cold-locate it, after the first add has spent the history allowance.
        let old_words = vec![(prompts[0].0.clone(), instruction)];
        let again = json!({"kind":"boundary","text":text,"quote":text,"paths":["tests/"]});
        let parent = task_structure::apply(
            None,
            &json!({"read_revision":0,"changes":[again.clone()]}),
            &UserWords::new(&old_words),
        )
        .unwrap();
        assert_eq!(parent["relations"][0]["accepted"], "proposed");
        assert!(parent["relations"][0]["source"].get("session").is_none());
        let before = serde_json::to_vec(&parent).unwrap();
        let lift = json!({"op":"revoke","target":"r1.1","quote":lift_text});
        let all = crate::task_structure::HISTORY_MAX_BYTES;
        let measure = SourceLocator::new(&prefix, "/workspace", None);
        assert!(measure
            .history_from_facts(head, Selection::Default)
            .unwrap()
            .is_some());
        let cost = all - measure.budget.remaining.get();
        assert!(cost > 1);
        let attempt = |budget, changes| {
            let locator = SourceLocator::new(&prefix, "/workspace", None);
            locator.budget.remaining.set(budget);
            let lookup = Lookup {
                locator,
                head,
                histories: Cell::new(0),
                locations: Cell::new(0),
            };
            let result = task_structure::apply(
                Some(&parent),
                &json!({"read_revision":1,"changes":changes}),
                &UserWords::recorded(&prompts, &lookup),
            );
            assert_eq!(serde_json::to_vec(&parent).unwrap(), before);
            (
                result,
                lookup.histories.get(),
                lookup.locations.get(),
                lookup.locator.budget.remaining.get(),
            )
        };
        for changes in [json!([again.clone()]), json!([lift.clone(), again.clone()])] {
            let (result, histories, _, _) = attempt(cost - 1, changes);
            assert!(result
                .unwrap_err()
                .starts_with("structure_history_unavailable:"));
            assert_eq!(histories, 1);
        }
        let (result, histories, locations, left) =
            attempt(cost, json!([again.clone(), lift.clone()]));
        assert_eq!(
            result.unwrap_err(),
            "structure_source_incomplete:byte_limit:0"
        );
        assert_eq!((histories, locations, left), (1, 1, 0));
        // Adequate budget reads the source. The sole citing event cannot also
        // prove a legacy source without its position; it remains unlocatable.
        let (result, histories, locations, _) = attempt(all, json!([again, lift.clone()]));
        assert_eq!(result.unwrap_err(), "structure_source_unlocatable:0");
        assert_eq!((histories, locations), (1, 1));
        // Final check executes with zero remaining bytes and reuses history;
        // unrelated effects need no cold source read and still publish a result.
        let other = json!({"kind":"boundary","text":text,"quote":text,"paths":["docs/"]});
        let (result, histories, locations, left) = attempt(cost, json!([other, lift]));
        let next = result.unwrap();
        assert_eq!(next["relations"][0]["accepted"], "revoked");
        assert_eq!(next["relations"][1]["accepted"], "proposed");
        assert_eq!((histories, locations, left), (1, 0, 0));
        fs::remove_dir_all(prefix).unwrap();
    }

    #[test]
    fn history_facts_spend_the_request_budget_before_they_are_read() {
        use crate::checkpoint_store::generation::test_settled_chain;
        let (prefix, chain) = test_settled_chain(90);
        let head = &chain[0].0;
        let all = crate::task_structure::HISTORY_MAX_BYTES;
        let ask = |budget: u64| {
            let locator = SourceLocator::new(&prefix, "/workspace", None);
            locator.budget.remaining.set(budget);
            let answer = locator
                .history_from_facts(head, Selection::Default)
                .map(|found| found.map(|h| (h.consumed.len(), h.facts_head)));
            (answer, locator.budget.remaining.get())
        };
        let (answer, left) = ask(all);
        let cost = all - left;
        assert!(
            matches!(&answer, Ok(Some((_, Some(h)))) if h == head),
            "{answer:?}"
        );
        assert!(cost > 0 && cost < 1 << 20, "{cost}");
        // Exactly what the facts take is enough; one byte less is the
        // request's refusal, and what was reserved before it is not returned.
        assert_eq!(ask(cost), (answer, 0));
        let (refused, left) = ask(cost - 1);
        assert_eq!(
            refused,
            Err("structure_source_incomplete:byte_limit".into())
        );
        assert!(left < cost - 1, "{left}");
        assert_eq!(
            ask(0),
            (Err("structure_source_incomplete:byte_limit".into()), 0)
        );
    }

    #[test]
    fn an_observed_capsule_is_charged_once_and_a_fallback_has_no_second_allowance() {
        use crate::checkpoint_store::generation::{test_remove_fact, test_settled_chain};
        let n = 120;
        let (prefix, chain) = test_settled_chain(n);
        let head = &chain[0].0;
        let at = |below: usize| chain[n - 1 - below].0.as_str();
        let all = crate::task_structure::HISTORY_MAX_BYTES;
        let locator = SourceLocator::new(&prefix, "/workspace", None);
        assert_eq!(locator.revision_on_chain(head, at(40)), Ok(Some(40)));
        let first = all - locator.budget.remaining.get();
        assert!(first > 0);
        // The same capsule observed again in this request costs nothing more.
        for _ in 0..3 {
            assert_eq!(locator.revision_on_chain(head, at(40)), Ok(Some(40)));
        }
        assert_eq!(all - locator.budget.remaining.get(), first);
        // Another capsule is charged for its own reads.
        assert_eq!(locator.revision_on_chain(head, at(7)), Ok(Some(7)));
        let second = all - locator.budget.remaining.get() - first;
        assert!(second > 0);
        assert!(
            locator.strict_revisions.get().is_none(),
            "the facts answered"
        );
        // Over budget is the request's refusal: the chain is not read instead.
        let short = SourceLocator::new(&prefix, "/workspace", None);
        short.budget.remaining.set(first - 1);
        assert_eq!(
            short.revision_on_chain(head, at(40)),
            Err("structure_source_incomplete:byte_limit".into())
        );
        assert!(short.strict_revisions.get().is_none());
        assert!(short.chain_revisions.borrow().is_empty());
        // The facts cannot tell: the strict read answers, out of what the
        // fact reads left. Its whole cost is the facts tried plus the chain.
        test_remove_fact(&prefix, at(40));
        let fallback = SourceLocator::new(&prefix, "/workspace", None);
        assert_eq!(fallback.revision_on_chain(head, at(40)), Ok(Some(40)));
        let whole = all - fallback.budget.remaining.get();
        let strict_only = SourceLocator::new(&prefix, "/workspace", None);
        strict_only.strict_revisions(head).unwrap();
        let chain_bytes = all - strict_only.budget.remaining.get();
        assert!(
            whole > chain_bytes,
            "the fact reads before the fallback stay spent"
        );
        let exact = SourceLocator::new(&prefix, "/workspace", None);
        exact.budget.remaining.set(whole);
        assert_eq!(exact.revision_on_chain(head, at(40)), Ok(Some(40)));
        assert_eq!(exact.budget.remaining.get(), 0);
        // The chain alone would fit, the facts and the chain do not: refused.
        let tight = SourceLocator::new(&prefix, "/workspace", None);
        tight.budget.remaining.set(whole - 1);
        assert!(tight.budget.remaining.get() >= chain_bytes);
        let refused = tight.revision_on_chain(head, at(40)).unwrap_err();
        assert!(refused.ends_with(":byte_limit"), "{refused}");
        assert!(tight.strict_revisions.get().is_none());
    }

    #[test]
    fn a_retried_request_is_recorded_once_and_a_conflicting_one_refused() {
        let temp = TestDirectory::new("request-id");
        open(temp.path(), "s", "/workspace", "test", None, "now").unwrap();
        let tool = |id: Option<&str>, digest: &str| {
            let mut event = json!({"kind":"tool","name":"Read","request_sha256":digest});
            if let Some(id) = id {
                event["request_id"] = json!(id);
            }
            event
        };
        let events = |temp: &TestDirectory| {
            fs::read_to_string(temp.path().join("sessions/s/events.jsonl"))
                .unwrap()
                .lines()
                .filter(|line| line.contains("\"kind\":\"tool\""))
                .count()
        };
        let a = tool(Some("post-tool:t1"), "sha256:a");
        assert_eq!(record(temp.path(), "s", &a, "now").unwrap(), true);
        assert_eq!(record(temp.path(), "s", &a, "now").unwrap(), true);
        assert_eq!(events(&temp), 1);
        assert_eq!(meta(temp.path(), "s")["events"], 1);
        let conflict = tool(Some("post-tool:t1"), "sha256:b");
        assert!(record(temp.path(), "s", &conflict, "now")
            .unwrap_err()
            .contains("conflicts"));
        assert_eq!(events(&temp), 1);
        // Another id, and two id-less equal events, are distinct executions.
        record(
            temp.path(),
            "s",
            &tool(Some("post-tool:t2"), "sha256:a"),
            "now",
        )
        .unwrap();
        record(temp.path(), "s", &tool(None, "sha256:a"), "now").unwrap();
        record(temp.path(), "s", &tool(None, "sha256:a"), "now").unwrap();
        assert_eq!(events(&temp), 4);
        assert_eq!(meta(temp.path(), "s")["events"], 4);
    }

    #[test]
    fn source_crash_worker() {
        let Some(prefix) = std::env::var_os("CORD_TEST_FILE_SOURCE_CRASH") else {
            return;
        };
        CRASH_AFTER_SOURCE.with(|value| value.set(true));
        record(
            Path::new(&prefix),
            "s",
            &json!({"kind":"tool","files":["durable"]}),
            "later",
        )
        .unwrap();
        panic!("crash point did not fire");
    }

    #[test]
    fn origin_loss_or_damage_cannot_fall_back_to_metadata() {
        let temp = TestDirectory::new("origin-required");
        open(temp.path(), "s", "/one", "test", None, "now").unwrap();
        let path = temp.path().join("sessions/s/events.jsonl");
        let original = fs::read(&path).unwrap();
        for raw in [
            None,
            Some(b"bad origin\n".as_slice()),
            Some(b"{}\n".as_slice()),
        ] {
            if let Some(raw) = raw {
                fs::write(&path, raw).unwrap();
            } else {
                fs::remove_file(&path).unwrap();
            }
            assert!(record(temp.path(), "s", &json!({"kind":"tool"}), "later").is_err());
            assert!(audit_file(temp.path(), "s").is_err());
            fs::write(&path, &original).unwrap();
        }
        let mut value: Value = serde_json::from_slice(&original).unwrap();
        for (field, bad) in [
            ("session_id", json!("other")),
            ("schema", json!("wrong")),
            ("events", json!(8)),
        ] {
            let saved = value["_cord_session"][field].clone();
            value["_cord_session"][field] = bad;
            fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
            assert!(audit_file(temp.path(), "s").is_err());
            value["_cord_session"][field] = saved;
        }
    }

    #[test]
    fn source_write_crash_recovers_metadata_and_releases_writer_lock() {
        let temp = TestDirectory::new("source-crash");
        open(temp.path(), "s", "/one", "test", None, "now").unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "session::tests::source_crash_worker",
                "--nocapture",
            ])
            .env("CORD_TEST_FILE_SOURCE_CRASH", temp.path())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(73));
        let recovered = read(temp.path(), "s").unwrap();
        assert_eq!(recovered["meta"]["events"], 1);
        assert_eq!(recovered["events"].as_array().unwrap().len(), 2);
        record(temp.path(), "s", &json!({"kind":"tool"}), "next").unwrap();
        assert_eq!(read(temp.path(), "s").unwrap()["meta"]["events"], 2);
        fs::remove_file(temp.path().join("sessions/s/meta.json")).unwrap();
        fs::remove_file(temp.path().join("sessions/s/.validated-v1.json")).unwrap();
        assert_eq!(read(temp.path(), "s").unwrap()["meta"]["events"], 2);
    }

    #[test]
    fn streaming_fold_preserves_facts_and_rejects_late_damage() {
        let temp = TestDirectory::new("stream-fold");
        open(temp.path(), "s", "/workspace", "test", None, "now").unwrap();
        let path = temp.path().join("sessions/s/events.jsonl");
        let origin = fs::read(&path).unwrap();
        let rules = crate::derive::load_rules(&json!({"rules":[]})).unwrap();
        for raw in [
            b"broken\n{\"kind\":\"tool\",\"files\":[\"a\"]}\n".as_slice(),
            b"{\"kind\":\"tool\",\"save\":true}\n{\"kind\":\"ended\"}",
            b"{}\nnull\n",
            b"{\"kind\":\"tool\"}\n\xff\n",
        ] {
            let mut source = origin.clone();
            source.extend_from_slice(raw);
            fs::write(&path, &source).unwrap();
            let batch = read(temp.path(), "s")
                .and_then(|source| crate::derive::derive(&source, &rules, None));
            let stream = fold_file(temp.path(), "s", "/workspace", &rules);
            assert_eq!(batch.is_ok(), stream.is_ok());
            if let (Ok(batch), Ok(stream)) = (batch, stream) {
                assert_eq!(batch, stream);
            }
            assert_eq!(fs::read(&path).unwrap(), source);
        }
        assert!(fold_file(temp.path(), "s", "/other", &rules).is_err());
    }

    #[test]
    fn admission_matches_full_reader_without_truncating_history() {
        let temp = TestDirectory::new("admission-parity");
        open(temp.path(), "s", "/workspace", "test", None, "now").unwrap();
        let path = temp.path().join("sessions/s/events.jsonl");
        let long = format!("{{\"tail\":\"{}\"}}\n", "界".repeat(100_000));
        for bytes in [
            b"".to_vec(),
            b"broken\n\r\n{".to_vec(),
            b"broken\nnull\n{\"kind\":\"recovered\"}\n".to_vec(),
            b"7\n[]\n{}\n".to_vec(),
            b"{\"kind\":\"start\"}\r\nbad\r\n{\"last\":true}".to_vec(),
            long.into_bytes(),
            b"{}\n\xff\n".to_vec(),
            b"{}\n\xe7\x95".to_vec(),
        ] {
            fs::write(&path, &bytes).unwrap();
            let full = read(temp.path(), "s");
            let admission = read_admission(temp.path(), "s");
            assert_eq!(full.is_ok(), admission.is_ok());
            if let (Ok(full), Ok(Some(admission))) = (full, admission) {
                assert_eq!(Value::Object(admission.meta), full["meta"]);
                assert_eq!(
                    admission.first_event.as_ref(),
                    full["events"].as_array().unwrap().first()
                );
            }
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
        assert!(read_admission(temp.path(), "missing").unwrap().is_none());
    }

    #[test]
    fn admission_propagates_late_io_error_after_valid_first_event() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("injected late read error"))
            }
        }
        let reader = std::io::Cursor::new(b"{}\n").chain(Broken);
        assert!(first_event_checked(BufReader::new(reader))
            .unwrap_err()
            .to_string()
            .contains("injected late read error"));
    }

    #[test]
    fn task6_admission_growth_observation_is_not_an_incremental_gate() {
        use std::cell::Cell;
        struct Counted<'a> {
            source: std::io::Cursor<Vec<u8>>,
            bytes: &'a Cell<usize>,
        }
        impl Read for Counted<'_> {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                let count = self.source.read(buffer)?;
                self.bytes.set(self.bytes.get() + count);
                Ok(count)
            }
        }
        let delta = b"{\"kind\":\"tool\",\"new\":true}\n";
        let mut previous = None;
        for history_events in [16, 128, 1024] {
            let mut raw = b"{\"kind\":\"start\"}\n".to_vec();
            for _ in 0..history_events {
                raw.extend_from_slice(b"{\"kind\":\"tool\",\"old\":true}\n");
            }
            raw.extend_from_slice(delta);
            let bytes = Cell::new(0);
            let first = first_event_checked(BufReader::new(Counted {
                source: std::io::Cursor::new(raw),
                bytes: &bytes,
            }))
            .unwrap();
            assert_eq!(first, Some(json!({"kind":"start"})));
            assert!(bytes.get() > 0, "observer must see a real read");
            let growth = previous.map(|old| bytes.get() > old);
            eprintln!(
                "task6-admission-observation {}",
                json!({
                    "history_events":history_events, "read_bytes":bytes.get(),
                    "new_event_bytes":delta.len(), "read_growth":growth,
                    "incremental_claim":if growth == Some(true) {"failed"} else {"inconclusive"},
                    "scope":"actual admission reader; not whole CLI or folded-segment implementation"
                })
            );
            previous = Some(bytes.get());
        }
        // This test validates the instrument and reports the current baseline.
        // Its success never means criterion 1 passed. 6c must add the actual
        // incremental bound/equivalence gate without weakening late-error checks.
    }

    #[test]
    #[cfg(unix)]
    fn admission_refuses_event_symlink_and_nonregular_file() {
        use std::os::unix::fs::symlink;
        let temp = TestDirectory::new("admission-symlink");
        open(temp.path(), "s", "/workspace", "test", None, "now").unwrap();
        let path = temp.path().join("sessions/s/events.jsonl");
        let target = temp.path().join("target");
        fs::write(&target, b"{}\n").unwrap();
        fs::remove_file(&path).unwrap();
        symlink(&target, &path).unwrap();
        assert!(read_admission(temp.path(), "s").is_err());
        assert_eq!(fs::read(&target).unwrap(), b"{}\n");
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(read_admission(temp.path(), "s").is_err());
    }

    #[test]
    fn missed_start_recovery_is_explicit_and_never_overwrites_history() {
        let temp = TestDirectory::new("recover");
        recover(
            temp.path(),
            "s",
            "/workspace/one",
            "claude-code",
            "post-tool",
            "2026-09-20T00:00:01Z",
        )
        .unwrap();
        let recovered = read(temp.path(), "s").unwrap();
        assert_eq!(recovered["meta"]["source"], "recovered:post-tool");
        assert_eq!(recovered["meta"]["recovered_origin"], "post-tool");
        assert_eq!(recovered["meta"]["recovered_at"], "2026-09-20T00:00:01Z");
        assert!(recovered["meta"].get("started").is_none());
        assert_eq!(recovered["events"][0]["kind"], "recovered");
        assert_eq!(recovered["events"][0]["origin"], "post-tool");
        assert!(recovered["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|event| event["kind"] != "start"));

        let metadata = fs::read(temp.path().join("sessions/s/meta.json")).unwrap();
        let events = fs::read(temp.path().join("sessions/s/events.jsonl")).unwrap();
        recover(
            temp.path(),
            "s",
            "/workspace/one",
            "claude-code",
            "stop",
            "2026-09-20T00:00:02Z",
        )
        .unwrap();
        assert_eq!(
            fs::read(temp.path().join("sessions/s/meta.json")).unwrap(),
            metadata
        );
        assert_eq!(
            fs::read(temp.path().join("sessions/s/events.jsonl")).unwrap(),
            events
        );
    }

    #[test]
    fn first_open_reentry_record_and_end_match_normal_python_semantics() {
        let temp = TestDirectory::new("lifecycle");
        let opened = open(
            temp.path(),
            "s/1",
            "/workspace/one",
            "codex",
            None,
            "2026-09-20T00:00:00Z",
        )
        .unwrap();
        assert_eq!(
            opened,
            Value::String(temp.path().join("sessions/s_1").to_str().unwrap().into())
        );
        assert_eq!(meta(temp.path(), "s_1")["events"], 0);

        assert_eq!(
            record(
                temp.path(),
                "s/1",
                &json!({"kind": "tool", "ts": null}),
                "2026-09-20T00:00:01Z"
            )
            .unwrap(),
            Value::Bool(true)
        );
        assert_eq!(meta(temp.path(), "s_1")["events"], 1);

        assert_eq!(
            end(temp.path(), "s/1", "compacted", "2026-09-20T00:00:02Z").unwrap(),
            Value::Bool(true)
        );
        assert_eq!(
            end(temp.path(), "s/1", "compacted", "2026-09-20T00:00:03Z").unwrap(),
            Value::Bool(true)
        );

        open(
            temp.path(),
            "s/1",
            "/workspace/two",
            "other-host",
            Some("resume"),
            "2026-09-20T00:00:04Z",
        )
        .unwrap();
        let meta = meta(temp.path(), "s_1");
        assert_eq!(meta["workspace"], "/workspace/one");
        assert_eq!(meta["events"], 2);
        assert!(meta.get("ended").is_none());
        assert!(meta.get("end_kind").is_none());

        let session = read(temp.path(), "s/1").unwrap();
        let events = session["events"].as_array().unwrap();
        assert_eq!(events.len(), 4);
        assert!(events[1]["ts"].is_null(), "setdefault preserves null");
        assert_eq!(events[3]["note"], "different workspace");
        assert_eq!(
            events
                .iter()
                .filter(|event| event["kind"] == "ended")
                .count(),
            1,
            "matching end is idempotent"
        );
    }

    #[test]
    fn declared_coverage_ignores_foreign_locks_and_leaves_a_held_own_session_unconfirmed() {
        let temp = TestDirectory::new("declared-coverage-lock-scope");
        let p = fs::canonicalize(temp.path()).unwrap();
        let ws = p.to_str().unwrap();
        open(&p, "foreign", "/another-workspace", "test", None, "one").unwrap();
        let foreign = p.join("sessions/foreign");
        let original = fs::read(foreign.join("events.jsonl")).unwrap();
        let _foreign_lock = acquire_session_lock(&foreign).unwrap();
        assert!(capture_declared(&p, &p).unwrap().is_none());

        open(&p, "current", ws, "test", None, "two").unwrap();
        let current = p.join("sessions/current");
        let before = read_meta(&current).unwrap().unwrap();
        let current_lock = acquire_session_lock(&current).unwrap();
        // Which live session made the save is unknown while one is held: the
        // save is not refused, and it acknowledges no session.
        let held = capture_declared(&p, &p).unwrap();
        assert!(matches!(&held, Some(Declared::Unconfirmed(reason))
            if reason.starts_with(SESSION_LOCK_TIMEOUT) && reason.contains("current")));
        let digest = format!("sha256:{}", "d".repeat(64));
        let mut receipt = json!({"capsule_sha256":digest});
        acknowledge_declared(&p, held, &mut receipt);
        assert_eq!(
            receipt["session_coverage"]["result"], "inconclusive",
            "{receipt}"
        );
        drop(current_lock);
        assert_eq!(read_meta(&current).unwrap().unwrap(), before);
        match capture_declared(&p, &p).unwrap() {
            Some(Declared::Captured(captured)) => assert_eq!(captured.sid, "current"),
            _ => panic!("an unheld own session is captured"),
        }
        assert_eq!(fs::read(foreign.join("events.jsonl")).unwrap(), original);
    }

    #[test]
    fn declared_coverage_does_not_wait_for_another_tasks_sessions() {
        let temp = TestDirectory::new("declared-coverage-other-task");
        let p = fs::canonicalize(temp.path()).unwrap();
        let ws = p.to_str().unwrap();
        let mine = format!("work-{}", "a".repeat(32));
        let theirs = format!("work-{}", "b".repeat(32));
        for (sid, work) in [
            ("mine", &mine),
            ("theirs", &theirs),
            ("theirs-ended", &theirs),
        ] {
            open(&p, sid, ws, "test", None, "one").unwrap();
            record(&p, sid, &json!({"kind":"tool","work_id":work}), "two").unwrap();
        }
        end(&p, "theirs-ended", "stopped", "three").unwrap();
        let _theirs = acquire_session_lock(&p.join("sessions/theirs")).unwrap();
        let _ended = acquire_session_lock(&p.join("sessions/theirs-ended")).unwrap();
        let began = std::time::Instant::now();
        let declared = capture_declared_for_work(&p, &p, Selection::Work(&mine)).unwrap();
        assert!(began.elapsed() < SESSION_LOCK_WAIT, "{:?}", began.elapsed());
        match declared {
            Some(Declared::Captured(captured)) => assert_eq!(captured.sid, "mine"),
            _ => panic!("the save's own session is captured past another task's"),
        }
    }

    #[test]
    fn a_held_session_that_may_become_this_tasks_leaves_coverage_unconfirmed() {
        // Ended (a reopen may be under way) or without task facts yet (its
        // first event may be under way): either could make the live session
        // ambiguous, so neither is passed over without its lock.
        let mine = format!("work-{}", "a".repeat(32));
        for (case, prepare) in [("ended", true), ("no-facts", false)] {
            let temp = TestDirectory::new(&format!("declared-coverage-{case}"));
            let p = fs::canonicalize(temp.path()).unwrap();
            let ws = p.to_str().unwrap();
            open(&p, "live", ws, "test", None, "one").unwrap();
            record(&p, "live", &json!({"kind":"tool","work_id":mine}), "two").unwrap();
            open(&p, "other", ws, "test", None, "one").unwrap();
            if prepare {
                record(&p, "other", &json!({"kind":"tool","work_id":mine}), "two").unwrap();
                end(&p, "other", "killed", "three").unwrap();
            }
            let _held = acquire_session_lock(&p.join("sessions/other")).unwrap();
            let declared = capture_declared_for_work(&p, &p, Selection::Work(&mine)).unwrap();
            assert!(
                matches!(&declared, Some(Declared::Unconfirmed(reason)) if reason.contains("other")),
                "{case}: the live session is not acknowledged while the other is held"
            );
        }
    }

    #[test]
    fn a_session_unreadable_without_its_lock_is_rechecked_under_it() {
        let mine = format!("work-{}", "a".repeat(32));
        let theirs = format!("work-{}", "b".repeat(32));
        let temp = TestDirectory::new("declared-coverage-unreadable");
        let p = fs::canonicalize(temp.path()).unwrap();
        let ws = p.to_str().unwrap();
        for (sid, work) in [("live", &mine), ("theirs", &theirs), ("other", &mine)] {
            open(&p, sid, ws, "test", None, "one").unwrap();
            record(&p, sid, &json!({"kind":"tool","work_id":work}), "two").unwrap();
        }
        // Passed over without its lock, another task's session is only read:
        // its metadata is not rebuilt behind its writer's back.
        let their_meta = p.join("sessions/theirs/meta.json");
        fs::remove_file(&their_meta).unwrap();
        let other = p.join("sessions/other");
        fs::write(other.join("meta.json"), "{").unwrap();
        let index = p.join("sessions/.active-index");
        for rebuilt in [false, true] {
            if rebuilt {
                // No snapshot and no dirty hints: the index classifies every
                // session from its metadata, the unreadable one included.
                fs::remove_file(index.join("candidates.json")).unwrap();
                for hint in fs::read_dir(index.join("dirty")).unwrap() {
                    fs::remove_file(hint.unwrap().path()).unwrap();
                }
            }
            let _theirs = acquire_session_lock(&p.join("sessions/theirs")).unwrap();
            let _other = acquire_session_lock(&other).unwrap();
            let declared = capture_declared_for_work(&p, &p, Selection::Work(&mine)).unwrap();
            assert!(
                matches!(&declared, Some(Declared::Unconfirmed(reason)) if reason.contains("other")),
                "rebuilt={rebuilt}: an unreadable held session leaves coverage unconfirmed"
            );
            assert!(!their_meta.exists(), "no unlocked metadata write");
        }
        let error = capture_declared_for_work(&p, &p, Selection::Work(&mine))
            .err()
            .expect("damage read under the lock still refuses");
        assert!(!error.contains(SESSION_LOCK_TIMEOUT), "{error}");
    }

    #[test]
    fn session_lock_waits_briefly_for_a_sibling_writer_then_refuses() {
        let temp = TestDirectory::new("lock-wait");
        let dir = temp.path().join("sessions/s");
        fs::create_dir_all(&dir).unwrap();
        // A holder that releases within the budget: the second writer waits and succeeds.
        let held = acquire_session_lock(&dir).unwrap();
        let d = dir.clone();
        let waiter = std::thread::spawn(move || {
            let t = std::time::Instant::now();
            (acquire_session_lock(&d).map(|_| ()), t.elapsed())
        });
        std::thread::sleep(std::time::Duration::from_millis(15));
        drop(held);
        let (result, waited) = waiter.join().unwrap();
        assert!(result.is_ok(), "{result:?}");
        assert!(waited >= std::time::Duration::from_millis(10), "{waited:?}");
        // A holder that outlives the budget: still an explicit refusal, never a second writer.
        let _held = acquire_session_lock(&dir).unwrap();
        let t = std::time::Instant::now();
        let error = acquire_session_lock(&dir)
            .err()
            .expect("contention past the budget refuses");
        assert!(error.contains("cannot lock session"), "{error}");
        assert!(
            t.elapsed() >= SESSION_LOCK_WAIT && t.elapsed() < SESSION_LOCK_WAIT * 4,
            "{:?}",
            t.elapsed()
        );
    }

    #[test]
    fn an_explicit_tasks_fold_progress_survives_a_replaced_source_file() {
        let temp = TestDirectory::new("work-coverage-proof");
        let p = fs::canonicalize(temp.path()).unwrap();
        let ws = p.to_str().unwrap();
        let id = format!("work-{}", "a".repeat(32));
        let work = Selection::parse(Some(&id)).unwrap();
        open(&p, "s", ws, "codex", None, "one").unwrap();
        record(
            &p,
            "s",
            &json!({"kind":"tool","files":["a"],"work_id":id}),
            "two",
        )
        .unwrap();
        let dir = p.join("sessions/s");
        let path = dir.join("events.jsonl");
        let source = journal::validate(&dir, false).unwrap();
        let digest = format!("sha256:{}", "c".repeat(64));
        work_coverage(&dir, work, &source, Some((source.length, Some(&digest)))).unwrap();
        let covered = source.length;
        assert_eq!(
            work_coverage(&dir, work, &source, None).unwrap(),
            Some(covered)
        );
        let replace = |bytes: &[u8]| {
            fs::rename(&path, dir.join("events.jsonl.before")).unwrap();
            fs::write(&path, bytes).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            fs::remove_file(dir.join("events.jsonl.before")).unwrap();
        };
        let cache = || {
            read_cache(&dir.join(format!(".file-fold-v1-{id}/coverage.json")))
                .unwrap()
                .unwrap()
        };
        let original = fs::read(&path).unwrap();

        // The same file validated anew (an audit): the same stamp, another
        // generation. The progress of the old generation does not carry over.
        let audited = journal::validate(&dir, true).unwrap();
        assert_ne!(audited.generation, source.generation);
        assert_eq!(audited.stamp, source.stamp);
        assert_eq!(work_coverage(&dir, work, &audited, None).unwrap(), None);
        work_coverage(&dir, work, &audited, Some((audited.length, Some(&digest)))).unwrap();
        let source = audited;

        // Another file with the same bytes: a new generation, the same progress.
        replace(&original);
        let moved = journal::validate(&dir, false).unwrap();
        assert_ne!(moved.generation, source.generation);
        assert_eq!(
            work_coverage(&dir, work, &moved, None).unwrap(),
            Some(covered)
        );
        // It was stored for the new generation and stamp: the next read is direct.
        assert_eq!(cache()["generation"], json!(moved.generation));
        assert_eq!(cache()["_cord_coverage_stamp"], moved.stamp);
        assert_eq!(
            work_coverage(&dir, work, &moved, None).unwrap(),
            Some(covered)
        );

        // The same file rewritten in place: a new generation, no progress.
        fs::write(&path, &original).unwrap();
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(
                fs::FileTimes::new()
                    .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1)),
            )
            .unwrap();
        let in_place = journal::validate(&dir, false).unwrap();
        assert_ne!(in_place.generation, moved.generation);
        assert_eq!(in_place.stamp[1], moved.stamp[1], "the same inode");
        assert_eq!(work_coverage(&dir, work, &in_place, None).unwrap(), None);

        // Published again, then another file whose covered prefix differs.
        work_coverage(
            &dir,
            work,
            &in_place,
            Some((in_place.length, Some(&digest))),
        )
        .unwrap();
        let mut changed = original.clone();
        let at = changed.iter().rposition(|b| *b == b'a').unwrap();
        changed[at] = b'b';
        replace(&changed);
        let other = journal::validate(&dir, false).unwrap();
        assert_eq!(work_coverage(&dir, work, &other, None).unwrap(), None);
        // Another task's id never reads this task's progress.
        let stranger = format!("work-{}", "b".repeat(32));
        assert_eq!(
            work_coverage(
                &dir,
                Selection::parse(Some(&stranger)).unwrap(),
                &other,
                None
            )
            .unwrap(),
            None
        );
    }

    #[test]
    fn a_session_that_cannot_be_restamped_does_not_fail_the_save() {
        let temp = TestDirectory::new("restamp-best-effort");
        let p = fs::canonicalize(temp.path()).unwrap();
        let ws = p.to_str().unwrap();
        open(&p, "s", ws, "codex", None, "one").unwrap();
        record(&p, "s", &json!({"kind":"tool","files":["a"]}), "two").unwrap();
        let capture = capture_declared(&p, &p).unwrap();
        let digest = format!("sha256:{}", "c".repeat(64));
        let mut receipt = json!({"capsule_sha256":digest});
        acknowledge_declared(&p, capture, &mut receipt);
        let dir = p.join("sessions/s");
        let covered = read_meta(&dir).unwrap().unwrap()["_cord_folded_bytes"].clone();
        assert!(covered.as_u64().is_some_and(|n| n > 0));
        // The source becomes another file with the same bytes (a copied store).
        let source = dir.join("events.jsonl");
        let bytes = fs::read(&source).unwrap();
        fs::rename(&source, dir.join("events.jsonl.before")).unwrap();
        fs::write(&source, &bytes).unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o600)).unwrap();
        fs::remove_file(dir.join("events.jsonl.before")).unwrap();
        let meta = read_meta(&dir).unwrap().unwrap();
        assert_eq!(meta["_cord_folded_bytes"], covered);
        assert!(coverage::stale_on_disk(&dir, &meta));
        // Its directory cannot be written: the save goes on, nothing is stored.
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
        let outcome = capture_declared(&p, &p);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        outcome.unwrap();
        assert!(coverage::stale_on_disk(
            &dir,
            &read_meta(&dir).unwrap().unwrap()
        ));
        // Writable again: the next save stores the current stamp.
        capture_declared(&p, &p).unwrap();
        let meta = read_meta(&dir).unwrap().unwrap();
        assert_eq!(meta["_cord_folded_bytes"], covered);
        assert!(!coverage::stale_on_disk(&dir, &meta));
    }

    /// The source file keeps its identity and bytes; only its stamp changes
    /// (a tool that touched it, or an append whose metadata was never stored).
    fn touch_in_place(directory: &Path) {
        let file = OpenOptions::new()
            .append(true)
            .open(directory.join("events.jsonl"))
            .unwrap();
        file.set_times(
            fs::FileTimes::new()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(7)),
        )
        .unwrap();
    }

    fn stored_meta(directory: &Path) -> Value {
        serde_json::from_slice(&fs::read(directory.join("meta.json")).unwrap()).unwrap()
    }

    #[test]
    fn coverage_dropped_by_a_change_in_place_is_stored_as_dropped() {
        let temp = TestDirectory::new("coverage-dropped-in-place");
        let p = fs::canonicalize(temp.path()).unwrap();
        let ws = p.to_str().unwrap();
        open(&p, "s", ws, "codex", None, "one").unwrap();
        record(&p, "s", &json!({"kind":"tool","files":["a"]}), "two").unwrap();
        let digest = format!("sha256:{}", "c".repeat(64));
        let mut receipt = json!({"capsule_sha256":digest});
        acknowledge_declared(&p, capture_declared(&p, &p).unwrap(), &mut receipt);
        let dir = p.join("sessions/s");
        assert!(stored_meta(&dir).get("_cord_folded_bytes").is_some());
        let before = journal::validate(&dir, false).unwrap().generation;

        touch_in_place(&dir);
        // A read that holds no lock drops the coverage for itself only.
        assert!(!read_meta(&dir)
            .unwrap()
            .unwrap()
            .contains_key("_cord_folded_bytes"));
        assert!(stored_meta(&dir).get("_cord_folded_bytes").is_some());

        // The save's locked read stores it as dropped: from here the source is
        // one generation, and the save's own acknowledgement belongs to it.
        let (capture, counters) = crate::timing::counted(|| capture_declared(&p, &p).unwrap());
        assert_eq!(counters["session.coverage_settled"], 1, "{counters}");
        assert!(stored_meta(&dir).get("_cord_folded_bytes").is_none());
        let settled = journal::validate(&dir, false).unwrap().generation;
        assert_ne!(settled, before);
        let mut receipt = json!({"capsule_sha256":digest});
        acknowledge_declared(&p, capture, &mut receipt);
        assert!(receipt.get("session_coverage").is_none(), "{receipt}");
        assert!(stored_meta(&dir)["_cord_folded_bytes"]
            .as_u64()
            .is_some_and(|n| n > 0));

        // Later reads and saves read no source byte and settle nothing.
        let (_, counters) = crate::timing::counted(|| {
            for _ in 0..3 {
                read_meta(&dir).unwrap().unwrap();
                let capture = capture_declared(&p, &p).unwrap();
                acknowledge_declared(&p, capture, &mut json!({"capsule_sha256":digest}));
            }
        });
        assert!(
            counters.get("session.validation_bytes").is_none(),
            "{counters}"
        );
        assert!(
            counters.get("session.coverage_settled").is_none(),
            "{counters}"
        );
        assert_eq!(journal::validate(&dir, false).unwrap().generation, settled);
    }

    #[test]
    fn every_locked_read_stores_the_coverage_it_settled() {
        let digest = format!("sha256:{}", "c".repeat(64));
        type Entry = fn(&Path, &str);
        let entries: [(&str, Entry); 2] = [
            ("count", |p, ws| {
                file_tool_count(p, "s", ws, &[], "rules").unwrap();
            }),
            ("projection", |p, ws| {
                with_file_projection(p, "s", ws, &[], "rules", |_, _| Ok(json!({}))).unwrap();
            }),
        ];
        for (name, entry) in entries {
            for replaced in [false, true] {
                let temp = TestDirectory::new("coverage-settled-entries");
                let p = fs::canonicalize(temp.path()).unwrap();
                let ws = p.to_str().unwrap();
                open(&p, "s", ws, "codex", None, "one").unwrap();
                record(&p, "s", &json!({"kind":"tool","files":["a"]}), "two").unwrap();
                let mut receipt = json!({"capsule_sha256":digest});
                acknowledge_declared(&p, capture_declared(&p, &p).unwrap(), &mut receipt);
                let dir = p.join("sessions/s");
                let covered = stored_meta(&dir)["_cord_folded_bytes"].clone();
                assert!(covered.as_u64().is_some_and(|n| n > 0));
                if replaced {
                    // Another file with the same bytes: the proof confirms it.
                    let source = dir.join("events.jsonl");
                    let bytes = fs::read(&source).unwrap();
                    fs::rename(&source, dir.join("events.jsonl.before")).unwrap();
                    fs::write(&source, &bytes).unwrap();
                    fs::set_permissions(&source, fs::Permissions::from_mode(0o600)).unwrap();
                    fs::remove_file(dir.join("events.jsonl.before")).unwrap();
                } else {
                    touch_in_place(&dir);
                }
                let ((), counters) = crate::timing::counted(|| entry(&p, ws));
                assert_eq!(
                    counters["session.coverage_settled"], 1,
                    "{name} replaced={replaced} {counters}"
                );
                let meta = read_meta(&dir).unwrap().unwrap();
                assert!(
                    !coverage::stale_on_disk(&dir, &meta),
                    "{name} replaced={replaced}"
                );
                // The index was told: no session is left for it to classify again.
                assert!(
                    active_index::dirty_names(&p).unwrap().is_empty(),
                    "{name} replaced={replaced}"
                );
                if replaced && name == "count" {
                    // Nothing else wrote it: the confirmed coverage itself is stored.
                    assert_eq!(stored_meta(&dir)["_cord_folded_bytes"], covered);
                    assert_eq!(
                        stored_meta(&dir)["_cord_coverage_stamp"],
                        journal::validate(&dir, false).unwrap().stamp
                    );
                }
            }
        }
    }

    #[test]
    fn a_session_of_two_tasks_is_published_once_after_a_change_in_place() {
        let temp = TestDirectory::new("coverage-mixed-session");
        let p = fs::canonicalize(temp.path()).unwrap();
        let ws = p.to_str().unwrap();
        let id = format!("work-{}", "a".repeat(32));
        let work = Selection::parse(Some(&id)).unwrap();
        let digest = format!("sha256:{}", "c".repeat(64));
        open(&p, "s", ws, "codex", None, "one").unwrap();
        record(&p, "s", &json!({"kind":"tool","files":["a"]}), "two").unwrap();
        let mut receipt = json!({"capsule_sha256":digest});
        acknowledge_declared(&p, capture_declared(&p, &p).unwrap(), &mut receipt);
        // Facts of an explicit task follow in the same session, which ends.
        record(
            &p,
            "s",
            &json!({"kind":"tool","files":["b"],"work_id":id}),
            "three",
        )
        .unwrap();
        end(&p, "s", "killed", "four").unwrap();
        let dir = p.join("sessions/s");
        let publish = || {
            with_file_projection_for_work(
                &p,
                "s",
                ws,
                &[],
                "rules",
                |_, _| Ok(json!({"capsule_sha256":digest})),
                work,
                Fold::Always,
            )
            .unwrap();
        };
        let pending = || file_tool_count_for_work(&p, "s", ws, &[], "rules", work).unwrap();
        assert!(pending() > 0);
        publish();
        assert_eq!(pending(), 0);
        // Both kinds of progress are held: the default task's in the
        // metadata, the explicit task's beside it.
        assert!(stored_meta(&dir).get("_cord_folded_bytes").is_some());
        assert!(dir
            .join(format!(".file-fold-v1-{id}/coverage.json"))
            .is_file());

        touch_in_place(&dir);
        // A change in place drops progress, as before: published once more.
        assert!(pending() > 0);
        assert!(stored_meta(&dir).get("_cord_folded_bytes").is_none());
        publish();
        // And only once: every later start finds it published.
        let generation = journal::validate(&dir, false).unwrap().generation;
        let (_, counters) = crate::timing::counted(|| {
            for _ in 0..3 {
                assert_eq!(pending(), 0);
            }
        });
        assert!(
            counters.get("session.validation_bytes").is_none(),
            "{counters}"
        );
        assert_eq!(
            journal::validate(&dir, false).unwrap().generation,
            generation
        );
    }

    #[test]
    fn a_start_stores_dropped_coverage_of_a_session_it_leaves_open() {
        let temp = TestDirectory::new("coverage-sweep-settles");
        let p = fs::canonicalize(temp.path()).unwrap();
        let ws = p.to_str().unwrap();
        let id = format!("work-{}", "a".repeat(32));
        let digest = format!("sha256:{}", "c".repeat(64));
        open(&p, "s", ws, "codex", None, "one").unwrap();
        record(&p, "s", &json!({"kind":"tool","files":["a"]}), "two").unwrap();
        let mut receipt = json!({"capsule_sha256":digest});
        acknowledge_declared(&p, capture_declared(&p, &p).unwrap(), &mut receipt);
        // With facts of two tasks no start ends it and no save covers it.
        record(
            &p,
            "s",
            &json!({"kind":"tool","files":["b"],"work_id":id}),
            "three",
        )
        .unwrap();
        let dir = p.join("sessions/s");
        assert!(stored_meta(&dir).get("_cord_folded_bytes").is_some());
        touch_in_place(&dir);
        let (marked, counters) =
            crate::timing::counted(|| sweep_killed(&p, ws, "other", "four").unwrap());
        assert_eq!(marked, json!([]));
        assert_eq!(counters["session.coverage_settled"], 1, "{counters}");
        assert!(stored_meta(&dir).get("_cord_folded_bytes").is_none());
        assert!(stored_meta(&dir).get("ended").is_none());
        assert!(active_index::dirty_names(&p).unwrap().is_empty());
        assert_eq!(active_index::candidates(&p).unwrap().len(), 1);
        let generation = journal::validate(&dir, false).unwrap().generation;
        let (_, counters) = crate::timing::counted(|| {
            for _ in 0..3 {
                sweep_killed(&p, ws, "other", "five").unwrap();
            }
        });
        assert!(
            counters.get("session.validation_bytes").is_none(),
            "{counters}"
        );
        assert_eq!(
            journal::validate(&dir, false).unwrap().generation,
            generation
        );
    }

    #[test]
    fn a_start_stores_confirmed_coverage_of_a_copied_session_it_leaves_open() {
        let temp = TestDirectory::new("coverage-sweep-restamps");
        let p = fs::canonicalize(temp.path()).unwrap();
        let ws = p.to_str().unwrap();
        let id = format!("work-{}", "a".repeat(32));
        let digest = format!("sha256:{}", "c".repeat(64));
        open(&p, "s", ws, "codex", None, "one").unwrap();
        record(&p, "s", &json!({"kind":"tool","files":["a"]}), "two").unwrap();
        let mut receipt = json!({"capsule_sha256":digest});
        acknowledge_declared(&p, capture_declared(&p, &p).unwrap(), &mut receipt);
        let dir = p.join("sessions/s");
        let covered = stored_meta(&dir)["_cord_folded_bytes"].clone();
        // The source becomes another file with the same bytes (a copied store).
        let source = dir.join("events.jsonl");
        let bytes = fs::read(&source).unwrap();
        fs::rename(&source, dir.join("events.jsonl.before")).unwrap();
        fs::write(&source, &bytes).unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o600)).unwrap();
        fs::remove_file(dir.join("events.jsonl.before")).unwrap();
        // A start for another task leaves the default task's session alone.
        let start = || {
            crate::timing::counted(|| {
                sweep_killed_for_work(&p, ws, "other", "three", Selection::Work(&id)).unwrap()
            })
        };
        let (marked, counters) = start();
        assert_eq!(marked, json!([]));
        assert_eq!(counters["session.coverage_settled"], 1, "{counters}");
        assert_eq!(stored_meta(&dir)["_cord_folded_bytes"], covered);
        assert_eq!(
            stored_meta(&dir)["_cord_coverage_stamp"],
            journal::validate(&dir, false).unwrap().stamp
        );
        assert!(stored_meta(&dir).get("ended").is_none());
        assert!(active_index::dirty_names(&p).unwrap().is_empty());
        let (_, counters) = start();
        assert!(
            counters.get("session.coverage_settled").is_none(),
            "{counters}"
        );
        assert!(
            counters.get("session.coverage_restamps").is_none(),
            "{counters}"
        );
    }

    #[test]
    fn declared_coverage_is_captured_before_save_and_does_not_swallow_later_tools() {
        let temp = TestDirectory::new("declared-coverage");
        let p = fs::canonicalize(temp.path()).unwrap();
        let ws = p.to_str().unwrap();
        open(&p, "s", ws, "codex", None, "one").unwrap();
        record(&p, "s", &json!({"kind":"tool","files":["a"]}), "two").unwrap();
        let capture = capture_declared(&p, &p).unwrap();
        record(&p, "s", &json!({"kind":"tool","files":["later"]}), "three").unwrap();
        let digest = format!("sha256:{}", "c".repeat(64));
        let mut receipt = json!({"capsule_sha256":digest});
        acknowledge_declared(&p, capture, &mut receipt);
        record_with_receipt(
            &p,
            "s",
            &json!({"kind":"tool","save":true}),
            "four",
            Some(&digest),
        )
        .unwrap();
        assert_eq!(file_tool_count(&p, "s", ws, &[], "rules").unwrap(), 3);
        let capture = capture_declared(&p, &p).unwrap();
        acknowledge_declared(&p, capture, &mut receipt);
        record_with_receipt(
            &p,
            "s",
            &json!({"kind":"tool","save":true}),
            "five",
            Some("sha256:wrong"),
        )
        .unwrap();
        assert_eq!(file_tool_count(&p, "s", ws, &[], "rules").unwrap(), 4);
        let capture = capture_declared(&p, &p).unwrap();
        acknowledge_declared(&p, capture, &mut receipt);
        record_with_receipt(
            &p,
            "s",
            &json!({"kind":"tool","save":true}),
            "six",
            Some(&digest),
        )
        .unwrap();
        end(&p, "s", "stopped", "seven").unwrap();
        assert_eq!(file_tool_count(&p, "s", ws, &[], "rules").unwrap(), 0);
        reopen(&p, "s", "eight").unwrap();
        record_with_receipt(
            &p,
            "s",
            &json!({"kind":"tool","save":true}),
            "replayed",
            Some(&digest),
        )
        .unwrap();
        assert!(
            file_tool_count(&p, "s", ws, &[], "rules").unwrap() > 0,
            "a consumed receipt cannot acknowledge another event"
        );
        open(&p, "other", ws, "codex", None, "nine").unwrap();
        assert!(
            capture_declared(&p, &p).unwrap().is_none(),
            "no guessing between agents"
        );
    }

    #[test]
    fn published_coverage_survives_lifecycle_but_not_new_tool_facts() {
        let temp = TestDirectory::new("coverage-lifecycle");
        let p = temp.path();
        open(p, "s", "/one", "codex", None, "one").unwrap();
        record(
            p,
            "s",
            &json!({"kind":"tool","name":"Edit","files":["a"]}),
            "two",
        )
        .unwrap();
        assert_eq!(file_tool_count(p, "s", "/one", &[], "rules").unwrap(), 1);
        assert!(
            with_file_projection(p, "s", "/one", &[], "rules", |_, _| Err(
                "CAS conflict".into()
            ))
            .is_err()
        );
        assert_eq!(file_tool_count(p, "s", "/one", &[], "rules").unwrap(), 1);
        with_file_projection(p, "s", "/one", &[], "rules", |_, _| {
            Ok(json!({"result":"pass"}))
        })
        .unwrap();
        record(p, "s", &json!({"kind":"stop_requested"}), "three").unwrap();
        end(p, "s", "stopped", "four").unwrap();
        assert_eq!(file_tool_count(p, "s", "/one", &[], "rules").unwrap(), 0);
        assert_eq!(sweep_killed(p, "/one", "other", "five").unwrap(), json!([]));
        reopen(p, "s", "six").unwrap();
        record(
            p,
            "s",
            &json!({"kind":"tool","name":"Edit","files":["b"]}),
            "seven",
        )
        .unwrap();
        end(p, "s", "stopped", "eight").unwrap();
        assert_eq!(file_tool_count(p, "s", "/one", &[], "rules").unwrap(), 2);
        assert_eq!(
            sweep_killed(p, "/one", "other", "nine").unwrap(),
            json!(["s"])
        );
    }

    #[test]
    fn sweep_is_workspace_bounded_and_latest_ties_use_sorted_ids() {
        let temp = TestDirectory::new("sweep");
        for sid in ["b", "a"] {
            open(temp.path(), sid, "/one", "codex", None, "same").unwrap();
        }
        open(temp.path(), "c", "/two", "codex", None, "later").unwrap();

        assert_eq!(latest_open(temp.path(), "/one").unwrap(), json!("a"));
        assert_eq!(
            sweep_killed(temp.path(), "/one", "b", "now").unwrap(),
            json!(["a"])
        );
        assert_eq!(meta(temp.path(), "a")["end_kind"], "killed");
        assert!(meta(temp.path(), "b").get("ended").is_none());
        assert!(meta(temp.path(), "c").get("ended").is_none());
        assert_eq!(latest_open(temp.path(), "/one").unwrap(), json!("b"));
    }

    #[test]
    fn latest_open_orders_recovered_sessions_by_recovered_at() {
        let temp = TestDirectory::new("latest-recovered");
        open(
            temp.path(),
            "old",
            "/one",
            "codex",
            None,
            "2026-09-20T00:00:01Z",
        )
        .unwrap();
        recover(
            temp.path(),
            "recovered",
            "/one",
            "codex",
            "post-tool",
            "2026-09-20T00:00:02Z",
        )
        .unwrap();
        assert_eq!(
            latest_open(temp.path(), "/one").unwrap(),
            json!("recovered")
        );
    }

    #[test]
    fn sweep_error_preserves_marked_ids_and_retry_continues() {
        let temp = TestDirectory::new("sweep-partial");
        open(temp.path(), "a-good", "/one", "codex", None, "one").unwrap();
        open(temp.path(), "z-bad", "/one", "codex", None, "two").unwrap();
        // Exercise a partial sweep, not the earlier racy-index rebuild. A
        // rebuild correctly refuses bad metadata before returning candidates.
        std::thread::sleep(std::time::Duration::from_millis(2100));
        latest_open(temp.path(), "/one").unwrap();
        let bad_meta = temp.path().join("sessions/z-bad/meta.json");
        let original = fs::read(&bad_meta).unwrap();
        fs::write(&bad_meta, b"not json").unwrap();

        let error = sweep_killed(temp.path(), "/one", "current", "three").unwrap_err();
        assert_eq!(error.marked, vec!["a-good"]);
        assert!(error.message.contains("invalid session metadata JSON"));
        assert_eq!(meta(temp.path(), "a-good")["end_kind"], "killed");

        fs::write(&bad_meta, original).unwrap();
        let retry = sweep_killed(temp.path(), "/one", "current", "four").unwrap();
        // No publication acknowledged a-good. It remains pending even though
        // its end event committed; retry must not lose that responsibility.
        assert_eq!(retry, json!(["a-good", "z-bad"]));
        let mut union = error.marked;
        union.extend(
            retry
                .as_array()
                .unwrap()
                .iter()
                .map(|sid| sid.as_str().unwrap().to_string()),
        );
        union.sort();
        union.dedup();
        assert_eq!(union, vec!["a-good", "z-bad"]);
    }

    #[test]
    fn a_budgeted_sweep_leaves_a_busy_session_and_reaches_the_rest() {
        let temp = TestDirectory::new("sweep-busy");
        for sid in ["a", "b", "c"] {
            open(temp.path(), sid, "/one", "codex", None, "one").unwrap();
        }
        let budget = RecoveryBudget::new(
            std::time::Instant::now(),
            std::time::Duration::from_secs(60),
            "current",
        );
        let held = try_session_lock(&temp.path().join("sessions/b")).unwrap();
        let swept = sweep_within(
            temp.path(),
            "/one",
            "current",
            "two",
            Selection::Default,
            &budget,
        )
        .unwrap();
        let mut marked = swept.marked.clone();
        marked.sort();
        assert_eq!(marked, vec!["a", "c"]);
        assert_eq!(swept.busy, vec!["b"]);
        assert!(!swept.cut);
        assert!(meta(temp.path(), "b").get("ended").is_none());
        drop(held);
        let later = sweep_within(
            temp.path(),
            "/one",
            "next",
            "three",
            Selection::Default,
            &budget,
        )
        .unwrap();
        assert!(
            later.marked.contains(&"b".to_string()),
            "{:?}",
            later.marked
        );
        assert_eq!(meta(temp.path(), "b")["end_kind"], "killed");
    }

    #[test]
    fn recovery_reads_a_held_session_as_busy_without_waiting() {
        let temp = TestDirectory::new("admission-busy");
        open(temp.path(), "a", "/one", "codex", None, "one").unwrap();
        let held = try_session_lock(&temp.path().join("sessions/a")).unwrap();
        let began = std::time::Instant::now();
        let error = read_admission_now(temp.path(), "a").err().unwrap();
        assert!(is_lock_busy(&error), "{error}");
        assert!(began.elapsed() < SESSION_LOCK_WAIT, "{:?}", began.elapsed());
        drop(held);
        assert!(read_admission_now(temp.path(), "a").unwrap().is_some());
    }

    #[test]
    fn a_spent_budget_leaves_every_session_for_a_later_start() {
        let temp = TestDirectory::new("sweep-spent");
        for sid in ["a", "b"] {
            open(temp.path(), sid, "/one", "codex", None, "one").unwrap();
        }
        let budget = RecoveryBudget::new(
            std::time::Instant::now(),
            std::time::Duration::ZERO,
            "current",
        );
        let swept = sweep_within(
            temp.path(),
            "/one",
            "current",
            "two",
            Selection::Default,
            &budget,
        )
        .unwrap();
        assert!(swept.marked.is_empty());
        assert!(swept.busy.is_empty());
        assert!(swept.cut);
        assert!(meta(temp.path(), "a").get("ended").is_none());
        assert!(meta(temp.path(), "b").get("ended").is_none());
    }

    #[test]
    fn a_budgeted_sweep_goes_on_past_a_session_it_cannot_read() {
        let temp = TestDirectory::new("sweep-past-bad");
        for sid in ["a-bad", "b-good", "c-bad"] {
            open(temp.path(), sid, "/one", "codex", None, sid).unwrap();
        }
        for sid in ["a-bad", "c-bad"] {
            fs::write(
                temp.path().join("sessions").join(sid).join("meta.json"),
                "{",
            )
            .unwrap();
        }
        for key in ["k0", "k1", "k2", "k3", "k4", "k5"] {
            let budget = RecoveryBudget::new(
                std::time::Instant::now(),
                std::time::Duration::from_secs(8),
                key,
            );
            let error = match sweep_within(
                temp.path(),
                "/one",
                "current",
                "two",
                Selection::Default,
                &budget,
            ) {
                Err(error) => error,
                Ok(_) => panic!("unreadable sessions are reported"),
            };
            assert_eq!(error.marked, vec!["b-good".to_string()], "{key}");
        }
        let held = try_session_lock(&temp.path().join("sessions/b-good")).unwrap();
        let budget = RecoveryBudget::new(
            std::time::Instant::now(),
            std::time::Duration::from_secs(8),
            "k0",
        );
        let error = match sweep_within(
            temp.path(),
            "/one",
            "current",
            "two",
            Selection::Default,
            &budget,
        ) {
            Err(error) => error,
            Ok(_) => panic!("unreadable sessions are reported"),
        };
        assert_eq!(error.busy, vec!["b-good".to_string()]);
        assert!(error.marked.is_empty());
        drop(held);
    }

    #[test]
    fn a_sweep_past_its_half_leaves_the_rest_of_the_budget_to_fold() {
        let temp = TestDirectory::new("sweep-half");
        open(temp.path(), "a", "/one", "codex", None, "one").unwrap();
        let budget = RecoveryBudget::new(
            std::time::Instant::now() - std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(8),
            "current",
        );
        let swept = sweep_within(
            temp.path(),
            "/one",
            "current",
            "two",
            Selection::Default,
            &budget,
        )
        .unwrap();
        assert!(swept.cut && swept.marked.is_empty());
        assert!(!budget.spent());
    }

    #[test]
    fn starts_enter_the_candidate_order_at_different_places() {
        let firsts: std::collections::BTreeSet<u32> = (0..16)
            .map(|n| {
                let budget = RecoveryBudget::new(
                    std::time::Instant::now(),
                    std::time::Duration::ZERO,
                    &format!("start-{n}"),
                );
                let mut order = [0u32, 1, 2];
                budget.rotate(&mut order);
                let mut sorted = order;
                sorted.sort();
                assert_eq!(sorted, [0, 1, 2]);
                order[0]
            })
            .collect();
        assert!(firsts.len() > 1, "{firsts:?}");
    }

    #[test]
    fn a_recovery_fold_publishes_once_when_two_starts_counted_it() {
        let temp = TestDirectory::new("fold-if-pending");
        let p = fs::canonicalize(temp.path()).unwrap();
        let ws = p.to_str().unwrap();
        let id = format!("work-{}", "a".repeat(32));
        let work = Selection::parse(Some(&id)).unwrap();
        let digest = format!("sha256:{}", "c".repeat(64));
        open(&p, "s", ws, "codex", None, "one").unwrap();
        record(
            &p,
            "s",
            &json!({"kind":"tool","files":["b"],"work_id":id}),
            "two",
        )
        .unwrap();
        end(&p, "s", "killed", "three").unwrap();
        let published = Cell::new(0);
        let fold = || {
            with_file_projection_for_work(
                &p,
                "s",
                ws,
                &[],
                "rules",
                |_, _| {
                    published.set(published.get() + 1);
                    Ok(json!({"capsule_sha256":digest}))
                },
                work,
                Fold::IfPending,
            )
        };
        // Both starts counted it before either published.
        assert!(file_tool_count_for_work(&p, "s", ws, &[], "rules", work).unwrap() > 0);
        fold().unwrap();
        assert_eq!(fold().unwrap_err(), FOLD_ALREADY_PUBLISHED);
        assert_eq!(published.get(), 1);

        record(
            &p,
            "s",
            &json!({"kind":"tool","files":["c"],"work_id":id}),
            "four",
        )
        .unwrap();
        end(&p, "s", "killed", "five").unwrap();
        let held = try_session_lock(&p.join("sessions/s")).unwrap();
        assert!(is_lock_busy(&fold().unwrap_err()));
        assert!(is_lock_busy(
            &file_tool_count_for_work(&p, "s", ws, &[], "rules", work).unwrap_err()
        ));
        drop(held);
        fold().unwrap();
        assert_eq!(published.get(), 2);
    }

    #[test]
    fn stray_files_do_not_poison_listing_latest_or_sweep() {
        let temp = TestDirectory::new("stray-file");
        open(temp.path(), "old", "/one", "codex", None, "one").unwrap();
        open(temp.path(), "current", "/one", "codex", None, "two").unwrap();
        fs::write(temp.path().join("sessions/.DS_Store"), b"desktop metadata").unwrap();

        assert_eq!(
            sessions_for(temp.path(), "/one")
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(latest_open(temp.path(), "/one").unwrap(), json!("current"));
        assert_eq!(
            sweep_killed(temp.path(), "/one", "current", "three").unwrap(),
            json!(["old"])
        );
        assert_eq!(meta(temp.path(), "old")["end_kind"], "killed");
        assert_eq!(
            fs::read(temp.path().join("sessions/.DS_Store")).unwrap(),
            b"desktop metadata"
        );
    }

    #[test]
    fn missing_is_quiet_but_malformed_metadata_is_an_error() {
        let temp = TestDirectory::new("missing");
        assert_eq!(read(temp.path(), "missing").unwrap(), Value::Null);
        assert_eq!(
            record(temp.path(), "missing", &json!({}), "now").unwrap(),
            json!(false)
        );
        assert_eq!(
            end(temp.path(), "missing", "stopped", "now").unwrap(),
            json!(false)
        );
        assert_eq!(sessions_for(temp.path(), "/one").unwrap(), json!([]));
        assert_eq!(latest_open(temp.path(), "/one").unwrap(), Value::Null);
        assert_eq!(
            sweep_killed(temp.path(), "/one", "current", "now").unwrap(),
            json!([])
        );

        open(temp.path(), "bad", "/one", "codex", None, "now").unwrap();
        fs::write(
            temp.path().join("sessions/bad/meta.json"),
            br#"{"events":"one","workspace":"/one"}"#,
        )
        .unwrap();
        assert!(record(temp.path(), "bad", &json!({"kind": "tool"}), "now").is_err());
        assert!(sessions_for(temp.path(), "/one").is_err());
    }

    #[test]
    fn invalid_jsonl_is_skipped_and_file_failures_are_not_success() {
        let temp = TestDirectory::new("jsonl");
        open(temp.path(), "s", "/one", "codex", None, "one").unwrap();
        let events = temp.path().join("sessions/s/events.jsonl");
        let mut file = OpenOptions::new().append(true).open(&events).unwrap();
        file.write_all(b"not json\n{\"kind\":\"tool\",\"ts\":\"two\"}\n")
            .unwrap();
        let session = read(temp.path(), "s").unwrap();
        assert_eq!(session["events"].as_array().unwrap().len(), 2);

        fs::remove_file(&events).unwrap();
        fs::create_dir(&events).unwrap();
        let metadata_path = temp.path().join("sessions/s/meta.json");
        let metadata_before = fs::read(&metadata_path).unwrap();
        assert!(record(temp.path(), "s", &json!({"kind": "tool"}), "three").is_err());
        assert_eq!(fs::read(&metadata_path).unwrap(), metadata_before);
    }

    #[test]
    fn append_recovers_a_newline_boundary_without_rewriting_a_partial_tail() {
        let temp = TestDirectory::new("partial-tail");
        open(temp.path(), "s", "/one", "codex", None, "one").unwrap();
        let events = temp.path().join("sessions/s/events.jsonl");
        let mut file = OpenOptions::new().append(true).open(&events).unwrap();
        file.write_all(b"{\"partial\":").unwrap();
        drop(file);

        assert_eq!(
            record(
                temp.path(),
                "s",
                &json!({"kind": "tool", "marker": "AFTERN_TORN_TAIL"}),
                "two"
            )
            .unwrap(),
            json!(true)
        );
        let raw = fs::read_to_string(&events).unwrap();
        assert!(raw.contains("{\"partial\":\n"));
        let session = read(temp.path(), "s").unwrap();
        let recovered = session["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|event| event["marker"] == "AFTERN_TORN_TAIL")
            .expect("new event remains independently readable");
        assert_eq!(recovered["ts"], "two");
        assert_eq!(meta(temp.path(), "s")["events"], 1);
    }

    #[cfg(unix)]
    #[test]
    fn private_directories_modes_and_existing_metadata_mode_are_preserved() {
        let temp = TestDirectory::new("permissions");
        open(temp.path(), "s", "/one", "codex", None, "one").unwrap();
        let root = temp.path().join("sessions");
        let directory = root.join("s");
        assert_eq!(
            fs::metadata(&root).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
            0o700
        );

        let metadata = directory.join("meta.json");
        fs::set_permissions(&metadata, fs::Permissions::from_mode(0o640)).unwrap();
        record(temp.path(), "s", &json!({"kind": "tool"}), "two").unwrap();
        assert_eq!(
            fs::metadata(metadata).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }

    #[test]
    fn dot_ids_are_rejected_without_escaping_sessions() {
        let temp = TestDirectory::new("dot");
        assert!(open(temp.path(), ".", "/one", "codex", None, "now").is_err());
        assert!(open(temp.path(), "..", "/one", "codex", None, "now").is_err());
        assert!(!temp.path().join("meta.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_root_id_metadata_and_events_are_rejected() {
        use std::os::unix::fs::symlink;

        let outside = TestDirectory::new("outside");

        let root_case = TestDirectory::new("root-link");
        symlink(outside.path(), root_case.path().join("sessions")).unwrap();
        assert!(read(root_case.path(), "s").is_err());

        let id_case = TestDirectory::new("id-link");
        fs::create_dir(id_case.path().join("sessions")).unwrap();
        symlink(outside.path(), id_case.path().join("sessions/s")).unwrap();
        assert!(read(id_case.path(), "s").is_err());

        let file_case = TestDirectory::new("file-link");
        open(file_case.path(), "s", "/one", "codex", None, "one").unwrap();
        let directory = file_case.path().join("sessions/s");
        fs::remove_file(directory.join("meta.json")).unwrap();
        symlink(
            outside.path().join("meta.json"),
            directory.join("meta.json"),
        )
        .unwrap();
        assert!(read(file_case.path(), "s").is_err());
        fs::remove_file(directory.join("meta.json")).unwrap();
        fs::write(directory.join("meta.json"), "{}").unwrap();
        fs::remove_file(directory.join("events.jsonl")).unwrap();
        symlink(
            outside.path().join("events.jsonl"),
            directory.join("events.jsonl"),
        )
        .unwrap();
        assert!(record(file_case.path(), "s", &json!({"kind": "tool"}), "two").is_err());
    }

    #[test]
    fn a_settlement_display_closes_the_window_an_earlier_proposal_opened() {
        let shown = json!({"kind":"proposal_provided","relation":"r1.1","identity":"sha256:i"});
        let all = |_: &Value| true;
        let open = |events: Vec<Value>| {
            let events: Vec<(u64, Value)> = events
                .into_iter()
                .enumerate()
                .map(|(i, e)| (i as u64 + 1, e))
                .collect();
            provision_in(&events, 99, all, all).and_then(|p| p.relation)
        };
        // Control: a tool result between the display and the approval closes nothing.
        assert_eq!(
            open(vec![shown.clone(), json!({"kind":"tool"})]).as_deref(),
            Some("r1.1")
        );
        for kind in [
            "settlement_provided",
            "settlement_ambiguous",
            "settlement_incomplete",
            "settlement_not_provided",
        ] {
            assert_eq!(
                open(vec![shown.clone(), json!({"kind": kind, "group": "s2.0"})]),
                None,
                "{kind}"
            );
        }
        assert_eq!(
            open(vec![shown.clone(), json!({"kind":"host_notification"})]),
            None
        );
        // A preview alone opens nothing.
        assert_eq!(
            open(vec![
                json!({"kind":"settlement_provided","stage":"preview","group":"s2.0"})
            ]),
            None
        );
        // A marker shown in the same message makes it ambiguous in whatever
        // order the records landed; another message's does not.
        let same = |kind: &str, m: &str| json!({"kind": kind, "message_id": m, "turn_id": "t"});
        let mut later = shown.clone();
        later["message_id"] = json!("m1");
        later["turn_id"] = json!("t");
        let events = vec![
            (1, same("settlement_not_provided", "m1")),
            (2, later.clone()),
        ];
        let p = provision_in(&events, 99, all, all).unwrap();
        assert!(p.ambiguous && p.relation.is_none());
        let events = vec![(1, same("settlement_not_provided", "m0")), (2, later)];
        assert_eq!(
            provision_in(&events, 99, all, all)
                .and_then(|p| p.relation)
                .as_deref(),
            Some("r1.1")
        );
        // A record another task owns does not close this one's window.
        let events = vec![
            (1, shown.clone()),
            (2, json!({"kind":"settlement_provided","foreign":true})),
        ];
        assert!(provision_in(&events, 99, |e| e["foreign"] != true, all).is_some());
    }

    #[test]
    fn a_retired_registration_line_of_the_same_message_keeps_a_proposal_closed() {
        let all = |_: &Value| true;
        let at = |events: Vec<Value>| -> Vec<(u64, Value)> {
            events
                .into_iter()
                .enumerate()
                .map(|(i, e)| (i as u64 + 1, e))
                .collect()
        };
        let retired = |m: Value| json!({"kind":"registration_decision_withheld","reason":"retired","message_id":m,"turn_id":"t"});
        let proposal = |m: Value| json!({"kind":"proposal_provided","relation":"r1.1","identity":"sha256:i","message_id":m,"turn_id":"t"});
        // Unnamed parts of one stretch cannot be told apart, in either order.
        for events in [
            vec![retired(Value::Null), proposal(Value::Null)],
            vec![proposal(Value::Null), retired(Value::Null)],
            vec![retired(json!("m1")), proposal(json!("m1"))],
        ] {
            let p = provision_in(&at(events.clone()), 99, all, all).unwrap();
            assert!(p.ambiguous && p.relation.is_none(), "{events:?}");
        }
        // Two named messages, or an instruction between them, stay apart.
        for events in [
            vec![retired(json!("m1")), proposal(json!("m2"))],
            vec![
                retired(Value::Null),
                json!({"kind":"prompt"}),
                proposal(Value::Null),
            ],
        ] {
            assert_eq!(
                provision_in(&at(events.clone()), 99, all, all)
                    .and_then(|p| p.relation)
                    .as_deref(),
                Some("r1.1"),
                "{events:?}"
            );
        }
    }

    #[test]
    fn only_a_group_shown_for_consent_can_be_agreed_to() {
        let all = |_: &Value| true;
        let at = |events: Vec<Value>| -> Vec<(u64, Value)> {
            events
                .into_iter()
                .enumerate()
                .map(|(i, e)| (i as u64 + 1, e))
                .collect()
        };
        let instance = json!({"revision": 2, "index": 0});
        let shown = |m: &str, stage: &str, rule: &str| {
            json!({"kind":"settlement_provided","stage":stage,"rule":rule,
            "instance":instance,"identity":"sha256:g","message_id":m,"turn_id":"t"})
        };
        let consent = |m: &str| shown(m, "consent", crate::task_structure::SETTLE_RULE);
        let natural = |events: Vec<Value>| settlement_in(&at(events), 99, all, all);
        let exact =
            |events: Vec<Value>| settlement_shown_in(&at(events), 99, &instance, "sha256:g", all);

        // Shown for consent and nothing since: both anchors hold.
        let p = natural(vec![consent("m1")]).unwrap();
        assert!(!p.ambiguous);
        assert_eq!(p.instance.as_ref(), Some(&instance));
        assert_eq!(p.identity.as_deref(), Some("sha256:g"));
        assert!(exact(vec![consent("m1")]));

        // A message between the display and the approval closes the natural
        // window (the exact command still holds). The same group shown again
        // in a new message opens it again: this is the way forward the
        // refusal names to the agent.
        let said = json!({"kind":"prompt","text":"one more thing"});
        assert!(natural(vec![consent("m1"), said.clone()]).is_none());
        assert!(exact(vec![consent("m1"), said.clone()]));
        let p = natural(vec![consent("m1"), said, consent("m2")]).unwrap();
        assert!(!p.ambiguous);
        assert_eq!(p.identity.as_deref(), Some("sha256:g"));

        // What the earlier version recorded as a preview is no anchor, under
        // either stage name or digest domain: nothing shown or said during a
        // preview is agreed to after an upgrade.
        for preview in [
            shown("m1", "preview", crate::task_structure::SETTLE_PREVIEW_RULE),
            shown("m1", "consent", crate::task_structure::SETTLE_PREVIEW_RULE),
            shown("m1", "preview", crate::task_structure::SETTLE_RULE),
        ] {
            assert!(natural(vec![preview.clone()]).is_none());
            assert!(!exact(vec![preview.clone()]));
            // And shown after a consent display, it closes that window.
            assert!(natural(vec![consent("m0"), preview]).is_none());
        }

        // Anything displayed, said or notified in between closes the natural
        // window; the exact command still has its anchor.
        for between in [
            json!({"kind":"prompt"}),
            json!({"kind":"host_notification"}),
            json!({"kind":"proposal_provided","relation":"r1.6","message_id":"m2","turn_id":"t"}),
            json!({"kind":"settlement_not_provided","group":"s9.0","message_id":"m2","turn_id":"t"}),
            json!({"kind":"display_unbound"}),
        ] {
            assert!(
                natural(vec![consent("m1"), between.clone()]).is_none(),
                "{between}"
            );
            assert!(exact(vec![consent("m1"), between]));
        }
        // A tool result closes nothing.
        assert!(natural(vec![consent("m1"), json!({"kind":"tool"})]).is_some());

        // Another marker in the same message, before or after: ambiguous for
        // the approval and no anchor for the command.
        let beside =
            json!({"kind":"proposal_provided","relation":"r1.6","message_id":"m1","turn_id":"t"});
        let before = natural(vec![beside.clone(), consent("m1")]).unwrap();
        assert!(before.ambiguous && before.identity.is_none() && before.instance.is_none());
        assert!(!exact(vec![beside.clone(), consent("m1")]));
        assert!(!exact(vec![consent("m1"), beside]));
        // The same group shown again in its message is not a marker beside it.
        assert!(natural(vec![consent("m1"), consent("m1")]).is_some_and(|p| !p.ambiguous));
        // Another group's display, or another task's, is not this anchor.
        let mut other = consent("m1");
        other["identity"] = json!("sha256:other");
        assert!(!exact(vec![other]));
        assert!(settlement_in(&at(vec![consent("m1")]), 99, |_| false, all).is_none());
    }

    #[test]
    fn a_display_that_cannot_be_told_apart_from_a_settlement_marker_opens_nothing() {
        let all = |_: &Value| true;
        let at = |events: Vec<Value>| -> Vec<(u64, Value)> {
            events
                .into_iter()
                .enumerate()
                .map(|(i, e)| (i as u64 + 1, e))
                .collect()
        };
        let proposal = |m: Value| json!({"kind":"proposal_provided","relation":"r1.1","identity":"sha256:i","message_id":m,"turn_id":"t"});
        let refused = |m: Value| json!({"kind":"settlement_not_provided","group":"s9.0","message_id":m,"turn_id":"t"});
        // Neither callback named its message, or only one did: the marker of
        // that turn may be in the proposal's own message, in either order.
        for (first, second) in [
            (refused(Value::Null), proposal(Value::Null)),
            (refused(json!("m0")), proposal(Value::Null)),
            (refused(Value::Null), proposal(json!("m1"))),
        ] {
            let p = provision_in(&at(vec![first, second]), 99, all, all).unwrap();
            assert!(p.ambiguous && p.relation.is_none());
        }
        // Control: two messages that each say which they are stay apart.
        let events = at(vec![refused(json!("m0")), proposal(json!("m1"))]);
        assert_eq!(
            provision_in(&events, 99, all, all)
                .and_then(|p| p.relation)
                .as_deref(),
            Some("r1.1")
        );
        // Control: a marker of another turn, or one before the instruction
        // this proposal answers, is not beside it.
        let mut other_turn = refused(Value::Null);
        other_turn["turn_id"] = json!("earlier");
        let events = at(vec![other_turn, proposal(Value::Null)]);
        assert!(provision_in(&events, 99, all, all).is_some_and(|p| !p.ambiguous));
        let events = at(vec![
            refused(Value::Null),
            json!({"kind":"prompt"}),
            proposal(Value::Null),
        ]);
        assert!(provision_in(&events, 99, all, all).is_some_and(|p| !p.ambiguous));

        // A turn id that one of the two lacks does not split a message: not
        // one both callbacks name, and not one neither names.
        let turnless = |mut e: Value| {
            e.as_object_mut().unwrap().remove("turn_id");
            e
        };
        for (first, second) in [
            (refused(json!("m1")), turnless(proposal(json!("m1")))),
            (turnless(refused(json!("m1"))), proposal(json!("m1"))),
            (refused(Value::Null), turnless(proposal(Value::Null))),
            (turnless(proposal(Value::Null)), refused(Value::Null)),
        ] {
            let p = provision_in(&at(vec![first, second]), 99, all, all);
            assert!(p.is_none_or(|p| p.ambiguous && p.relation.is_none()));
        }
        // Control: a host notification ends the stretch as an instruction does.
        let events = at(vec![
            refused(Value::Null),
            json!({"kind":"host_notification"}),
            proposal(Value::Null),
        ]);
        assert!(provision_in(&events, 99, all, all).is_some_and(|p| !p.ambiguous));
        assert!(may_share_message(
            &json!({"message_id":"m","turn_id":"t"}),
            &json!({"message_id":"m"}),
            false
        ));
        assert!(!may_share_message(
            &json!({"message_id":"m","turn_id":"t"}),
            &json!({"message_id":"m","turn_id":"u"}),
            true
        ));

        // A marker displayed while the binding could not be used closes the
        // window of the task the session was bound to, and no other task's.
        let unbound = json!({"kind":"display_unbound","bound_task":"work-a"});
        let events = at(vec![proposal(json!("m1")), unbound.clone()]);
        let here = |e: &Value| e["bound_task"] == "work-a";
        let elsewhere = |e: &Value| e["bound_task"] == "work-b";
        assert!(provision_in(&events, 99, all, here).is_none());
        assert!(provision_in(&events, 99, all, elsewhere).is_some());
        // Shown again afterwards, it can be approved.
        let events = at(vec![proposal(json!("m1")), unbound, proposal(json!("m2"))]);
        assert_eq!(
            provision_in(&events, 99, all, here)
                .and_then(|p| p.relation)
                .as_deref(),
            Some("r1.1")
        );
    }
}
