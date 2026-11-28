use anyhow::{Context, Result, bail};
use std::process::Command;

#[derive(Debug)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub started_at: String,
}

impl ProcessIdentity {
    pub(crate) fn observe(pid: u32) -> Result<Self> {
        let (state, started_at) = process_status(pid)?.context("App Server already exited")?;
        if exited(&state) {
            bail!("App Server already exited");
        }
        Ok(Self { pid, started_at })
    }

    pub fn is_stopped(&self) -> Result<bool> {
        Ok(process_status(self.pid)?
            .is_none_or(|(state, start)| exited(&state) || start != self.started_at))
    }
}

fn process_status(pid: u32) -> Result<Option<(String, String)>> {
    // Capture the creation time as well as the PID. A restarted Server must
    // distinguish the original child from an unrelated process with that PID.
    let output = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "stat=", "-o", "lstart="])
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .context("inspect App Server process")?;
    let data = std::str::from_utf8(&output.stdout)?.trim();
    if output.status.code() == Some(1) && data.is_empty() && output.stderr.is_empty() {
        return Ok(None);
    }
    if !output.status.success() {
        bail!("inspect App Server process failed ({})", output.status);
    }
    let (state, start) = data
        .split_once(char::is_whitespace)
        .context("missing App Server process start time")?;
    Ok(Some((state.to_owned(), start.trim().to_owned())))
}

fn exited(state: &str) -> bool {
    state.starts_with(['Z', 'X'])
}

#[cfg(unix)]
pub(crate) fn write_pipe(
    pipe: &mut std::process::ChildStdin,
    mut bytes: &[u8],
    timeout: std::time::Duration,
) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind, Write};
    use std::os::fd::AsRawFd;
    use std::time::Instant;

    let fd = pipe.as_raw_fd();
    // SAFETY: The Client owns this live pipe and is its only writer. The
    // file status flags are changed only for the duration of this write.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        return Err(Error::last_os_error());
    }
    let deadline = Instant::now() + timeout;
    let result = (|| {
        while !bytes.is_empty() {
            if Instant::now() >= deadline {
                return Err(ErrorKind::TimedOut.into());
            }
            match pipe.write(bytes) {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(written) => bytes = &bytes[written..],
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    let wait = deadline.saturating_duration_since(Instant::now());
                    let mut pollfd = libc::pollfd {
                        fd,
                        events: libc::POLLOUT,
                        revents: 0,
                    };
                    let wait_ms = wait.as_millis().clamp(1, i32::MAX as u128) as i32;
                    // SAFETY: pollfd points to one live descriptor record.
                    if unsafe { libc::poll(&mut pollfd, 1, wait_ms) } == -1 {
                        let error = Error::last_os_error();
                        if error.kind() != ErrorKind::Interrupted {
                            return Err(error);
                        }
                    }
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    })();
    // SAFETY: fd still belongs to pipe, which is not closed until we return.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags) } == -1 && result.is_ok() {
        return Err(Error::last_os_error());
    }
    result
}

/// Bounds the entire lifetime of an isolated App Server, including blocked
/// pipe writes. The owning Client leaves the child unreaped until this worker
/// is joined, so the PID cannot be reused while a signal is still possible.
#[cfg(unix)]
pub(crate) struct ProcessDeadline {
    pid: u32,
    cancel: std::sync::mpsc::Sender<()>,
    worker: std::thread::JoinHandle<()>,
}

#[cfg(unix)]
impl ProcessDeadline {
    pub(crate) fn start(pid: u32, limit: std::time::Duration) -> Self {
        let (cancel, stopped) = std::sync::mpsc::channel();
        let deadline = std::time::Instant::now() + limit;
        let worker = std::thread::spawn(move || {
            if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                stopped.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            {
                Self::kill_group(pid);
            }
        });
        Self {
            pid,
            cancel,
            worker,
        }
    }

    pub(crate) fn stop(self) {
        let _ = self.cancel.send(());
        let _ = self.worker.join();
        Self::kill_group(self.pid);
    }

    fn kill_group(pid: u32) {
        // SAFETY: Command was spawned as a new process group with group ID
        // equal to this child PID. The Client is its sole reaper and doesn't
        // release that PID while a watchdog or this call can signal it.
        unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
    }
}
