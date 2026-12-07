//! Rebuildable workspace navigation. The active-index writer is the coverage
//! owner: a snapshot is usable only while its root/legacy/writer stamps match
//! and no source mutation is pending. Rebuild reads never hold the writer lock.
use super::*;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const FORMAT: u64 = 4;
fn root(prefix: &Path) -> PathBuf {
    prefix.join("sessions/.active-index/catalog")
}
fn manifest(prefix: &Path) -> PathBuf {
    root(prefix).join("current.json")
}
/// Advisory construction ownership only. Source writers never take this lock;
/// the active-index coverage CAS remains the sole publication authority.
struct RebuildGuard(File);
impl Drop for RebuildGuard {
    fn drop(&mut self) {
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}
fn try_rebuild(prefix: &Path) -> Result<Option<RebuildGuard>, String> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(root(prefix).join("rebuild.lock"))
        .map_err(|e| e.to_string())?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("invalid catalog rebuild lock".into());
    }
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        Ok(Some(RebuildGuard(file)))
    } else {
        let e = std::io::Error::last_os_error();
        if e.kind() == std::io::ErrorKind::WouldBlock {
            Ok(None)
        } else {
            Err(e.to_string())
        }
    }
}
fn key(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}
fn stamp(path: &Path) -> Result<Value, String> {
    use std::os::unix::fs::MetadataExt;
    Ok(match checked_metadata(path, "session catalog coverage")? {
        None => Value::Null,
        Some(m) => json!([
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec()
        ]),
    })
}
fn coverage(prefix: &Path) -> Result<Value, String> {
    Ok(json!([
        stamp(&prefix.join("sessions"))?,
        stamp(&prefix.join("sessions/.active-index/candidates.json"))?,
        stamp(&prefix.join("sessions/.index-invalidated"))?,
        stamp(&root(prefix).join("audit-epoch.json"))?,
    ]))
}
/// An explicit source audit or a known failed read invalidates cumulative
/// display facts before touching old bytes. This is only a cache generation,
/// not an audit pass/fail ledger.
pub(super) fn invalidate(prefix: &Path) -> Result<(), String> {
    if checked_directory(&root(prefix), "session catalog")?.is_some() {
        write_cache(
            &root(prefix).join("audit-epoch.json"),
            &json!(unique_generation()),
        )?;
    }
    Ok(())
}
fn clean(prefix: &Path) -> Result<bool, String> {
    Ok(active_index::dirty_names(prefix)?.is_empty())
}
fn valid_generation(v: &Value) -> Option<&str> {
    let s = v["generation"].as_str()?;
    (v["version"] == FORMAT
        && !s.is_empty()
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    .then_some(s)
}
/// Called inside the existing short index critical section, before mutation.
/// Unknown/old writers cannot have their coverage silently blessed by the next
/// known writer: a mismatching manifest is never advanced.
pub(super) fn before(prefix: &Path) -> Option<Value> {
    checked_directory(&prefix.join("sessions/.active-index"), "session index").ok()??;
    checked_directory(&root(prefix), "session catalog").ok()??;
    let v = read_cache(&manifest(prefix)).ok()??;
    valid_generation(&v)?;
    (v["coverage"] == coverage(prefix).ok()?).then_some(v)
}
fn scope_dir(prefix: &Path, v: &Value, workspace: &str) -> Result<PathBuf, String> {
    let generation = valid_generation(v).ok_or("invalid session catalog generation")?;
    let base = root(prefix);
    checked_directory(&base, "session catalog")?;
    checked_directory(&base.join(generation), "session catalog generation")?;
    let scope = base.join(generation).join(key(workspace));
    checked_directory(&scope, "session catalog workspace")?;
    Ok(scope)
}
fn put(prefix: &Path, v: &mut Value, sid: &str, meta: &Map<String, Value>) -> Result<(), String> {
    let workspace = meta
        .get("workspace")
        .and_then(Value::as_str)
        .ok_or("session workspace missing")?;
    let dir = scope_dir(prefix, v, workspace)?;
    create_private_directory(dir.parent().unwrap(), "session catalog generation")?;
    create_private_directory(&dir, "session catalog workspace")?;
    let bucket = &key(sid)[..2];
    let path = dir.join(format!("{bucket}.json"));
    let known = v["workspaces"].get(key(workspace)).is_some();
    let mut buckets = match read_cache(&dir.join("index.json"))? {
        Some(v) => v,
        None if !known => json!({}),
        None => return Err("session catalog index missing".into()),
    };
    let mut rows = match read_cache(&path)? {
        Some(v) => v,
        None if buckets.get(bucket).is_none() => json!({}),
        None => return Err("session catalog bucket missing".into()),
    };
    let mut aggregate = match read_cache(&dir.join("summary.json"))? {
        Some(v) => v,
        None if !known => json!({"summary":contribution::summary_empty(),"unknown":0}),
        None => return Err("session catalog summary missing".into()),
    };
    let entries = rows
        .as_object_mut()
        .ok_or("invalid session catalog bucket")?;
    if let Some(old) = entries.get(sid) {
        if old["summary"].is_object() {
            contribution::combine(&mut aggregate["summary"], &old["summary"], true)?;
        } else {
            aggregate["unknown"] = json!(aggregate["unknown"]
                .as_u64()
                .ok_or("invalid unknown count")?
                .checked_sub(1)
                .ok_or("invalid unknown count")?);
        }
    }
    let entry = source_entry(prefix, sid, meta, false)?;
    add_entry(&mut aggregate, &entry)?;
    entries.insert(sid.into(), entry);
    write_cache(&dir.join("summary.json"), &aggregate)?;
    write_cache(&path, &rows)?;
    buckets
        .as_object_mut()
        .ok_or("invalid session catalog index")?
        .insert(bucket.into(), json!(true));
    write_cache(&dir.join("index.json"), &buckets)?;
    v["workspaces"]
        .as_object_mut()
        .ok_or("catalog workspace set missing")?
        .insert(key(workspace), json!(true));
    Ok(())
}
/// The same row and aggregate rules serve incremental writers and cold builds.
/// Only a cold reader may rebuild missing contributions; source writers do not.
fn source_entry(
    prefix: &Path,
    sid: &str,
    meta: &Map<String, Value>,
    rebuild: bool,
) -> Result<Value, String> {
    let directory = prefix.join("sessions").join(sid);
    let mut facts = contribution::facts(&directory);
    if rebuild && facts.is_none() {
        let _ = contribution::read_view(&directory);
        facts = contribution::facts(&directory);
    }
    Ok(
        json!({"meta":meta,"summary":facts.as_ref().map(|v|v["summary"].clone()),
        "members":facts.as_ref().map(|v|v["members"].clone()),
        "meta_stamp":stamp(&directory.join("meta.json"))?,
        "source_stamp":stamp(&directory.join("events.jsonl"))?}),
    )
}
fn add_entry(aggregate: &mut Value, entry: &Value) -> Result<(), String> {
    if entry["summary"].is_object() {
        contribution::combine(&mut aggregate["summary"], &entry["summary"], false)
    } else {
        aggregate["unknown"] = json!(aggregate["unknown"]
            .as_u64()
            .ok_or("invalid unknown count")?
            .checked_add(1)
            .ok_or("contribution count overflow")?);
        Ok(())
    }
}

/// An invisible generation is built bucket by bucket, not by repeatedly
/// reading and rewriting its index, summary and partially populated buckets.
/// Hold references into the existing scan; only one bucket's values are added
/// to memory at a time. The caller retains the original coverage CAS.
fn stage(
    prefix: &Path,
    v: &mut Value,
    rows: &[(String, Map<String, Value>)],
) -> Result<(), String> {
    let mut scopes = BTreeMap::<&str, BTreeMap<String, Vec<usize>>>::new();
    for (n, (sid, meta)) in rows.iter().enumerate() {
        let workspace = meta
            .get("workspace")
            .and_then(Value::as_str)
            .ok_or("session workspace missing")?;
        scopes
            .entry(workspace)
            .or_default()
            .entry(key(sid)[..2].to_owned())
            .or_default()
            .push(n);
    }
    for (workspace, buckets) in scopes {
        let dir = scope_dir(prefix, v, workspace)?;
        create_private_directory(dir.parent().unwrap(), "session catalog generation")?;
        create_private_directory(&dir, "session catalog workspace")?;
        let mut index = json!({});
        let mut aggregate = json!({"summary":contribution::summary_empty(),"unknown":0});
        for (bucket, positions) in buckets {
            let mut entries = Map::new();
            for n in positions {
                let (sid, meta) = &rows[n];
                let entry = source_entry(prefix, sid, meta, true)?;
                add_entry(&mut aggregate, &entry)?;
                entries.insert(sid.clone(), entry);
                crate::timing::count("session.catalog_stage_rows", 1);
            }
            write_cache(&dir.join(format!("{bucket}.json")), &Value::Object(entries))?;
            crate::timing::count("session.catalog_stage_bucket_writes", 1);
            index[&bucket] = json!(true);
        }
        write_cache(&dir.join("summary.json"), &aggregate)?;
        write_cache(&dir.join("index.json"), &index)?;
        crate::timing::count("session.catalog_stage_scope_writes", 2);
        v["workspaces"]
            .as_object_mut()
            .ok_or("catalog workspace set missing")?
            .insert(key(workspace), json!(true));
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    // Deterministic writer/publication races, without a production switch.
    static AFTER_STAGE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

/// No source result depends on this best-effort publication. If it fails, the
/// old coverage no longer matches and the next query uses the original reader.
pub(super) fn after(prefix: &Path, prior: Option<Value>, row: Option<(&str, &Map<String, Value>)>) {
    let Some(mut v) = prior else { return };
    let result = (|| -> Result<(), String> {
        if let Some((sid, meta)) = row {
            put(prefix, &mut v, sid, meta)?;
        }
        v["coverage"] = coverage(prefix)?;
        v["revision"] = json!(unique_generation());
        write_cache(&manifest(prefix), &v)
    })();
    if result.is_err() {
        crate::timing::count("session.catalog_publish_failures", 1);
    }
}
fn load(
    prefix: &Path,
    workspace: &str,
    v: &Value,
    work: Option<&str>,
) -> Result<Vec<Value>, String> {
    crate::timing::count("session.catalog_load_calls", 1);
    let dir = scope_dir(prefix, v, workspace)?;
    let Some(buckets) = read_cache(&dir.join("index.json"))? else {
        // Absence is only valid when the workspace has no published directory.
        if v["workspaces"].get(key(workspace)).is_some() || dir.exists() {
            return Err("session catalog index missing".into());
        }
        return Ok(Vec::new());
    };
    let mut rows = BTreeMap::new();
    for (bucket, present) in buckets.as_object().ok_or("invalid session catalog index")? {
        if *present != true
            || bucket.len() != 2
            || !bucket
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err("invalid session catalog bucket key".into());
        }
        let part = read_cache(&dir.join(format!("{bucket}.json")))?
            .ok_or("session catalog bucket missing")?;
        crate::timing::count("session.catalog_buckets", 1);
        for (sid, entry) in part.as_object().ok_or("invalid session catalog bucket")? {
            query_budget::entry()?;
            let meta = &entry["meta"];
            if safe_id(sid)?.as_deref() != Some(sid) {
                return Err("invalid catalog session id".into());
            }
            let source = prefix.join("sessions").join(sid);
            crate::timing::count("session.catalog_source_stats", 2);
            if entry["meta_stamp"] != stamp(&source.join("meta.json"))?
                || entry["source_stamp"] != stamp(&source.join("events.jsonl"))?
            {
                return Err("session catalog source changed".into());
            }
            if &key(sid)[..2] != bucket
                || meta["workspace"] != workspace
                || meta["session_id"] != *sid
            {
                return Err("session catalog membership invalid".into());
            }
            crate::timing::count("session.catalog_rows", 1);
            // Every source stamp is still checked. A validated source with
            // no facts of this explicit task and no world-unassigned facts
            // contributes nothing to the report. Unknown coverage is read.
            if work.is_some_and(|id| {
                entry["members"].is_object()
                    && entry["members"].get(id).is_none()
                    && entry["summary"]["matched"] == 0
            }) {
                continue;
            }
            rows.insert(sid.clone(), meta.clone());
        }
    }
    Ok(rows.into_values().collect())
}
/// Explicit original-reader fallback. Also the baseline for equivalence tests.
fn scan(prefix: &Path, publish: bool) -> Result<Vec<(String, Map<String, Value>)>, String> {
    crate::timing::count("session.catalog_scan_calls", 1);
    let mut rows = Vec::new();
    for (sid, directory) in session_directories(prefix)? {
        if let Some(meta) = read_meta_mode(&directory, publish)? {
            rows.push((sid, meta));
        }
    }
    Ok(rows)
}
pub(super) fn sessions_for(prefix: &Path, workspace: &str) -> Result<Value, String> {
    sessions_for_mode(prefix, workspace, None)
}
fn cached_sessions(
    prefix: &Path,
    workspace: &str,
    work: Option<&str>,
) -> Result<Option<Value>, String> {
    if let Some(v) = before(prefix) {
        if clean(prefix)? {
            if let Ok(rows) = load(prefix, workspace, &v, work) {
                if clean(prefix)? && before(prefix).as_ref() == Some(&v) {
                    crate::timing::count("session.catalog_hits", 1);
                    return Ok(Some(json!(rows)));
                }
            }
        }
    }
    Ok(None)
}
pub(super) fn sessions_for_mode(
    prefix: &Path,
    workspace: &str,
    work: Option<&str>,
) -> Result<Value, String> {
    crate::timing::count("session.catalog_query_calls", 1);
    if let Some(rows) = cached_sessions(prefix, workspace, work)? {
        return Ok(rows);
    }
    crate::timing::count("session.catalog_rebuilds", 1);
    // A query may publish under an existing native writer, but must not create
    // its index in a legacy/read-only prefix. Discovery still returns the scan.
    // A busy writer never waits for this read; publication is a non-blocking CAS.
    let writable = checked_directory(&prefix.join("sessions/.active-index"), "session index")
        .and_then(|owner| owner.ok_or_else(|| "session index absent".to_string()))
        .and_then(|_| create_private_directory(&root(prefix), "session catalog"))
        .is_ok();
    let builder = if writable {
        match try_rebuild(prefix) {
            Ok(Some(guard)) => {
                crate::timing::count("session.catalog_build_acquired", 1);
                Some(guard)
            }
            Ok(None) => {
                crate::timing::count("session.catalog_build_busy", 1);
                None
            }
            Err(_) => {
                crate::timing::count("session.catalog_build_unavailable", 1);
                None
            }
        }
    } else {
        None
    };
    // Another builder may have published between the initial miss and our
    // acquisition. Reuse its validated result instead of replacing it again.
    if builder.is_some() {
        if let Some(rows) = cached_sessions(prefix, workspace, work)? {
            return Ok(rows);
        }
    }
    let before = coverage(prefix).ok();
    let was_clean = clean(prefix).unwrap_or(false);
    let rows = scan(prefix, builder.is_some())?;
    let result: Vec<_> = rows
        .iter()
        .filter(|(_, m)| m.get("workspace").and_then(Value::as_str) == Some(workspace))
        .map(|(_, m)| json!(m))
        .collect();
    // Stage outside the source/index lock. The generation is invisible until
    // current.json is replaced, so interruption cannot expose a partial set.
    if builder.is_some()
        && was_clean
        && before.is_some()
        && clean(prefix).unwrap_or(false)
        && coverage(prefix).ok() == before
    {
        let before = before.unwrap();
        let mut v = json!({"version":FORMAT,"generation":unique_generation(),"revision":unique_generation(),"coverage":before,"workspaces":{}});
        let stage = (|| -> Result<(), String> {
            stage(prefix, &mut v, &rows)?;
            #[cfg(test)]
            AFTER_STAGE.with(|slot| {
                let action = slot.borrow_mut().take();
                if let Some(action) = action {
                    action();
                }
            });
            let Some(_guard) = active_index::try_lock(prefix)? else {
                return Ok(());
            };
            if clean(prefix)? && coverage(prefix)? == before {
                v["coverage"] = coverage(prefix)?;
                write_cache(&manifest(prefix), &v)?;
            }
            Ok(())
        })();
        if stage.is_err() {
            crate::timing::count("session.catalog_publish_failures", 1);
        }
    }
    Ok(json!(result))
}

/// Constant-size output, with member-stamp checks proportional to this
/// workspace's sessions. No authorizing decision uses this projection.
pub(super) fn unassigned_summary(prefix: &Path, workspace: &str) -> Result<Value, String> {
    // Global coverage cannot detect an offline edit inside a member directory.
    if before(prefix).is_none() || !clean(prefix)? {
        let rows = sessions_for(prefix, workspace)?;
        if before(prefix).is_none() || !clean(prefix)? {
            // No publication owner, a busy builder/writer, or superseded
            // coverage: preserve the strict result without waiting or making
            // an absent derived manifest look like unavailable source facts.
            let entries = crate::task_report::unassigned_from_sessions(prefix, &rows)?;
            let mut summary = crate::task_report::unassigned_projection(entries, 0);
            summary.as_object_mut().unwrap().remove("entries");
            return Ok(summary);
        }
    }
    let v = before(prefix).ok_or("session_catalog_coverage_unavailable")?;
    if !clean(prefix)? {
        return Err("session_catalog_writer_pending".into());
    }
    let v = if load(prefix, workspace, &v, None).is_ok() {
        v
    } else {
        // A member changed under unchanged global coverage: an unknown or
        // older writer touched its originals. Re-derive that coverage once
        // from the originals now, instead of answering inconclusive until a
        // complete report happens to rebuild it. Damage stays inconclusive
        // through the unknown count; a repaired or legitimately appended
        // source becomes countable again.
        let rows = sessions_for_mode(prefix, workspace, None)?;
        match before(prefix) {
            Some(v) if clean(prefix)? && load(prefix, workspace, &v, None).is_ok() => v,
            _ => {
                // Publication did not happen (busy writer or changed
                // coverage): answer from the originals, strictly.
                let entries = crate::task_report::unassigned_from_sessions(prefix, &rows)?;
                let mut summary = crate::task_report::unassigned_projection(entries, 0);
                summary.as_object_mut().unwrap().remove("entries");
                return Ok(summary);
            }
        }
    };
    let dir = scope_dir(prefix, &v, workspace)?;
    let summary = if v["workspaces"].get(key(workspace)).is_none() {
        contribution::summary_empty()
    } else {
        let aggregate = read_cache(&dir.join("summary.json"))?.ok_or("session_summary_missing")?;
        if aggregate["unknown"] != 0 {
            return Err("session_summary_source_unavailable".into());
        }
        aggregate["summary"].clone()
    };
    if !clean(prefix)? || before(prefix).as_ref() != Some(&v) {
        return Err("session_summary_changed".into());
    }
    crate::timing::count("session.summary_hits", 1);
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::super::tests::TestDirectory;
    use super::*;
    fn setup() -> TestDirectory {
        let t = TestDirectory::new("catalog");
        open(t.path(), "a", "/one", "test", None, "1").unwrap();
        open(t.path(), "b", "/two", "test", None, "2").unwrap();
        t
    }
    fn expected(p: &Path, w: &str) -> Value {
        json!(scan(p, true)
            .unwrap()
            .into_iter()
            .filter(|(_, m)| m["workspace"] == w)
            .map(|(_, m)| m)
            .collect::<Vec<_>>())
    }
    #[test]
    fn builder_excludes_staging_not_readers_or_source_writers() {
        let t = setup();
        let p = t.path();
        let owned = p.to_path_buf();
        AFTER_STAGE.with(|s| {
            *s.borrow_mut() = Some(Box::new(move || {
                assert!(try_rebuild(&owned).unwrap().is_none());
                assert_eq!(
                    sessions_for(&owned, "/one").unwrap(),
                    expected(&owned, "/one")
                );
                // A competing query must not publish its own generation.
                assert!(!manifest(&owned).exists());
                record(
                    &owned,
                    "a",
                    &json!({"kind":"prompt","text":"write",
                    "attribution":"unassigned"}),
                    "4",
                )
                .unwrap();
                assert_eq!(unassigned_summary(&owned, "/one").unwrap()["matched"], 1);
            }));
        });
        sessions_for(p, "/one").unwrap();
        // The source mutation invalidates the first builder's coverage.
        assert!(!manifest(p).exists());
        assert_eq!(unassigned_summary(p, "/one").unwrap()["matched"], 1);
        assert!(before(p).is_some());
    }

    #[test]
    fn busy_builder_keeps_bad_sources_unknown_and_releases_after_unwind() {
        let t = setup();
        let p = t.path();
        create_private_directory(&root(p), "session catalog").unwrap();
        let guard = try_rebuild(p).unwrap().unwrap();
        assert_eq!(unassigned_summary(p, "/one").unwrap()["matched"], 0);
        fs::write(p.join("sessions/a/events.jsonl"), b"{broken\n").unwrap();
        assert!(unassigned_summary(p, "/one").is_err());
        assert!(!manifest(p).exists());
        let result = std::panic::catch_unwind(move || {
            let _guard = guard;
            panic!("fixture builder interruption");
        });
        assert!(result.is_err());
        assert!(try_rebuild(p).unwrap().is_some());
    }

    #[test]
    fn unsafe_rebuild_lock_never_changes_its_target_or_source_result() {
        let t = setup();
        let p = t.path();
        create_private_directory(&root(p), "session catalog").unwrap();
        let target = p.join("sentinel");
        fs::write(&target, "untouched").unwrap();
        std::os::unix::fs::symlink(&target, root(p).join("rebuild.lock")).unwrap();
        assert!(try_rebuild(p).is_err());
        assert_eq!(unassigned_summary(p, "/one").unwrap()["matched"], 0);
        assert_eq!(fs::read_to_string(target).unwrap(), "untouched");
        assert!(!manifest(p).exists());
    }
    #[test]
    fn bulk_stage_matches_incremental_rows_and_aggregates() {
        let t = setup();
        let p = t.path();
        for n in 0..24 {
            let sid = format!("batch-{n}");
            open(
                p,
                &sid,
                if n % 2 == 0 { "/one" } else { "/two" },
                "test",
                None,
                "3",
            )
            .unwrap();
            record(
                p,
                &sid,
                &json!({"kind":"prompt","text":"inspect","attribution":"unassigned"}),
                "4",
            )
            .unwrap();
        }
        // Unknown input remains unknown; it must not turn into an empty count.
        let rows = scan(p, true).unwrap();
        fs::write(p.join("sessions/b/events.jsonl"), b"{broken\n").unwrap();
        let version = |id| {
            json!({"version":FORMAT,"generation":id,"revision":id,
            "coverage":coverage(p).unwrap(),"workspaces":{}})
        };
        create_private_directory(&root(p), "session catalog").unwrap();
        let mut bulk = version("bulk");
        stage(p, &mut bulk, &rows).unwrap();
        let mut sequential = version("sequential");
        for (sid, meta) in &rows {
            put(p, &mut sequential, sid, meta).unwrap();
        }
        assert_eq!(bulk["workspaces"], sequential["workspaces"]);
        for workspace in ["/one", "/two"] {
            let a = scope_dir(p, &bulk, workspace).unwrap();
            let b = scope_dir(p, &sequential, workspace).unwrap();
            for name in ["index.json", "summary.json"] {
                assert_eq!(
                    read_cache(&a.join(name)).unwrap(),
                    read_cache(&b.join(name)).unwrap()
                );
            }
            let index = read_cache(&a.join("index.json")).unwrap().unwrap();
            for bucket in index.as_object().unwrap().keys() {
                assert_eq!(
                    read_cache(&a.join(format!("{bucket}.json"))).unwrap(),
                    read_cache(&b.join(format!("{bucket}.json"))).unwrap()
                );
            }
        }
    }

    #[test]
    fn writer_after_stage_wins_and_reader_does_not_publish_stale_generation() {
        let t = setup();
        let p = t.path();
        sessions_for(p, "/one").unwrap();
        invalidate(p).unwrap();
        let old = fs::read(manifest(p)).unwrap();
        let owned = p.to_path_buf();
        AFTER_STAGE.with(|s| {
            *s.borrow_mut() = Some(Box::new(move || {
                // Actual mutation owners must complete while the cold reader is
                // paused here. No reader lock is held during staged construction.
                record(
                    &owned,
                    "a",
                    &json!({"kind":"prompt","text":"writer","attribution":"unassigned"}),
                    "4",
                )
                .unwrap();
                open(&owned, "new", "/one", "test", None, "5").unwrap();
            }))
        });
        sessions_for(p, "/one").unwrap();
        assert_eq!(fs::read(manifest(p)).unwrap(), old);
        assert!(before(p).is_none());
        assert_eq!(sessions_for(p, "/one").unwrap(), expected(p, "/one"));
        assert_eq!(unassigned_summary(p, "/one").unwrap()["matched"], 1);
    }

    #[test]
    fn busy_publication_lock_keeps_strict_discovery_available() {
        let t = setup();
        let p = t.path();
        sessions_for(p, "/one").unwrap();
        invalidate(p).unwrap();
        let old = fs::read(manifest(p)).unwrap();
        let guard = active_index::try_lock(p).unwrap().unwrap();
        assert_eq!(sessions_for(p, "/one").unwrap(), expected(p, "/one"));
        assert_eq!(fs::read(manifest(p)).unwrap(), old);
        drop(guard);
        assert_eq!(sessions_for(p, "/one").unwrap(), expected(p, "/one"));
        assert!(before(p).is_some());
    }

    #[test]
    fn partial_stage_failure_never_changes_current_manifest() {
        let t = setup();
        let p = t.path();
        sessions_for(p, "/one").unwrap();
        let old = fs::read(manifest(p)).unwrap();
        let mut v = before(p).unwrap();
        v["generation"] = json!("unpublished");
        let dir = scope_dir(p, &v, "/two").unwrap();
        fs::create_dir_all(&dir).unwrap();
        // A directory at a required bucket path makes staging fail. Other
        // staged workspace files may exist, but no manifest selects them.
        fs::create_dir(dir.join(format!("{}.json", &key("b")[..2]))).unwrap();
        assert!(stage(p, &mut v, &scan(p, true).unwrap()).is_err());
        assert_eq!(fs::read(manifest(p)).unwrap(), old);
        assert_eq!(sessions_for(p, "/one").unwrap(), expected(p, "/one"));
    }

    #[test]
    fn cold_hot_append_lifecycle_and_new_membership_match_original() {
        let t = setup();
        let p = t.path();
        assert_eq!(sessions_for(p, "/one").unwrap(), expected(p, "/one"));
        assert!(before(p).is_some(), "cold publication");
        record(p, "a", &json!({"kind":"tool","name":"Read"}), "3").unwrap();
        assert!(before(p).is_some(), "append preserves coverage");
        assert_eq!(sessions_for(p, "/one").unwrap(), expected(p, "/one"));
        end(p, "a", "stopped", "4").unwrap();
        assert_eq!(sessions_for(p, "/one").unwrap(), expected(p, "/one"));
        reopen(p, "a", "5").unwrap();
        open(p, "c", "/one", "test", None, "6").unwrap();
        assert!(before(p).is_some(), "known creation preserves coverage");
        assert_eq!(sessions_for(p, "/one").unwrap(), expected(p, "/one"));
        assert_eq!(sessions_for(p, "/two").unwrap(), expected(p, "/two"));
    }
    #[test]
    fn unknown_directory_changes_and_damaged_bucket_rebuild() {
        let t = setup();
        let p = t.path();
        sessions_for(p, "/one").unwrap();
        let v = before(p).unwrap();
        fs::remove_file(scope_dir(p, &v, "/one").unwrap().join("index.json")).unwrap();
        assert_eq!(sessions_for(p, "/one").unwrap(), expected(p, "/one"));
        fs::rename(p.join("sessions/a"), p.join("sessions/gone")).unwrap();
        // A rename keeps the directory's length, and inside one coarse clock
        // tick its timestamps do not move either. Make the stamp differ
        // instead of relying on the host clock.
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::File::open(p.join("sessions"))
            .unwrap()
            .set_modified(later)
            .unwrap();
        assert!(before(p).is_none());
        // The original reader retains the recorded id; rebuilding must agree.
        assert_eq!(sessions_for(p, "/one").unwrap(), expected(p, "/one"));
    }
    #[test]
    fn old_writer_change_cannot_be_blessed_by_later_native_write() {
        let t = setup();
        let p = t.path();
        sessions_for(p, "/one").unwrap();
        let cache = p.join("sessions/.active-index/candidates.json");
        let bytes = fs::read(&cache).unwrap();
        fs::write(&cache, bytes).unwrap();
        // The rewrite keeps device, inode and length, and a coarse clock can
        // give it the timestamps of the write just before. Coverage is a
        // stamp comparison, so make the stamp differ instead of relying on
        // the host clock.
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::File::open(&cache)
            .unwrap()
            .set_modified(later)
            .unwrap();
        assert!(before(p).is_none());
        record(p, "b", &json!({"kind":"tool","name":"Read"}), "3").unwrap();
        assert!(before(p).is_none());
        assert_eq!(sessions_for(p, "/one").unwrap(), expected(p, "/one"));
    }
    #[test]
    fn interrupted_source_keeps_dirty_and_uses_original_reader() {
        let t = setup();
        let p = t.path();
        sessions_for(p, "/one").unwrap();
        active_index::invalidate(p, "a").unwrap();
        let dir = p.join("sessions/a");
        append_event(
            &dir,
            json!({"kind":"tool","name":"Read"})
                .as_object()
                .unwrap()
                .clone(),
            "3",
        )
        .unwrap();
        assert!(!clean(p).unwrap());
        assert_eq!(sessions_for(p, "/one").unwrap(), expected(p, "/one"));
        assert!(
            !clean(p).unwrap(),
            "query must not clear writer recovery hint"
        );
    }

    #[test]
    fn hot_summary_rejects_member_source_and_meta_changes_before_report() {
        let t = setup();
        let p = t.path();
        unassigned_summary(p, "/one").unwrap();
        let source = p.join("sessions/a/events.jsonl");
        let original = fs::read(&source).unwrap();
        let mut changed = original.clone();
        changed.extend_from_slice(b"{broken\n");
        fs::write(&source, changed).unwrap();
        assert!(before(p).is_some(), "global coverage is unchanged");
        assert!(unassigned_summary(p, "/one").is_err());
        assert!(unassigned_summary(p, "/two").is_ok());
        fs::write(&source, original).unwrap();
        sessions_for(p, "/one").unwrap();
        unassigned_summary(p, "/one").unwrap();
        fs::write(p.join("sessions/a/meta.json"), b"{broken").unwrap();
        assert!(before(p).is_some());
        assert!(unassigned_summary(p, "/one").is_err());
    }

    #[test]
    fn read_only_discovery_does_not_create_absent_writer_index() {
        let t = setup();
        let p = t.path();
        record(
            p,
            "a",
            &json!({"kind":"prompt","text":"original","attribution":"unassigned"}),
            "2",
        )
        .unwrap();
        fs::remove_dir_all(p.join("sessions/.active-index")).unwrap();
        assert!(active_index::try_lock(p).unwrap().is_none());
        for _ in 0..2 {
            assert_eq!(sessions_for(p, "/one").unwrap(), expected(p, "/one"));
            assert_eq!(unassigned_summary(p, "/one").unwrap()["matched"], 1);
            assert_eq!(unassigned_summary(p, "/two").unwrap()["matched"], 0);
            assert_eq!(unassigned_summary(p, "/absent").unwrap()["matched"], 0);
            assert!(!p.join("sessions/.active-index").exists());
        }
        fs::write(p.join("sessions/a/events.jsonl"), b"{broken\n").unwrap();
        assert!(unassigned_summary(p, "/one").is_err());
        assert!(!p.join("sessions/.active-index").exists());
    }

    #[test]
    fn hot_summary_recovers_after_member_repair_or_external_append() {
        let t = setup();
        let p = t.path();
        let strict = |w: &str| {
            crate::task_report::unassigned_from_sessions(
                p,
                &scan(p, true)
                    .map(|rows| {
                        json!(rows
                            .into_iter()
                            .filter(|(_, m)| m["workspace"] == w)
                            .map(|(_, m)| m)
                            .collect::<Vec<_>>())
                    })
                    .unwrap(),
            )
            .unwrap()
            .len() as u64
        };
        assert_eq!(
            unassigned_summary(p, "/one").unwrap()["matched"],
            strict("/one")
        );
        let source = p.join("sessions/a/events.jsonl");
        let original = fs::read(&source).unwrap();
        let mut damaged = original.clone();
        damaged.extend_from_slice(b"{broken\n");
        fs::write(&source, damaged).unwrap();
        assert!(unassigned_summary(p, "/one").is_err());
        // Repairing the bytes must heal the next hot query without a report.
        fs::write(&source, &original).unwrap();
        assert_eq!(
            unassigned_summary(p, "/one").unwrap()["matched"],
            strict("/one")
        );
        assert_eq!(
            unassigned_summary(p, "/one").unwrap()["matched"],
            strict("/one")
        );
        // A legitimate append by an unknown writer is counted, not stuck.
        let mut appended = original.clone();
        appended.extend_from_slice(
            b"{\"kind\":\"prompt\",\"text\":\"legacy writer\",\"attribution\":\"unassigned\"}\n",
        );
        fs::write(&source, appended).unwrap();
        let after = unassigned_summary(p, "/one").unwrap();
        assert_eq!(after["matched"], strict("/one"));
        assert_eq!(after["matched"].as_u64().unwrap(), 1);
        // Metadata-only changes (same bytes, new stamp) also heal.
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::File::open(&source)
            .unwrap()
            .set_modified(later)
            .unwrap();
        assert_eq!(
            unassigned_summary(p, "/one").unwrap()["matched"],
            strict("/one")
        );
        // Still-damaged sources stay inconclusive on every query.
        fs::write(&source, b"{broken\n").unwrap();
        assert!(unassigned_summary(p, "/one").is_err());
        assert!(unassigned_summary(p, "/one").is_err());
        assert!(unassigned_summary(p, "/two").is_ok());
    }
}
