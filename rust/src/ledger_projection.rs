//! Disposable report-ledger folds. The JSONL remains the source; neither this
//! coverage hint nor the view can authorize a task or advance report provision.
use crate::checkpoint_format::{digest, parse_exact};
use crate::task_report::ledger_facts::{Facts, Key};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const RULE: &str = "report-ledger/v1";
const HINT: &str = ".append-coverage-v1.json";
const VIEW: &str = ".report-fold-v1";
const VIEW_LOCK: &str = ".report-fold-v1.lock";
const FAILED_AUDIT: &str = ".report-audit-failed-v1.json";
static IDS: AtomicU64 = AtomicU64::new(0);
type Parts = (HashMap<String, Value>, Vec<Value>);
fn err(e: impl std::fmt::Display) -> String {
    format!("report_ledger_unavailable:{e}")
}
fn stamp(f: &File) -> Result<Value, String> {
    let m = f.metadata().map_err(err)?;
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
fn unique() -> String {
    digest(
        format!(
            "{}:{:?}:{}",
            std::process::id(),
            std::time::SystemTime::now(),
            IDS.fetch_add(1, Ordering::Relaxed)
        )
        .as_bytes(),
    )
}
fn regular(path: &Path) -> Result<(), String> {
    let m = fs::symlink_metadata(path).map_err(err)?;
    if m.is_file() && !m.file_type().is_symlink() {
        Ok(())
    } else {
        Err(err("source_not_regular"))
    }
}
fn directory(path: &Path) -> Result<(), String> {
    let m = fs::symlink_metadata(path).map_err(err)?;
    if m.is_dir() && !m.file_type().is_symlink() {
        Ok(())
    } else {
        Err(err("directory_not_regular"))
    }
}
fn read_json(path: &Path, limit: u64) -> Result<Value, String> {
    regular(path)?;
    let mut f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(err)?;
    if !f.metadata().map_err(err)?.is_file() {
        return Err(err("source_not_regular"));
    }
    let mut bytes = Vec::new();
    (&mut f)
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(err)?;
    if bytes.len() as u64 > limit {
        return Err(err("view_size"));
    }
    parse_exact(&bytes).map_err(err)
}
fn atomic_json(path: &Path, value: &Value) -> Result<(), String> {
    replace_json(path, value, true)
}
// A coverage hint is a change signal, not a durable source receipt. Lost hints
// force reconstruction; durable view publication syncs the source first.
fn replace_json(path: &Path, value: &Value, durable: bool) -> Result<(), String> {
    let dir = path.parent().ok_or_else(|| err("no_parent"))?;
    directory(dir)?;
    if let Ok(m) = fs::symlink_metadata(path) {
        if !m.is_file() || m.file_type().is_symlink() {
            return Err(err("view_not_regular"));
        }
    }
    let temp = dir.join(format!(
        ".report-write-{}-{}",
        std::process::id(),
        IDS.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&temp)
            .map_err(err)?;
        let bytes = serde_json::to_vec(value).map_err(err)?;
        f.write_all(&bytes).map_err(err)?;
        if durable {
            f.sync_all().map_err(err)?;
        }
        fs::rename(&temp, path).map_err(err)?;
        if durable {
            File::open(dir).and_then(|d| d.sync_all()).map_err(err)?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}
fn envelope(body: Value) -> Value {
    let bytes = serde_json::to_vec(&body).expect("JSON");
    json!({"sha256":digest(&bytes),"body":body})
}
fn body(value: Value) -> Result<Value, String> {
    if value["sha256"].as_str()
        != Some(digest(&serde_json::to_vec(&value["body"]).map_err(err)?).as_str())
    {
        return Err(err("view_digest"));
    }
    Ok(value["body"].clone())
}

/// Coordination only: callers never wait for another process. In particular,
/// failure to acquire this lock must not prevent appending the source record.
pub(crate) struct SourceLock<'a>(&'a File);
impl Drop for SourceLock<'_> {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}
pub(crate) fn lock(file: &File) -> Result<Option<SourceLock<'_>>, String> {
    let _span = crate::timing::span("ledger.source_lock");
    try_lock(file)
}
fn try_lock(file: &File) -> Result<Option<SourceLock<'_>>, String> {
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::WouldBlock {
            return Ok(None);
        }
        return Err(err(error));
    }
    Ok(Some(SourceLock(file)))
}
pub(crate) fn before_append(prefix: &Path, file: &File) -> Value {
    let _span = crate::timing::span("ledger.coverage_read");
    let current = stamp(file).unwrap_or(Value::Null);
    let old = read_json(&prefix.join("ledger").join(HINT), 65536)
        .ok()
        .and_then(|v| body(v).ok());
    match old {
        Some(v) if v["stamp"] == current && v["epoch"].is_string() && v["schema"] == RULE => v,
        _ => json!({"schema":RULE,"epoch":unique(),"stamp":current}),
    }
}
/// A failed hint publication never changes the already-written source result.
/// Its old stamp will not match, so the next reader must rebuild from bytes.
pub(crate) fn after_append(prefix: &Path, file: &File, old: Value, written: u64) {
    let _span = crate::timing::span("ledger.coverage_update");
    let outcome = (|| {
        let after = stamp(file)?;
        if old["stamp"][2]
            .as_u64()
            .and_then(|n| n.checked_add(written))
            != after[2].as_u64()
            || old["stamp"][0] != after[0]
            || old["stamp"][1] != after[1]
        {
            return Err(err("source_changed"));
        }
        replace_json(
            &prefix.join("ledger").join(HINT),
            &envelope(json!({"schema":RULE,"epoch":old["epoch"],"stamp":after})),
            false,
        )
    })();
    if let Err(e) = outcome {
        eprintln!("Cord ledger coverage unavailable after append: {e}");
    }
}

