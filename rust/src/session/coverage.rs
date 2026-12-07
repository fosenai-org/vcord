//! Publication coverage is a hint bound to source bytes, not just a stat tuple.
//! A stamp observed inside the filesystem race window requires a prefix hash
//! check even after it ages. Continuous recent writes can therefore cost a
//! covered-prefix read; do not advertise this boundary as unconditional O(1).
use super::*;
use serde_json::json;
use sha2::{Digest, Sha256};

#[cfg(test)]
thread_local! {
    static HASH_BYTES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub(super) const KEYS: [&str; 4] = [
    "_cord_folded_bytes",
    "_cord_folded_checkpoint",
    "_cord_coverage_stamp",
    "_cord_coverage_proof",
];

pub(super) fn clear(meta: &mut Map<String, Value>) {
    for key in KEYS {
        meta.remove(key);
    }
}

fn racy(stamp: &Value) -> bool {
    [(3, 4), (5, 6)]
        .into_iter()
        .any(|(s, ns)| match (stamp[s].as_i64(), stamp[ns].as_i64()) {
            (Some(s), Some(ns)) => active_index::recent_directory_time(s, ns),
            _ => true,
        })
}

fn proof(meta: &Map<String, Value>, length: u64) -> Option<(&str, bool)> {
    let p = meta.get("_cord_coverage_proof")?;
    let hash = p.get("sha256")?.as_str()?;
    if p.get("version")?.as_u64() != Some(1)
        || p.get("bytes")?.as_u64() != Some(length)
        || hash.len() != 64
        || !hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    Some((hash, p.get("racy")?.as_bool()?))
}

fn hash_prefix(
    directory: &Path,
    length: u64,
    stamp: &Value,
    prior: Option<(u64, &str)>,
) -> Result<String, String> {
    hash_prefix_within(directory, length, stamp, prior, None)
}
fn hash_prefix_within(
    directory: &Path,
    length: u64,
    stamp: &Value,
    prior: Option<(u64, &str)>,
    budget: Option<&SourceBudget>,
) -> Result<String, String> {
    let path = directory.join("events.jsonl");
    let mut file = open_read_no_follow(&path, "covered session source")?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file()
        || journal::stamp(&file)? != *stamp
        || stamp[2].as_u64().is_none_or(|n| length > n)
    {
        return Err("session source changed before coverage hash".into());
    }
    let mut hash = Sha256::new();
    if let Some(b) = budget {
        b.reserve(length)?;
    }
    let mut prior_hash = Sha256::new();
    let mut prior_remaining = prior.map_or(0, |p| p.0);
    if prior_remaining > length {
        return Err("coverage cannot shrink beneath its proof".into());
    }
    let mut remaining = length;
    let mut block = [0u8; 64 * 1024];
    while remaining > 0 {
        let limit = remaining.min(block.len() as u64) as usize;
        file.read_exact(&mut block[..limit])
            .map_err(|e| e.to_string())?;
        #[cfg(test)]
        HASH_BYTES.with(|bytes| bytes.set(bytes.get() + limit as u64));
        hash.update(&block[..limit]);
        let previous = prior_remaining.min(limit as u64) as usize;
        prior_hash.update(&block[..previous]);
        prior_remaining -= previous as u64;
        remaining -= limit as u64;
    }
    let current = open_read_no_follow(&path, "covered session source")?;
    if journal::stamp(&file)? != *stamp || journal::stamp(&current)? != *stamp {
        return Err("session source changed during coverage hash".into());
    }
    if prior.is_some_and(|(_, expected)| format!("{:x}", prior_hash.finalize()) != expected) {
        // Invalidate the same-stamp journal/fold generation too. Publication
        // may already have committed; never mint fresh coverage for changed facts.
        journal::validate(directory, true)?;
        return Err("covered prefix changed during publication; coverage not confirmed".into());
    }
    Ok(format!("{:x}", hash.finalize()))
}

/// Returns true if source replay is required. A hash mismatch must also discard
/// the journal's same-stamp validation/fold generation, not only the offset.
pub(super) fn validate(
    directory: &Path,
    meta: &mut Map<String, Value>,
    stamp: &Value,
) -> Result<bool, String> {
    validate_within(directory, meta, stamp, None)
}
pub(super) fn validate_within(
    directory: &Path,
    meta: &mut Map<String, Value>,
    stamp: &Value,
    budget: Option<&SourceBudget>,
) -> Result<bool, String> {
    if !meta.contains_key("_cord_folded_bytes") {
        clear(meta);
        return Ok(false);
    }
    let valid = (|| -> Result<bool, String> {
        let Some(length) = meta.get("_cord_folded_bytes").and_then(Value::as_u64) else {
            return Ok(false);
        };
        if stamp[2].as_u64().is_none_or(|n| length > n) {
            return Ok(false);
        }
        let Some((expected, was_racy)) = proof(meta, length) else {
            return Ok(false);
        };
        // The stamp is a shortcut for "these are the bytes that were covered";
        // the proof is the claim itself. Another file holding the source (a
        // store that was copied, restored or moved: another device or inode)
        // is checked against the proof, not discarded: dropping the coverage
        // would make a published session look unpublished. The same file with
        // another stamp was changed in place, and that is not a renewed
        // publication even when its bytes happen to match again.
        let moved = meta.get("_cord_coverage_stamp") != Some(stamp);
        if moved && !relocated(meta, stamp) {
            return Ok(false);
        }
        let current_racy = racy(stamp);
        if moved || was_racy || current_racy {
            if hash_prefix_within(directory, length, stamp, None, budget)? != expected {
                return Ok(false);
            }
            // Only a successful settled audit can restore the fast path.
            meta.get_mut("_cord_coverage_proof").unwrap()["racy"] = Value::Bool(current_racy);
            if moved {
                crate::timing::count("session.coverage_restamps", 1);
                meta.insert("_cord_coverage_stamp".into(), stamp.clone());
            }
        }
        Ok(true)
    })()?;
    if !valid {
        clear(meta);
    }
    Ok(!valid)
}

/// Whether the coverage in `meta` was bound to another file than the one
/// `stamp` describes (another device or inode): a copied, restored or moved
/// store. The same file with another stamp was changed in place.
pub(super) fn relocated(meta: &Map<String, Value>, stamp: &Value) -> bool {
    meta.get("_cord_coverage_stamp")
        .is_some_and(|old| old[0] != stamp[0] || old[1] != stamp[1])
}

/// Whether the stored metadata holds coverage that `meta` (as just read and
/// verified) does not: bound to another stamp (the proof was confirmed for
/// another file), or dropped (the same file was changed in place). The caller,
/// under the session lock, writes the metadata, so the next read neither
/// hashes the prefix nor reads the source whole again.
pub(super) fn stale_on_disk(directory: &Path, meta: &Map<String, Value>) -> bool {
    let held = meta
        .contains_key("_cord_folded_bytes")
        .then(|| meta.get("_cord_coverage_stamp"));
    if held == Some(None) {
        return false;
    }
    fs::read(directory.join("meta.json"))
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .is_some_and(|stored| {
            stored.get("_cord_folded_bytes").is_some()
                && held.is_none_or(|current| stored.get("_cord_coverage_stamp") != current)
        })
}

/// Called under the existing session lock after source validation/publication.
/// Unchanged coverage may retain its already-validated digest across append;
/// new coverage needs a hash of exactly the newly acknowledged prefix.
pub(super) fn seal(
    directory: &Path,
    meta: &mut Map<String, Value>,
    stamp: &Value,
) -> Result<(), String> {
    let Some(length) = meta.get("_cord_folded_bytes").and_then(Value::as_u64) else {
        clear(meta);
        return Ok(());
    };
    if stamp[2].as_u64().is_none_or(|n| length > n) {
        return Err("coverage exceeds source length".into());
    }
    let prior = meta
        .get("_cord_coverage_proof")
        .and_then(|p| p["bytes"].as_u64())
        .and_then(|n| proof(meta, n).map(|(hash, was_racy)| (n, hash, was_racy)));
    let (hash, was_racy) = match prior {
        Some((n, hash, was_racy)) if n == length => (hash.to_owned(), was_racy),
        _ => (
            hash_prefix(
                directory,
                length,
                stamp,
                prior.map(|(n, hash, _)| (n, hash)),
            )?,
            false,
        ),
    };
    meta.insert("_cord_coverage_stamp".into(), stamp.clone());
    meta.insert(
        "_cord_coverage_proof".into(),
        json!({"version":1,"bytes":length,"sha256":hash,"racy":was_racy || racy(stamp)}),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::tests::TestDirectory;
    use super::*;

    struct ClockAndStamp;
    impl Drop for ClockAndStamp {
        fn drop(&mut self) {
            active_index::set_test_now_ns(None);
            journal::TEST_STAMP.with(|slot| *slot.borrow_mut() = None);
        }
    }

    fn fixture() -> (TestDirectory, PathBuf, Value) {
        let temp = TestDirectory::new("coverage-proof");
        open(temp.path(), "s", "/one", "codex", None, "one").unwrap();
        record(
            temp.path(),
            "s",
            &json!({"kind":"tool","name":"Alpha"}),
            "two",
        )
        .unwrap();
        let dir = temp.path().join("sessions/s");
        let stamp = journal::stamp(&File::open(dir.join("events.jsonl")).unwrap()).unwrap();
        let now =
            stamp[3].as_i64().unwrap() as i128 * 1_000_000_000 + stamp[4].as_i64().unwrap() as i128;
        active_index::set_test_now_ns(Some(now));
        with_file_projection(temp.path(), "s", "/one", &[], "rules", |_, _| {
            Ok(json!({"result":"pass"}))
        })
        .unwrap();
        (temp, dir, stamp)
    }

    #[test]
    fn same_inode_same_stamp_edit_drops_coverage_and_replays_source() {
        for aged in [false, true] {
            let _reset = ClockAndStamp;
            let (temp, dir, stamp) = fixture();
            let before_generation = journal::validate(&dir, false).unwrap().generation;
            let path = dir.join("events.jsonl");
            let original = fs::read_to_string(&path).unwrap();
            assert!(original.contains("Alpha"));
            fs::write(&path, original.replace("Alpha", "Bravo")).unwrap();
            journal::TEST_STAMP.with(|slot| *slot.borrow_mut() = Some(stamp.clone()));
            if aged {
                active_index::set_test_now_ns(Some(i128::MAX / 2));
            }
            let meta = read_meta(&dir).unwrap().unwrap();
            assert!(!meta.contains_key("_cord_folded_bytes"));
            assert_ne!(
                before_generation,
                journal::validate(&dir, false).unwrap().generation
            );
            assert_eq!(
                file_tool_count(temp.path(), "s", "/one", &[], "rules").unwrap(),
                1
            );
            assert_eq!(
                fs::read_to_string(path).unwrap(),
                original.replace("Alpha", "Bravo")
            );
        }
    }

    #[test]
    fn extending_coverage_does_not_rebless_changed_old_prefix() {
        let _reset = ClockAndStamp;
        let (temp, dir, _) = fixture();
        record(
            temp.path(),
            "s",
            &json!({"kind":"tool","name":"Read"}),
            "three",
        )
        .unwrap();
        let path = dir.join("events.jsonl");
        let stamp = journal::stamp(&File::open(&path).unwrap()).unwrap();
        let generation = journal::validate(&dir, false).unwrap().generation;
        journal::TEST_STAMP.with(|slot| *slot.borrow_mut() = Some(stamp));
        let error = with_file_projection(temp.path(), "s", "/one", &[], "rules", |_, _| {
            let original = fs::read_to_string(&path).unwrap();
            fs::write(&path, original.replace("Alpha", "Bravo")).unwrap();
            Ok(json!({"result":"pass"}))
        })
        .unwrap_err();
        assert!(error.contains("coverage not confirmed"), "{error}");
        assert_ne!(
            generation,
            journal::validate(&dir, false).unwrap().generation
        );
        assert!(!read_meta(&dir)
            .unwrap()
            .unwrap()
            .contains_key("_cord_folded_bytes"));
        assert_eq!(
            file_tool_count(temp.path(), "s", "/one", &[], "rules").unwrap(),
            2
        );
    }

    #[test]
    fn publication_crossing_window_does_not_settle_reused_proof() {
        let _reset = ClockAndStamp;
        let (temp, dir, _) = fixture();
        with_file_projection(temp.path(), "s", "/one", &[], "rules", |_, _| {
            active_index::set_test_now_ns(Some(i128::MAX / 2));
            Ok(json!({"result":"pass"}))
        })
        .unwrap();
        let stored: Value =
            serde_json::from_slice(&fs::read(dir.join("meta.json")).unwrap()).unwrap();
        assert_eq!(stored["_cord_coverage_proof"]["racy"], true);
        HASH_BYTES.with(|bytes| bytes.set(0));
        let meta = read_meta(&dir).unwrap().unwrap();
        assert_eq!(meta["_cord_coverage_proof"]["racy"], false);
        assert_eq!(
            HASH_BYTES.with(|bytes| bytes.get()),
            meta["_cord_folded_bytes"].as_u64().unwrap()
        );
    }

    #[test]
    fn external_same_inode_source_edit_drops_coverage() {
        let _reset = ClockAndStamp;
        let (temp, dir, _) = fixture();
        let path = dir.join("events.jsonl");
        let raw = fs::read_to_string(&path).unwrap();
        use std::os::unix::fs::MetadataExt;
        let inode = fs::metadata(&path).unwrap().ino();
        let mut file = OpenOptions::new().write(true).open(&path).unwrap();
        file.write_all(raw.replace("Alpha", "Bravo").as_bytes())
            .unwrap();
        assert_eq!(inode, fs::metadata(&path).unwrap().ino());
        assert_eq!(raw.len() as u64, fs::metadata(&path).unwrap().len());
        assert!(!read_meta(&dir)
            .unwrap()
            .unwrap()
            .contains_key("_cord_folded_bytes"));
        assert_eq!(
            file_tool_count(temp.path(), "s", "/one", &[], "rules").unwrap(),
            1
        );
    }

    #[test]
    fn unchanged_racy_coverage_requires_settled_audit_before_fast_path() {
        let _reset = ClockAndStamp;
        let (_temp, dir, stamp) = fixture();
        let mut meta = read_meta(&dir).unwrap().unwrap();
        assert_eq!(meta["_cord_coverage_proof"]["racy"], true);
        active_index::set_test_now_ns(Some(i128::MAX / 2));
        HASH_BYTES.with(|bytes| bytes.set(0));
        assert!(!validate(&dir, &mut meta, &stamp).unwrap());
        assert_eq!(
            HASH_BYTES.with(|bytes| bytes.get()),
            meta["_cord_folded_bytes"].as_u64().unwrap()
        );
        assert_eq!(meta["_cord_coverage_proof"]["racy"], false);
        assert!(meta.contains_key("_cord_folded_bytes"));
        write_meta(&dir, &meta).unwrap();
        HASH_BYTES.with(|bytes| bytes.set(0));
        assert_eq!(
            read_meta(&dir).unwrap().unwrap()["_cord_coverage_proof"]["racy"],
            false
        );
        assert_eq!(
            HASH_BYTES.with(|bytes| bytes.get()),
            0,
            "settled verified coverage must not re-read old bytes"
        );
    }

    /// Put `bytes` in a new file under the source's name: what a copy, a
    /// restore or a move of the store leaves behind.
    fn replace_source(dir: &Path, bytes: &[u8]) {
        let path = dir.join("events.jsonl");
        fs::rename(&path, dir.join("events.jsonl.before")).unwrap();
        fs::write(&path, bytes).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::remove_file(dir.join("events.jsonl.before")).unwrap();
    }

    fn folded(dir: &Path) -> Option<u64> {
        read_meta(dir)
            .unwrap()
            .unwrap()
            .get("_cord_folded_bytes")
            .and_then(Value::as_u64)
    }

    #[test]
    fn a_replaced_source_file_keeps_the_coverage_its_proof_confirms() {
        let _reset = ClockAndStamp;
        let (_temp, dir, stamp) = fixture();
        let path = dir.join("events.jsonl");
        let original = fs::read(&path).unwrap();
        let covered = folded(&dir).expect("the fixture is published");
        assert_eq!(covered, original.len() as u64);

        // The same bytes in another file: the coverage holds, under the new stamp.
        replace_source(&dir, &original);
        let moved = journal::stamp(&File::open(&path).unwrap()).unwrap();
        assert_ne!(moved[1], stamp[1], "another inode");
        let meta = read_meta(&dir).unwrap().unwrap();
        assert_eq!(
            meta.get("_cord_folded_bytes").and_then(Value::as_u64),
            Some(covered)
        );
        assert_eq!(meta.get("_cord_coverage_stamp"), Some(&moved));
        // The stored metadata still names the old stamp until it is written.
        assert!(stale_on_disk(&dir, &meta));
        write_meta(&dir, &meta).unwrap();
        let meta = read_meta(&dir).unwrap().unwrap();
        assert!(!stale_on_disk(&dir, &meta));
        assert_eq!(folded(&dir), Some(covered));

        // Another file whose covered prefix differs by one byte, same length:
        // the proof does not confirm it and the coverage is gone.
        let mut changed = original.clone();
        let at = changed
            .iter()
            .position(|b| *b == b'A')
            .expect("the tool name");
        changed[at] = b'B';
        replace_source(&dir, &changed);
        assert_eq!(folded(&dir), None);
    }

    #[test]
    fn a_replaced_source_file_with_more_events_keeps_only_the_covered_prefix() {
        let _reset = ClockAndStamp;
        let (_temp, dir, _) = fixture();
        let path = dir.join("events.jsonl");
        let original = fs::read(&path).unwrap();
        let covered = folded(&dir).unwrap();
        let mut longer = original.clone();
        longer.extend_from_slice(b"{\"kind\":\"tool\",\"name\":\"Later\"}\n");
        replace_source(&dir, &longer);
        assert_eq!(folded(&dir), Some(covered));
        assert!(
            covered < longer.len() as u64,
            "the later event is not covered"
        );
    }

    #[test]
    fn the_same_file_rewritten_with_the_same_bytes_is_not_a_renewed_publication() {
        let _reset = ClockAndStamp;
        let (_temp, dir, stamp) = fixture();
        let path = dir.join("events.jsonl");
        let original = fs::read(&path).unwrap();
        assert!(folded(&dir).is_some());
        // In place: the same inode, another modification time.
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
        let now = journal::stamp(&File::open(&path).unwrap()).unwrap();
        assert_eq!(now[1], stamp[1], "the same inode");
        assert_ne!(now, stamp);
        assert_eq!(folded(&dir), None);
    }

    #[test]
    fn legacy_or_invalid_proof_is_not_accepted_as_coverage() {
        let _reset = ClockAndStamp;
        let (_temp, dir, stamp) = fixture();
        let good = read_meta(&dir).unwrap().unwrap();
        for invalid in [
            Value::Null,
            json!({"version":1,"bytes":0,"sha256":"0".repeat(64),"racy":false}),
        ] {
            let mut meta = good.clone();
            meta.insert("_cord_coverage_proof".into(), invalid);
            assert!(validate(&dir, &mut meta, &stamp).unwrap());
            assert!(KEYS.iter().all(|k| !meta.contains_key(*k)));
        }
    }
}
