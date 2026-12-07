//! Rebuildable, bounded projection of a validated file session.
//!
//! The journal is the only fact source. The caller holds the session lock and
//! supplies a validated source generation/length. Snapshot publication follows
//! member publication; member offsets beyond the committed cursor are ignored
//! after a crash. No source record is changed or removed here.

use crate::{derive, work_selection::Selection};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

const REDUCER_VERSION: &str = "file-fold-v1";
const SNAPSHOT: &str = "snapshot.json";
const BATCH_LINES: usize = 256;

#[cfg(test)]
thread_local! {
    static MEMBER_READS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static MEMBER_DIR_SCANS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub(super) struct Projection {
    pub facts: Value,
    pub changed_count: u64,
    // Exact IO accounting for the growth acceptance tests, not a timing proxy.
    #[cfg_attr(not(test), allow(dead_code))]
    pub processed_bytes: u64,
}

#[derive(Clone)]
struct State {
    cache_generation: String,
    source_generation: String,
    rules_digest: String,
    cursor: u64, // Only complete newline-terminated records are committed.
    observed_length: u64,
    tool_calls: u64,
    files: Vec<Value>,
    verifications: Vec<Value>,
    epoch: u64,
    changed_count: u64,
    changed_first: Vec<Value>,
    member_xor: [u8; 32],
    member_stamp: Value,
    member_racy: bool,
    // The final unterminated line is projected but not committed. If it grows,
    // replay starts at cursor. A zero-delta call uses this bounded view.
    tail: Option<(Value, u64)>,
}

impl State {
    fn fresh(source_generation: &str, rules_digest: &str) -> Self {
        Self {
            cache_generation: super::unique_generation(),
            source_generation: source_generation.to_owned(),
            rules_digest: rules_digest.to_owned(),
            cursor: 0,
            observed_length: 0,
            tool_calls: 0,
            files: Vec::new(),
            verifications: Vec::new(),
            epoch: 0,
            changed_count: 0,
            changed_first: Vec::new(),
            member_xor: [0; 32],
            member_stamp: Value::Null,
            member_racy: false,
            tail: None,
        }
    }

    fn facts(&self, meta: &Map<String, Value>) -> Value {
        json!({
            "session_id": meta.get("session_id").cloned().unwrap_or(Value::Null),
            "end_kind": meta.get("end_kind").cloned().unwrap_or(Value::Null),
            "tool_calls": self.tool_calls,
            "files": self.files,
            "verifications": self.verifications,
            "last_verification": self.verifications.last().cloned().unwrap_or(Value::Null),
            "changed_after_last_verification": self.changed_first,
        })
    }

    fn snapshot(&self) -> Value {
        json!({
            "format": REDUCER_VERSION,
            "cache_generation": self.cache_generation,
            "source_generation": self.source_generation,
            "rules_digest": self.rules_digest,
            "cursor": self.cursor,
            "observed_length": self.observed_length,
            "tool_calls": self.tool_calls,
            "files": self.files,
            "verifications": self.verifications,
            "epoch": self.epoch,
            "changed_count": self.changed_count,
            "changed_first": self.changed_first,
            "member_xor": hex(&self.member_xor),
            "member_stamp": self.member_stamp,
            "member_racy": self.member_racy,
            "tail": self.tail.as_ref().map(|(facts, count)| json!({"facts":facts,"changed_count":count})),
        })
    }

    fn from_value(value: &Value) -> Option<Self> {
        let obj = value.as_object()?;
        if obj.get("format")?.as_str()? != REDUCER_VERSION {
            return None;
        }
        let cache_generation = obj.get("cache_generation")?.as_str()?.to_owned();
        if cache_generation.is_empty()
            || !cache_generation
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return None;
        }
        let files = obj.get("files")?.as_array()?.clone();
        let verifications = obj.get("verifications")?.as_array()?.clone();
        let changed_first = obj.get("changed_first")?.as_array()?.clone();
        if files.len() > 6 || verifications.len() > 8 || changed_first.len() > 6 {
            return None;
        }
        let member_xor = unhex(obj.get("member_xor")?.as_str()?)?;
        let epoch = obj.get("epoch")?.as_u64()?;
        let changed_count = obj.get("changed_count")?.as_u64()?;
        if changed_first.len() as u64 > changed_count
            || epoch == 0 && (changed_count != 0 || !verifications.is_empty())
            || epoch > 0 && verifications.is_empty()
        {
            return None;
        }
        let cursor = obj.get("cursor")?.as_u64()?;
        let observed_length = obj.get("observed_length")?.as_u64()?;
        if cursor > observed_length {
            return None;
        }
        let tail = match obj.get("tail")? {
            Value::Null => None,
            value => {
                let tail = value.as_object()?;
                let facts = tail.get("facts")?.clone();
                if !facts.is_object() || facts["verifications"].as_array()?.len() > 8 {
                    return None;
                }
                Some((facts, tail.get("changed_count")?.as_u64()?))
            }
        };
        if (cursor == observed_length) != tail.is_none() {
            return None;
        }
        Some(Self {
            cache_generation,
            source_generation: obj.get("source_generation")?.as_str()?.to_owned(),
            rules_digest: obj.get("rules_digest")?.as_str()?.to_owned(),
            cursor,
            observed_length,
            tool_calls: obj.get("tool_calls")?.as_u64()?,
            files,
            verifications,
            epoch,
            changed_count,
            changed_first,
            member_xor,
            member_stamp: obj.get("member_stamp")?.clone(),
            member_racy: obj.get("member_racy")?.as_bool()?,
            tail,
        })
    }
}

