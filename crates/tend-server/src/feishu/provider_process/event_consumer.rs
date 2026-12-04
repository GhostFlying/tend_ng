//! The event consumer's watchdog owns its launcher's process group. The
//! Server owns the lifetime pipe, which also closes on an abrupt Server exit.
use super::running_image;
use std::{
    ffi::OsString,
    io::{self, ErrorKind},
    os::unix::process::{CommandExt, ExitStatusExt},
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

pub(crate) const MODE: &str = "--internal-feishu-event-consumer";
static TERMINATING: AtomicBool = AtomicBool::new(false);

extern "C" fn terminate(_: libc::c_int) {
    TERMINATING.store(true, Ordering::Relaxed);
}

fn observe_sigterm() -> io::Result<()> {
    // SAFETY: The handler only sets a flag. This private watchdog process
    // installs it before spawning the CLI, whose exec resets the handler.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = terminate as libc::sighandler_t;
        libc::sigemptyset(&mut action.sa_mask);
        if libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut()) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

pub(in crate::feishu) fn start(cli: &Path, key: &str, profile: Option<&str>) -> io::Result<Child> {
    let mut watchdog = Command::new(running_image()?);
    watchdog
        .arg(MODE)
        .arg(cli)
        .arg(key)
        .process_group(0)
        .env_remove("TEND_TOKEN")
        .env("TZ", "UTC")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    watchdog.args(profile);
    #[cfg(target_os = "linux")]
    // SAFETY: The hook only marks inherited non-stdio fds for close-on-exec.
    unsafe {
        watchdog.pre_exec(|| {
            libc::syscall(
                libc::SYS_close_range,
                3_u32,
                u32::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            );
            Ok(())
        });
    }
    watchdog.spawn()
}

pub(crate) fn supervise(mut args: impl Iterator<Item = OsString>) -> io::Result<i32> {
    let program = args
        .next()
        .filter(|arg| Path::new(arg).is_absolute())
        .ok_or(ErrorKind::InvalidInput)?;
    let key = args.next().ok_or(ErrorKind::InvalidInput)?;
    let profile = args.next();
    if args.next().is_some() {
        return Err(ErrorKind::InvalidInput.into());
    }
    // Adopt only to reap terminated in-group orphans. A detached CLI bus
    // keeps its own process group and continues after this watchdog exits.
    #[cfg(target_os = "linux")]
    // SAFETY: only process-local state is changed before spawning the CLI.
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) } != 0 {
        return Err(io::Error::last_os_error());
    }
    observe_sigterm()?;
    if TERMINATING.load(Ordering::Relaxed) || server_pipe_closed(0)? {
        return Ok(0);
    }

    let mut command = Command::new(program);
    command
        .arg("event")
        .arg("consume")
        .arg(key)
        .args(["--as", "bot"])
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    if let Some(profile) = profile {
        command.arg("--profile").arg(profile);
    }
    let mut child = command.spawn()?;
    // SAFETY: Only the watchdog's copies are closed. No watchdog code writes
    // to them. The Server observes EOF from the CLI itself, not our lifetime.
    unsafe {
        libc::close(libc::STDOUT_FILENO);
        libc::close(libc::STDERR_FILENO);
    }
    let watched = (|| -> io::Result<()> {
        while !TERMINATING.load(Ordering::Relaxed)
            && !leader_exited(&child)?
            && !server_pipe_closed(50)?
        {}
        Ok(())
    })();
    let status = reap_group(&mut child);
    watched?;
    let status = status.ok_or(ErrorKind::BrokenPipe)?;
    Ok(status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)))
}

fn server_pipe_closed(timeout: libc::c_int) -> io::Result<bool> {
    let mut fd = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: the lifetime pipe occupies stdin and no data is exchanged.
    let polled = unsafe { libc::poll(&mut fd, 1, timeout) };
    if polled < 0 {
        let error = io::Error::last_os_error();
        return if error.kind() == ErrorKind::Interrupted {
            Ok(false)
        } else {
            Err(error)
        };
    }
    Ok(fd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0)
}

pub(in crate::feishu) fn leader_exited(child: &Child) -> io::Result<bool> {
    // SAFETY: waitid initializes siginfo on success. WNOWAIT observes the
    // child without returning the PID/process-group ID to the system.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        if libc::waitid(
            libc::P_PID,
            child.id(),
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        ) != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(info.si_pid() != 0)
    }
}

pub(in crate::feishu) fn reap_group(child: &mut Child) -> Option<ExitStatus> {
    drop(child.stdin.take());
    let group = child.id() as libc::pid_t;
    let grace = Duration::from_millis(150);
    // SAFETY: the unreaped leader reserves this process group ID. The CLI's
    // shared bus starts in its own session and is not in this group.
    if group_alive(group) {
        thread::sleep(grace);
        if group_alive(group) {
            unsafe { libc::killpg(group, libc::SIGTERM) };
            thread::sleep(grace);
            if group_alive(group) {
                unsafe { libc::killpg(group, libc::SIGKILL) };
            }
        }
    }
    let status = child.wait().ok();
    #[cfg(target_os = "linux")]
    {
        let deadline = Instant::now() + grace;
        loop {
            // SAFETY: only reaps this watchdog's own children in the old
            // consumer group, never the detached shared bus.
            let pid = unsafe { libc::waitpid(-group, std::ptr::null_mut(), libc::WNOHANG) };
            if Instant::now() >= deadline {
                break;
            }
            if pid < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == ErrorKind::Interrupted {
                    continue;
                }
                if error.raw_os_error() != Some(libc::ECHILD) || !group_alive(group) {
                    break;
                }
                // A killed intermediate parent may not have reparented
                // its own group children to the subreaper yet.
            }
            if pid <= 0 {
                thread::sleep(Duration::from_millis(5));
            }
        }
    }
    status
}

#[cfg(target_os = "linux")]
pub(in crate::feishu) fn group_alive(group: libc::pid_t) -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return true;
    };
    entries.filter_map(std::result::Result::ok).any(|entry| {
        if !entry
            .file_name()
            .as_encoded_bytes()
            .iter()
            .all(u8::is_ascii_digit)
        {
            return false;
        }
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            return false;
        };
        let Some((_, fields)) = stat.rsplit_once(')') else {
            return false;
        };
        let mut fields = fields.split_whitespace();
        !matches!(fields.next(), Some("Z" | "X"))
            && fields.nth(1).and_then(|id| id.parse().ok()) == Some(group)
    })
}

#[cfg(not(target_os = "linux"))]
pub(in crate::feishu) fn group_alive(group: libc::pid_t) -> bool {
    // SAFETY: signal 0 only inspects membership of the unreaped child group.
    unsafe { libc::killpg(group, 0) == 0 }
}
