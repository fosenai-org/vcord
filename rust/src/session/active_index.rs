//! Rebuildable projection of sessions that are active or still need folding.
//! Source events and metadata remain authoritative. No index lock is ever held
//! while acquiring a session lock.

use super::{
    create_private_directory, ensure_prefix, open_read_no_follow, read_cache, read_meta, safe_id,
    session_directories, write_cache,
};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

const INDEX_DIR: &str = ".active-index";
const CACHE: &str = "candidates.json";
const LISTING: &str = "listing.json";
const LEGACY_MARKER: &str = ".index-invalidated";
// A directory update may reuse its old timestamp on coarse filesystems. A
// saved stamp inside this window is never sufficient evidence of no change.
// Reads may rescan cold sessions during this interval after each root edit;
// an aged stamp returns to the ordinary O(1) metadata check.
const RACY_WINDOW_NS: i128 = 2_000_000_000;

#[cfg(test)]
thread_local! {
    static TEST_NOW_NS: std::cell::Cell<Option<i128>> = const { std::cell::Cell::new(None) };
}

fn now_ns() -> Option<i128> {
    #[cfg(test)]
    if let Some(value) = TEST_NOW_NS.with(|clock| clock.get()) {
        return Some(value);
    }
    let elapsed = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    Some(i128::from(elapsed.as_secs()) * 1_000_000_000 + i128::from(elapsed.subsec_nanos()))
}

#[cfg(test)]
pub(super) fn set_test_now_ns(value: Option<i128>) {
    TEST_NOW_NS.with(|clock| clock.set(value));
}

pub(super) fn recent_directory_time(seconds: i64, nanoseconds: i64) -> bool {
    let Some(now) = now_ns() else { return true };
    let stamp = i128::from(seconds) * 1_000_000_000 + i128::from(nanoseconds);
    now.saturating_sub(stamp) <= RACY_WINDOW_NS
}

struct RootStamp {
    text: String,
    racy: bool,
}

#[cfg(unix)]
pub(super) struct IndexLock(File);

#[cfg(unix)]
impl Drop for IndexLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

fn root(prefix: &Path) -> PathBuf {
    prefix.join("sessions")
}
fn index(prefix: &Path) -> PathBuf {
    root(prefix).join(INDEX_DIR)
}

pub(super) fn prepare(prefix: &Path) -> Result<(), String> {
    ensure_prefix(prefix)?;
    create_private_directory(&root(prefix), "sessions root")?;
    create_private_directory(&index(prefix), "session index")?;
    create_private_directory(
        &index(prefix).join("dirty"),
        "session index dirty directory",
    )
}

#[cfg(unix)]
fn lock(prefix: &Path) -> Result<IndexLock, String> {
    prepare(prefix)?;
    let path = index(prefix).join(".lock");
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW);
    let file = options
        .open(&path)
        .map_err(|e| format!("cannot open index lock {}: {e}", path.display()))?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err(format!(
            "index lock is not a regular file: {}",
            path.display()
        ));
    }
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(format!(
            "cannot lock session index {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }
    Ok(IndexLock(file))
}

/// Cold-query publication never waits for a source writer.
#[cfg(unix)]
pub(super) fn try_lock(prefix: &Path) -> Result<Option<IndexLock>, String> {
    // A query may publish only under an existing native writer's index. If it
    // disappeared after discovery, do not recreate it while taking the lock.
    if super::checked_directory(&index(prefix), "session index")?.is_none() {
        return Ok(None);
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(index(prefix).join(".lock"))
        .map_err(|e| e.to_string())?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("invalid index lock".into());
    }
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        Ok(Some(IndexLock(file)))
    } else {
        let e = std::io::Error::last_os_error();
        if e.kind() == std::io::ErrorKind::WouldBlock {
            Ok(None)
        } else {
            Err(e.to_string())
        }
    }
}

#[cfg(not(unix))]
fn lock(_prefix: &Path) -> Result<(), String> {
    Err("session index locking is unsupported on this platform".into())
}

fn observed_root_stamp(prefix: &Path) -> Result<RootStamp, String> {
    let path = root(prefix);
    let md = fs::symlink_metadata(&path)
        .map_err(|e| format!("cannot inspect sessions root {}: {e}", path.display()))?;
    if !md.is_dir() {
        return Err(format!(
            "sessions root is not a directory: {}",
            path.display()
        ));
    }
    let time = md
        .modified()
        .map_err(|e| format!("cannot inspect sessions root time: {e}"))?
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?;
    let racy = i64::try_from(time.as_secs()).map_or(true, |seconds| {
        recent_directory_time(seconds, i64::from(time.subsec_nanos()))
    });
    Ok(RootStamp {
        text: format!("{}:{}:{}", time.as_secs(), time.subsec_nanos(), md.len()),
        racy,
    })
}

