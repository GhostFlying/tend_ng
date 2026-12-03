use anyhow::{Context, Result, bail};
use std::process::Command;

pub struct CapturedCommand {
    pub status: std::process::ExitStatus,
    pub stdout: std::fs::File,
    pub stderr: std::fs::File,
}

impl CapturedCommand {
    pub fn output(self) -> Result<std::process::Output> {
        use std::io::Read;
        fn read(file: std::fs::File) -> Result<Vec<u8>> {
            let mut bytes = Vec::new();
            file.take(128 * 1024).read_to_end(&mut bytes)?;
            Ok(bytes)
        }
        Ok(std::process::Output {
            status: self.status,
            stdout: read(self.stdout)?,
            stderr: read(self.stderr)?,
        })
    }
}

pub fn supervised_output(
    command: Command,
    deadline: impl Into<Option<std::time::Instant>>,
    poll: impl FnMut() -> Result<()>,
) -> Result<std::process::Output> {
    supervised_capture(command, deadline, poll)?.output()
}

/// Drive a supervisor while servicing the caller's controls. Closing its
/// stdin cancels the command and the supervisor retains its resource fence
/// until the command group exits. File-backed capture cannot hold up exit.
#[cfg(unix)]
pub fn supervised_capture(
    mut command: Command,
    deadline: impl Into<Option<std::time::Instant>>,
    mut poll: impl FnMut() -> Result<()>,
) -> Result<CapturedCommand> {
    use std::fs::{self, File};
    use std::io::Seek;
    use std::os::unix::{fs::OpenOptionsExt, process::CommandExt};
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    fn capture() -> Result<File> {
        let path = std::env::temp_dir().join(format!("tend-command-{}", protocol::new_id()));
        let file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        fs::remove_file(path)?;
        Ok(file)
    }

    fn check(deadline: Option<Instant>, poll: &mut impl FnMut() -> Result<()>) -> Result<()> {
        poll()?;
        anyhow::ensure!(
            deadline.is_none_or(|end| Instant::now() < end),
            "local command deadline exceeded"
        );
        Ok(())
    }

    let deadline = deadline.into();
    let (mut stdout, mut stderr) = (capture()?, capture()?);
    check(deadline, &mut poll)?;
    // Keep a paused supervisor alive when the owner exits. In the owner's
    // session its newly orphaned process group would receive SIGHUP/SIGCONT
    // and could release the resource fence with the command still running.
    // SAFETY: setsid is async-signal-safe and operates only on this child.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .spawn()?;
    let status = loop {
        let progress = check(deadline, &mut poll).and_then(|()| Ok(child.try_wait()?));
        match progress {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(error) => {
                drop(child.stdin.take());
                child.wait().context("reap interrupted command")?;
                return Err(error);
            }
        }
    };
    stdout.rewind()?;
    stderr.rewind()?;
    Ok(CapturedCommand {
        status,
        stdout,
        stderr,
    })
}

/// Run a command in a new group, with stdin reserved for the owner's
/// lifetime signal. Call while holding the resource fence the command uses.
#[cfg(unix)]
pub fn supervise_command(
    command: &mut Command,
    lock: Option<&std::fs::File>,
) -> Result<std::process::ExitStatus> {
    use std::io;
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    use std::time::Duration;

    fn owner_gone(timeout: i32) -> io::Result<bool> {
        let mut input = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            // SAFETY: input describes our own stdin and lives through poll.
            let ready = unsafe { libc::poll(&mut input, 1, timeout) };
            if ready >= 0 {
                return Ok(ready != 0);
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }

    fn leader_exited(pid: u32) -> io::Result<bool> {
        // SAFETY: Zero is a valid initial siginfo_t. waitid writes its result
        // into this live struct and leaves the child unreaped (WNOWAIT).
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result == -1 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                return Ok(false);
            }
            return Err(error);
        }
        // SAFETY: waitid either filled the child status or left a zero PID.
        Ok(unsafe { info.si_pid() } != 0)
    }

    fn group_active(pid: u32) -> Result<bool> {
        let output = Command::new("ps")
            .args(["-ax", "-o", "pgid=", "-o", "stat="])
            .env("LC_ALL", "C")
            .output()?;
        anyhow::ensure!(
            output.status.success(),
            "cannot confirm supervised process group stopped"
        );
        for line in std::str::from_utf8(&output.stdout)?.lines() {
            let mut columns = line.split_whitespace();
            let group: u32 = columns.next().context("missing process group")?.parse()?;
            let state = columns.next().context("missing process state")?;
            if group == pid && !exited(state) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    if let Some(lock) = lock {
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) => {
                    anyhow::ensure!(
                        !owner_gone(50)?,
                        "supervised command owner exited waiting for lock"
                    );
                }
                Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
            }
        }
    }
    // Check synchronously after acquiring the fence. If recovery acquired
    // and released it before this supervisor ran, the closed pipe forbids
    // a late command from touching the recovered workspace.
    anyhow::ensure!(
        !owner_gone(0)?,
        "supervised command owner exited before start"
    );
    let mut child = command.process_group(0).stdin(Stdio::null()).spawn()?;
    let pid = child.id();
    let result = (|| -> Result<()> {
        loop {
            anyhow::ensure!(!owner_gone(50)?, "supervised command owner hung up");
            if leader_exited(pid)? {
                return Ok(());
            }
        }
    })();
    // Keep the leader unreaped so a reused numeric PID cannot identify
    // another group while we signal and inspect the original group.
    kill_group(pid);
    loop {
        match group_active(pid) {
            Ok(false) => break,
            Ok(true) => (),
            Err(error) => eprintln!("Supervised command still fenced: {error:#}"),
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let status = child.wait().context("reap supervised command")?;
    result?;
    Ok(status)
}

#[derive(Clone, Debug)]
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
                kill_group(pid);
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
        kill_group(self.pid);
    }
}

#[cfg(unix)]
fn kill_group(pid: u32) {
    // SAFETY: Callers spawn a new group and retain the unreaped group leader
    // until all potential callers of this function have stopped.
    unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn a_blocked_command_finishes_at_its_deadline() {
        let start = Instant::now();
        let mut command = Command::new("sh");
        command.args(["-c", "read -r line"]);
        let error =
            supervised_output(command, start + Duration::from_millis(100), || Ok(())).unwrap_err();
        assert!(error.to_string().contains("deadline exceeded"));
        assert!(start.elapsed() < Duration::from_secs(3));
    }
}