#[derive(Clone)]
struct Pending {
    epoch: u64,
    hash: String,
    path: Value,
    offset: u64,
}

#[cfg(test)]
pub(super) fn project(
    directory: &Path,
    meta: &Map<String, Value>,
    rules: &[derive::Rule],
    rules_digest: &str,
    source: &super::journal::Validated,
) -> Result<Projection, String> {
    project_for_work(
        directory,
        meta,
        rules,
        rules_digest,
        source,
        Selection::Default,
    )
}

pub(super) fn project_for_work(
    directory: &Path,
    meta: &Map<String, Value>,
    rules: &[derive::Rule],
    rules_digest: &str,
    source: &super::journal::Validated,
    work: Selection<'_>,
) -> Result<Projection, String> {
    let name = work
        .id()
        .map(|id| format!(".file-fold-v1-{id}"))
        .unwrap_or_else(|| ".file-fold-v1".into());
    let root = directory.join(name);
    let scoped_rules = format!("{rules_digest}:explicit-work-v1");
    let rules_digest = scoped_rules.as_str();
    super::create_private_directory(&root, "file fold cache")?;
    let snapshot_path = root.join(SNAPSHOT);
    let previous = super::read_cache(&snapshot_path)?
        .as_ref()
        .and_then(State::from_value)
        .filter(|state| {
            state.source_generation == source.generation
                && state.rules_digest == rules_digest
                && state.observed_length <= source.length
        });

    if let Some(mut state) = previous {
        let (current_stamp, current_racy) = observed_member_stamp(&root, &state)?;
        if (current_stamp == state.member_stamp && !state.member_racy && !current_racy)
            || audit_members(&root, &state)?
        {
            let repaired_stamp =
                current_stamp != state.member_stamp || state.member_racy != current_racy;
            state.member_stamp = current_stamp;
            state.member_racy = current_racy;
            if repaired_stamp {
                super::write_cache(&snapshot_path, &state.snapshot())?;
            }
            if let Some(projection) = run(&root, &snapshot_path, state, meta, rules, source, work)?
            {
                return Ok(projection);
            }
        }
    }
    // Cache absence, drift, a damaged snapshot, or damaged membership starts a
    // new cache generation. The previous cache is irrelevant to source truth.
    let state = State::fresh(&source.generation, rules_digest);
    run(&root, &snapshot_path, state, meta, rules, source, work)?
        .ok_or_else(|| "fresh file fold membership is inconsistent".to_owned())
}