#[cfg(test)]
fn root_stamp(prefix: &Path) -> Result<String, String> {
    Ok(observed_root_stamp(prefix)?.text)
}

pub(super) fn dirty_names(prefix: &Path) -> Result<BTreeSet<String>, String> {
    let mut names = BTreeSet::new();
    let path = index(prefix).join("dirty");
    for entry in fs::read_dir(&path)
        .map_err(|e| format!("cannot list index dirty directory {}: {e}", path.display()))?
    {
        super::query_budget::entry()?;
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| "non-UTF-8 index dirty entry".to_string())?;
        let md = fs::symlink_metadata(entry.path()).map_err(|e| e.to_string())?;
        if !md.is_file() {
            return Err(format!(
                "invalid index dirty entry: {}",
                entry.path().display()
            ));
        }
        names.insert(name);
    }
    Ok(names)
}

fn legacy_stamp(prefix: &Path) -> Result<Option<String>, String> {
    let path = root(prefix).join(LEGACY_MARKER);
    match fs::symlink_metadata(&path) {
        Ok(md) if md.is_file() => {
            // Python atomically replaces a random generation under our index
            // lock. Its post-write generation becomes the next cache key.
            if md.len() != 16 {
                return Err(format!(
                    "invalid legacy index marker length: {}",
                    path.display()
                ));
            }
            let mut bytes = Vec::new();
            open_read_no_follow(&path, "legacy index marker")?
                .take(17)
                .read_to_end(&mut bytes)
                .map_err(|e| format!("cannot read legacy index marker {}: {e}", path.display()))?;
            if bytes.len() != 16 {
                return Err(format!("legacy index marker changed: {}", path.display()));
            }
            Ok(Some(
                bytes
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<Vec<_>>()
                    .concat(),
            ))
        }
        Ok(_) => Err(format!("invalid legacy index marker: {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!(
            "cannot inspect legacy index marker {}: {e}",
            path.display()
        )),
    }
}

fn wanted(directory: &Path, meta: &Map<String, Value>) -> Result<bool, String> {
    // Native observations have no task attribution or publication obligation.
    if super::is_report_scope(meta) || crate::verification_events::is_unassigned_source(meta) {
        return Ok(false);
    }
    if !meta.get("ended").is_some_and(super::python_truthy) {
        return Ok(true);
    }
    let Some(folded) = meta.get("_cord_folded_bytes").and_then(Value::as_u64) else {
        return Ok(true);
    };
    let path = directory.join("events.jsonl");
    let length = match fs::symlink_metadata(&path) {
        Ok(md) if md.is_file() => md.len(),
        Ok(_) => {
            return Err(format!(
                "session events are not a regular file: {}",
                path.display()
            ))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        Err(e) => {
            return Err(format!(
                "cannot inspect session events {}: {e}",
                path.display()
            ))
        }
    };
    Ok(folded != length)
}

/// Session directories by name with their inode, from one readdir: no lstat
/// and no session file is opened. This is what the root stamp stands for
/// (which directories exist); changes inside a session directory reach the
/// index through dirty markers, as on the settled fast path.
fn listing(prefix: &Path) -> Result<BTreeMap<String, u64>, String> {
    #[cfg(unix)]
    use std::os::unix::fs::DirEntryExt;
    let path = root(prefix);
    let mut out = BTreeMap::new();
    for entry in fs::read_dir(&path)
        .map_err(|e| format!("cannot list sessions root {}: {e}", path.display()))?
    {
        super::query_budget::entry()?;
        let entry =
            entry.map_err(|e| format!("cannot read sessions root {}: {e}", path.display()))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| format!("session directory name is not UTF-8: {}", path.display()))?;
        if name == INDEX_DIR {
            continue;
        }
        // d_type where the filesystem reports it; lstat otherwise.
        let kind = entry.file_type().map_err(|e| e.to_string())?;
        if kind.is_symlink() {
            return Err(format!(
                "session directory must not be a symlink: {}",
                entry.path().display()
            ));
        }
        if !kind.is_dir() {
            continue;
        }
        #[cfg(unix)]
        let ino = entry.ino();
        #[cfg(not(unix))]
        let ino = 0;
        crate::timing::count("session.dirs_enumerated", 1);
        out.insert(name, ino);
    }
    Ok(out)
}

fn listing_value(entries: &BTreeMap<String, u64>) -> Value {
    json!({ "entries": entries })
}

struct Snapshot {
    names: BTreeSet<String>,
    /// The digest of the directory listing these names were derived from.
    listing_sha256: String,
    /// A listing to publish with this snapshot (None: unchanged).
    listing: Option<BTreeMap<String, u64>>,
}

fn classify(directory: &Path, name: &str, dirty: &BTreeSet<String>) -> Result<bool, String> {
    if dirty.contains(name) {
        return Ok(true);
    }
    match read_meta(directory)? {
        Some(meta) => wanted(directory, &meta),
        None => Ok(true),
    }
}

