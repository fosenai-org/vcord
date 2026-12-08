//! Bounded native input for hooks and the verification CLI.
//!
//! The caller retains ownership of `fd` and must provide exclusive read access
//! while this function runs.  Unlike the Python reader, which can retain a
//! final 64 KiB chunk after crossing its nominal limit, this implementation
//! reads one byte beyond the limit only to detect overflow, then discards all
//! bytes observed within the deadline window. This is a bound on observed
//! input, not a claim about future bytes from a writer that remains open.

#[cfg(not(unix))]
compile_error!("the internal hook stdin reader is unsupported on non-Unix targets");

#[cfg(unix)]
use std::io;
#[cfg(unix)]
use std::os::fd::RawFd;
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
const MAX_EVENT_BYTES: usize = 4 * 1024 * 1024;
#[cfg(unix)]
const READ_CHUNK_BYTES: usize = 64 * 1024;

use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

pub(crate) fn decode_uri(text: &str) -> Option<String> {
    let mut bytes = Vec::new();
    let mut i = 0;
    let raw = text.as_bytes();
    while i < raw.len() {
        if raw[i] == b'%' {
            let high = (*raw.get(i + 1)? as char).to_digit(16)?;
            let low = (*raw.get(i + 2)? as char).to_digit(16)?;
            bytes.push((high * 16 + low) as u8);
            i += 3;
        } else {
            bytes.push(raw[i]);
            i += 1;
        }
    }
    String::from_utf8(bytes).ok()
}

pub(crate) fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        Some(Value::Bool(true)) => true,
    }
}

/// Only the delivery options can accompany a report-only read.
pub(crate) fn report_only(args: &Map<String, Value>) -> bool {
    args.get("report").and_then(Value::as_bool) == Some(true)
        && args.keys().all(|key| {
            matches!(
                key.as_str(),
                "report" | "report_language" | "workspace" | "work_id"
            )
        })
}

/// Common workspace argument grammar used by the native transports.
pub(crate) fn workspace_of(default: &Path, args: &Map<String, Value>) -> Result<PathBuf, String> {
    let ws = match args.get("workspace") {
        Some(value) if truthy(Some(value)) => match value.as_str() {
            Some(s) => PathBuf::from(s),
            None => return Err("workspace must be an absolute path".into()),
        },
        _ => default.to_owned(),
    };
    if !ws.is_absolute() {
        return Err("workspace must be an absolute path".into());
    }
    if !ws.is_dir() {
        return Err(format!("workspace is not a directory: {}", ws.display()));
    }
    Ok(ws)
}

/// Read one JSON hook event from a borrowed Unix file descriptor.
///
/// The wait uses a monotonic deadline. Empty input, a terminal, timeout with an
/// incomplete value, invalid JSON, I/O failure, or more than 4 MiB observed
/// before EOF/deadline returns an empty JSON object. Once the deadline passes,
/// the bytes observed so far are parsed; bytes a still-open writer sends later
/// are outside this read and cannot be predicted. Invalid UTF-8 is replaced
/// before JSON parsing, matching Python's `decode("utf-8", "replace")`. Within
/// the supported parse domain, JSON numbers retain their source precision. The
/// bounded parser deliberately keeps serde_json's default recursion limit: at
/// most 127 nested array/object containers are accepted; 128 or more fail
/// quietly to an empty object.
///
/// This function neither closes `fd` nor changes its descriptor flags. The
/// caller must ensure no other reader consumes from `fd` concurrently.
#[cfg(unix)]
pub fn read_event(fd: RawFd, wait: Duration) -> serde_json::Value {
    let empty = || serde_json::Value::Object(serde_json::Map::new());
    let Ok((bytes, _)) = read_bytes(fd, wait, MAX_EVENT_BYTES, None) else {
        return empty();
    };
    let text = String::from_utf8_lossy(&bytes);
    serde_json::from_str(&text).unwrap_or_else(|_| empty())
}

