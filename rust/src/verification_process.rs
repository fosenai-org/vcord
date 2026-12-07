//! The invoking native process owns its verifier group until cleanup and reaping finish.
//! This covers ordinary descendants in that group, not processes using setsid.
use sha2::{Digest, Sha256};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

static CANCELLED: AtomicI32 = AtomicI32::new(0);

extern "C" fn cancel(signal: libc::c_int) {
    let _ = CANCELLED.compare_exchange(0, signal, Ordering::SeqCst, Ordering::SeqCst);
}

pub fn signal() -> i32 {
    CANCELLED.load(Ordering::SeqCst)
}

/// Installed by the public stdio server or native verify CLI, never on import.
/// No SA_RESTART: an idle server's stdin read must wake up on cancellation.
pub struct Signals(Vec<(i32, libc::sigaction)>);
impl Signals {
    pub fn install() -> io::Result<Self> {
        CANCELLED.store(0, Ordering::SeqCst);
        let mut scope = Self(Vec::new());
        for sig in [libc::SIGTERM, libc::SIGINT] {
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                let mut old: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = cancel as *const () as usize;
                libc::sigemptyset(&mut action.sa_mask);
                if libc::sigaction(sig, &action, &mut old) != 0 {
                    return Err(io::Error::last_os_error());
                }
                scope.0.push((sig, old));
            }
        }
        Ok(scope)
    }
}
impl Drop for Signals {
    fn drop(&mut self) {
        for (sig, old) in &self.0 {
            unsafe { libc::sigaction(*sig, old, std::ptr::null_mut()) };
        }
    }
}

pub struct Verification {
    pub interval: serde_json::Value,
    pub code: i32,
    pub digest: String,
    pub tail: String,
    pub duration_ms: u128,
    pub timed_out: bool,
    pub pipefail: bool,
    pub signal: i32,
}

// Observe exit without reaping: the owned PID cannot be reused until killpg.
fn exited(pid: i32) -> io::Result<bool> {
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        if libc::waitid(
            libc::P_PID,
            pid as _,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        ) != 0
        {
            let error = io::Error::last_os_error();
            return if error.kind() == io::ErrorKind::Interrupted {
                Ok(false)
            } else {
                Err(error)
            };
        }
        Ok(info.si_pid() == pid)
    }
}

struct Group(Child, bool);
impl Group {
    fn send(&self, sig: i32) {
        unsafe { libc::killpg(self.0.id() as i32, sig) };
    }
}
impl Drop for Group {
    fn drop(&mut self) {
        if self.1 {
            self.send(libc::SIGKILL);
            let _ = self.0.wait();
        }
    }
}