/// Classify every session from its metadata: the fallback when no usable
/// snapshot exists (first use, damaged cache, legacy writer generation).
fn rebuild(prefix: &Path, dirty: &BTreeSet<String>) -> Result<Snapshot, String> {
    let mut names = BTreeSet::new();
    for (name, directory) in session_directories(prefix)? {
        // As in refresh: unreadable metadata stays a candidate for its reader.
        if name != INDEX_DIR && classify(&directory, &name, dirty).unwrap_or(true) {
            names.insert(name);
        }
    }
    let entries = listing(prefix)?;
    Ok(Snapshot {
        names,
        listing_sha256: digest(&listing_value(&entries))?,
        listing: Some(entries),
    })
}

/// The root changed, or its stamp is too recent to vouch for "unchanged":
/// compare the directory listing instead of reading every session. The same
/// listing (same names, same inodes) keeps the names as they are. Otherwise
/// a directory present before with the same inode keeps its classification,
/// a new or replaced one is classified from its metadata as a rebuild would
/// (a directory without metadata is a candidate), and names that disappeared
/// leave the set. A missing or foreign saved listing means a full rebuild.
///
/// A replaced directory is not simply kept as a candidate: nothing would
/// ever take it out again (a cold session is not written), so a store that
/// was copied, restored or moved would treat every session as a candidate
/// on every lookup from then on.
fn refresh(prefix: &Path, dirty: &BTreeSet<String>, old: Snapshot) -> Result<Snapshot, String> {
    let entries = listing(prefix)?;
    let sha = digest(&listing_value(&entries))?;
    if sha == old.listing_sha256 {
        return Ok(Snapshot {
            listing: None,
            ..old
        });
    }
    let Some(previous) = load_listing(prefix, &old.listing_sha256)? else {
        return rebuild(prefix, dirty);
    };
    let mut names = BTreeSet::new();
    for (name, ino) in &entries {
        let keep = match previous.get(name) {
            Some(before) if before == ino => old.names.contains(name),
            // Unreadable metadata stays a candidate, as before: the caller
            // validates candidates and reports what is wrong with one.
            _ => classify(&root(prefix).join(name), name, dirty).unwrap_or(true),
        };
        if keep {
            names.insert(name.clone());
        }
    }
    Ok(Snapshot {
        names,
        listing_sha256: sha,
        listing: Some(entries),
    })
}

fn digest(value: &Value) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(value).map_err(|e| e.to_string())?)
    ))
}

/// The listing the candidate file names, or None when it is missing, damaged
/// or from another generation (the caller then rebuilds).
fn load_listing(prefix: &Path, sha256: &str) -> Result<Option<BTreeMap<String, u64>>, String> {
    let Some(value) = read_cache(&index(prefix).join(LISTING))? else {
        return Ok(None);
    };
    if digest(&value)? != sha256 {
        return Ok(None);
    }
    let Some(saved) = value.get("entries").and_then(Value::as_object) else {
        return Ok(None);
    };
    let mut entries = BTreeMap::new();
    for (name, value) in saved {
        if name == INDEX_DIR || safe_id(name).ok().flatten().as_deref() != Some(name.as_str()) {
            return Ok(None);
        }
        let Some(ino) = value.as_u64() else {
            return Ok(None);
        };
        entries.insert(name.clone(), ino);
    }
    Ok(Some(entries))
}

enum Cached {
    /// The saved root stamp still matches and is settled.
    Fresh(Snapshot),
    /// A usable snapshot whose root stamp cannot vouch for the listing.
    Stale(Snapshot),
    Missing,
}

fn cached(prefix: &Path, stamp: &RootStamp, legacy: Option<&str>) -> Result<Cached, String> {
    let Some(value) = read_cache(&index(prefix).join(CACHE))? else {
        return Ok(Cached::Missing);
    };
    let Some(obj) = value.as_object() else {
        return Ok(Cached::Missing);
    };
    let legacy_matches = match (obj.get("legacy_stamp"), legacy) {
        (Some(Value::Null), None) => true,
        (Some(Value::String(saved)), Some(current)) => saved == current,
        _ => false,
    };
    if obj.get("version").and_then(Value::as_u64) != Some(4) || !legacy_matches {
        return Ok(Cached::Missing);
    }
    let Some(listing_sha256) = obj.get("listing_sha256").and_then(Value::as_str) else {
        return Ok(Cached::Missing);
    };
    let mut names = BTreeSet::new();
    let Some(items) = obj.get("names").and_then(Value::as_array) else {
        return Ok(Cached::Missing);
    };
    for item in items {
        let Some(name) = item.as_str() else {
            return Ok(Cached::Missing);
        };
        if name == INDEX_DIR || safe_id(name).ok().flatten().as_deref() != Some(name) {
            return Ok(Cached::Missing);
        }
        names.insert(name.to_owned());
    }
    let snapshot = Snapshot {
        names,
        listing_sha256: listing_sha256.to_owned(),
        listing: None,
    };
    if obj.get("root_stamp").and_then(Value::as_str) == Some(stamp.text.as_str())
        && obj.get("root_racy").and_then(Value::as_bool) == Some(false)
        && !stamp.racy
    {
        Ok(Cached::Fresh(snapshot))
    } else {
        Ok(Cached::Stale(snapshot))
    }
}

