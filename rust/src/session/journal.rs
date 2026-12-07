//! Validated append prefix. A trusted append advances the stamp under the
//! session lock. Any unexplained filesystem change forces a complete UTF-8
//! scan and a new generation, invalidating derived cursors. Metadata is a
//! change detector, not a proof against silent corruption or hostile writers.
use super::*;
use serde_json::json;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

pub(super) struct Validated {
    pub generation: String,
    pub length: u64,
    pub first_event: Option<Value>,
    pub read_bytes: u64,
    pub metadata: Option<Map<String, Value>>,
    pub(super) stamp: Value,
}

#[cfg(test)]
thread_local! {
    // Reproduce coarse filesystem timestamps without relying on the host FS.
    pub(super) static TEST_STAMP: std::cell::RefCell<Option<Value>> = const { std::cell::RefCell::new(None) };
}

pub(super) fn stamp(file: &File) -> Result<Value, String> {
    let m = file.metadata().map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        #[cfg(test)]
        if let Some(value) = TEST_STAMP.with(|slot| slot.borrow().clone()) {
            if value[0].as_u64() == Some(m.dev())
                && value[1].as_u64() == Some(m.ino())
                && value[2].as_u64() == Some(m.len())
            {
                return Ok(value);
            }
        }
        Ok(json!([
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec()
        ]))
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        Err("incremental file sessions require Unix file identity".into())
    }
}

fn cache_path(directory: &Path) -> PathBuf {
    directory.join(".validated-v1.json")
}

/// One source read has a fixed byte boundary. `Take` belongs below the
/// buffer, so neither parsing nor read-ahead can follow a growing journal.
/// This is not a byte/time budget or a guarantee against undetectable edits.
pub(super) struct SourceRead {
    reader: BufReader<std::io::Take<File>>,
    path: PathBuf,
    before: Value,
}

impl SourceRead {
    pub(super) fn new(file: File, path: PathBuf, before: Value) -> Result<Self, String> {
        Self::new_within(file, path, before, None)
    }

    /// As `new`, charging the opening length to an authorization request's
    /// source budget before reading (W5 step 5 F3); the fixed boundary and
    /// the end-of-read identity check are the same with or without a budget.
    pub(super) fn new_within(
        file: File,
        path: PathBuf,
        before: Value,
        budget: Option<&SourceBudget>,
    ) -> Result<Self, String> {
        let length = before[2].as_u64().ok_or("invalid session source length")?;
        if let Some(b) = budget {
            b.reserve(length)?;
        }
        query_budget::reserve(length)?;
        let source = Self {
            reader: BufReader::new(file.take(length)),
            path,
            before,
        };
        #[cfg(test)]
        AFTER_SOURCE_OPEN.with(|slot| {
            let action = slot.borrow_mut().take();
            if let Some(action) = action {
                action();
            }
        });
        Ok(source)
    }

    pub(super) fn read_line(&mut self, line: &mut String) -> std::io::Result<usize> {
        query_budget::read_line(&mut self.reader, line)
    }

    pub(super) fn verify(&self, changed: &str) -> Result<(), String> {
        if self.reader.get_ref().limit() != 0
            || !self.reader.buffer().is_empty()
            || stamp(self.reader.get_ref().get_ref())? != self.before
            || stamp(&open_read_no_follow(&self.path, "session events")?)? != self.before
        {
            return Err(changed.into());
        }
        Ok(())
    }
}