fn view_lock(directory: &Path) -> Result<File, String> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(directory.join(VIEW_LOCK))
        .map_err(err)?;
    if !file.metadata().map_err(err)?.is_file() {
        return Err(err("view_lock_not_regular"));
    }
    Ok(file)
}

fn require_no_audit_failure(path: &Path) -> Result<(), String> {
    if fs::symlink_metadata(path).is_ok() {
        return Err(err(
            "audit_required:repair source and run memory audit-ledger",
        ));
    }
    Ok(())
}

// A busy/unwritable derived view is not a reason to wait behind another
// report. Read the authoritative source strictly, without touching the view.
fn uncached(prefix: &Path, failure_path: &Path) -> Result<(Parts, Value), String> {
    require_no_audit_failure(failure_path)?;
    let mut facts = Facts::default();
    crate::task_report::ledger_input::read(prefix, |v| facts.consume(v, true, |_, _, _| {}))?;
    require_no_audit_failure(failure_path)?;
    Ok((facts.into_parts(), Value::Null))
}

struct Snapshot {
    file: File,
    directory: PathBuf,
    path: PathBuf,
    initial: Value,
    dir_id: (u64, u64),
}
impl Snapshot {
    fn open(prefix: &Path) -> Result<Self, String> {
        let directory = prefix.join("ledger");
        directory_check(&directory)?;
        let dm = fs::metadata(&directory).map_err(err)?;
        let path = directory.join("projections.jsonl");
        regular(&path)?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
            .map_err(err)?;
        if !file.metadata().map_err(err)?.is_file() {
            return Err(err("source_not_regular"));
        }
        let initial = stamp(&file)?;
        Ok(Self {
            file,
            directory,
            path,
            initial,
            dir_id: (dm.dev(), dm.ino()),
        })
    }
    fn check(&self) -> Result<(), String> {
        directory_check(&self.directory)?;
        regular(&self.path)?;
        let dm = fs::metadata(&self.directory).map_err(err)?;
        let f = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&self.path)
            .map_err(err)?;
        if stamp(&self.file)? != self.initial
            || stamp(&f)? != self.initial
            || self.dir_id != (dm.dev(), dm.ino())
        {
            return Err(err("source_changed"));
        }
        Ok(())
    }
}
fn directory_check(path: &Path) -> Result<(), String> {
    directory(path)
}
fn bucket(key: &str) -> String {
    let hash = digest(key.as_bytes());
    let n = u8::from_str_radix(&hash[7..9], 16).expect("digest");
    format!("{:02x}", n % 32)
}
fn valid_bucket(k: &str) -> bool {
    k == "claims" || (k.len() == 2 && u8::from_str_radix(k, 16).is_ok_and(|v| v < 32))
}