/// The current snapshot, reading as little as the evidence allows; true when
/// it differs from what is saved.
fn current(
    prefix: &Path,
    stamp: &RootStamp,
    legacy: Option<&str>,
    dirty: &BTreeSet<String>,
) -> Result<(Snapshot, bool), String> {
    Ok(match cached(prefix, stamp, legacy)? {
        Cached::Fresh(snapshot) => (snapshot, false),
        Cached::Stale(snapshot) => (refresh(prefix, dirty, snapshot)?, true),
        Cached::Missing => (rebuild(prefix, dirty)?, true),
    })
}

fn save(
    prefix: &Path,
    stamp: &RootStamp,
    legacy: Option<&str>,
    snapshot: &Snapshot,
) -> Result<(), String> {
    if let Some(entries) = &snapshot.listing {
        write_cache(&index(prefix).join(LISTING), &listing_value(entries))?;
    }
    write_cache(
        &index(prefix).join(CACHE),
        &json!({"version":4,"root_stamp":&stamp.text,"root_racy":stamp.racy,"legacy_stamp":legacy,
                "names":&snapshot.names,"listing_sha256":&snapshot.listing_sha256}),
    )
}

/// Register a native directory creation while holding the index lock. This is
/// the known cause of the root-stamp change, so a new session does not trigger
/// a scan of every old session. Unknown external changes still show up in the
/// listing comparison.
pub(super) fn create_directory(prefix: &Path, sid: &str) -> Result<PathBuf, String> {
    let _guard = lock(prefix)?;
    let catalog = super::catalog::before(prefix);
    let stamp = observed_root_stamp(prefix)?;
    let legacy = legacy_stamp(prefix)?;
    let (mut snapshot, _) = current(prefix, &stamp, legacy.as_deref(), &dirty_names(prefix)?)?;
    let directory = root(prefix).join(sid);
    create_private_directory(&directory, "session directory")?;
    // The listing now includes the new directory; publishing it means the
    // next lookup finds the same listing and trusts the names as they are.
    let entries = listing(prefix)?;
    snapshot.listing_sha256 = digest(&listing_value(&entries))?;
    snapshot.listing = Some(entries);
    snapshot.names.insert(sid.into());
    save(
        prefix,
        &observed_root_stamp(prefix)?,
        legacy.as_deref(),
        &snapshot,
    )?;
    super::catalog::after(prefix, catalog, None);
    Ok(directory)
}

/// Candidate lookup has no session-lock dependency. Dirty sessions are always
/// included, even when their metadata still says an older generation was folded.
pub(super) fn candidates(prefix: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let _guard = lock(prefix)?;
    let catalog = super::catalog::before(prefix);
    let stamp = observed_root_stamp(prefix)?;
    let dirty = dirty_names(prefix)?;
    let legacy = legacy_stamp(prefix)?;
    let (snapshot, changed) = current(prefix, &stamp, legacy.as_deref(), &dirty)?;
    if changed {
        save(prefix, &stamp, legacy.as_deref(), &snapshot)?;
    }
    if changed {
        super::catalog::after(prefix, catalog, None);
    }
    let mut names = snapshot.names;
    names.extend(dirty.iter().cloned());
    let mut result = Vec::new();
    for name in names {
        let path = root(prefix).join(&name);
        match fs::symlink_metadata(&path) {
            Ok(md) if md.is_dir() => result.push((name, path)),
            Ok(_) => {
                return Err(format!(
                    "indexed session is not a directory: {}",
                    path.display()
                ))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // A crash before directory creation leaves only a dirty
                // hint. It is not a lost accepted session and need not force
                // every future lookup to rescan cold history.
                if dirty.contains(&name) {
                    continue;
                }
                return Err(format!("indexed session disappeared: {}", path.display()));
            }
            Err(e) => {
                return Err(format!(
                    "cannot inspect indexed session {}: {e}",
                    path.display()
                ))
            }
        }
    }
    Ok(result)
}

/// Must be called before creating a session directory or writing its source.
/// Caller holds the per-session lock for existing sessions.
pub(super) fn invalidate(prefix: &Path, sid: &str) -> Result<(), String> {
    let safe = safe_id(sid)?.ok_or("empty session id")?;
    if safe == INDEX_DIR {
        return Err("reserved session id for active index".into());
    }
    let _guard = lock(prefix)?;
    let path = index(prefix).join("dirty").join(safe);
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options
        .open(&path)
        .map_err(|e| format!("cannot mark index dirty {}: {e}", path.display()))?;
    file.write_all(b"dirty\n")
        .map_err(|e| format!("cannot persist index dirty marker {}: {e}", path.display()))?;
    Ok(())
}

