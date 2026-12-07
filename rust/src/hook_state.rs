//! Bounded persistence for the existing `hook-state/<safe-id>.json` counters.
//!
//! This is workshop state, not memory and not a second lifecycle ledger.  The
//! loader preserves unknown keys for compatibility with the Python hook, but
//! it refuses malformed, oversized, symlinked, or non-regular state instead of
//! manufacturing a successful default.  Writes use a private same-directory
//! temporary file and atomic replacement. The write lock protects applying a
//! hook's changes; the separate session turn orders instructions and selections.
//! An identity change during safe open retries the whole observation with a
//! finite bound; malformed/unsafe state and exhausted retries remain errors.

use serde_json::{Map, Number, Value};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};

const MAX_STATE_BYTES: u64 = 64 * 1024;
const PRIVATE_DIR_MODE: u32 = 0o700;
const PRIVATE_FILE_MODE: u32 = 0o600;
const MAX_READ_ATTEMPTS: usize = 8;

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq)]
enum Change {
    Set(String, Value),
    Increment(String),
    IncrementBoundary(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct State {
    pending: Vec<Change>,
    fields: Map<String, Value>,
}

impl Default for State {
    fn default() -> Self {
        let mut fields = Map::new();
        fields.insert("calls".into(), Value::Number(Number::from(0)));
        fields.insert("since_agent_save".into(), Value::Number(Number::from(0)));
        fields.insert("auto_saves".into(), Value::Number(Number::from(0)));
        fields.insert("stop_refused".into(), Value::Number(Number::from(0)));
        Self {
            fields,
            pending: Vec::new(),
        }
    }
}

impl State {
    pub fn as_value(&self) -> Value {
        Value::Object(self.fields.clone())
    }

    pub fn count(&self, key: &str) -> Result<u64, String> {
        match self.fields.get(key) {
            None => Ok(0),
            Some(Value::Number(value)) => value
                .as_u64()
                .ok_or_else(|| format!("hook state field {key:?} must be a non-negative integer")),
            Some(_) => Err(format!(
                "hook state field {key:?} must be a non-negative integer"
            )),
        }
    }

    pub fn increment(&mut self, key: &str) -> Result<u64, String> {
        let next = self.add_one(key)?;
        self.pending.push(Change::Increment(key.into()));
        Ok(next)
    }

    fn add_one(&mut self, key: &str) -> Result<u64, String> {
        let next = self
            .count(key)?
            .checked_add(1)
            .ok_or_else(|| format!("hook state field {key:?} overflow"))?;
        self.fields.insert(key.into(), next.into());
        Ok(next)
    }

    pub fn set_count(&mut self, key: &str, value: u64) {
        self.set_value(key, value.into());
    }

    pub fn set_number(&mut self, key: &str, value: f64) -> Result<(), String> {
        let number = Number::from_f64(value)
            .ok_or_else(|| format!("hook state field {key:?} must be finite"))?;
        self.set_value(key, Value::Number(number));
        Ok(())
    }

    pub fn set_value(&mut self, key: &str, value: Value) {
        self.pending.push(Change::Set(key.into(), value.clone()));
        self.fields.insert(key.into(), value);
    }

    pub fn increment_boundary(&mut self, name: &str) -> Result<u64, String> {
        let next = self.add_boundary(name)?;
        self.pending.push(Change::IncrementBoundary(name.into()));
        Ok(next)
    }

    fn add_boundary(&mut self, name: &str) -> Result<u64, String> {
        let boundaries = match self.fields.entry("boundaries") {
            serde_json::map::Entry::Vacant(entry) => {
                entry.insert(Value::Object(Map::new()));
                self.fields
                    .get_mut("boundaries")
                    .and_then(Value::as_object_mut)
                    .expect("new boundary map is an object")
            }
            serde_json::map::Entry::Occupied(entry) => entry
                .into_mut()
                .as_object_mut()
                .ok_or_else(|| "hook state field \"boundaries\" must be an object".to_string())?,
        };
        let current = match boundaries.get(name) {
            None => 0,
            Some(Value::Number(value)) => value.as_u64().ok_or_else(|| {
                format!("hook state boundary {name:?} must be a non-negative integer")
            })?,
            Some(_) => {
                return Err(format!(
                    "hook state boundary {name:?} must be a non-negative integer"
                ))
            }
        };
        let next = current
            .checked_add(1)
            .ok_or_else(|| format!("hook state boundary {name:?} overflow"))?;
        boundaries.insert(name.into(), Value::Number(Number::from(next)));
        Ok(next)
    }
}

/// Return the legacy-safe state identifier. Runtime callers can additionally
/// require `safe_id(raw) == raw` when collision-free host identity matters.
pub fn safe_id(raw: &str) -> Result<String, String> {
    let source = if raw.is_empty() { "default" } else { raw };
    let safe: String = source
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
    if safe.is_empty() || safe == "." || safe == ".." {
        return Err(format!("unsafe hook session id {safe:?}"));
    }
    Ok(safe)
}

/// How long an instruction waits for the one before it in the same session.
const SERIAL_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Held until dropped: the session's instructions and task selections read
/// and write its state in turn. `None` when the turn cannot be taken in time
/// (or at all); the caller then decides nothing about the session.
pub fn serialize(prefix: &Path, sid: &str) -> Option<File> {
    let root = ensure_root(prefix).ok()?;
    lock_file(&root.join(format!("{}.turn", safe_id(sid).ok()?))).ok()
}

fn lock_file(path: &Path) -> Result<File, String> {
    use std::os::fd::AsRawFd;
    let describe = |error: std::io::Error| format!("cannot lock {}: {error}", path.display());
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(PRIVATE_FILE_MODE)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(describe)?;
    if !file.metadata().map_err(describe)?.is_file() {
        return Err(format!("lock is not a regular file: {}", path.display()));
    }
    let deadline = std::time::Instant::now() + SERIAL_WAIT;
    loop {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(file);
        }
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EWOULDBLOCK) || std::time::Instant::now() >= deadline
        {
            return Err(describe(error));
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

pub fn load(prefix: &Path, sid: &str) -> Result<State, String> {
    let _timing = crate::timing::span("hook_state.load");
    let root = ensure_root(prefix)?;
    let path = root.join(format!("{}.json", safe_id(sid)?));
    read_state(&path)
}

fn read_state(path: &Path) -> Result<State, String> {
    let Some(raw) = read_bounded_regular(path)? else {
        return Ok(State::default());
    };
    let value = crate::checkpoint_format::parse_exact(&raw)
        .map_err(|error| format!("invalid hook state JSON {}: {error}", path.display()))?;
    let fields = value
        .as_object()
        .cloned()
        .ok_or_else(|| format!("hook state must be an object: {}", path.display()))?;
    Ok(State {
        fields,
        pending: Vec::new(),
    })
}

pub fn save(prefix: &Path, sid: &str, state: &mut State) -> Result<(), String> {
    let _timing = crate::timing::span("hook_state.save");
    let root = ensure_root(prefix)?;
    let path = root.join(format!("{}.json", safe_id(sid)?));
    let _commit = lock_file(&path.with_extension("write"))?;
    let mut latest = read_state(&path)?;
    for change in &state.pending {
        match change {
            Change::Set(key, value) => {
                latest.fields.insert(key.clone(), value.clone());
            }
            Change::Increment(key) => {
                latest.add_one(key)?;
            }
            Change::IncrementBoundary(name) => {
                latest.add_boundary(name)?;
            }
        }
    }
    replace_state(&root, &path, &latest)?;
    *state = latest;
    Ok(())
}

fn replace_state(root: &Path, path: &Path, state: &State) -> Result<(), String> {
    let raw = serde_json::to_vec(&state.fields)
        .map_err(|error| format!("cannot encode hook state: {error}"))?;
    if raw.len() as u64 > MAX_STATE_BYTES {
        return Err("hook state exceeds 65536 bytes".into());
    }

    let mut last_collision = None;
    for _ in 0..64 {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let temp = root.join(format!(
            ".hook-state.{}.{}.tmp",
            std::process::id(),
            sequence
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            options.mode(PRIVATE_FILE_MODE);
            options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        }
        let mut file = match options.open(&temp) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                last_collision = Some(error);
                continue;
            }
            Err(error) => {
                return Err(format!(
                    "cannot create hook state temporary file {}: {error}",
                    temp.display()
                ))
            }
        };
        let result = (|| -> Result<(), String> {
            set_private_file_mode(&file, &temp)?;
            file.write_all(&raw).map_err(|error| {
                format!(
                    "cannot write hook state temporary file {}: {error}",
                    temp.display()
                )
            })?;
            // No fsync (Claude 2026-09-23): the counters are advisory hook
            // state (write-trigger contract rule 5), not memory. Write-temp +
            // atomic rename already rules out a torn file on process death;
            // fsync only bought power-loss durability of a counter, at a
            // full-flush cost of tens of ms on every tool call. Same as the
            // Python writer.
            drop(file);
            require_regular_or_missing(path, "hook state")?;
            fs::rename(&temp, path).map_err(|error| {
                format!(
                    "cannot atomically replace hook state {}: {error}",
                    path.display()
                )
            })
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        return result;
    }
    Err(format!(
        "cannot allocate hook state temporary file in {}: {}",
        root.display(),
        last_collision
            .map(|error| error.to_string())
            .unwrap_or_else(|| "temporary name collisions".into())
    ))
}

fn ensure_root(prefix: &Path) -> Result<PathBuf, String> {
    let prefix_meta = fs::symlink_metadata(prefix)
        .map_err(|error| format!("cannot inspect hook prefix {}: {error}", prefix.display()))?;
    if prefix_meta.file_type().is_symlink() || !prefix_meta.is_dir() {
        return Err(format!(
            "hook prefix must be a direct directory: {}",
            prefix.display()
        ));
    }

    let root = prefix.join("hook-state");
    match fs::symlink_metadata(&root) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err(format!(
                "hook state root must be a direct directory: {}",
                root.display()
            ))
        }
        Ok(_) => set_private_directory_mode(&root)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            builder.mode(PRIVATE_DIR_MODE);
            match builder.create(&root) {
                Ok(()) => set_private_directory_mode(&root)?,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let metadata = fs::symlink_metadata(&root).map_err(|inspect| {
                        format!(
                            "cannot inspect hook state root {}: {inspect}",
                            root.display()
                        )
                    })?;
                    if metadata.file_type().is_symlink() || !metadata.is_dir() {
                        return Err(format!(
                            "hook state root must be a direct directory: {}",
                            root.display()
                        ));
                    }
                    set_private_directory_mode(&root)?;
                }
                Err(error) => {
                    return Err(format!(
                        "cannot create hook state root {}: {error}",
                        root.display()
                    ))
                }
            }
        }
        Err(error) => {
            return Err(format!(
                "cannot inspect hook state root {}: {error}",
                root.display()
            ))
        }
    }
    Ok(root)
}

