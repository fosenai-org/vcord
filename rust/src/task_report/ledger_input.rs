//! Complete ledger input for report facts. This is not a cache or an audit of
//! source capsules/sessions. A successful read covers one stable ledger file;
//! navigation's legacy tolerant reader stays separate.
use serde_json::Value;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{BufRead, BufReader, Read};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

fn error(reason: impl std::fmt::Display) -> String {
    format!("report_ledger_unavailable:{reason}")
}

#[cfg(unix)]
fn stamp(m: &Metadata) -> [i128; 7] {
    [
        m.dev() as i128,
        m.ino() as i128,
        m.len() as i128,
        m.mtime() as i128,
        m.mtime_nsec() as i128,
        m.ctime() as i128,
        m.ctime_nsec() as i128,
    ]
}

/// Retry only a possibly transient snapshot change or unfinished tail, once.
/// This stays inside the caller's one query/deadline; no timer is restarted.
/// The closure must own its candidate facts, so Err drops the whole attempt.
pub(crate) fn retry<T>(mut attempt: impl FnMut() -> Result<T, String>) -> Result<T, String> {
    for index in 0..2 {
        let _span = crate::timing::span("report.ledger_attempt");
        match attempt() {
            Err(e)
                if index == 0
                    && (e == "report_ledger_unavailable:source_changed"
                        || e.starts_with("report_ledger_unavailable:incomplete_line:")) => {}
            result => return result,
        }
    }
    unreachable!("the second attempt always returns")
}

pub(crate) fn read(prefix: &Path, consume: impl FnMut(Value)) -> Result<(), String> {
    read_checked(prefix, consume, || {})
}