/// Caller holds the same per-session lock used for the source write. The dirty
/// entry is removed only after the updated index is atomically published.
/// Both are rebuildable hints; no power-loss ordering is promised.
pub(super) fn update(
    prefix: &Path,
    sid: &str,
    meta: &Map<String, Value>,
    pending: bool,
) -> Result<(), String> {
    let safe = safe_id(sid)?.ok_or("empty session id")?;
    if safe == INDEX_DIR {
        return Err("reserved session id for active index".into());
    }
    let _guard = lock(prefix)?;
    let catalog = super::catalog::before(prefix);
    let stamp = observed_root_stamp(prefix)?;
    let legacy = legacy_stamp(prefix)?;
    let (mut snapshot, _) = current(prefix, &stamp, legacy.as_deref(), &dirty_names(prefix)?)?;
    let directory = root(prefix).join(&safe);
    if !super::is_report_scope(meta)
        && !crate::verification_events::is_unassigned_source(meta)
        && (pending || wanted(&directory, meta)?)
    {
        snapshot.names.insert(safe.clone());
    } else {
        snapshot.names.remove(&safe);
    }
    save(prefix, &stamp, legacy.as_deref(), &snapshot)?;
    super::catalog::after(prefix, catalog, Some((&safe, meta)));
    let dirty = index(prefix).join("dirty").join(&safe);
    match fs::remove_file(&dirty) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(format!(
                "cannot clear index dirty marker {}: {e}",
                dirty.display()
            ))
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "cord-active-index-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn session(prefix: &Path, sid: &str, meta: Value, events: &[u8]) {
        let d = root(prefix).join(sid);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("events.jsonl"), events).unwrap();
        // Valid covered fixtures carry the same byte proof as publication.
        // Missing-proof compatibility is tested separately and stays pending.
        let mut meta = meta.as_object().unwrap().clone();
        let stamp =
            super::super::journal::stamp(&File::open(d.join("events.jsonl")).unwrap()).unwrap();
        super::super::coverage::seal(&d, &mut meta, &stamp).unwrap();
        fs::write(d.join("meta.json"), serde_json::to_vec(&meta).unwrap()).unwrap();
    }
    fn ids(prefix: &Path) -> Vec<String> {
        candidates(prefix)
            .unwrap()
            .into_iter()
            .map(|x| x.0)
            .collect()
    }
    struct FutureClock;
    impl FutureClock {
        fn new() -> Self {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            set_test_now_ns(Some(
                i128::from(now.as_secs()) * 1_000_000_000
                    + i128::from(now.subsec_nanos())
                    + 10_000_000_000,
            ));
            Self
        }
    }
    impl Drop for FutureClock {
        fn drop(&mut self) {
            set_test_now_ns(None);
        }
    }
    struct ClockReset;
    impl Drop for ClockReset {
        fn drop(&mut self) {
            set_test_now_ns(None);
        }
    }

    #[test]
    fn native_observations_stay_readable_but_never_become_pending_work() {
        let t = Temp::new();
        crate::session::open(&t.0, "native", "/world", "cord_mcp", Some("cord_mcp"), "1").unwrap();
        assert!(ids(&t.0).is_empty()); // Includes sources interrupted before end.
        crate::session::record(
            &t.0,
            "native",
            &json!({"kind":"tool","command":"true"}),
            "2",
        )
        .unwrap();
        assert!(ids(&t.0).is_empty());
        crate::session::end(&t.0, "native", "stopped", "3").unwrap();
        assert!(ids(&t.0).is_empty());
        let native = crate::session::read(&t.0, "native").unwrap();
        assert_eq!(native["events"].as_array().unwrap().len(), 3);
        assert!(native["meta"].get("_cord_folded_bytes").is_none());
        crate::session::open(&t.0, "host", "/world", "claude", None, "4").unwrap();
        crate::session::end(&t.0, "host", "stopped", "5").unwrap();
        assert_eq!(ids(&t.0), vec!["host"]);
        assert_eq!(
            crate::session::sessions_for(&t.0, "/world")
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn report_scopes_stay_readable_without_becoming_execution_or_recovery_work() {
        let t = Temp::new();
        crate::session::open(
            &t.0,
            "report",
            "/world",
            "cord_mcp",
            Some("mcp-connection"),
            "1",
        )
        .unwrap();
        crate::session::record(
            &t.0,
            "report",
            &json!({"kind":"mcp_save", "save_accepted":true}),
            "2",
        )
        .unwrap();
        assert!(ids(&t.0).is_empty());
        let folded = crate::session::with_file_projection_for_work(
            &t.0,
            "report",
            "/world",
            &[],
            "rules",
            |_, _| panic!("report must not publish a capsule"),
            crate::work_selection::Selection::Default,
            crate::session::Fold::Always,
        );
        assert_eq!(
            folded.unwrap_err(),
            "report scope is not an execution session"
        );
        // A stale index or interrupted update can still nominate this source.
        invalidate(&t.0, "report").unwrap();
        assert!(crate::session::latest_open_for_work(
            &t.0,
            "/world",
            crate::work_selection::Selection::Default
        )
        .unwrap()
        .is_null());
        update(
            &t.0,
            "report",
            crate::session::read(&t.0, "report").unwrap()["meta"]
                .as_object()
                .unwrap(),
            true,
        )
        .unwrap();
        crate::session::open(&t.0, "host", "/world", "claude", None, "3").unwrap();
        assert_eq!(ids(&t.0), vec!["host"]);
        crate::session::sweep_killed(&t.0, "/world", "new-host", "4").unwrap();
        let report = crate::session::read(&t.0, "report").unwrap();
        assert!(report["meta"]["ended"].is_null());
        assert_eq!(report["events"].as_array().unwrap().len(), 2);
        assert_eq!(
            crate::session::sessions_for(&t.0, "/world")
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn coarse_stamp_at_commit_is_untrusted_until_audit() {
        let t = Temp::new();
        session(
            &t.0,
            "old",
            json!({"ended":"yes","_cord_folded_bytes":0}),
            b"",
        );
        prepare(&t.0).unwrap();
        let before = root_stamp(&t.0).unwrap();
        let mut parts = before.split(':');
        let secs: i128 = parts.next().unwrap().parse().unwrap();
        let nanos: i128 = parts.next().unwrap().parse().unwrap();
        set_test_now_ns(Some(secs * 1_000_000_000 + nanos));
        let _clock_reset = ClockReset;
        assert!(ids(&t.0).is_empty());
        let saved = read_cache(&index(&t.0).join(CACHE)).unwrap().unwrap();
        assert_eq!(saved["root_racy"], true);
        session(&t.0, "external", json!({}), b"");
        // Model a coarse filesystem tick deterministically: the cached name
        // set is stale, while the persisted stamp equals the current stamp.
        let mut coarse = saved;
        coarse["root_stamp"] = json!(root_stamp(&t.0).unwrap());
        write_cache(&index(&t.0).join(CACHE), &coarse).unwrap();
        assert_eq!(ids(&t.0), vec!["external"]);
        // Once the same stamp has aged, one successful audit clears the
        // conservative fallback and a cold malformed meta stays untouched.
        set_test_now_ns(Some(now_ns().unwrap() + 10_000_000_000));
        assert_eq!(ids(&t.0), vec!["external"]);
        let settled = read_cache(&index(&t.0).join(CACHE)).unwrap().unwrap();
        assert_eq!(settled["root_racy"], false);
        fs::write(root(&t.0).join("old/meta.json"), b"{").unwrap();
        assert_eq!(ids(&t.0), vec!["external"]);
        assert!(recent_directory_time(i64::MAX, 0));
        let old = now_ns().unwrap() - RACY_WINDOW_NS - 1;
        assert!(!recent_directory_time(
            (old / 1_000_000_000) as i64,
            (old % 1_000_000_000) as i64
        ));
    }
    #[test]
    fn ended_without_matching_coverage_remains_candidate() {
        let t = Temp::new();
        session(
            &t.0,
            "cold",
            json!({"ended":"now","_cord_folded_bytes":2}),
            b"hi",
        );
        session(&t.0, "old", json!({"ended":"now"}), b"hi");
        session(&t.0, "active", json!({}), b"hi");
        assert_eq!(ids(&t.0), vec!["active", "old"]);
        session(
            &t.0,
            "cold",
            json!({"ended":"now","_cord_folded_bytes":1}),
            b"hi",
        );
        invalidate(&t.0, "cold").unwrap();
        assert_eq!(ids(&t.0), vec!["active", "cold", "old"]);
    }
    #[test]
    fn dirty_is_per_session_and_survives_until_own_update() {
        let t = Temp::new();
        session(
            &t.0,
            "a",
            json!({"ended":"now","_cord_folded_bytes":0}),
            b"",
        );
        session(
            &t.0,
            "b",
            json!({"ended":"now","_cord_folded_bytes":0}),
            b"",
        );
        assert!(ids(&t.0).is_empty());
        invalidate(&t.0, "a").unwrap();
        invalidate(&t.0, "b").unwrap();
        update(
            &t.0,
            "a",
            json!({"ended":"now","_cord_folded_bytes":0})
                .as_object()
                .unwrap(),
            false,
        )
        .unwrap();
        assert_eq!(ids(&t.0), vec!["b"]);
    }
    #[test]
    fn marker_forces_legacy_rebuild() {
        let t = Temp::new();
        session(
            &t.0,
            "a",
            json!({"ended":"now","_cord_folded_bytes":0}),
            b"",
        );
        assert!(ids(&t.0).is_empty());
        fs::write(root(&t.0).join(LEGACY_MARKER), b"1234567890abcdef").unwrap();
        fs::write(root(&t.0).join("a/events.jsonl"), b"x").unwrap();
        assert_eq!(ids(&t.0), vec!["a"]);
        // A matching observed legacy generation can use the cache again.
        assert_eq!(ids(&t.0), vec!["a"]);
        fs::write(root(&t.0).join("a/events.jsonl"), b"").unwrap();
        // Make this metadata-change control deterministic on coarse clocks.
        // If both empty bytes and stamps are identical, the valid empty-prefix
        // hash legitimately still matches; that is not the case tested here.
        File::options()
            .write(true)
            .open(root(&t.0).join("a/events.jsonl"))
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_modified(UNIX_EPOCH + std::time::Duration::from_secs(1)),
            )
            .unwrap();
        fs::write(root(&t.0).join(LEGACY_MARKER), b"fedcba0987654321").unwrap();
        // External truncation is not renewed publication, even if the old
        // coverage offset happens to equal the new length.
        assert_eq!(ids(&t.0), vec!["a"]);
        session(
            &t.0,
            "a",
            json!({"ended":"now","_cord_folded_bytes":0}),
            b"",
        );
        fs::write(root(&t.0).join(LEGACY_MARKER), b"0123456789abcdef").unwrap();
        assert!(ids(&t.0).is_empty());
    }

    #[test]
    fn new_directory_and_broken_cache_rebuild() {
        let t = Temp::new();
        session(
            &t.0,
            "a",
            json!({"ended":"now","_cord_folded_bytes":0}),
            b"",
        );
        assert!(ids(&t.0).is_empty());
        session(&t.0, "b", json!({"ended":"now"}), b"");
        assert_eq!(ids(&t.0), vec!["b"]);
        fs::write(index(&t.0).join(CACHE), b"broken").unwrap();
        assert_eq!(ids(&t.0), vec!["b"]);
    }

    #[test]
    fn invalidate_before_sessions_root_exists() {
        let t = Temp::new();
        invalidate(&t.0, "new").unwrap();
        session(
            &t.0,
            "new",
            json!({"ended":"now","_cord_folded_bytes":0}),
            b"",
        );
        assert_eq!(ids(&t.0), vec!["new"]);
    }

    #[test]
    fn managed_creation_and_precreation_dirty_hint_do_not_scan_cold_history() {
        let _clock = FutureClock::new();
        let t = Temp::new();
        session(
            &t.0,
            "cold",
            json!({"ended":"now","_cord_folded_bytes":0}),
            b"",
        );
        session(&t.0, "warm", json!({}), b"");
        assert_eq!(ids(&t.0), vec!["warm"]);
        let before = root_stamp(&t.0).unwrap();

        // Editing a child metadata file does not change the sessions-root
        // stamp. Any cold scan from here would fail on this malformed JSON.
        let cold_meta = root(&t.0).join("cold/meta.json");
        fs::write(&cold_meta, b"{").unwrap();
        assert_eq!(root_stamp(&t.0).unwrap(), before);

        invalidate(&t.0, "new").unwrap();
        assert_eq!(root_stamp(&t.0).unwrap(), before);
        // The precreation dirty hint is absent from the filesystem. It must
        // coexist with the cached warm name without inspecting cold metadata.
        assert_eq!(ids(&t.0), vec!["warm"]);
        assert_eq!(ids(&t.0), vec!["warm"]);

        let created = create_directory(&t.0, "new").unwrap();
        assert_eq!(created, root(&t.0).join("new"));
        assert!(created.is_dir());
        let after_creation = root_stamp(&t.0).unwrap();
        assert_eq!(
            read_cache(&index(&t.0).join(CACHE)).unwrap().unwrap()["root_stamp"].as_str(),
            Some(after_creation.as_str())
        );
        for _ in 0..3 {
            assert_eq!(ids(&t.0), vec!["new", "warm"]);
        }

        // An external directory creation is unknown to the managed index. The
        // listing comparison finds it (a candidate, conservatively) without
        // reading any unchanged cold session.
        fs::create_dir(root(&t.0).join("external")).unwrap();
        let dir = File::open(root(&t.0)).unwrap();
        dir.set_times(
            fs::FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(4)),
        )
        .unwrap();
        assert_ne!(root_stamp(&t.0).unwrap(), after_creation);
        assert_eq!(ids(&t.0), vec!["external", "new", "warm"]);
    }

    #[test]
    fn replaced_cold_directory_is_read_again() {
        // Real clock: the replacement lands inside the race window, as it
        // would in use. (A clock pretending the stamp has settled models a
        // coarse filesystem tick in which the stamp cannot show the change;
        // that case is the window's job, covered by the coarse-stamp test.)
        let t = Temp::new();
        session(
            &t.0,
            "cold",
            json!({"ended":"now","_cord_folded_bytes":0}),
            b"",
        );
        assert!(ids(&t.0).is_empty());
        // Same name, new directory (a new inode): its old classification
        // does not carry over, even inside one coarse timestamp tick.
        fs::rename(root(&t.0).join("cold"), t.0.join("moved")).unwrap();
        session(&t.0, "cold", json!({}), b"");
        assert_eq!(ids(&t.0), vec!["cold"]);
    }

    #[test]
    fn replaced_directories_are_classified_not_kept_as_candidates() {
        // A store that was copied, restored or moved: every directory is a
        // new one under its old name. Finished sessions stay out of the
        // candidates, an open one stays in, and so does one whose metadata
        // cannot be read.
        let t = Temp::new();
        for name in ["cold-a", "cold-b", "cold-c"] {
            session(
                &t.0,
                name,
                json!({"ended":"now","_cord_folded_bytes":0}),
                b"",
            );
        }
        session(&t.0, "open", json!({}), b"");
        session(
            &t.0,
            "broken",
            json!({"ended":"now","_cord_folded_bytes":0}),
            b"",
        );
        assert_eq!(ids(&t.0), vec!["open"]);
        let aside = t.0.join("aside");
        fs::create_dir(&aside).unwrap();
        for name in ["cold-a", "cold-b", "cold-c", "open", "broken"] {
            fs::rename(root(&t.0).join(name), aside.join(name)).unwrap();
        }
        for name in ["cold-a", "cold-b", "cold-c"] {
            session(
                &t.0,
                name,
                json!({"ended":"now","_cord_folded_bytes":0}),
                b"",
            );
        }
        session(&t.0, "open", json!({}), b"");
        session(&t.0, "broken", json!({}), b"");
        fs::write(root(&t.0).join("broken/meta.json"), b"{").unwrap();
        assert_eq!(ids(&t.0), vec!["broken", "open"]);
        // And it stays that way: nothing was left behind as a candidate.
        assert_eq!(ids(&t.0), vec!["broken", "open"]);
    }

    #[test]
    fn missing_or_foreign_listing_falls_back_to_a_full_rebuild() {
        let _clock = FutureClock::new();
        let t = Temp::new();
        session(
            &t.0,
            "cold",
            json!({"ended":"now","_cord_folded_bytes":0}),
            b"",
        );
        assert!(ids(&t.0).is_empty());
        // Make any listing comparison impossible to trust: a listing from
        // another generation (digest mismatch), then none at all. Either way
        // the next untrusted-stamp lookup classifies every session again,
        // which this cold session's metadata, malformed and then restored,
        // makes visible: unreadable, it becomes a candidate; readable, it
        // leaves the set it would otherwise have kept.
        let cold_meta = root(&t.0).join("cold/meta.json");
        let readable = fs::read(&cold_meta).unwrap();
        fs::write(&cold_meta, b"{").unwrap();
        let touch_root = |secs| {
            File::open(root(&t.0))
                .unwrap()
                .set_times(
                    fs::FileTimes::new()
                        .set_modified(SystemTime::now() - Duration::from_secs(secs)),
                )
                .unwrap()
        };
        // An unchanged listing is recognised by its digest alone.
        write_cache(&index(&t.0).join(LISTING), &json!({"entries": {}})).unwrap();
        touch_root(5);
        assert!(ids(&t.0).is_empty());
        // A changed listing must be compared with the saved one; a foreign
        // or missing saved listing cannot be, so everything is read again.
        fs::create_dir(root(&t.0).join("new-a")).unwrap();
        touch_root(6);
        assert_eq!(ids(&t.0), ["cold", "new-a"]);
        fs::write(&cold_meta, readable).unwrap();
        fs::remove_file(index(&t.0).join(LISTING)).unwrap();
        fs::create_dir(root(&t.0).join("new-b")).unwrap();
        touch_root(7);
        assert_eq!(ids(&t.0), ["new-a", "new-b"]);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_cache_and_marker_are_errors() {
        use std::os::unix::fs::symlink;
        let t = Temp::new();
        assert!(ids(&t.0).is_empty());
        let cache = index(&t.0).join(CACHE);
        fs::remove_file(&cache).unwrap();
        symlink(root(&t.0), &cache).unwrap();
        assert!(candidates(&t.0).is_err());
        fs::remove_file(&cache).unwrap();
        let marker = root(&t.0).join(LEGACY_MARKER);
        symlink(index(&t.0), &marker).unwrap();
        assert!(candidates(&t.0).is_err());
    }
}