/// Borrow a descriptor with a byte bound and deadline. The caller chooses
/// whether partial input at the deadline is usable; the second result is EOF.
/// Optional cancellation wakes within 25 ms without a detached reader thread.
pub fn read_bytes(
    fd: RawFd,
    wait: Duration,
    limit: usize,
    cancelled: Option<fn() -> bool>,
) -> Result<(Vec<u8>, bool), String> {
    // SAFETY: `isatty` only inspects the descriptor and takes no ownership.
    if unsafe { libc::isatty(fd) } == 1 {
        return Err("input unavailable or exceeds its bound".into());
    }

    let started = std::time::Instant::now();
    let mut bytes = Vec::new();
    let mut eof = false;

    'wait: loop {
        if cancelled.is_some_and(|check| check()) {
            return Err("input cancelled".into());
        }
        let elapsed = started.elapsed();
        if elapsed >= wait {
            break;
        }

        let remaining = wait.saturating_sub(elapsed);
        let interval = if cancelled.is_some() {
            remaining.min(Duration::from_millis(25))
        } else {
            remaining
        };
        let timeout_ms = duration_to_poll_timeout(interval);
        let mut poll_fd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };

        // SAFETY: `poll_fd` is a valid one-element pollfd array for this call.
        let ready = unsafe { libc::poll(&mut poll_fd, 1 as libc::nfds_t, timeout_ms) };
        if ready == 0 {
            if cancelled.is_some() {
                continue;
            }
            break;
        }
        if ready < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err("input unavailable or exceeds its bound".into());
        }
        if poll_fd.revents & libc::POLLNVAL != 0 {
            return Err("input unavailable or exceeds its bound".into());
        }
        if poll_fd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) == 0 {
            continue;
        }

        let capacity = (limit + 1 - bytes.len()).min(READ_CHUNK_BYTES);
        let mut chunk = [0_u8; READ_CHUNK_BYTES];

        // SAFETY: `chunk` is writable for `capacity` bytes, and `fd` remains
        // borrowed from the caller. Exclusive read access is required by the
        // public contract, so readiness cannot be stolen by a peer.
        let count = unsafe { libc::read(fd, chunk.as_mut_ptr().cast(), capacity) };
        if count < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue 'wait;
            }
            return Err("input unavailable or exceeds its bound".into());
        }
        let count = count as usize;

        if count == 0 {
            eof = true;
            break;
        }
        bytes.extend_from_slice(&chunk[..count]);
        if bytes.len() > limit {
            return Err("input unavailable or exceeds its bound".into());
        }
    }

    Ok((bytes, eof))
}