/// Deadline starts at verify admission, including native preparation.
pub fn run(
    ws: &Path,
    command: &str,
    started: Instant,
    deadline: Instant,
) -> io::Result<Verification> {
    run_observed(ws, command, started, deadline, None)
}
pub fn run_observed(
    ws: &Path,
    command: &str,
    started: Instant,
    deadline: Instant,
    mut attempt: Option<&mut crate::execution_interval::Attempt>,
) -> io::Result<Verification> {
    let mut interval = serde_json::Value::Null;
    let mut hasher = Sha256::new();
    let mut tail = Vec::new();
    let mut timed_out = Instant::now() >= deadline;
    let mut requested = attempt
        .as_ref()
        .map(|a| a.cancellation_requested())
        .transpose()
        .map_err(io::Error::other)?
        .unwrap_or(false);
    let mut last_poll = Instant::now();
    let mut interrupted = if requested { libc::SIGTERM } else { signal() };
    let mut code = if interrupted != 0 {
        128 + interrupted
    } else {
        124
    };
    let pipefail = Path::new("/bin/bash").is_file();
    if !timed_out && interrupted == 0 {
        let (mut reader, writer) = io::pipe()?;
        unsafe {
            let fd = reader.as_raw_fd();
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        // Preparation may have consumed the budget. Refuse at the actual
        // spawn boundary, then register the child before any further work.
        interrupted = if requested { libc::SIGTERM } else { signal() };
        timed_out = Instant::now() >= deadline;
        if interrupted != 0 || timed_out {
            return Ok(Verification {
                interval,
                code: if interrupted != 0 {
                    128 + interrupted
                } else {
                    124
                },
                digest: format!("sha256:{:x}", hasher.finalize()),
                tail: String::new(),
                duration_ms: started.elapsed().as_millis(),
                timed_out,
                pipefail,
                signal: interrupted,
            });
        }
        // No fallible operation or return is allowed between spawn and owner
        // registration. The loop rechecks cancellation immediately afterwards.
        let child = Command::new(if pipefail { "/bin/bash" } else { "/bin/sh" })
            .args([
                "-c",
                &format!(
                    "{}{command}",
                    if pipefail { "set -o pipefail\n" } else { "" }
                ),
            ])
            .current_dir(ws)
            .stdin(Stdio::null())
            .stdout(writer.try_clone()?)
            .stderr(writer)
            .process_group(0)
            .spawn()?;
        let mut group = Group(child, true);
        if let Some(owner) = attempt.as_mut() {
            owner.spawned(group.0.id()).map_err(io::Error::other)?;
        }
        let mut stop_at = None;
        let mut buf = [0; 65536];
        let mut ended = false;
        loop {
            // Bound each drain to give cancellation a turn even under output flood.
            for _ in 0..16 {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        hasher.update(&buf[..n]);
                        tail.extend_from_slice(&buf[..n]);
                        if tail.len() > 65536 {
                            tail.drain(..tail.len() - 65536);
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) => return Err(e),
                }
            }
            if ended {
                break;
            }
            if last_poll.elapsed() >= Duration::from_millis(100) {
                requested |= attempt
                    .as_ref()
                    .map(|a| a.cancellation_requested())
                    .transpose()
                    .map_err(io::Error::other)?
                    .unwrap_or(false);
                last_poll = Instant::now();
            }
            interrupted = if requested { libc::SIGTERM } else { signal() };
            timed_out |= Instant::now() >= deadline;
            if (interrupted != 0 || timed_out) && stop_at.is_none() {
                group.send(libc::SIGTERM);
                stop_at = Some(Instant::now() + Duration::from_secs(5));
            }
            // A shell can exit before a child finishes its TERM handler (for
            // example removing a container). Keep that child's grace even
            // when the unreaped leader has already exited.
            let clean_now = match stop_at {
                Some(end) => Instant::now() >= end,
                None => exited(group.0.id() as i32)?,
            };
            if clean_now {
                // Also closes pipes retained by ordinary background descendants.
                let pgid = group.0.id() as i32;
                group.send(libc::SIGKILL);
                let status = group.0.wait()?;
                code = status
                    .code()
                    .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
                // Cleanup is complete; do not kill an already-reaped PID again.
                group.1 = false;
                if let Some(owner) = attempt.as_ref() {
                    let absent = unsafe { libc::killpg(pgid, 0) } < 0
                        && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
                    interval = owner.finish(absent);
                }
                ended = true;
            } else {
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
    interrupted = if requested { libc::SIGTERM } else { signal() };
    if interrupted != 0 {
        code = 128 + interrupted;
    } else if timed_out {
        code = 124;
    }
    Ok(Verification {
        interval,
        code,
        digest: format!("sha256:{:x}", hasher.finalize()),
        tail: String::from_utf8_lossy(&tail).into_owned(),
        duration_ms: started.elapsed().as_millis(),
        timed_out,
        pipefail,
        signal: interrupted,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exited_leader_does_not_wait_for_inherited_stdout() {
        let start = Instant::now();
        let value = run(
            &std::env::temp_dir(),
            "sleep 30 & echo kept; exit 7",
            start,
            start + Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(value.code, 7);
        assert!(value.tail.contains("kept"));
        assert!(!value.timed_out);
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn expired_admission_never_launches_the_command() {
        let path =
            std::env::temp_dir().join(format!("cord-cancel-not-started-{}", std::process::id()));
        let value = run(
            &std::env::temp_dir(),
            &format!("touch {}", path.display()),
            Instant::now() - Duration::from_secs(2),
            Instant::now() - Duration::from_secs(1),
        )
        .unwrap();
        assert_eq!(value.code, 124);
        assert!(value.timed_out);
        assert!(
            value.duration_ms >= 2000,
            "exhausted preparation remains measured"
        );
        assert!(!path.exists());
    }
}