fn run(
    root: &Path,
    snapshot_path: &Path,
    mut state: State,
    meta: &Map<String, Value>,
    rules: &[derive::Rule],
    source: &super::journal::Validated,
    work: Selection<'_>,
) -> Result<Option<Projection>, String> {
    if source.length == state.observed_length {
        return Ok(Some(projection(&state, meta, 0)));
    }
    let start = state.cursor;
    let path = root
        .parent()
        .expect("cache has a session parent")
        .join("events.jsonl");
    let mut file = super::open_read_no_follow(&path, "session events")?;
    file.seek(SeekFrom::Start(start))
        .map_err(|error| format!("cannot seek session events {}: {error}", path.display()))?;
    let mut reader = BufReader::new(file.take(source.length - start));
    let mut line = Vec::new();
    let mut pending = Vec::new();
    let mut in_batch = HashSet::new();
    let mut committed_cursor = start;
    let mut batch_lines = 0_usize;
    let mut offset = start;
    let mut tail = None;

    while offset < source.length {
        line.clear();
        let size = reader
            .read_until(b'\n', &mut line)
            .map_err(|error| format!("cannot read session events: {error}"))?;
        if size == 0 {
            return Err("validated session source ended before its length".into());
        }
        let next = offset
            .checked_add(size as u64)
            .ok_or("file fold source offset overflow")?;
        let raw = std::str::from_utf8(&line)
            .map_err(|error| format!("validated session source is not UTF-8: {error}"))?;
        if line.ends_with(b"\n") {
            if let Ok(event) = serde_json::from_str::<Value>(raw) {
                if work.event_matches(&event)
                    && !apply(
                        &mut state,
                        &event,
                        rules,
                        root,
                        offset,
                        committed_cursor,
                        &mut pending,
                        &mut in_batch,
                    )?
                {
                    return Ok(None);
                }
            }
            state.cursor = next;
            batch_lines += 1;
            if batch_lines == BATCH_LINES {
                state.observed_length = state.cursor;
                state.tail = None;
                flush(root, snapshot_path, &mut state, &mut pending, &mut in_batch)?;
                committed_cursor = state.cursor;
                batch_lines = 0;
            }
        } else {
            // The line is visible now, but its effect is not durable until a
            // newline appears. An appended continuation will replay it once.
            let mut view = state.clone();
            let mut view_pending = pending.clone();
            let mut view_batch = in_batch.clone();
            if let Ok(event) = serde_json::from_str::<Value>(raw) {
                if work.event_matches(&event)
                    && !apply(
                        &mut view,
                        &event,
                        rules,
                        root,
                        offset,
                        committed_cursor,
                        &mut view_pending,
                        &mut view_batch,
                    )?
                {
                    return Ok(None);
                }
            }
            tail = Some((view.facts(meta), view.changed_count));
        }
        offset = next;
    }
    if offset != source.length {
        return Err("validated session source length changed during fold".into());
    }
    state.observed_length = source.length;
    state.tail = tail;
    flush(root, snapshot_path, &mut state, &mut pending, &mut in_batch)?;
    Ok(Some(projection(&state, meta, source.length - start)))
}

fn flush(
    root: &Path,
    snapshot_path: &Path,
    state: &mut State,
    pending: &mut Vec<Pending>,
    in_batch: &mut HashSet<String>,
) -> Result<(), String> {
    // Obsolete verification epochs within this batch never need publication.
    for item in pending.drain(..).filter(|item| item.epoch == state.epoch) {
        write_member(root, state, &item)?;
    }
    (state.member_stamp, state.member_racy) = observed_member_stamp(root, state)?;
    super::write_cache(snapshot_path, &state.snapshot())?;
    in_batch.clear();
    Ok(())
}

fn projection(state: &State, meta: &Map<String, Value>, processed_bytes: u64) -> Projection {
    let (mut facts, changed_count) = state
        .tail
        .as_ref()
        .cloned()
        .unwrap_or_else(|| (state.facts(meta), state.changed_count));
    // Metadata may change without a journal delta.
    facts["session_id"] = meta.get("session_id").cloned().unwrap_or(Value::Null);
    facts["end_kind"] = meta.get("end_kind").cloned().unwrap_or(Value::Null);
    Projection {
        facts,
        changed_count,
        processed_bytes,
    }
}

fn apply(
    state: &mut State,
    event: &Value,
    rules: &[derive::Rule],
    root: &Path,
    offset: u64,
    committed_cursor: u64,
    pending: &mut Vec<Pending>,
    in_batch: &mut HashSet<String>,
) -> Result<bool, String> {
    let object = event
        .as_object()
        .ok_or_else(|| "session event must be an object".to_owned())?;
    if object.get("kind").and_then(Value::as_str) != Some("tool") {
        return Ok(true);
    }
    state.tool_calls = state
        .tool_calls
        .checked_add(1)
        .ok_or("file fold tool count overflow")?;
    let files = derive::event_files(object)?;
    for file in files {
        if !state.files.contains(file) && state.files.len() < 6 {
            state.files.push(file.clone());
        }
    }
    let verification = derive::classify(event, rules)?;
    if !verification.is_null() {
        state.epoch = state
            .epoch
            .checked_add(1)
            .ok_or("file fold epoch overflow")?;
        state.verifications.push(verification);
        if state.verifications.len() > 8 {
            state.verifications.remove(0);
        }
        state.changed_count = 0;
        state.changed_first.clear();
        state.member_xor = [0; 32];
        in_batch.clear();
        return Ok(true);
    }
    if state.epoch == 0 {
        return Ok(true);
    }
    for file in files {
        let hash = path_hash(file)?;
        if in_batch.contains(&hash) {
            continue;
        }
        match committed_member(root, state, &hash, file, committed_cursor)? {
            Some(true) => continue,
            Some(false) => {}
            None => return Ok(false),
        }
        state.changed_count = state
            .changed_count
            .checked_add(1)
            .ok_or("file fold changed count overflow")?;
        if state.changed_first.len() < 6 {
            state.changed_first.push(file.clone());
        }
        xor_hash(&mut state.member_xor, &hash)?;
        in_batch.insert(hash.clone());
        pending.push(Pending {
            epoch: state.epoch,
            hash,
            path: file.clone(),
            offset,
        });
    }
    Ok(true)
}