fn require_regular_or_missing(path: &Path, label: &str) -> Result<Option<Metadata>, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => Err(format!(
            "{label} must be a direct regular file: {}",
            path.display()
        )),
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!(
            "cannot inspect {label} {}: {error}",
            path.display()
        )),
    }
}

fn read_bounded_regular(path: &Path) -> Result<Option<Vec<u8>>, String> {
    read_bounded_regular_with(path, || {})
}

// An atomic writer may replace the name between lstat and open. Reject that
// observation and retry the entire safe open, never relax the identity check.
// The callback is an internal deterministic test seam, not a runtime switch.
fn read_bounded_regular_with(
    path: &Path,
    mut after_stat: impl FnMut(),
) -> Result<Option<Vec<u8>>, String> {
    for attempt in 0..MAX_READ_ATTEMPTS {
        let Some(before) = require_regular_or_missing(path, "hook state")? else {
            return if attempt == 0 {
                Ok(None)
            } else {
                Err(format!(
                    "hook state disappeared during read: {}",
                    path.display()
                ))
            };
        };
        if before.len() > MAX_STATE_BYTES {
            return Err(format!(
                "hook state exceeds 65536 bytes: {}",
                path.display()
            ));
        }
        after_stat();
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
        let mut file = options
            .open(path)
            .map_err(|error| format!("cannot open hook state {}: {error}", path.display()))?;
        if !normalize_and_validate_open(path, &file, &before)? {
            continue;
        }
        let mut raw = Vec::with_capacity(before.len() as usize);
        Read::by_ref(&mut file)
            .take(MAX_STATE_BYTES + 1)
            .read_to_end(&mut raw)
            .map_err(|error| format!("cannot read hook state {}: {error}", path.display()))?;
        if raw.len() as u64 > MAX_STATE_BYTES {
            return Err(format!(
                "hook state exceeds 65536 bytes: {}",
                path.display()
            ));
        }
        return Ok(Some(raw));
    }
    Err(format!(
        "hook state changed while opening after {MAX_READ_ATTEMPTS} attempts: {}",
        path.display()
    ))
}