struct View {
    facts: Facts,
    head: Value,
    dirty: HashSet<String>,
}
impl View {
    fn empty() -> Self {
        Self {
            facts: Facts::default(),
            head: json!({"schema":RULE,"covered":0,"rows":0,"chain":digest(b""),"buckets":{}}),
            dirty: HashSet::new(),
        }
    }
    fn load(dir: &Path, epoch: Option<&Value>, length: u64) -> Result<Self, String> {
        directory(dir)?;
        let head = body(read_json(&dir.join("HEAD.json"), 1024 * 1024)?)?;
        if head["schema"] != RULE
            || epoch.is_some_and(|e| head["epoch"] != *e)
            || head["covered"].as_u64().is_none_or(|n| n > length)
            || head["rows"].as_u64().is_none()
            || head["chain"]
                .as_str()
                .is_none_or(|s| !s.starts_with("sha256:") || s.len() != 71)
        {
            return Err(err("view_coverage"));
        }
        let refs = head["buckets"]
            .as_object()
            .ok_or_else(|| err("view_buckets"))?;
        let mut checkpoints = HashMap::new();
        let mut claims = Vec::new();
        for (key, expected) in refs {
            if !valid_bucket(key) {
                return Err(err("view_bucket_key"));
            }
            let value = read_json(&dir.join(format!("{key}.json")), 64 * 1024 * 1024)?;
            if expected.as_str() != Some(digest(&serde_json::to_vec(&value).map_err(err)?).as_str())
            {
                return Err(err("view_bucket_digest"));
            }
            if key == "claims" {
                claims = value.as_array().ok_or_else(|| err("view_claims"))?.clone();
            } else {
                for (k, v) in value.as_object().ok_or_else(|| err("view_checkpoints"))? {
                    if bucket(k) != *key {
                        return Err(err("view_bucket_membership"));
                    }
                    checkpoints.insert(k.clone(), v.clone());
                }
            }
            crate::timing::count("ledger.view_buckets", 1);
        }
        Ok(Self {
            facts: Facts::from_parts(checkpoints, claims),
            head,
            dirty: HashSet::new(),
        })
    }
    fn extend(&mut self, s: &Snapshot, start: u64, length: u64) -> Result<(), String> {
        let mut file = &s.file;
        file.seek(SeekFrom::Start(start)).map_err(err)?;
        let mut reader = BufReader::new(file.take(length - start));
        let mut chain = self.head["chain"].as_str().unwrap_or("").to_owned();
        let rows = self.head["rows"].as_u64().unwrap_or(0);
        let rows =
            crate::task_report::ledger_input::read_rows_from(&mut reader, rows, |row, line| {
                let mut bytes = chain.as_bytes().to_vec();
                bytes.extend_from_slice(line);
                chain = digest(&bytes);
                let dirty = &mut self.dirty;
                self.facts.consume(row, true, |key, _, _| {
                    dirty.insert(match key {
                        Key::Checkpoint(k) => bucket(k),
                        Key::Claim(_) => "claims".into(),
                    });
                });
            })?;
        self.head["covered"] = json!(length);
        self.head["rows"] = json!(rows);
        self.head["chain"] = json!(chain);
        Ok(())
    }
    fn publish(&mut self, dir: &Path, epoch: &Value) -> Result<(), String> {
        if !dir.exists() {
            fs::DirBuilder::new().mode(0o700).create(dir).map_err(err)?;
        }
        directory(dir)?;
        let (checkpoints, claims) = self.facts.parts();
        for key in &self.dirty {
            let value = if key == "claims" {
                json!(claims)
            } else {
                Value::Object(
                    checkpoints
                        .iter()
                        .filter(|(k, _)| bucket(k) == *key)
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                )
            };
            atomic_json(&dir.join(format!("{key}.json")), &value)?;
            self.head["buckets"][key] = json!(digest(&serde_json::to_vec(&value).map_err(err)?));
            crate::timing::count("ledger.view_bucket_writes", 1);
        }
        self.head["epoch"] = epoch.clone();
        atomic_json(&dir.join("HEAD.json"), &envelope(self.head.clone()))
    }
}

