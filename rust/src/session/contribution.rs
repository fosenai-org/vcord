//! Strict report inputs, advanced by the existing session append owner. Source
//! authorization never reads these caches. A journal generation change forces a
//! strict source replay; only known append bytes extend an existing cursor.
use super::*;
use serde_json::json;

const RULE: &str = "report-inputs/v2";
const CHUNK: usize = 128;
fn root(dir: &Path) -> PathBuf {
    dir.join(".report-inputs")
}
fn header(dir: &Path) -> PathBuf {
    root(dir).join("current.json")
}
fn generation(v: &Value) -> Option<&str> {
    let s = v["cache"].as_str()?;
    (v["rule"] == RULE
        && !s.is_empty()
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    .then_some(s)
}
fn chunk_path(dir: &Path, v: &Value, n: u64) -> Result<PathBuf, String> {
    let base = root(dir);
    checked_directory(&base, "report input cache")?;
    let group = base.join(generation(v).ok_or("invalid report input generation")?);
    checked_directory(&group, "report input generation")?;
    Ok(group.join(format!("{n}.json")))
}
pub(super) fn summary_empty() -> Value {
    json!({"status":"pass","scope":"world","attribution":"unassigned","matched":0,"shown":0,"by_kind":{},"by_reason":{},
        "cost":{"verification_runs":0,"verification_time_ms":0,"reuse_observations":0,"host_references":0}})
}
pub(super) fn combine(total: &mut Value, part: &Value, remove: bool) -> Result<(), String> {
    fn number(a: &mut Value, b: &Value, remove: bool) -> Result<(), String> {
        let n = a.as_u64().unwrap_or(0);
        let k = b.as_u64().ok_or("invalid contribution count")?;
        *a = json!(if remove {
            n.checked_sub(k)
        } else {
            n.checked_add(k)
        }
        .ok_or("contribution count overflow")?);
        Ok(())
    }
    number(&mut total["matched"], &part["matched"], remove)?;
    for field in ["by_kind", "by_reason", "cost"] {
        for (key, value) in part[field]
            .as_object()
            .ok_or("invalid contribution counts")?
        {
            if total[field].get(key).is_none() {
                total[field][key] = json!(0);
            }
            number(&mut total[field][key], value, remove)?;
            if field != "cost" && total[field][key] == 0 {
                total[field].as_object_mut().unwrap().remove(key);
            }
        }
    }
    Ok(())
}
fn add_summary(v: &mut Value, ev: &Value) -> Result<(), String> {
    if !crate::verification_events::is_unassigned(ev) {
        return Ok(());
    }
    let entries = crate::task_report::unassigned_from_source(
        &json!({"events":[ev],"events_locator":null}),
        "",
    )?;
    let mut part = crate::task_report::unassigned_projection(entries, 0);
    part.as_object_mut().unwrap().remove("entries");
    combine(&mut v["summary"], &part, false)
}
fn write_events(dir: &Path, v: &mut Value, events: &[Value]) -> Result<(), String> {
    let mut count = v["count"].as_u64().ok_or("invalid report cursor")?;
    let mut at = 0;
    while at < events.len() {
        let slot = count / CHUNK as u64;
        let offset = count % CHUNK as u64;
        let path = chunk_path(dir, v, slot)?;
        let mut chunk = if offset == 0 {
            Vec::new()
        } else {
            let old = read_cache(&path)?.ok_or("report input chunk missing")?;
            let mut xs = old.as_array().ok_or("invalid report input chunk")?.clone();
            if xs.len() < offset as usize {
                return Err("report input chunk short".into());
            }
            xs.truncate(offset as usize);
            xs
        };
        let n = (CHUNK - chunk.len()).min(events.len() - at);
        for ev in &events[at..at + n] {
            add_summary(v, ev)?;
            if let Ok(work) = Selection::from_value(ev) {
                if work.event_matches(ev) {
                    v["members"][work.id().unwrap_or("default")] = json!(true);
                }
            }
            chunk.push(ev.clone());
        }
        write_cache(&path, &json!(chunk))?;
        at += n;
        count += n as u64;
    }
    v["count"] = json!(count);
    Ok(())
}
fn cached(dir: &Path) -> Option<Value> {
    checked_directory(&root(dir), "report input cache").ok()??;
    let v = read_cache(&header(dir)).ok()??;
    generation(&v)?;
    v["count"].as_u64()?;
    v["cursor"].as_u64()?;
    v["summary"].as_object()?;
    v["members"].as_object()?;
    Some(v)
}
fn fresh(dir: &Path, source: &journal::Validated) -> Result<Value, String> {
    create_private_directory(&root(dir), "report input cache")?;
    let v = json!({"rule":RULE,"cache":unique_generation(),"generation":source.generation,"cursor":0,"count":0,"stamp":source.stamp,"summary":summary_empty(),"members":{}});
    create_private_directory(
        &root(dir).join(generation(&v).unwrap()),
        "report input generation",
    )?;
    Ok(v)
}
/// Best effort, after source append; callers already hold the session lock.
/// Never start a historical rebuild in a source writer.
pub(super) fn appended(dir: &Path, prior: &journal::Validated, ev: &Value, file: &File) {
    let result = (|| -> Result<(), String> {
        let mut v = match cached(dir) {
            Some(v)
                if v["stamp"] == prior.stamp
                    && v["generation"] == prior.generation
                    && v["cursor"] == prior.length =>
            {
                v
            }
            _ if prior.length == 0 => fresh(dir, prior)?,
            _ => return Ok(()),
        };
        write_events(dir, &mut v, &[journal::public_event(ev.clone())])?;
        v["cursor"] = json!(file.metadata().map_err(|e| e.to_string())?.len());
        v["stamp"] = journal::stamp(file)?;
        write_cache(&header(dir), &v)
    })();
    if result.is_err() {
        crate::timing::count("session.contribution_publish_failures", 1);
    }
}
/// A summary can be used in the navigation aggregate only for the exact source
/// stamp the writer just completed (not merely a matching filename).
pub(super) fn facts(dir: &Path) -> Option<Value> {
    let v = cached(dir)?;
    let f = open_read_no_follow(&dir.join("events.jsonl"), "report source").ok()?;
    let validated = journal::validate(dir, false).ok()?;
    (journal::stamp(&f).ok()? == v["stamp"] && validated.generation == v["generation"]).then_some(v)
}
#[cfg(test)]
pub(super) fn summary(dir: &Path) -> Option<Value> {
    facts(dir).map(|v| v["summary"].clone())
}
fn load_events(dir: &Path, v: &Value) -> Result<Vec<Value>, String> {
    let count = v["count"].as_u64().ok_or("invalid report count")?;
    let mut events = Vec::new();
    for n in 0..count.div_ceil(CHUNK as u64) {
        let path = chunk_path(dir, v, n)?;
        let part = read_cache(&path)?.ok_or("report contribution missing")?;
        if crate::timing::enabled() {
            crate::timing::count(
                "session.contribution_bytes",
                fs::metadata(&path).map(|m| m.len()).unwrap_or(0),
            );
        }
        let Value::Array(mut xs) = part else {
            return Err("invalid report contribution".into());
        };
        let expected = (count - n * CHUNK as u64).min(CHUNK as u64) as usize;
        if xs.len() < expected || xs.len() > CHUNK {
            return Err("invalid report contribution length".into());
        }
        xs.truncate(expected);
        events.append(&mut xs);
        crate::timing::count("session.contribution_chunks", 1);
    }
    Ok(events)
}
#[cfg(test)]
pub(super) fn read(dir: &Path) -> Result<Vec<Value>, String> {
    Ok(read_view(dir)?.0)
}

pub(super) fn read_view(dir: &Path) -> Result<(Vec<Value>, Option<Value>), String> {
    crate::timing::count("session.contribution_read_calls", 1);
    let source = journal::validate_report_input(dir)?;
    if let Some(v) = cached(dir) {
        if v["stamp"] == source.stamp
            && v["generation"] == source.generation
            && v["cursor"] == source.length
        {
            if let Ok(events) = load_events(dir, &v) {
                if journal::stamp(&open_read_no_follow(
                    &dir.join("events.jsonl"),
                    "report source",
                )?)? == source.stamp
                {
                    crate::timing::count("session.contribution_hits", 1);
                    return Ok((events, Some(v)));
                }
            }
        }
    }
    crate::timing::count("session.contribution_rebuilds", 1);
    // Same strict parser as before. Parse completely before publishing anything.
    let events = read_events_mode(dir, true)?;
    let after = journal::stamp(&open_read_no_follow(
        &dir.join("events.jsonl"),
        "report source",
    )?)?;
    if after != source.stamp {
        return Err("session_source_changed_during_query".into());
    }
    // A final unterminated record is readable under the historical feedback
    // contract but is not a stable append cursor. Do not publish it.
    let stable = source.length == 0 || {
        let mut f = open_read_no_follow(&dir.join("events.jsonl"), "report source")?;
        f.seek(SeekFrom::End(-1)).map_err(|e| e.to_string())?;
        let mut b = [0];
        f.read_exact(&mut b).map_err(|e| e.to_string())?;
        b[0] == b'\n'
    };
    let mut token = None;
    if stable {
        let result = (|| -> Result<(), String> {
            let mut v = fresh(dir, &source)?;
            write_events(dir, &mut v, &events)?;
            v["cursor"] = json!(source.length);
            // Publication is best effort and never holds a session writer lock.
            // If a writer advanced, this old stamp can never be a hot hit.
            if journal::stamp(&open_read_no_follow(
                &dir.join("events.jsonl"),
                "report source",
            )?)? == source.stamp
            {
                write_cache(&header(dir), &v)?;
                token = Some(v);
            }
            Ok(())
        })();
        if result.is_err() {
            crate::timing::count("session.contribution_publish_failures", 1);
        }
    }
    Ok((events, token))
}

/// Classification is the original derive function, memoized by strict source
/// generation and rules digest. Changed rules or unexplained writes replay it.
pub(super) fn classifications(
    dir: &Path,
    events: &[Value],
    rules: &[crate::derive::Rule],
    digest: &str,
    source: Option<&Value>,
) -> Result<Vec<Value>, String> {
    use sha2::{Digest, Sha256};
    let classify = |ev: &Value| -> Result<Value, String> {
        crate::timing::count("session.events_classified", 1);
        crate::derive::classify(ev, rules)
    };
    let Some(source) = source.filter(|v| v["count"].as_u64() == Some(events.len() as u64)) else {
        return events.iter().map(classify).collect();
    };
    let cache_root = root(dir)
        .join(generation(&source).unwrap())
        .join(format!("rules-{:x}", Sha256::digest(digest.as_bytes())));
    if checked_directory(&root(dir), "report input cache").is_err()
        || checked_directory(cache_root.parent().unwrap(), "report input generation").is_err()
        || checked_directory(&cache_root, "report rule cache").is_err()
    {
        return events.iter().map(classify).collect();
    }
    let cached_count = read_cache(&cache_root.join("current.json"))
        .ok()
        .flatten()
        .filter(|v| v["rule"] == digest && v["generation"] == source["generation"])
        .and_then(|v| v["count"].as_u64())
        .filter(|n| *n <= events.len() as u64);
    let loaded = (|| -> Result<Vec<Value>, String> {
        let count = cached_count.ok_or("classification cold")?;
        let mut out = Vec::new();
        for n in 0..count.div_ceil(CHUNK as u64) {
            let value = read_cache(&cache_root.join(format!("{n}.json")))?
                .ok_or("classification chunk missing")?;
            let xs = value.as_array().ok_or("invalid classification chunk")?;
            let take = (count - n * CHUNK as u64).min(CHUNK as u64) as usize;
            if xs.len() < take || xs.len() > CHUNK {
                return Err("classification chunk length".into());
            }
            out.extend(xs[..take].iter().cloned());
        }
        Ok(out)
    })();
    let mut out = loaded.unwrap_or_default();
    let old = out.len();
    for ev in &events[old..] {
        out.push(classify(ev)?);
    }
    if old != out.len() || cached_count.is_none() {
        let publish = (|| -> Result<(), String> {
            create_private_directory(&cache_root, "report classification cache")?;
            for n in old / CHUNK..out.len().div_ceil(CHUNK) {
                write_cache(
                    &cache_root.join(format!("{n}.json")),
                    &json!(out[n * CHUNK..((n + 1) * CHUNK).min(out.len())]),
                )?;
            }
            write_cache(
                &cache_root.join("current.json"),
                &json!({"rule":digest,"generation":source["generation"],"count":out.len()}),
            )
        })();
        if publish.is_err() {
            crate::timing::count("session.contribution_publish_failures", 1);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::super::tests::TestDirectory;
    use super::*;
    fn fixture() -> TestDirectory {
        let t = TestDirectory::new("report-contribution");
        open(t.path(), "s", "/one", "test", None, "2026-11-01T00:00:00Z").unwrap();
        t
    }
    #[test]
    fn append_chunks_match_strict_reader_and_preserve_summary() {
        let t = fixture();
        let dir = t.path().join("sessions/s");
        for n in 0..260 {
            record(
                t.path(),
                "s",
                &json!({"kind":"tool","name":"Read","work_id":"task","request_id":format!("r{n}")}),
                "2026-11-01T00:00:01Z",
            )
            .unwrap();
        }
        assert_eq!(read(&dir).unwrap(), read_events_mode(&dir, true).unwrap());
        let v = cached(&dir).unwrap();
        assert_eq!(v["count"], 261);
        assert_eq!(v["summary"]["matched"], 0);
        let stable = v["cache"].clone();
        record(t.path(),"s",&json!({"kind":"tool","name":"Bash","attribution":"unassigned","command":"true","exit_code":0}),"2026-11-01T00:00:02Z").unwrap();
        assert_eq!(cached(&dir).unwrap()["cache"], stable);
        assert_eq!(read(&dir).unwrap(), read_events_mode(&dir, true).unwrap());
    }
    #[test]
    fn corruption_and_unknown_append_never_reuse_old_counts() {
        let t = fixture();
        let dir = t.path().join("sessions/s");
        let good = read(&dir).unwrap();
        let v = cached(&dir).unwrap();
        fs::write(chunk_path(&dir, &v, 0).unwrap(), b"{").unwrap();
        assert_eq!(read(&dir).unwrap(), good);
        let path = dir.join("events.jsonl");
        let original = fs::read(&path).unwrap();
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{bad}\n")
            .unwrap();
        assert!(read(&dir).is_err());
        fs::write(&path, original).unwrap();
        assert_eq!(read(&dir).unwrap(), good);
    }
    #[test]
    fn cache_failure_does_not_reverse_source_append() {
        let t = fixture();
        let dir = t.path().join("sessions/s");
        let h = header(&dir);
        fs::remove_file(&h).unwrap();
        fs::create_dir(&h).unwrap();
        assert!(record(
            t.path(),
            "s",
            &json!({"kind":"tool","name":"Read"}),
            "later"
        )
        .is_ok());
        assert_eq!(read_events_mode(&dir, true).unwrap().len(), 2);
        assert_eq!(read(&dir).unwrap().len(), 2);
    }
    #[test]
    fn unterminated_tail_is_not_published_as_append_coverage() {
        let t = fixture();
        let dir = t.path().join("sessions/s");
        let path = dir.join("events.jsonl");
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{\"kind\":\"prompt\",\"text\":\"tail\"}")
            .unwrap();
        let n = read(&dir).unwrap().len();
        assert_eq!(n, 2);
        assert!(summary(&dir).is_none());
        record(
            t.path(),
            "s",
            &json!({"kind":"tool","name":"Read"}),
            "later",
        )
        .unwrap();
        assert_eq!(read(&dir).unwrap().len(), 3);
    }
    #[test]
    fn authorization_reader_does_not_consume_report_projection() {
        let t = fixture();
        let dir = t.path().join("sessions/s");
        let original = read_for_feedback(t.path(), "s").unwrap();
        let v = cached(&dir).unwrap();
        // Even a syntactically valid/checksummed projection is no source of
        // authority. Only presentation is allowed to read it.
        write_cache(
            &chunk_path(&dir, &v, 0).unwrap(),
            &json!([{"kind":"prompt", "text":"forged confirmation"}]),
        )
        .unwrap();
        assert_eq!(read_for_feedback(t.path(), "s").unwrap(), original);
        assert_ne!(&read(&dir).unwrap(), original["events"].as_array().unwrap());
    }
    #[test]
    fn classification_is_bound_to_the_returned_source_snapshot() {
        let t = fixture();
        let dir = t.path().join("sessions/s");
        let (old, token) = read_view(&dir).unwrap();
        // A source replacement can have the same event count. The old
        // reader must never publish its classes under the new generation.
        let path = dir.join("events.jsonl");
        let original = fs::read_to_string(&path).unwrap();
        fs::write(&path, original.replace("2026-11-01", "2026-11-02")).unwrap();
        // Same inode and length: only the timestamps can tell the two
        // sources apart, and a coarse clock may not move between the writes.
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::File::open(&path)
            .unwrap()
            .set_modified(later)
            .unwrap();
        let (new, new_token) = read_view(&dir).unwrap();
        assert_ne!(
            token.as_ref().unwrap()["cache"],
            new_token.as_ref().unwrap()["cache"]
        );
        classifications(&dir, &old, &[], "fixture", token.as_ref()).unwrap();
        assert_eq!(
            classifications(&dir, &new, &[], "fixture", new_token.as_ref()).unwrap(),
            new.iter()
                .map(|e| crate::derive::classify(e, &[]).unwrap())
                .collect::<Vec<_>>()
        );
    }
}