#[cfg(unix)]
fn normalize_and_validate_open(
    path: &Path,
    file: &File,
    before: &Metadata,
) -> Result<bool, String> {
    let opened = file
        .metadata()
        .map_err(|error| format!("cannot inspect open hook state {}: {error}", path.display()))?;
    if !opened.is_file() || opened.uid() != unsafe { libc::geteuid() } || opened.nlink() > 1 {
        return Err(format!(
            "hook state opened object is unsafe: {}",
            path.display()
        ));
    }
    if opened.len() > MAX_STATE_BYTES {
        return Err(format!(
            "hook state exceeds 65536 bytes: {}",
            path.display()
        ));
    }
    if opened.dev() != before.dev() || opened.ino() != before.ino() {
        return Ok(false);
    }
    // No chmod on an unverified replacement, symlink target or hard link.
    file.set_permissions(fs::Permissions::from_mode(PRIVATE_FILE_MODE))
        .map_err(|error| format!("cannot make hook state private {}: {error}", path.display()))?;
    if file
        .metadata()
        .map_err(|error| error.to_string())?
        .permissions()
        .mode()
        & 0o7777
        != PRIVATE_FILE_MODE
    {
        return Err(format!(
            "cannot verify private hook state mode: {}",
            path.display()
        ));
    }
    Ok(true)
}