fn member_root(root: &Path, state: &State) -> PathBuf {
    root.join(&state.cache_generation)
        .join(format!("epoch-{:016x}", state.epoch))
}

fn committed_member(
    root: &Path,
    state: &State,
    hash: &str,
    path: &Value,
    cursor: u64,
) -> Result<Option<bool>, String> {
    if !cache_directory(&root.join(&state.cache_generation))?
        || !cache_directory(&member_root(root, state))?
    {
        return Ok(Some(false));
    }
    let marker = member_root(root, state).join(hash);
    #[cfg(test)]
    MEMBER_READS.with(|count| count.set(count.get() + 1));
    let Some(value) = super::read_cache(&marker)? else {
        // A missing key is new only if it truly does not exist. A present but
        // unreadable checksum envelope invalidates this cache generation.
        return match fs::symlink_metadata(&marker) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Some(false)),
            Ok(metadata) if metadata.file_type().is_symlink() => {
                Err("file fold marker must not be a symlink".into())
            }
            Ok(_) => Ok(None),
            Err(error) => Err(format!(
                "cannot inspect file fold member {}: {error}",
                marker.display()
            )),
        };
    };
    let Some(first) = value["first_offset"].as_u64() else {
        return Ok(None);
    };
    if value["path"] != *path || path_hash(&value["path"])? != hash {
        return Ok(None);
    }
    Ok(Some(first < cursor)) // A marker past cursor belongs to an aborted batch.
}

fn write_member(root: &Path, state: &State, item: &Pending) -> Result<(), String> {
    let generation = root.join(&state.cache_generation);
    super::create_private_directory(&generation, "file fold generation")?;
    let epoch = member_root(root, state);
    super::create_private_directory(&epoch, "file fold epoch")?;
    let path = epoch.join(&item.hash);
    super::write_cache(&path, &json!({"path":item.path,"first_offset":item.offset}))
}

// The settled epoch directory stamp makes the normal path O(1) in membership
// size. Recent stamps remain untrusted and may audit on every read until aged.
// Its flat child files each carry a first source offset; only on a changed
// stamp do we enumerate them, excluding markers past the committed cursor.
// Explicit source audit creates a new source generation and rebuilds cache.
// A malicious writer able to forge metadata stamps is outside this private
// cache's threat boundary; a touched marker is checked before it affects count.
fn audit_members(root: &Path, state: &State) -> Result<bool, String> {
    if state.epoch == 0 {
        return Ok(state.changed_count == 0 && state.member_xor == [0; 32]);
    }
    if !cache_directory(&root.join(&state.cache_generation))? {
        return Ok(state.changed_count == 0 && state.member_xor == [0; 32]);
    }
    let directory = member_root(root, state);
    if !cache_directory(&directory)? {
        return Ok(state.changed_count == 0 && state.member_xor == [0; 32]);
    }
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(state.changed_count == 0 && state.member_xor == [0; 32]);
        }
        Err(error) => {
            return Err(format!(
                "cannot audit file fold members {}: {error}",
                directory.display()
            ))
        }
    };
    #[cfg(test)]
    MEMBER_DIR_SCANS.with(|count| count.set(count.get() + 1));
    let mut count = 0_u64;
    let mut fingerprint = [0_u8; 32];
    for entry in entries {
        let entry = entry.map_err(|error| format!("cannot list file fold members: {error}"))?;
        if entry
            .file_type()
            .map_err(|error| error.to_string())?
            .is_symlink()
        {
            return Err("file fold member must not be a symlink".into());
        }
        let hash = entry
            .file_name()
            .into_string()
            .map_err(|_| "non-UTF8 file fold member".to_owned())?;
        if unhex(&hash).is_none() {
            return Ok(false);
        }
        if !entry
            .file_type()
            .map_err(|error| error.to_string())?
            .is_file()
        {
            return Ok(false);
        }
        #[cfg(test)]
        MEMBER_READS.with(|count| count.set(count.get() + 1));
        let Some(value) = super::read_cache(&entry.path())? else {
            return Ok(false);
        };
        if path_hash(&value["path"])? != hash {
            return Ok(false);
        }
        let Some(offset) = value["first_offset"].as_u64() else {
            return Ok(false);
        };
        if offset < state.cursor {
            count = count
                .checked_add(1)
                .ok_or("file fold member count overflow")?;
            xor_hash(&mut fingerprint, &hash)?;
        }
    }
    Ok(count == state.changed_count && fingerprint == state.member_xor)
}