fn read_once(prefix: &Path, audit: bool) -> Result<(Parts, Value), String> {
    let snapshot = Snapshot::open(prefix)?;
    let failure_path = snapshot.directory.join(FAILED_AUDIT);
    if !audit {
        require_no_audit_failure(&failure_path)?;
    }
    // Only derived readers/publishers share this lock; source writers never
    // acquire it. A competing report falls back to strict source reading.
    let mutex = view_lock(&snapshot.directory);
    let guard = {
        let _span = crate::timing::span("ledger.view_lock");
        mutex
            .as_ref()
            .ok()
            .and_then(|file| try_lock(file).ok().flatten())
    };
    if guard.is_none() {
        if audit {
            return Err(err("audit_view_busy_or_unavailable:retry audit"));
        }
        crate::timing::count("ledger.view_busy_fallbacks", 1);
        return uncached(prefix, &failure_path);
    }
    let length = snapshot.initial[2]
        .as_u64()
        .ok_or_else(|| err("source_length"))?;
    let hint_path = snapshot.directory.join(HINT);
    let observed_hint = read_json(&hint_path, 65536).ok();
    let hint = before_append(prefix, &snapshot.file);
    snapshot.check()?;
    let epoch = hint["epoch"].clone();
    let dir = snapshot.directory.join(VIEW);
    // Audit compares old covered bytes even if an unobserved writer changed
    // the generation. Hot reads accept only a matching managed generation.
    let loaded = View::load(
        &dir,
        if audit { None } else { Some(&epoch) },
        if audit { u64::MAX } else { length },
    )
    .ok();
    let warm = loaded.is_some();
    if audit && fs::symlink_metadata(&failure_path).is_ok() && !warm {
        return Err(err(
            "audit_recovery_checkpoint_unavailable:restore verified source and prior view",
        ));
    }
    let mut view;
    let changed;
    if audit {
        view = View::empty();
        if let Some(old) = loaded {
            let covered = old.head["covered"].as_u64().unwrap();
            if covered > length {
                snapshot.check()?;
                atomic_json(
                    &failure_path,
                    &json!({"schema":RULE,"reason":"covered_prefix_truncated"}),
                )?;
                return Err(err("audit_diverged:covered_prefix_truncated"));
            }
            view.extend(&snapshot, 0, covered)?;
            if view.head["chain"] != old.head["chain"] || view.facts.parts() != old.facts.parts() {
                snapshot.check()?;
                // Keep the previous checkpoint for a repaired-source audit.
                // Do not let the next hot read silently bless the new bytes.
                atomic_json(
                    &failure_path,
                    &json!({"schema":RULE,"reason":"covered_prefix_diverged"}),
                )
                .map_err(|e| err(format!("audit_diverged:failure_record_unavailable:{e}")))?;
                return Err(err("audit_diverged:covered_prefix"));
            }
            view.extend(&snapshot, covered, length)?;
        } else {
            view.extend(&snapshot, 0, length)?;
        }
        changed = true;
    } else {
        view = loaded.unwrap_or_else(View::empty);
        let from = view.head["covered"].as_u64().unwrap_or(0);
        changed = !warm || from != length;
        if changed {
            view.extend(&snapshot, from, length)?;
        }
    }
    snapshot.check()?;
    if changed {
        // Parsing and all fsyncs/bucket writes are outside the source lock.
        // Facts already passed their snapshot check. A later change may skip
        // persistence without turning those checked facts into partial input.
        let publication = (|| {
            snapshot.file.sync_all().map_err(err)?;
            let Some(source_guard) = lock(&snapshot.file)? else {
                crate::timing::count("ledger.view_publish_skipped", 1);
                return Ok(());
            };
            if snapshot.check().is_err() || read_json(&hint_path, 65536).ok() != observed_hint {
                crate::timing::count("ledger.view_publish_skipped", 1);
                return Ok(());
            }
            // The hint is disposable, not a durable receipt. If it is lost,
            // readers rebuild. Its small rename is the only publisher write
            // under the source lock; syncing belongs to the source/view path.
            replace_json(&hint_path, &envelope(hint), false)?;
            drop(source_guard);
            view.publish(&dir, &epoch)
        })();
        if let Err(e) = publication {
            crate::timing::count("ledger.view_publish_failures", 1);
            eprintln!("Cord report view not persisted (source read succeeded): {e}");
        }
    }
    // An audit may clear a known failure only while its checked source still
    // matches; ordinary reports return the snapshot checked before publishing.
    if audit {
        snapshot.check()?;
    }
    if audit && fs::symlink_metadata(&failure_path).is_ok() {
        fs::remove_file(&failure_path).map_err(err)?;
        File::open(&snapshot.directory)
            .and_then(|f| f.sync_all())
            .map_err(err)?;
    }
    let receipt = json!({"command":"ledger_audit","result":"pass","scope":"ledger bytes and report-ledger fold only; not capsule/session authorization",
        "source_bytes":length,"source_rows":view.head["rows"],"source_chain_sha256":view.head["chain"],"warm_before_audit":warm});
    Ok((view.facts.into_parts(), receipt))
}
/// Strict report inputs. A failed attempt owns all candidate facts.
pub(crate) fn read(prefix: &Path, collect_claims: bool) -> Result<Parts, String> {
    crate::task_report::ledger_input::retry(|| read_once(prefix, false))
        .map(|((map, claims), _)| (map, if collect_claims { claims } else { Vec::new() }))
}
/// Explicit management audit; no report is provided and no cursor is moved.
pub fn audit(prefix: &Path) -> Result<Value, String> {
    crate::task_report::ledger_input::retry(|| read_once(prefix, true)).map(|(_, receipt)| receipt)
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .join(format!("cord-ledger-view-{}", unique().replace(':', "-")));
            fs::create_dir_all(path.join("ledger")).unwrap();
            fs::write(path.join("ledger/projections.jsonl"), b"").unwrap();
            Self(path)
        }
        fn source(&self) -> PathBuf {
            self.0.join("ledger/projections.jsonl")
        }
        fn view(&self) -> PathBuf {
            self.0.join("ledger").join(VIEW)
        }
        fn append(&self, row: Value) {
            crate::checkpoint_ledger::append(&self.0, &row).unwrap();
        }
        fn checkpoint(&self, key: &str, ts: &str) {
            self.append(json!({"kind":"checkpoint","capsule_sha256":key,"ts":ts}));
        }
        fn head(&self) -> Value {
            body(read_json(&self.view().join("HEAD.json"), 65536).unwrap()).unwrap()
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn managed_suffix_matches_full_fold_and_idle_read_does_not_publish() {
        let t = Temp::new();
        t.checkpoint("one", "old");
        t.append(json!({"kind":"projection","ignored":"payload"}));
        let first = read(&t.0, true).unwrap();
        assert_eq!(first.0["one"]["ts"], "old");
        let head = fs::metadata(t.view().join("HEAD.json")).unwrap();
        let hint = fs::metadata(t.0.join("ledger").join(HINT)).unwrap();
        assert_eq!(read(&t.0, true).unwrap(), first);
        assert_eq!(
            fs::metadata(t.view().join("HEAD.json")).unwrap().ino(),
            head.ino()
        );
        assert_eq!(
            fs::metadata(t.0.join("ledger").join(HINT)).unwrap().ino(),
            hint.ino()
        );
        let epoch = t.head()["epoch"].clone();
        t.checkpoint("one", "new");
        t.append(json!({"kind":"requirement_backing","claim":"x"}));
        t.append(json!({"kind":"requirement_backing","claim":"x"}));
        let tail = read(&t.0, true).unwrap();
        assert_eq!(tail.0["one"]["ts"], "new");
        assert_eq!(tail.1.len(), 2);
        assert_eq!(t.head()["epoch"], epoch);
        let mut full = Facts::default();
        crate::task_report::ledger_input::read(&t.0, |v| full.consume(v, true, |_, _, _| {}))
            .unwrap();
        assert_eq!(tail, full.into_parts());
        assert!(read(&t.0, false).unwrap().1.is_empty());
    }
    #[test]
    fn legacy_append_and_replacement_rebuild_instead_of_trusting_old_coverage() {
        let t = Temp::new();
        t.checkpoint("one", "old");
        read(&t.0, true).unwrap();
        let epoch = t.head()["epoch"].clone();
        OpenOptions::new()
            .append(true)
            .open(t.source())
            .unwrap()
            .write_all(b"{\"kind\":\"checkpoint\",\"capsule_sha256\":\"two\"}\n")
            .unwrap();
        assert_eq!(read(&t.0, true).unwrap().0.len(), 2);
        assert_ne!(t.head()["epoch"], epoch);
        fs::rename(t.source(), t.source().with_extension("old")).unwrap();
        fs::write(t.source(), b"{}\n").unwrap();
        assert!(read(&t.0, true).unwrap().0.is_empty());
    }
    #[test]
    fn broken_view_is_disposable_but_broken_source_never_is() {
        let t = Temp::new();
        t.checkpoint("one", "old");
        let expected = read(&t.0, true).unwrap();
        fs::write(t.view().join(format!("{}.json", bucket("one"))), b"{}").unwrap();
        assert_eq!(read(&t.0, true).unwrap(), expected);
        let raw = fs::read(t.source()).unwrap();
        for bad in [
            b"{\"x\":1,\"x\":2}\n".as_slice(),
            b"[]\n",
            b"{}",
            b"bad\n",
            b"{\"x\":\"\xff\"}\n",
        ] {
            fs::write(t.source(), bad).unwrap();
            assert!(read(&t.0, true)
                .unwrap_err()
                .starts_with("report_ledger_unavailable:"));
        }
        fs::write(t.source(), raw).unwrap();
        assert_eq!(read(&t.0, true).unwrap(), expected);
    }
    #[test]
    fn failed_hint_or_bucket_publication_does_not_roll_back_source() {
        let t = Temp::new();
        fs::create_dir(t.0.join("ledger").join(HINT)).unwrap();
        t.checkpoint("one", "old");
        assert!(read(&t.0, true).unwrap().0.contains_key("one"));
        fs::remove_dir(t.0.join("ledger").join(HINT)).unwrap();
        fs::write(t.view(), b"blocked").unwrap();
        t.checkpoint("two", "new");
        assert_eq!(read(&t.0, true).unwrap().0.len(), 2);
        assert!(audit(&t.0).is_ok());
    }
    #[test]
    fn explicit_audit_detects_changed_ignored_bytes_and_blocks_until_repaired() {
        let t = Temp::new();
        t.append(json!({"kind":"projection","ignored":"original"}));
        read(&t.0, true).unwrap();
        let raw = fs::read(t.source()).unwrap();
        fs::write(
            t.source(),
            String::from_utf8(raw.clone())
                .unwrap()
                .replace("original", "modified"),
        )
        .unwrap();
        assert!(audit(&t.0).unwrap_err().contains("audit_diverged"));
        assert!(read(&t.0, true).unwrap_err().contains("audit_required"));
        let head = fs::read(t.view().join("HEAD.json")).unwrap();
        fs::remove_file(t.view().join("HEAD.json")).unwrap();
        assert!(audit(&t.0)
            .unwrap_err()
            .contains("audit_recovery_checkpoint_unavailable"));
        fs::write(t.view().join("HEAD.json"), head).unwrap();
        // The old checkpoint survives the failed audit; restoration is checked.
        fs::write(t.source(), raw).unwrap();
        assert!(audit(&t.0).is_ok());
        assert!(read(&t.0, true).is_ok());
    }
    #[test]
    fn explicit_audit_detects_truncation_and_accepts_append() {
        let t = Temp::new();
        t.checkpoint("one", "a");
        read(&t.0, true).unwrap();
        t.checkpoint("two", "b");
        assert_eq!(audit(&t.0).unwrap()["source_rows"], 2);
        fs::write(t.source(), b"").unwrap();
        assert!(audit(&t.0).unwrap_err().contains("audit_diverged"));
        assert!(read(&t.0, true).is_err());
    }
    #[test]
    fn untrusted_paths_are_not_followed() {
        use std::os::unix::fs::symlink;
        let t = Temp::new();
        t.checkpoint("one", "a");
        let expected = read(&t.0, true).unwrap();
        let other = t.0.join("other");
        fs::create_dir(&other).unwrap();
        fs::remove_dir_all(t.view()).unwrap();
        symlink(&other, t.view()).unwrap();
        assert_eq!(read(&t.0, true).unwrap(), expected);
        assert_eq!(fs::read_dir(other).unwrap().count(), 0);
        let outside = t.0.join("outside");
        fs::rename(t.source(), &outside).unwrap();
        symlink(&outside, t.source()).unwrap();
        assert!(read(&t.0, true).is_err());
    }
    #[test]
    fn busy_source_lock_never_blocks_append_or_refreshes_old_coverage() {
        let t = Temp::new();
        t.checkpoint("one", "a");
        read(&t.0, true).unwrap();
        let old_epoch = t.head()["epoch"].clone();
        let hint = fs::read(t.0.join("ledger").join(HINT)).unwrap();
        let f = File::open(t.source()).unwrap();
        let guard = lock(&f).unwrap().unwrap();
        let path = t.0.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let result = crate::checkpoint_ledger::append(
                &path,
                &json!({"kind":"checkpoint","capsule_sha256":"two"}),
            );
            tx.send(result).unwrap();
        });
        let result = rx.recv_timeout(std::time::Duration::from_secs(5));
        drop(guard);
        handle.join().unwrap();
        result.unwrap().unwrap();
        assert_eq!(fs::read(t.0.join("ledger").join(HINT)).unwrap(), hint);
        // A following managed append must reset the generation, not certify
        // the skipped writer under the old coverage.
        t.checkpoint("three", "c");
        assert_eq!(read(&t.0, true).unwrap().0.len(), 3);
        assert_ne!(t.head()["epoch"], old_epoch);
    }

    #[test]
    fn busy_view_falls_back_without_publishing_and_keeps_audit_failure() {
        let t = Temp::new();
        t.checkpoint("one", "a");
        read(&t.0, true).unwrap();
        let head = fs::read(t.view().join("HEAD.json")).unwrap();
        let file = view_lock(&t.0.join("ledger")).unwrap();
        let guard = lock(&file).unwrap().unwrap();
        t.checkpoint("two", "b");
        assert_eq!(read(&t.0, true).unwrap().0.len(), 2);
        assert_eq!(fs::read(t.view().join("HEAD.json")).unwrap(), head);
        assert!(audit(&t.0).unwrap_err().contains("audit_view_busy"));
        fs::write(t.0.join("ledger").join(FAILED_AUDIT), b"{}").unwrap();
        assert!(read(&t.0, true).unwrap_err().contains("audit_required"));
        drop(guard);
        assert!(audit(&t.0).is_ok());
    }
}