fn read_checked(
    prefix: &Path,
    consume: impl FnMut(Value),
    before_check: impl FnOnce(),
) -> Result<(), String> {
    let directory = prefix.join("ledger");
    let dm = fs::symlink_metadata(&directory).map_err(error)?;
    if !dm.is_dir() || dm.file_type().is_symlink() {
        return Err(error("directory_not_regular"));
    }
    let path = directory.join("projections.jsonl");
    let pm = fs::symlink_metadata(&path).map_err(error)?;
    if !pm.is_file() || pm.file_type().is_symlink() {
        return Err(error("source_not_regular"));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = options.open(&path).map_err(error)?;
    let initial = file.metadata().map_err(error)?;
    if !initial.is_file() {
        return Err(error("source_not_regular"));
    }
    #[cfg(unix)]
    if stamp(&initial) != stamp(&pm) {
        return Err(error("source_changed"));
    }
    // Freeze the byte boundary: a writer that keeps appending cannot make
    // this read chase an unbounded tail. The final identity check still
    // rejects any change rather than presenting a mixed snapshot.
    let mut reader = BufReader::new(file.take(initial.len()));
    read_rows(&mut reader, consume)?;
    before_check();
    verify_unchanged(
        &reader.into_inner().into_inner(),
        &path,
        &directory,
        &initial,
        &dm,
    )
}

fn verify_unchanged(
    file: &File,
    path: &Path,
    directory: &Path,
    initial: &Metadata,
    dm: &Metadata,
) -> Result<(), String> {
    let after = file.metadata().map_err(error)?;
    let current = fs::symlink_metadata(path).map_err(error)?;
    let current_dir = fs::symlink_metadata(directory).map_err(error)?;
    if !current.is_file()
        || current.file_type().is_symlink()
        || !current_dir.is_dir()
        || current_dir.file_type().is_symlink()
    {
        return Err(error("source_changed"));
    }
    #[cfg(unix)]
    if stamp(initial) != stamp(&after)
        || stamp(initial) != stamp(&current)
        || dm.dev() != current_dir.dev()
        || dm.ino() != current_dir.ino()
    {
        return Err(error("source_changed"));
    }
    #[cfg(not(unix))]
    {
        let _ = (after, initial, dm);
        return Err(error("file_identity_unsupported"));
    }
    Ok(())
}

fn read_rows(reader: &mut impl BufRead, mut consume: impl FnMut(Value)) -> Result<(), String> {
    read_rows_from(reader, 0, |value, _| consume(value)).map(|_| ())
}

/// Shared strict grammar for a full scan and an incremental suffix. The caller
/// supplies an already verified row boundary and owns all candidate facts.
pub(crate) fn read_rows_from(
    reader: &mut impl BufRead,
    mut index: u64,
    mut consume: impl FnMut(Value, &[u8]),
) -> Result<u64, String> {
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = reader.read_until(b'\n', &mut line).map_err(error)?;
        if n == 0 {
            return Ok(index);
        }
        index += 1;
        crate::timing::count("ledger.source_bytes", n as u64);
        crate::timing::count("ledger.source_rows", 1);
        if line.last() != Some(&b'\n') {
            return Err(error(format!("incomplete_line:{index}")));
        }
        let row = crate::checkpoint_format::parse_exact(&line)
            .map_err(|_| error(format!("invalid_line:{index}")))?;
        if !row.is_object() {
            return Err(error(format!("nonobject_line:{index}")));
        }
        consume(row, &line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, Cursor, Read};
    use std::sync::atomic::{AtomicU64, Ordering};
    static IDS: AtomicU64 = AtomicU64::new(0);
    struct Temp(std::path::PathBuf);
    impl Temp {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "cord-report-ledger-{}-{}",
                std::process::id(),
                IDS.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(path.join("ledger")).unwrap();
            Self(path)
        }
        fn file(&self) -> std::path::PathBuf {
            self.0.join("ledger/projections.jsonl")
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn retry_drops_partial_facts_after_append_and_is_bounded() {
        use std::io::Write;
        for persistent in [false, true] {
            let t = Temp::new();
            fs::write(t.file(), b"{}\n").unwrap();
            let mut attempts = 0;
            let result = retry(|| {
                attempts += 1;
                let mut rows = Vec::new();
                read_checked(
                    &t.0,
                    |r| rows.push(r),
                    || {
                        if persistent || attempts == 1 {
                            OpenOptions::new()
                                .append(true)
                                .open(t.file())
                                .unwrap()
                                .write_all(b"{}\n")
                                .unwrap();
                        }
                    },
                )?;
                Ok(rows)
            });
            assert_eq!(attempts, 2);
            if persistent {
                assert_eq!(result.unwrap_err(), error("source_changed"));
            } else {
                assert_eq!(result.unwrap().len(), 2); // not 1 + 2
            }
        }
    }

    #[test]
    fn unfinished_tail_must_complete_or_fail_not_disappear() {
        use std::io::Write;
        for finish in [false, true] {
            let t = Temp::new();
            fs::write(t.file(), b"{}\n{").unwrap();
            let mut attempts = 0;
            let result = retry(|| {
                attempts += 1;
                if attempts == 2 && finish {
                    OpenOptions::new()
                        .append(true)
                        .open(t.file())
                        .unwrap()
                        .write_all(b"}\n")
                        .unwrap();
                }
                let mut rows = Vec::new();
                read(&t.0, |r| rows.push(r))?;
                Ok(rows)
            });
            assert_eq!(attempts, 2);
            if finish {
                assert_eq!(result.unwrap().len(), 2);
            } else {
                assert_eq!(result.unwrap_err(), error("incomplete_line:2"));
            }
        }
    }

    #[test]
    fn permanent_failure_is_not_retried_and_success_needs_one_attempt() {
        for fail in [
            None,
            Some("invalid_line:2"),
            Some("source_not_regular"),
            Some("permission denied"),
            Some("injected_io"),
        ] {
            let mut attempts = 0;
            let result = retry(|| {
                attempts += 1;
                fail.map_or(Ok(7), |reason| Err(error(reason)))
            });
            assert_eq!(attempts, 1);
            assert_eq!(result.is_err(), fail.is_some());
        }
    }

    #[test]
    fn complete_rows_and_empty_source_succeed() {
        let t = Temp::new();
        fs::write(
            t.file(),
            b"{\"kind\":\"checkpoint\"}\n{\"kind\":\"other\"}\n",
        )
        .unwrap();
        let mut rows = Vec::new();
        read(&t.0, |r| rows.push(r)).unwrap();
        assert_eq!(rows.len(), 2);
        fs::write(t.file(), b"").unwrap();
        read(&t.0, |_| panic!("empty")).unwrap();
    }

    #[test]
    fn invalid_inputs_do_not_produce_successful_prefix() {
        for raw in [
            b"{}\nbroken\n{}\n".as_slice(),
            b"{}\n{}",
            b"{}\n[]\n",
            b"{\"a\":1,\"a\":2}\n",
            b"{}\n\xff\n",
            b"\n",
        ] {
            let mut reader = Cursor::new(raw);
            assert!(read_rows(&mut reader, |_| {}).is_err(), "{raw:?}");
        }
    }

    #[test]
    fn io_failure_after_good_prefix_is_not_eof() {
        struct Broken(Cursor<Vec<u8>>);
        impl Read for Broken {
            fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                if self.0.position() as usize == self.0.get_ref().len() {
                    Err(io::Error::other("injected"))
                } else {
                    self.0.read(b)
                }
            }
        }
        let mut reader = BufReader::new(Broken(Cursor::new(b"{}\n".to_vec())));
        assert!(read_rows(&mut reader, |_| {})
            .unwrap_err()
            .contains("injected"));
    }

    #[test]
    fn missing_nonregular_and_symlink_are_not_empty() {
        let t = Temp::new();
        assert!(read(&t.0, |_| {}).is_err());
        fs::create_dir(t.file()).unwrap();
        assert!(read(&t.0, |_| {}).is_err());
        fs::remove_dir(t.file()).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("missing", t.file()).unwrap();
            assert!(read(&t.0, |_| {}).is_err());
            fs::remove_file(t.file()).unwrap();
            use std::ffi::CString;
            use std::os::unix::ffi::OsStrExt;
            let p = CString::new(t.file().as_os_str().as_bytes()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(p.as_ptr(), 0o600) }, 0);
            assert!(read(&t.0, |_| {}).is_err());
        }
    }

    #[test]
    fn appending_during_consumption_does_not_extend_the_frozen_range() {
        use std::io::Write;
        let t = Temp::new();
        fs::write(t.file(), b"{}\n{}\n").unwrap();
        let mut seen = 0;
        let result = read_checked(
            &t.0,
            |_| {
                seen += 1;
                if seen == 1 {
                    OpenOptions::new()
                        .append(true)
                        .open(t.file())
                        .unwrap()
                        .write_all(b"{}\n")
                        .unwrap();
                }
            },
            || {},
        );
        assert_eq!(seen, 2);
        assert!(result.unwrap_err().contains("source_changed"));
    }

    #[test]
    fn append_replacement_and_directory_replacement_invalidate_read() {
        for fault in 0..3 {
            let t = Temp::new();
            fs::write(t.file(), b"{}\n").unwrap();
            let result = read_checked(
                &t.0,
                |_| {},
                || {
                    if fault == 0 {
                        use std::io::Write;
                        OpenOptions::new()
                            .append(true)
                            .open(t.file())
                            .unwrap()
                            .write_all(b"{}\n")
                            .unwrap();
                    } else if fault == 1 {
                        let replacement = t.0.join("replacement");
                        fs::write(&replacement, b"{}\n").unwrap();
                        fs::rename(replacement, t.file()).unwrap();
                    } else {
                        fs::rename(t.0.join("ledger"), t.0.join("old")).unwrap();
                        fs::create_dir(t.0.join("ledger")).unwrap();
                        fs::write(t.file(), b"{}\n").unwrap();
                    }
                },
            );
            assert!(result.unwrap_err().contains("source_changed"));
            read(&t.0, |_| {}).unwrap();
        }
    }
}
