//! The SQLite session store (task 6) is retired: file sessions are the only
//! store. A prefix that declares or holds a SQLite store (an older opt-in
//! install) is refused, never read as file sessions and never changed: two
//! stores for one prefix would be two sources of truth. The code is in Git
//! history (removed after main f4b761e).
use crate::checkpoint_format;
use serde_json::Value;
use std::io::Read;
use std::path::Path;

pub(crate) const NOT_BUILT: &str = "sqlite_session_store_not_built";
const MANIFEST_LIMIT: u64 = 1024 * 1024;
const ARTIFACTS: [&str; 4] = [
    "session-state.sqlite3",
    "session-state.sqlite3-wal",
    "session-state.sqlite3-shm",
    "session-state.sqlite3-journal",
];

fn declared(prefix: &Path) -> Result<Option<String>, String> {
    let path = prefix.join("manifest.json");
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("cannot inspect session store manifest: {error}")),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > MANIFEST_LIMIT {
        return Err("session store manifest is unsafe".into());
    }
    let mut raw = Vec::new();
    std::fs::File::open(&path)
        .and_then(|file| file.take(MANIFEST_LIMIT + 1).read_to_end(&mut raw))
        .map_err(|error| format!("cannot read session store manifest: {error}"))?;
    let manifest = checkpoint_format::parse_exact(&raw)
        .map_err(|error| format!("invalid session store manifest: {error}"))?;
    match manifest.get("session_store") {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err("manifest session_store must be a string".into()),
    }
}

/// Accept a file-session prefix; refuse any sign of a SQLite store
/// (declared in the manifest, the `sessions` format fence as a regular file,
/// or database files), so nothing proceeds as if it were absent.
pub fn ensure_file_store(prefix: &Path) -> Result<(), String> {
    if let Some(store) = declared(prefix)? {
        return Err(format!(
            "{NOT_BUILT}: prefix declares session_store {store:?}"
        ));
    }
    match std::fs::symlink_metadata(prefix.join("sessions")) {
        Ok(metadata) if metadata.is_file() => {
            return Err(format!("{NOT_BUILT}: prefix holds a SQLite session fence"));
        }
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err("sessions backend marker has an unsafe file type".into());
        }
        _ => {}
    }
    for name in ARTIFACTS {
        if std::fs::symlink_metadata(prefix.join(name)).is_ok() {
            return Err(format!("{NOT_BUILT}: prefix holds {name}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn assert_session_calls_refuse(prefix: &Path) {
        use crate::session;
        assert!(session::open(prefix, "old", "/workspace", "test", None, "now").is_err());
        assert!(session::recover(prefix, "old", "/workspace", "test", "hook", "now").is_err());
        assert!(
            session::record(prefix, "old", &serde_json::json!({"kind":"tool"}), "now").is_err()
        );
        assert!(session::reopen(prefix, "old", "now").is_err());
        assert!(session::end(prefix, "old", "stopped", "now").is_err());
        assert!(session::sweep_killed(prefix, "/workspace", "old", "now").is_err());
        assert!(session::read(prefix, "old").is_err());
        assert!(session::read_admission(prefix, "old").is_err());
        assert!(session::sessions_for(prefix, "/workspace").is_err());
        assert!(session::latest_open(prefix, "/workspace").is_err());
        assert!(session::capture_declared(prefix, prefix)
            .err()
            .unwrap()
            .starts_with(NOT_BUILT));
        assert!(session::audit_file(prefix, "old")
            .unwrap_err()
            .starts_with(NOT_BUILT));
    }

    #[test]
    fn a_file_prefix_is_usable_and_any_sqlite_trace_is_refused() {
        let root = std::env::temp_dir().join(format!("cord-sqlite-absent-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("sessions")).unwrap();
        ensure_file_store(&root).unwrap();

        fs::write(
            root.join("manifest.json"),
            br#"{"session_store":"sqlite-v1"}"#,
        )
        .unwrap();
        assert!(ensure_file_store(&root).unwrap_err().starts_with(NOT_BUILT));
        assert_session_calls_refuse(&root);
        assert_eq!(
            fs::read(root.join("manifest.json")).unwrap(),
            br#"{"session_store":"sqlite-v1"}"#
        );
        fs::write(root.join("manifest.json"), br#"{"keep":"exact"}"#).unwrap();
        ensure_file_store(&root).unwrap();

        for artifact in ARTIFACTS {
            let path = root.join(artifact);
            fs::write(&path, b"retained legacy bytes").unwrap();
            assert!(ensure_file_store(&root).unwrap_err().contains(artifact));
            assert_session_calls_refuse(&root);
            assert_eq!(fs::read(&path).unwrap(), b"retained legacy bytes");
            assert_eq!(fs::read_dir(root.join("sessions")).unwrap().count(), 0);
            assert!(!root.join("workspace-checkpoints").exists());
            fs::remove_file(path).unwrap();
        }

        fs::remove_dir(root.join("sessions")).unwrap();
        fs::write(root.join("sessions"), b"sqlite-v1\n").unwrap();
        assert!(ensure_file_store(&root).unwrap_err().contains("fence"));
        assert_session_calls_refuse(&root);
        assert_eq!(fs::read(root.join("sessions")).unwrap(), b"sqlite-v1\n");
        let _ = fs::remove_dir_all(&root);
    }
}