fn cache_directory(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(format!(
            "file fold cache directory must not be a symlink: {}",
            path.display()
        )),
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!(
            "cannot inspect file fold cache {}: {error}",
            path.display()
        )),
    }
}

fn observed_member_stamp(root: &Path, state: &State) -> Result<(Value, bool), String> {
    if state.epoch == 0 {
        return Ok((Value::Null, false));
    }
    let generation = root.join(&state.cache_generation);
    if !cache_directory(&generation)? {
        return Ok((Value::Null, false));
    }
    let epoch = member_root(root, state);
    if !cache_directory(&epoch)? {
        return Ok((Value::Null, false));
    }
    let metadata = fs::symlink_metadata(&epoch)
        .map_err(|error| format!("cannot stat file fold epoch {}: {error}", epoch.display()))?;
    #[cfg(unix)]
    {
        let stamp = json!([
            metadata.dev(),
            metadata.ino(),
            metadata.mtime(),
            metadata.mtime_nsec(),
            metadata.ctime(),
            metadata.ctime_nsec()
        ]);
        let racy = member_stamp_racy(&stamp);
        Ok((stamp, racy))
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        Err("file fold directory stamps require Unix".into())
    }
}

#[cfg(test)]
fn member_stamp(root: &Path, state: &State) -> Result<Value, String> {
    Ok(observed_member_stamp(root, state)?.0)
}

fn member_stamp_racy(stamp: &Value) -> bool {
    let Some(parts) = stamp.as_array() else {
        return false;
    };
    if parts.len() != 6 {
        return true;
    }
    let Some(mtime) = parts[2].as_i64() else {
        return true;
    };
    let Some(mtime_ns) = parts[3].as_i64() else {
        return true;
    };
    let Some(ctime) = parts[4].as_i64() else {
        return true;
    };
    let Some(ctime_ns) = parts[5].as_i64() else {
        return true;
    };
    super::active_index::recent_directory_time(mtime, mtime_ns)
        || super::active_index::recent_directory_time(ctime, ctime_ns)
}

fn path_hash(path: &Value) -> Result<String, String> {
    let raw = serde_json::to_vec(path)
        .map_err(|error| format!("cannot encode file fold path: {error}"))?;
    Ok(hex(&Sha256::digest(raw)))
}

fn xor_hash(target: &mut [u8; 32], hash: &str) -> Result<(), String> {
    let bytes = unhex(hash).ok_or("invalid file fold path hash")?;
    for (left, right) in target.iter_mut().zip(bytes) {
        *left ^= right;
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(DIGITS[(byte >> 4) as usize] as char);
        output.push(DIGITS[(byte & 15) as usize] as char);
    }
    output
}