#[cfg(unix)]
fn duration_to_poll_timeout(duration: Duration) -> libc::c_int {
    let rounded_up = duration.as_nanos().div_ceil(1_000_000);
    rounded_up.min(libc::c_int::MAX as u128) as libc::c_int
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::{PipeReader, PipeWriter, Write};
    use std::os::fd::AsRawFd;
    use std::thread;
    use std::time::{Duration, Instant};

    fn pipe_pair() -> (PipeReader, PipeWriter) {
        // Other tests spawn processes concurrently. Do not let them retain a
        // writer across exec and delay this fixture's EOF after drop(writer).
        std::io::pipe().unwrap()
    }

    #[test]
    fn pipe_fixture_descriptors_close_on_exec() {
        let (reader, writer) = pipe_pair();
        for fd in [reader.as_raw_fd(), writer.as_raw_fd()] {
            // SAFETY: F_GETFD only inspects our live, borrowed descriptor.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            assert_ne!(flags, -1);
            assert_ne!(flags & libc::FD_CLOEXEC, 0);
        }
    }

    fn write_in_thread(mut writer: PipeWriter, bytes: Vec<u8>) -> thread::JoinHandle<()> {
        thread::spawn(move || {
            let _ = writer.write_all(&bytes);
        })
    }

    #[test]
    fn cancellation_interrupts_input_even_while_writer_keeps_pipe_open() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static CANCELLED: AtomicBool = AtomicBool::new(false);
        fn cancelled() -> bool {
            CANCELLED.load(Ordering::SeqCst)
        }
        CANCELLED.store(false, Ordering::SeqCst);
        let (reader, _held_open_writer) = pipe_pair();
        let request = thread::spawn(|| {
            thread::sleep(Duration::from_millis(20));
            CANCELLED.store(true, Ordering::SeqCst);
        });
        let started = Instant::now();
        assert_eq!(
            read_bytes(
                reader.as_raw_fd(),
                Duration::from_secs(5),
                1024,
                Some(cancelled)
            )
            .unwrap_err(),
            "input cancelled"
        );
        assert!(started.elapsed() < Duration::from_secs(1));
        request.join().unwrap();
    }

    #[test]
    fn bounded_input_distinguishes_eof_from_a_partial_deadline() {
        let (reader, mut writer) = pipe_pair();
        writer.write_all(b"{}").unwrap();
        // Test EOF semantics, not a 10 ms scheduling guarantee on shared CI.
        // A deadline can expire even before the reader's first poll.
        assert_eq!(
            read_bytes(reader.as_raw_fd(), Duration::from_millis(100), 8, None).unwrap(),
            (b"{}".to_vec(), false)
        );
        drop(writer);
        assert_eq!(
            read_bytes(reader.as_raw_fd(), Duration::from_secs(1), 8, None).unwrap(),
            (Vec::new(), true)
        );
    }

    #[test]
    fn empty_eof_is_empty_object() {
        let (reader, writer) = pipe_pair();
        drop(writer);
        assert_eq!(
            read_event(reader.as_raw_fd(), Duration::from_millis(100)),
            serde_json::json!({})
        );
    }

    #[test]
    fn open_pipe_without_input_times_out() {
        let (reader, _held_open_writer) = pipe_pair();
        let started = Instant::now();
        assert_eq!(
            read_event(reader.as_raw_fd(), Duration::from_millis(30)),
            serde_json::json!({})
        );
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn complete_chunks_wait_for_deadline_while_pipe_stays_open() {
        let (reader, mut writer) = pipe_pair();
        writer.write_all(br#"{"ok":"#).unwrap();
        writer.write_all(b"true}").unwrap();

        let started = Instant::now();
        let value = read_event(reader.as_raw_fd(), Duration::from_millis(100));
        let elapsed = started.elapsed();
        drop(writer);

        assert_eq!(value, serde_json::json!({"ok": true}));
        assert!(elapsed >= Duration::from_millis(80), "elapsed: {elapsed:?}");
        assert!(elapsed < Duration::from_secs(1), "elapsed: {elapsed:?}");
    }

    #[test]
    fn borrowed_descriptor_remains_open_for_the_caller() {
        let (reader, mut writer) = pipe_pair();
        writer.write_all(b"1").unwrap();
        assert_eq!(
            read_event(reader.as_raw_fd(), Duration::from_millis(20)),
            serde_json::json!(1)
        );

        writer.write_all(b"2").unwrap();
        drop(writer);
        assert_eq!(
            read_event(reader.as_raw_fd(), Duration::from_millis(100)),
            serde_json::json!(2)
        );
    }

    #[test]
    fn preserves_any_json_value_and_replaces_invalid_utf8() {
        let (reader, mut writer) = pipe_pair();
        writer.write_all(b"\"\xff\"").unwrap();
        drop(writer);
        assert_eq!(
            read_event(reader.as_raw_fd(), Duration::from_millis(100)),
            serde_json::Value::String("\u{fffd}".to_owned())
        );
    }

    #[test]
    fn partial_or_garbage_json_is_empty_object() {
        for bytes in [b"{\"partial\":".as_slice(), b"not json".as_slice()] {
            let (reader, mut writer) = pipe_pair();
            writer.write_all(bytes).unwrap();
            drop(writer);
            assert_eq!(
                read_event(reader.as_raw_fd(), Duration::from_millis(100)),
                serde_json::json!({})
            );
        }
    }

    #[test]
    fn preserves_arbitrary_precision_numbers_from_real_pipes() {
        for raw in [
            "18446744073709551617",
            "-18446744073709551617",
            "10000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
        ] {
            let (reader, mut writer) = pipe_pair();
            writer.write_all(raw.as_bytes()).unwrap();
            drop(writer);

            let value = read_event(reader.as_raw_fd(), Duration::from_millis(100));
            assert_eq!(value.to_string(), raw);
        }
    }

    #[test]
    fn recursion_bound_accepts_127_containers_and_rejects_128_or_more() {
        for (depth, accepted) in [(127, true), (128, false), (130, false)] {
            let mut raw = "[".repeat(depth);
            raw.push('0');
            raw.push_str(&"]".repeat(depth));
            let (reader, mut writer) = pipe_pair();
            writer.write_all(raw.as_bytes()).unwrap();
            drop(writer);

            let value = read_event(reader.as_raw_fd(), Duration::from_millis(100));
            if accepted {
                assert_eq!(value.to_string(), raw, "depth {depth}");
            } else {
                assert_eq!(value, serde_json::json!({}), "depth {depth}");
            }
        }
    }

    #[test]
    fn accepts_an_event_exactly_at_the_limit() {
        let (reader, writer) = pipe_pair();
        let mut input = Vec::with_capacity(MAX_EVENT_BYTES);
        input.push(b'"');
        input.resize(MAX_EVENT_BYTES - 1, b'a');
        input.push(b'"');
        let writer_thread = write_in_thread(writer, input);

        let value = read_event(reader.as_raw_fd(), Duration::from_secs(5));
        drop(reader);
        writer_thread.join().unwrap();
        assert_eq!(value.as_str().map(str::len), Some(MAX_EVENT_BYTES - 2));
    }

    #[test]
    fn discards_oversize_input_even_when_the_prefix_is_valid_json() {
        let (reader, writer) = pipe_pair();
        let mut input = b"null".to_vec();
        input.resize(MAX_EVENT_BYTES + 1, b' ');
        let writer_thread = write_in_thread(writer, input);

        let value = read_event(reader.as_raw_fd(), Duration::from_secs(5));
        drop(reader);
        writer_thread.join().unwrap();
        assert_eq!(value, serde_json::json!({}));
    }
}