#[cfg(test)]
thread_local! {
    // Deterministic mutation after the descriptor and byte boundary are frozen.
    // No environment switch or production hook is exposed.
    pub(super) static AFTER_SOURCE_OPEN: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

pub(super) fn validate(directory: &Path, audit: bool) -> Result<Validated, String> {
    validate_mode(directory, audit, true)
}

pub(super) fn validate_report_input(directory: &Path) -> Result<Validated, String> {
    validate_source(directory, false, None, |source| {
        if persist(directory, source).is_err() {
            crate::timing::count("session.validation_publish_failures", 1);
        }
        Ok(())
    })
}

pub(super) fn validate_mode(
    directory: &Path,
    audit: bool,
    publish: bool,
) -> Result<Validated, String> {
    validate_within(directory, audit, publish, None)
}

pub(super) fn validate_within(
    directory: &Path,
    audit: bool,
    publish: bool,
    budget: Option<&SourceBudget>,
) -> Result<Validated, String> {
    validate_source(directory, audit, budget, |source| {
        if publish {
            persist(directory, source)?;
        }
        Ok(())
    })
}

fn validate_source(
    directory: &Path,
    audit: bool,
    budget: Option<&SourceBudget>,
    on_rebuilt: impl FnOnce(&Validated) -> Result<(), String>,
) -> Result<Validated, String> {
    crate::timing::count("session.validation_calls", 1);
    let path = directory.join("events.jsonl");
    let origin_required =
        ensure_regular_or_missing(&directory.join(".source-origin-v1"), "source format marker")?
            .is_some();
    if ensure_regular_or_missing(&path, "session events")?.is_none() {
        if origin_required {
            return Err("session source missing for origin-v1 format".into());
        }
        return Ok(Validated {
            generation: unique_generation(),
            length: 0,
            first_event: None,
            read_bytes: 0,
            metadata: None,
            stamp: Value::Null,
        });
    }
    let file = open_read_no_follow(&path, "session events")?;
    let before = stamp(&file)?;
    if !audit {
        if let Some(cached) = read_cache_within(&cache_path(directory), budget)? {
            if cached["stamp"] == before
                && cached["version"] == 2
                && (!origin_required || cached["metadata"].is_object())
            {
                if let (Some(generation), Some(length), Some(first)) = (
                    cached["generation"].as_str(),
                    cached["length"].as_u64(),
                    cached["first"].as_array(),
                ) {
                    if length == file.metadata().map_err(|e| e.to_string())?.len()
                        && first.len() <= 1
                    {
                        crate::timing::count("session.validation_hits", 1);
                        return Ok(Validated {
                            generation: generation.into(),
                            length,
                            first_event: first.first().cloned(),
                            read_bytes: 0,
                            metadata: cached["metadata"].as_object().cloned(),
                            stamp: before,
                        });
                    }
                }
            }
        }
    }
    let mut reader = SourceRead::new_within(file, path, before.clone(), budget)?;
    let mut line = String::new();
    let mut first_event = None;
    let mut bytes = 0;
    let mut metadata = None;
    loop {
        line.clear();
        let count = reader
            .read_line(&mut line)
            .map_err(|e| format!("cannot read session events: {e}"))?;
        if count == 0 {
            break;
        }
        bytes += count as u64;
        crate::timing::count("session.validation_bytes", count as u64);
        if let Ok(event) = serde_json::from_str::<Value>(&line) {
            if event.get("_cord_session").is_some() {
                if bytes != count as u64 {
                    return Err("session origin must be the first source record".into());
                }
                validate_origin(directory, &event)?;
            }
            apply_metadata(&mut metadata, &event)?;
            if first_event.is_none() {
                first_event = Some(public_event(event));
            }
        }
    }
    reader.verify("session events changed during validation")?;
    if origin_required && metadata.is_none() {
        return Err("session source origin missing".into());
    }
    let state = Validated {
        generation: unique_generation(),
        length: bytes,
        first_event,
        read_bytes: bytes,
        metadata,
        stamp: before,
    };
    on_rebuilt(&state)?;
    Ok(state)
}

fn persist(directory: &Path, state: &Validated) -> Result<(), String> {
    write_cache(
        &cache_path(directory),
        &json!({"version":2,"generation":state.generation,
        "length":state.length,"stamp":state.stamp,"metadata":state.metadata,
        "first":state.first_event.iter().collect::<Vec<_>>()}),
    )
}

pub(super) fn finish_append(
    directory: &Path,
    mut state: Validated,
    event: &Value,
    file: &File,
) -> Result<(), String> {
    state.stamp = stamp(file)?;
    state.length = file.metadata().map_err(|e| e.to_string())?.len();
    if event.get("_cord_session").is_some() {
        validate_origin(directory, event)?;
        let marker = directory.join(".source-origin-v1");
        ensure_regular_or_missing(&marker, "source format marker")?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        match options.open(&marker) {
            Ok(mut f) => {
                f.write_all(b"origin-v1\n").map_err(|e| e.to_string())?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    apply_metadata(&mut state.metadata, event)?;
    if state.first_event.is_none() {
        state.first_event = Some(public_event(event.clone()));
    }
    persist(directory, &state)
}

pub(super) fn guard_append(state: &Validated, file: &File) -> Result<(), String> {
    let current = stamp(file)?;
    if (state.stamp.is_null() && file.metadata().map_err(|e| e.to_string())?.len() == 0)
        || current == state.stamp
    {
        Ok(())
    } else {
        Err("session source changed before append".into())
    }
}

pub(super) fn public_event(mut value: Value) -> Value {
    if let Some(obj) = value.as_object_mut() {
        obj.remove("_cord_session");
        obj.remove("_cord_counted");
    }
    value
}

pub(super) fn validate_origin(directory: &Path, event: &Value) -> Result<(), String> {
    let base = event
        .get("_cord_session")
        .and_then(Value::as_object)
        .ok_or("session origin is not an object")?;
    let sid = directory
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("invalid session directory")?;
    let kind = event.get("kind").and_then(Value::as_str);
    let nonempty = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .map(|s| !s.is_empty())
            .unwrap_or(false)
    };
    if !nonempty(event.get("ts")) {
        return Err("session origin timestamp missing".into());
    }
    if base.get("schema").and_then(Value::as_str) != Some(SCHEMA)
        || base.get("session_id").and_then(Value::as_str) != Some(sid)
        || base.get("events").and_then(Value::as_u64) != Some(0)
        || !matches!(kind, Some("start" | "recovered"))
        || base.get("workspace") != event.get("workspace")
        || ["workspace", "host", "source"]
            .iter()
            .any(|k| base.get(*k).and_then(Value::as_str).is_none())
        || base.contains_key("ended")
        || base.contains_key("end_kind")
    {
        return Err("invalid session source origin identity or lifecycle".into());
    }
    if kind == Some("start")
        && (!nonempty(base.get("started"))
            || base.get("started") != event.get("ts")
            || base.get("source") != event.get("source"))
    {
        return Err("session start origin disagrees with event".into());
    }
    if kind == Some("recovered")
        && (!nonempty(base.get("recovered_at"))
            || !nonempty(event.get("origin"))
            || base.get("recovered_at") != event.get("ts")
            || base.get("recovered_origin") != event.get("origin")
            || base.get("source").and_then(Value::as_str)
                != Some(format!("recovered:{}", event["origin"].as_str().unwrap_or("")).as_str()))
    {
        return Err("session recovered origin disagrees with event".into());
    }
    Ok(())
}

fn apply_metadata(meta: &mut Option<Map<String, Value>>, event: &Value) -> Result<(), String> {
    if let Some(base) = event.get("_cord_session") {
        if meta.is_some() {
            return Err("duplicate session origin in source log".into());
        }
        *meta = Some(validate_meta(base.clone(), Path::new("events.jsonl"))?);
        return Ok(());
    }
    let Some(meta) = meta.as_mut() else {
        return Ok(());
    };
    let kind = event.get("kind").and_then(Value::as_str);
    if event.get("_cord_counted") == Some(&Value::Bool(true)) || kind == Some("start") {
        increment_events(meta)?;
    }
    if event.get("_cord_counted") == Some(&Value::Bool(true)) {
        // A recorded payload cannot impersonate a lifecycle transition.
    } else if matches!(kind, Some("start" | "reopened")) {
        meta.remove("ended");
        meta.remove("end_kind");
    } else if kind == Some("ended") {
        meta.insert("ended".into(), event["ts"].clone());
        meta.insert("end_kind".into(), event["end_kind"].clone());
    }
    meta.remove("_cord_folded_bytes");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests::TestDirectory;

    #[test]
    fn source_read_stops_at_open_length_even_if_each_read_appends() {
        let tmp = TestDirectory::new("source-boundary");
        let path = tmp.path().join("events.jsonl");
        fs::write(&path, b"{}\n{}\n").unwrap();
        let file = open_read_no_follow(&path, "session events").unwrap();
        let before = stamp(&file).unwrap();
        let mut source = SourceRead::new(file, path.clone(), before).unwrap();
        let mut total = 0;
        for _ in 0..3 {
            OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap()
                .write_all(b"{}\n")
                .unwrap();
            let mut line = String::new();
            total += source.read_line(&mut line).unwrap();
        }
        assert_eq!(total, 6);
        assert_eq!(source.read_line(&mut String::new()).unwrap(), 0);
        assert!(source.verify("changed").is_err());
        assert_eq!(fs::metadata(path).unwrap().len(), 15);
    }

    #[test]
    fn changed_source_refuses_both_readers_without_publishing_validation() {
        for validation in [false, true] {
            for mutation in ["append", "truncate", "replace", "rewrite", "delete"] {
                let tmp = TestDirectory::new("source-mutation");
                let path = tmp.path().join("events.jsonl");
                fs::write(&path, b"{\"n\":1}\n").unwrap();
                // Make the same-length rewrite observable even within one coarse clock tick.
                File::options()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_times(
                        fs::FileTimes::new().set_modified(
                            std::time::UNIX_EPOCH + std::time::Duration::from_secs(1),
                        ),
                    )
                    .unwrap();
                AFTER_SOURCE_OPEN.with(|slot| {
                    *slot.borrow_mut() = Some(Box::new(move || match mutation {
                        "append" => OpenOptions::new()
                            .append(true)
                            .open(&path)
                            .unwrap()
                            .write_all(b"{\"n\":2}\n")
                            .unwrap(),
                        "truncate" => fs::write(path, b"").unwrap(),
                        "replace" => {
                            let next = path.with_extension("next");
                            fs::write(&next, b"{\"n\":1}\n").unwrap();
                            fs::rename(next, path).unwrap();
                        }
                        "rewrite" => fs::write(path, b"{\"n\":2}\n").unwrap(),
                        "delete" => fs::remove_file(path).unwrap(),
                        _ => unreachable!(),
                    }));
                });
                let result = if validation {
                    validate(tmp.path(), false).map(|_| ())
                } else {
                    super::super::read_events_numbered(tmp.path(), true, true).map(|_| ())
                };
                assert!(result.is_err(), "{validation} {mutation}");
                assert!(!cache_path(tmp.path()).exists());
            }
        }
    }

    #[test]
    fn source_boundary_preserves_strictness_tail_and_physical_lines() {
        let tmp = TestDirectory::new("source-policy");
        let path = tmp.path().join("events.jsonl");
        fs::write(&path, b"{\"n\":1}\r\n{\"n\":2}").unwrap();
        let events = super::super::read_events_numbered(tmp.path(), true, false).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!((events[0].0, events[1].0), (1, 2));
        assert!(super::super::read_events_numbered(tmp.path(), true, true).is_err());
        fs::write(&path, b"{\"n\":1,\"n\":2}\n").unwrap();
        assert!(super::super::read_events_numbered(tmp.path(), true, false).is_err());
        assert!(validate(tmp.path(), true).is_ok()); // audit is UTF-8, not strict JSON
        fs::write(&path, b"{}\n\xff\n").unwrap();
        assert!(super::super::read_events_numbered(tmp.path(), false, false).is_err());
        assert!(validate(tmp.path(), true).is_err());
        fs::write(&path, b"").unwrap();
        assert!(super::super::read_events_numbered(tmp.path(), true, true)
            .unwrap()
            .is_empty());
        assert_eq!(validate(tmp.path(), true).unwrap().length, 0);
    }
    #[test]
    fn new_origin_fence_invalidates_legacy_cache_and_old_validation_version() {
        let tmp = TestDirectory::new("cache-origin-fence");
        fs::write(tmp.path().join("events.jsonl"), b"{}\n").unwrap();
        validate(tmp.path(), false).unwrap();
        fs::write(tmp.path().join(".source-origin-v1"), b"origin-v1\n").unwrap();
        assert!(validate(tmp.path(), false).is_err());
        fs::remove_file(tmp.path().join(".source-origin-v1")).unwrap();
        let mut old = read_cache(&cache_path(tmp.path())).unwrap().unwrap();
        old["version"] = json!(1);
        write_cache(&cache_path(tmp.path()), &old).unwrap();
        assert_eq!(validate(tmp.path(), false).unwrap().read_bytes, 3);
    }

    #[test]
    fn missing_origin_pairs_and_wrong_recovery_source_are_rejected() {
        let tmp = TestDirectory::new("origin-pairs");
        crate::session::recover(tmp.path(), "s", "/workspace", "test", "post-tool", "now").unwrap();
        let dir = tmp.path().join("sessions/s");
        let path = dir.join("events.jsonl");
        let good: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        for (field, event_field) in [("recovered_at", "ts"), ("recovered_origin", "origin")] {
            let mut value = good.clone();
            value["_cord_session"]
                .as_object_mut()
                .unwrap()
                .remove(field);
            value.as_object_mut().unwrap().remove(event_field);
            assert!(validate_origin(&dir, &value).is_err());
        }
        let mut bad = good.clone();
        bad["_cord_session"]["source"] = json!("unrelated");
        assert!(validate_origin(&dir, &bad).is_err());
        crate::session::open(tmp.path(), "started", "/workspace", "test", None, "now").unwrap();
        let dir = tmp.path().join("sessions/started");
        let mut value: Value =
            serde_json::from_slice(&fs::read(dir.join("events.jsonl")).unwrap()).unwrap();
        value["_cord_session"]
            .as_object_mut()
            .unwrap()
            .remove("started");
        value.as_object_mut().unwrap().remove("ts");
        assert!(validate_origin(&dir, &value).is_err());
    }

    #[test]
    fn unchanged_prefix_reads_zero_but_external_damage_is_not_hidden() {
        let tmp = TestDirectory::new("validation-cursor");
        let dir = tmp.path();
        fs::write(dir.join("events.jsonl"), b"{}\n{}\n").unwrap();
        let first = validate(dir, false).unwrap();
        assert_eq!(first.read_bytes, 6);
        assert_eq!(validate(dir, false).unwrap().read_bytes, 0);
        fs::write(dir.join("events.jsonl"), b"{}\n\xff\n").unwrap();
        assert!(validate(dir, false).is_err());
        fs::write(dir.join("events.jsonl"), b"{}\n").unwrap();
        let changed = validate(dir, false).unwrap();
        assert_ne!(changed.generation, first.generation);
        assert_eq!(changed.read_bytes, 3);
        assert_eq!(validate(dir, true).unwrap().read_bytes, 3);
    }
}