fn unhex(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 {
        return None;
    }
    let mut result = [0_u8; 32];
    for (index, chunk) in text.as_bytes().chunks_exact(2).enumerate() {
        let part = std::str::from_utf8(chunk).ok()?;
        result[index] = u8::from_str_radix(part, 16).ok()?;
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests::TestDirectory;
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct FutureClock;
    impl FutureClock {
        fn new() -> Self {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            super::super::active_index::set_test_now_ns(Some(
                i128::from(now.as_secs()) * 1_000_000_000
                    + i128::from(now.subsec_nanos())
                    + 10_000_000_000,
            ));
            Self
        }
    }
    impl Drop for FutureClock {
        fn drop(&mut self) {
            super::super::active_index::set_test_now_ns(None);
        }
    }

    fn meta() -> Map<String, Value> {
        json!({"session_id":"fold-test","end_kind":"stop"})
            .as_object()
            .unwrap()
            .clone()
    }

    fn empty_rules() -> Vec<derive::Rule> {
        derive::load_rules(&json!({"rules":[]})).unwrap()
    }

    fn append_managed(directory: &Path, bytes: &[u8], event: &Value) {
        let validated = super::super::journal::validate(directory, false).unwrap();
        let mut file = OpenOptions::new()
            .append(true)
            .open(directory.join("events.jsonl"))
            .unwrap();
        file.write_all(bytes).unwrap();
        super::super::journal::finish_append(directory, validated, event, &file).unwrap();
    }

    fn project_here(directory: &Path, rules: &[derive::Rule], digest: &str) -> Projection {
        let source = super::super::journal::validate(directory, false).unwrap();
        project(directory, &meta(), rules, digest, &source).unwrap()
    }

    fn reset_member_io() {
        MEMBER_READS.with(|count| count.set(0));
        MEMBER_DIR_SCANS.with(|count| count.set(0));
    }

    fn member_io() -> (u64, u64) {
        (
            MEMBER_READS.with(|count| count.get()),
            MEMBER_DIR_SCANS.with(|count| count.get()),
        )
    }

    fn assert_batch_equivalent(directory: &Path, actual: &Projection, rules: &[derive::Rule]) {
        let raw = fs::read_to_string(directory.join("events.jsonl")).unwrap();
        let events: Vec<Value> = raw
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        let batch = derive::derive(&json!({"meta":meta(),"events":events}), rules, None).unwrap();
        let files = batch["files"].as_array().unwrap();
        let verifications = batch["verifications"].as_array().unwrap();
        let changed = batch["changed_after_last_verification"].as_array().unwrap();
        assert_eq!(actual.facts["tool_calls"], batch["tool_calls"]);
        assert_eq!(actual.facts["files"], json!(&files[..files.len().min(6)]));
        assert_eq!(
            actual.facts["verifications"],
            json!(&verifications[verifications.len().saturating_sub(8)..])
        );
        assert_eq!(
            actual.facts["last_verification"],
            batch["last_verification"]
        );
        assert_eq!(
            actual.facts["changed_after_last_verification"],
            json!(&changed[..changed.len().min(6)])
        );
        assert_eq!(actual.changed_count, changed.len() as u64);
        assert!(actual.facts.get("output_tail").is_none());
    }

    #[test]
    fn equivalence_restart_and_zero_delta() {
        let tmp = TestDirectory::new("file-fold-equivalence");
        let dir = tmp.path();
        let records = [
            json!({"kind":"tool","files":["a","b","a"],"output_tail":"unretained"}),
            json!({"kind":"tool","command":"test","exit_code":0,"verified_by":"cord","tier":"unit","output_tail":"pass"}),
            json!({"kind":"tool","files":["b","c","c"]}),
            json!({"kind":"tool","files":["d","e","f","g","h","i"]}),
            json!({"kind":"tool","files":["i","g"]}),
        ];
        let initial = format!("{}\n{}\nbroken\n", records[0], records[1]);
        fs::write(dir.join("events.jsonl"), initial.as_bytes()).unwrap();
        let rules = empty_rules();
        let first = project_here(dir, &rules, "rule-a");
        assert_eq!(first.processed_bytes, initial.len() as u64);
        assert_batch_equivalent(dir, &first, &rules);
        let repeat = project_here(dir, &rules, "rule-a");
        assert_eq!(repeat.processed_bytes, 0);
        assert_eq!(repeat.facts, first.facts);
        for event in &records[2..] {
            let line = format!("{event}\n");
            append_managed(dir, line.as_bytes(), event);
            let source = super::super::journal::validate(dir, false).unwrap();
            assert_eq!(source.read_bytes, 0);
            let folded = project(dir, &meta(), &rules, "rule-a", &source).unwrap();
            assert_eq!(folded.processed_bytes, line.len() as u64);
            assert_batch_equivalent(dir, &folded, &rules);
        }
        assert_eq!(project_here(dir, &rules, "rule-a").processed_bytes, 0);
    }

    #[test]
    fn rule_change_and_damaged_snapshot_rebuild_from_source() {
        let tmp = TestDirectory::new("file-fold-rebuild");
        let dir = tmp.path();
        let raw =
            b"{\"kind\":\"tool\",\"command\":\"test\",\"exit_code\":0,\"output_tail\":\"alpha\"}\n";
        fs::write(dir.join("events.jsonl"), raw).unwrap();
        let alpha =
            derive::load_rules(&json!({"rules":[{"id":"alpha","report":"alpha"}]})).unwrap();
        let beta = derive::load_rules(&json!({"rules":[{"id":"beta","report":"beta"}]})).unwrap();
        let first = project_here(dir, &alpha, "alpha-digest");
        assert_eq!(first.facts["last_verification"]["rule"], "alpha");
        let changed = project_here(dir, &beta, "beta-digest");
        assert_eq!(changed.processed_bytes, raw.len() as u64);
        assert!(changed.facts["last_verification"].is_null());
        assert_batch_equivalent(dir, &changed, &beta);
        let snapshot = dir.join(".file-fold-v1/snapshot.json");
        fs::write(&snapshot, b"bad checksum and JSON").unwrap();
        let rebuilt = project_here(dir, &alpha, "alpha-digest");
        assert_eq!(rebuilt.processed_bytes, raw.len() as u64);
        assert_eq!(rebuilt.facts, first.facts);
        let audited_source = super::super::journal::validate(dir, true).unwrap();
        assert_eq!(audited_source.read_bytes, raw.len() as u64);
        let after_audit = project(dir, &meta(), &alpha, "alpha-digest", &audited_source).unwrap();
        assert_eq!(after_audit.processed_bytes, raw.len() as u64);
        assert_eq!(after_audit.facts, first.facts);
    }

    #[test]
    fn missing_and_corrupt_member_rebuild_instead_of_dropping_unique_count() {
        let tmp = TestDirectory::new("file-fold-member-damage");
        let dir = tmp.path();
        let verify = json!({"kind":"tool","command":"test","exit_code":0,"verified_by":"cord","tier":"unit"});
        let edit = json!({"kind":"tool","files":["a"]});
        let raw = format!("{verify}\n{edit}\n");
        fs::write(dir.join("events.jsonl"), raw.as_bytes()).unwrap();
        let rules = empty_rules();
        let first = project_here(dir, &rules, "r");
        assert_eq!(first.changed_count, 1);
        let root = dir.join(".file-fold-v1");
        let state = State::from_value(
            &super::super::read_cache(&root.join(SNAPSHOT))
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        let marker = member_root(&root, &state).join(path_hash(&json!("a")).unwrap());
        fs::remove_file(&marker).unwrap();
        let rebuilt = project_here(dir, &rules, "r");
        assert_eq!(rebuilt.processed_bytes, raw.len() as u64);
        assert_eq!(rebuilt.changed_count, 1);
        let state = State::from_value(
            &super::super::read_cache(&root.join(SNAPSHOT))
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        let marker = member_root(&root, &state).join(path_hash(&json!("a")).unwrap());
        fs::write(&marker, b"bad marker").unwrap();
        let duplicate = format!("{edit}\n");
        append_managed(dir, duplicate.as_bytes(), &edit);
        let rebuilt = project_here(dir, &rules, "r");
        assert_eq!(rebuilt.changed_count, 1);
        assert_batch_equivalent(dir, &rebuilt, &rules);
        assert_eq!(
            rebuilt.processed_bytes,
            (raw.len() + duplicate.len()) as u64
        );
    }

    #[test]
    fn coarse_member_stamp_collision_audits_missing_marker() {
        let tmp = TestDirectory::new("file-fold-coarse-member-stamp");
        let dir = tmp.path();
        let verify = json!({"kind":"tool","command":"test","exit_code":0,"verified_by":"cord","tier":"unit"});
        let edit = json!({"kind":"tool","files":["a"]});
        let raw = format!("{verify}\n{edit}\n");
        fs::write(dir.join("events.jsonl"), raw.as_bytes()).unwrap();
        super::super::active_index::set_test_now_ns(Some(0));
        let _clock_reset = ClockReset;
        let rules = empty_rules();
        assert_eq!(project_here(dir, &rules, "r").changed_count, 1);
        let root = dir.join(".file-fold-v1");
        let mut state = State::from_value(
            &super::super::read_cache(&root.join(SNAPSHOT))
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert!(state.member_racy);
        let marker = member_root(&root, &state).join(path_hash(&json!("a")).unwrap());
        fs::remove_file(marker).unwrap();
        state.member_stamp = member_stamp(&root, &state).unwrap();
        super::super::write_cache(&root.join(SNAPSHOT), &state.snapshot()).unwrap();
        reset_member_io();
        let rebuilt = project_here(dir, &rules, "r");
        assert_eq!(rebuilt.processed_bytes, raw.len() as u64);
        assert_eq!(rebuilt.changed_count, 1);
        assert_eq!(member_io().1, 1, "recent equal stamp must audit members");
    }

    struct ClockReset;
    impl Drop for ClockReset {
        fn drop(&mut self) {
            super::super::active_index::set_test_now_ns(None);
        }
    }

    #[test]
    fn uncommitted_member_and_unterminated_tail_replay_once() {
        let tmp = TestDirectory::new("file-fold-crash-tail");
        let dir = tmp.path();
        let verify = json!({"kind":"tool","command":"test","exit_code":0,"verified_by":"cord","tier":"unit"});
        fs::write(dir.join("events.jsonl"), format!("{verify}\n")).unwrap();
        let rules = empty_rules();
        let first = project_here(dir, &rules, "r");
        assert_eq!(first.changed_count, 0);
        let root = dir.join(".file-fold-v1");
        let state = State::from_value(
            &super::super::read_cache(&root.join(SNAPSHOT))
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        let edit = json!({"kind":"tool","files":["later"]});
        write_member(
            &root,
            &state,
            &Pending {
                epoch: state.epoch,
                hash: path_hash(&json!("later")).unwrap(),
                path: json!("later"),
                offset: state.cursor,
            },
        )
        .unwrap();
        let line = edit.to_string();
        append_managed(dir, line.as_bytes(), &edit);
        let tail = project_here(dir, &rules, "r");
        assert_eq!(tail.changed_count, 1);
        assert_eq!(tail.facts["tool_calls"], 2);
        assert_eq!(project_here(dir, &rules, "r").processed_bytes, 0);
        append_managed(dir, b"\n", &json!({}));
        let committed = project_here(dir, &rules, "r");
        assert_eq!(committed.changed_count, 1);
        assert_eq!(committed.facts["tool_calls"], 2);
        assert_batch_equivalent(dir, &committed, &rules);
        assert_eq!(project_here(dir, &rules, "r").processed_bytes, 0);
    }

    #[test]
    fn incomplete_json_tail_becomes_one_event_when_completed() {
        let tmp = TestDirectory::new("file-fold-partial-json");
        let dir = tmp.path();
        fs::write(
            dir.join("events.jsonl"),
            b"{\"kind\":\"tool\",\"files\":[\"a\"",
        )
        .unwrap();
        let rules = empty_rules();
        let partial = project_here(dir, &rules, "r");
        assert_eq!(partial.facts["tool_calls"], 0);
        assert_eq!(project_here(dir, &rules, "r").processed_bytes, 0);
        append_managed(dir, b"]}\n", &json!({}));
        let complete = project_here(dir, &rules, "r");
        assert_eq!(complete.facts["tool_calls"], 1);
        assert_batch_equivalent(dir, &complete, &rules);
        assert_eq!(project_here(dir, &rules, "r").processed_bytes, 0);
    }

    #[test]
    fn large_history_keeps_snapshot_bounded_and_delta_raw_read_small() {
        let _clock = FutureClock::new();
        let tmp = TestDirectory::new("file-fold-growth");
        let dir = tmp.path();
        let verify = json!({"kind":"tool","command":"test","exit_code":0,"verified_by":"cord","tier":"unit"});
        let mut raw = format!("{verify}\n");
        for index in 0..320 {
            raw.push_str(&format!(
                "{{\"kind\":\"tool\",\"files\":[\"file-{index}\"]}}\n"
            ));
        }
        fs::write(dir.join("events.jsonl"), raw.as_bytes()).unwrap();
        let rules = empty_rules();
        let first = project_here(dir, &rules, "r");
        assert_eq!(first.changed_count, 320);
        assert_batch_equivalent(dir, &first, &rules);
        let snapshot = dir.join(".file-fold-v1/snapshot.json");
        let size = fs::metadata(&snapshot).unwrap().len();
        assert!(
            size < 4_096,
            "snapshot grew with changed membership: {size}"
        );
        let event = json!({"kind":"tool","files":["file-1","file-320"]});
        let delta = format!("{event}\n");
        append_managed(dir, delta.as_bytes(), &event);
        reset_member_io();
        let next = project_here(dir, &rules, "r");
        assert_eq!(next.processed_bytes, delta.len() as u64);
        assert_eq!(
            member_io(),
            (2, 0),
            "normal delta must not enumerate member history"
        );
        assert_eq!(next.changed_count, 321);
        assert_batch_equivalent(dir, &next, &rules);
        reset_member_io();
        assert_eq!(project_here(dir, &rules, "r").processed_bytes, 0);
        assert_eq!(
            member_io(),
            (0, 0),
            "zero delta must not load member history"
        );
        assert!(fs::metadata(&snapshot).unwrap().len() <= size + 128);
    }

    #[test]
    fn verification_window_and_changed_epoch_survive_batch_boundaries() {
        let tmp = TestDirectory::new("file-fold-epochs");
        let dir = tmp.path();
        let mut raw = String::new();
        for index in 0..270 {
            raw.push_str(&format!(
                "{{\"kind\":\"tool\",\"files\":[\"old-{index}\"]}}\n"
            ));
        }
        for index in 0..10 {
            raw.push_str(&format!(
                "{{\"kind\":\"tool\",\"command\":\"verify-{index}\",\"exit_code\":0,\"verified_by\":\"cord\",\"tier\":\"unit\"}}\n"
            ));
            raw.push_str(&format!(
                "{{\"kind\":\"tool\",\"files\":[\"changed-{index}\"]}}\n"
            ));
        }
        fs::write(dir.join("events.jsonl"), raw.as_bytes()).unwrap();
        let rules = empty_rules();
        let projection = project_here(dir, &rules, "r");
        assert_eq!(
            projection.facts["verifications"].as_array().unwrap().len(),
            8
        );
        assert_eq!(projection.changed_count, 1);
        assert_eq!(
            projection.facts["changed_after_last_verification"],
            json!(["changed-9"])
        );
        assert_batch_equivalent(dir, &projection, &rules);
        assert_eq!(project_here(dir, &rules, "r").processed_bytes, 0);
    }
}
