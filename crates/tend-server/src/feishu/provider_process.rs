use std::{
    env,
    ffi::{CString, OsString},
    io::{self, ErrorKind, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

pub(crate) const MODE: &str = "--internal-feishu-provider";
const STARTED: u8 = 1;
pub(crate) const MEMBERSHIP_ERROR_CODE: &str = "--tend-membership-error-code";
pub(crate) const EDIT_ERROR_CODE: &str = "--tend-feishu-edit-error-code";

pub(crate) fn command(cli: &Path, limit: Duration, grace: Duration) -> io::Result<Command> {
    // On Linux, use the running image even if its installed path was replaced.
    let current = if cfg!(target_os = "linux") {
        PathBuf::from("/proc/self/exe")
    } else {
        env::current_exe()?
    };
    let mut command = Command::new(current);
    command
        .args([
            MODE,
            &limit.as_millis().to_string(),
            &grace.as_millis().to_string(),
        ])
        .arg(cli_program(cli)?)
        .process_group(0)
        .env("TZ", "UTC")
        .env_remove("TEND_TOKEN")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped());
    Ok(command)
}

fn cli_program(configured: &Path) -> io::Result<PathBuf> {
    let path = if configured.components().count() == 1 && configured.is_relative() {
        let path = env::var_os("PATH").unwrap_or_else(|| "/bin:/usr/bin".into());
        env::split_paths(&path)
            .filter_map(|dir| dir.join(configured).canonicalize().ok())
            .find(|candidate| executable(candidate))
            .ok_or(ErrorKind::NotFound)?
    } else {
        configured.canonicalize()?
    };
    if path.ends_with("@larksuite/cli/scripts/run.js")
        && let Some(package) = path.parent().and_then(Path::parent)
    {
        // Execute the installed reader instead of the npm launcher, which
        // can start the actual process later or download a missing binary.
        return Ok(package.join("bin/lark-cli"));
    }
    Ok(path)
}

fn executable(path: &Path) -> bool {
    let Ok(name) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: name is a live NUL-terminated path. Check the same effective
    // identity that will exec this exact path, including ACLs.
    path.is_file()
        && unsafe { libc::faccessat(libc::AT_FDCWD, name.as_ptr(), libc::X_OK, libc::AT_EACCESS) }
            == 0
}

pub(crate) struct Supervised {
    child: Child,
    started: io::Result<()>,
}

pub(crate) fn start(mut command: Command) -> io::Result<Supervised> {
    let mut child = command.spawn()?;
    let mut prefix = [0];
    let started = child
        .stdout
        .as_mut()
        .expect("supervisor stdout must be piped")
        .read_exact(&mut prefix)
        .and_then(|()| {
            if prefix == [STARTED] {
                Ok(())
            } else {
                Err(ErrorKind::InvalidData.into())
            }
        });
    Ok(Supervised { child, started })
}

impl Supervised {
    pub(crate) fn output(mut self, input: Option<&[u8]>) -> io::Result<Vec<u8>> {
        // Reap the supervisor outside the rule gate even if start failed.
        let written = input.map(|bytes| {
            self.child
                .stdin
                .take()
                .ok_or(ErrorKind::BrokenPipe)?
                .write_all(bytes)
        });
        let output = self.child.wait_with_output()?;
        self.started?;
        written.transpose()?;
        if !output.status.success() {
            return Err(io::Error::other("Feishu provider failed"));
        }
        Ok(output.stdout)
    }
}

pub(crate) fn supervise(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
    fn duration(arg: Option<OsString>) -> io::Result<Duration> {
        arg.and_then(|s| s.to_str()?.parse::<u64>().ok())
            .map(Duration::from_millis)
            .ok_or_else(|| ErrorKind::InvalidInput.into())
    }
    let limit = duration(args.next())?;
    let grace = duration(args.next())?;
    let program = args
        .next()
        .filter(|arg| Path::new(arg).is_absolute())
        .ok_or(ErrorKind::InvalidInput)?;
    let mut args = args.peekable();
    let edit_error_code = args.next_if(|arg| arg == EDIT_ERROR_CODE).is_some();
    let membership = args.next_if(|arg| arg == MEMBERSHIP_ERROR_CODE).is_some();
    let mut command = Command::new(program);
    command.args(args).process_group(0).stdout(Stdio::piped());
    if edit_error_code || membership {
        // The CLI puts structured API failures on stderr. Merge it into the
        // supervised pipe only for navigation edits; forward only a recognized
        // numeric error, never provider diagnostics or user content.
        // SAFETY: dup2 is async-signal-safe and both descriptors are standard I/O.
        unsafe {
            command.pre_exec(|| {
                if libc::dup2(libc::STDOUT_FILENO, libc::STDERR_FILENO) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    let child = command.spawn()?;
    let mut stdout = io::stdout().lock();
    // spawn has confirmed exec. A lost Server pipe must not cancel cleanup.
    let started = stdout.write_all(&[STARTED]).and_then(|()| stdout.flush());
    let (status, output) = wait(child, limit, grace)?;
    started?;
    if status.success() {
        stdout.write_all(&output)?;
    } else if membership {
        let failure: serde_json::Value = serde_json::from_slice(&output)?;
        let code = failure["error"]["code"]
            .as_i64()
            .filter(|_| failure["identity"] == "user" && failure["ok"] == false)
            .ok_or(ErrorKind::InvalidData)?;
        serde_json::to_writer(
            &mut stdout,
            &serde_json::json!({"ok":false,"identity":"user","error":{"code":code}}),
        )?;
    } else if let Some(code) = edit_error_code.then(|| edit_limit_code(&output)).flatten() {
        serde_json::to_writer(
            &mut stdout,
            &serde_json::json!({"ok":false,"identity":"bot","error":{"code":code}}),
        )?;
    } else {
        return Err(io::Error::other("Feishu CLI failed"));
    }
    stdout.flush()
}

fn edit_limit_code(output: &[u8]) -> Option<i64> {
    let data: serde_json::Value = serde_json::from_slice(output).ok()?;
    let code = data["error"]["code"].as_i64()?;
    (data["identity"] == "bot" && data["ok"] == false && matches!(code, 230072 | 230075))
        .then_some(code)
}

/// Wait with one deadline for both pipe output and the actual CLI exit. The
/// child owns a new process group and this function is its sole reaper.
fn wait(mut child: Child, limit: Duration, grace: Duration) -> io::Result<(ExitStatus, Vec<u8>)> {
    let deadline = Instant::now() + limit;
    let mut stdout = child.stdout.take().expect("provider stdout must be piped");
    let result = read_until_eof(&mut stdout, deadline)
        .and_then(|bytes| wait_for_exit(&mut child, deadline).map(|status| (status, bytes)));
    if let Err(error) = &result {
        // Do not reap the leader before signaling its group, even if it has
        // already exited and a descendant is still holding stdout open.
        let pid = child.id() as libc::pid_t;
        if error.kind() == ErrorKind::TimedOut {
            // SAFETY: the unreaped child PID is the dedicated process-group ID.
            unsafe { libc::killpg(pid, libc::SIGTERM) };
            thread::sleep(grace);
        }
        // SAFETY: as above, nothing has reaped this child since launch.
        unsafe { libc::killpg(pid, libc::SIGKILL) };
        let _ = child.wait();
    }
    result
}

fn remaining(deadline: Instant) -> io::Result<Duration> {
    let wait = deadline.saturating_duration_since(Instant::now());
    if wait.is_zero() {
        return Err(ErrorKind::TimedOut.into());
    }
    Ok(wait)
}

fn read_until_eof(stdout: &mut ChildStdout, deadline: Instant) -> io::Result<Vec<u8>> {
    let fd = stdout.as_raw_fd();
    // SAFETY: We own the live reader. No other reader can drain this pipe.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        return Err(io::Error::last_os_error());
    }
    let mut output = Vec::new();
    let mut buffer = [0; 8192];
    loop {
        remaining(deadline)?;
        match stdout.read(&mut buffer) {
            Ok(0) => return Ok(output),
            Ok(n) => output.extend_from_slice(&buffer[..n]),
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                let millis = remaining(deadline)?.as_millis().clamp(1, i32::MAX as u128) as i32;
                let mut pipe = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: pipe describes one live descriptor and poll cannot outlive it.
                if unsafe { libc::poll(&mut pipe, 1, millis) } == -1 {
                    let error = io::Error::last_os_error();
                    if error.kind() != ErrorKind::Interrupted {
                        return Err(error);
                    }
                }
            }
            Err(error) => return Err(error),
        }
    }
}

fn wait_for_exit(child: &mut Child, deadline: Instant) -> io::Result<ExitStatus> {
    loop {
        let wait = remaining(deadline)?;
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        thread::sleep(wait.min(Duration::from_millis(5)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::process::CommandExt,
        process::{Command, Stdio},
    };

    fn cli(script: &str) -> Child {
        Command::new("sh")
            .args(["-c", script])
            .process_group(0)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    }

    #[test]
    fn only_explicit_bot_edit_limits_allow_navigation_replacement() {
        for code in [230072, 230075] {
            let error = serde_json::json!({"ok":false,"identity":"bot","error":{"code":code,"message":"private provider details"}});
            assert_eq!(
                edit_limit_code(&serde_json::to_vec(&error).unwrap()),
                Some(code)
            );
        }
        for (identity, code) in [("user", 230075), ("bot", 232014)] {
            let error = serde_json::json!({"ok":false,"identity":identity,"error":{"code":code}});
            assert!(edit_limit_code(&serde_json::to_vec(&error).unwrap()).is_none());
        }
        assert!(edit_limit_code(b"230075").is_none());
    }

    #[test]
    fn collects_large_stdout_and_returns_cli_exit_status() {
        let (status, bytes) = wait(
            cli("head -c 131072 /dev/zero; exit 42"),
            Duration::from_secs(5),
            Duration::ZERO,
        )
        .unwrap();
        assert_eq!(status.code(), Some(42));
        assert_eq!(bytes, vec![0; 131072]);
    }

    #[test]
    fn times_out_after_stdout_closes_or_a_descendant_keeps_it_open() {
        for script in ["exec 1>&-; exec sleep 30", "sleep 30 & exit 0"] {
            let child = cli(script);
            let pid = child.id() as libc::pid_t;
            let started = Instant::now();
            let error =
                wait(child, Duration::from_millis(200), Duration::from_millis(10)).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::TimedOut);
            assert!(started.elapsed() < Duration::from_secs(5));
            // SAFETY: signal 0 only probes the original child PID, it does not signal it.
            assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
            assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
        }
    }
}