#[cfg(not(unix))]
fn normalize_and_validate_open(
    path: &Path,
    file: &File,
    _before: &Metadata,
) -> Result<bool, String> {
    if !file
        .metadata()
        .map_err(|error| format!("cannot inspect open hook state {}: {error}", path.display()))?
        .is_file()
    {
        return Err(format!("hook state is not regular: {}", path.display()));
    }
    Ok(true)
}

#[cfg(unix)]
fn set_private_directory_mode(path: &Path) -> Result<(), String> {
    fs::set_permissions(path, fs::Permissions::from_mode(PRIVATE_DIR_MODE)).map_err(|error| {
        format!(
            "cannot set private hook state directory mode {}: {error}",
            path.display()
        )
    })
}

#[cfg(not(unix))]
fn set_private_directory_mode(_path: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(unix)]
fn set_private_file_mode(file: &File, path: &Path) -> Result<(), String> {
    file.set_permissions(fs::Permissions::from_mode(PRIVATE_FILE_MODE))
        .map_err(|error| {
            format!(
                "cannot set private hook state mode {}: {error}",
                path.display()
            )
        })
}

#[cfg(not(unix))]
fn set_private_file_mode(_file: &File, _path: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn atomic_replacement_retries_without_chmod_unverified_inode() {
        let prefix = test_prefix("read-replace");
        let path = prefix.join("state.json");
        fs::write(&path, br#"{"calls":1}"#).unwrap();
        let mut attempts = 0;
        let bytes = read_bounded_regular_with(&path, || {
            attempts += 1;
            if attempts == 1 {
                let replacement = prefix.join("replacement");
                fs::write(&replacement, br#"{"calls":2,"future":"kept"}"#).unwrap();
                fs::set_permissions(&replacement, fs::Permissions::from_mode(0o644)).unwrap();
                fs::rename(replacement, &path).unwrap();
            } else {
                // The mismatched opened inode was rejected before chmod.
                assert_eq!(
                    fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                    0o644
                );
            }
        })
        .unwrap()
        .unwrap();
        assert_eq!(attempts, 2);
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap()["calls"], 2);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::remove_dir_all(prefix).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn perpetual_replacement_exhausts_instead_of_returning_default() {
        let prefix = test_prefix("read-exhaust");
        let path = prefix.join("state.json");
        fs::write(&path, b"{}").unwrap();
        let mut attempts = 0;
        let error = read_bounded_regular_with(&path, || {
            attempts += 1;
            let replacement = prefix.join(format!("replacement-{attempts}"));
            fs::write(&replacement, b"{}").unwrap();
            fs::rename(replacement, &path).unwrap();
        })
        .unwrap_err();
        assert_eq!(attempts, MAX_READ_ATTEMPTS);
        assert!(error.contains("changed while opening after 8 attempts"));
        fs::remove_dir_all(prefix).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn replacement_with_unsafe_or_oversized_object_is_not_retried() {
        use std::os::unix::fs::symlink;
        for kind in ["symlink", "directory", "oversized", "hardlink"] {
            let prefix = test_prefix(kind);
            let path = prefix.join("state.json");
            let target = prefix.join("target");
            fs::write(&path, b"{}").unwrap();
            fs::write(&target, b"{broken").unwrap();
            fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
            let mut attempts = 0;
            let error = read_bounded_regular_with(&path, || {
                attempts += 1;
                fs::remove_file(&path).unwrap();
                match kind {
                    "symlink" => symlink(&target, &path).unwrap(),
                    "directory" => fs::create_dir(&path).unwrap(),
                    "hardlink" => fs::hard_link(&target, &path).unwrap(),
                    _ => fs::write(&path, vec![b' '; MAX_STATE_BYTES as usize + 1]).unwrap(),
                }
            })
            .unwrap_err();
            assert_eq!(attempts, 1, "{kind}: {error}");
            assert_eq!(
                fs::metadata(&target).unwrap().permissions().mode() & 0o777,
                0o644
            );
            assert_eq!(fs::read(&target).unwrap(), b"{broken");
            fs::remove_dir_all(prefix).unwrap();
        }
    }

    fn test_prefix(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "cord-plg-hook-state-{name}-{}-{}",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        path
    }

    #[test]
    fn round_trip_preserves_unknown_keys_and_private_modes() {
        let prefix = test_prefix("round-trip");
        let mut state = load(&prefix, "session-1").unwrap();
        state.increment("calls").unwrap();
        state.set_value("future", Value::String("kept".into()));
        save(&prefix, "session-1", &mut state).unwrap();
        let loaded = load(&prefix, "session-1").unwrap();
        assert_eq!(loaded.count("calls").unwrap(), 1);
        assert_eq!(loaded.as_value()["future"], "kept");
        #[cfg(unix)]
        {
            assert_eq!(
                fs::metadata(prefix.join("hook-state"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o7777,
                PRIVATE_DIR_MODE
            );
            assert_eq!(
                fs::metadata(prefix.join("hook-state/session-1.json"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o7777,
                PRIVATE_FILE_MODE
            );
        }
        fs::remove_dir_all(prefix).unwrap();
    }

    #[test]
    fn stale_counters_preserve_new_binding_and_accumulate_once() {
        let prefix = test_prefix("binding-writeback");
        let mut tool = load(&prefix, "s").unwrap();
        let mut stop = load(&prefix, "s").unwrap();
        let mut selection = load(&prefix, "s").unwrap();
        tool.increment("calls").unwrap();
        tool.increment_boundary("verification").unwrap();
        stop.set_count("stop_refused", 1);
        selection.set_value("task_binding", serde_json::json!({"work_id":"B"}));
        selection.increment("calls").unwrap();
        selection.increment_boundary("verification").unwrap();

        save(&prefix, "s", &mut selection).unwrap();
        save(&prefix, "s", &mut tool).unwrap();
        save(&prefix, "s", &mut stop).unwrap();
        save(&prefix, "s", &mut tool).unwrap();
        let stored = load(&prefix, "s").unwrap().as_value();
        assert_eq!(stored["task_binding"]["work_id"], "B");
        assert_eq!(stored["calls"], 2);
        assert_eq!(stored["boundaries"]["verification"], 2);
        assert_eq!(stored["stop_refused"], 1);
        fs::remove_dir_all(prefix).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinked_state_instead_of_defaulting() {
        use std::os::unix::fs::symlink;
        let prefix = test_prefix("symlink");
        fs::create_dir(prefix.join("hook-state")).unwrap();
        let target = prefix.join("target");
        fs::write(&target, b"{}").unwrap();
        symlink(&target, prefix.join("hook-state/session.json")).unwrap();
        assert!(load(&prefix, "session")
            .unwrap_err()
            .contains("direct regular"));
        fs::remove_dir_all(prefix).unwrap();
    }

    #[test]
    fn malformed_existing_state_is_not_a_fresh_state() {
        let prefix = test_prefix("malformed");
        fs::create_dir(prefix.join("hook-state")).unwrap();
        fs::write(prefix.join("hook-state/session.json"), b"{broken").unwrap();
        assert!(load(&prefix, "session").is_err());
        fs::remove_dir_all(prefix).unwrap();
    }
}
