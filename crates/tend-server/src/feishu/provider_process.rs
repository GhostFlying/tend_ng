use std::{
    borrow::Cow,
    env,
    ffi::{CString, OsString},
    fmt,
    io::{self, ErrorKind, Read, Write},
    marker::PhantomData,
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            process::{CommandExt, ExitStatusExt},
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

mod diagnostics;
pub(crate) mod event_consumer;
use diagnostics::Stderr;

pub(crate) const MODE: &str = "--internal-feishu-provider";
const STARTED: u8 = 1;
const DIAGNOSE: &str = "--tend-feishu-failure-diagnostics";
// Uploads/downloads use files or stdin. This is ample for one paged API
// response and prevents a runaway writer from exhausting memory before timeout.
const RESPONSE_LIMIT: usize = 32 * 1024 * 1024;
pub(crate) const USER_ERROR_CODE: &str = "--tend-membership-error-code";
pub(crate) const BOT_ERROR_CODE: &str = "--tend-feishu-bot-error-code";
pub(crate) const EDIT_ERROR_CODE: &str = "--tend-feishu-edit-error-code";

pub(crate) fn command(cli: &Path, limit: Duration, grace: Duration) -> io::Result<Command> {
    let mut command = supervisor_command(cli, limit, grace)?;
    command.arg(DIAGNOSE).stderr(Stdio::piped());
    Ok(command)
}

pub(super) fn supervisor_command(
    cli: &Path,
    limit: Duration,
    grace: Duration,
) -> io::Result<Command> {
    let mut command = Command::new(running_image()?);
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

fn running_image() -> io::Result<PathBuf> {
    // Use the running image even if its installed path was replaced.
    if cfg!(target_os = "linux") {
        Ok(PathBuf::from("/proc/self/exe"))
    } else {
        env::current_exe()
    }
}

pub(super) fn cli_program(configured: &Path) -> io::Result<PathBuf> {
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
    pub(crate) fn dispatched(&self) -> bool {
        self.started.is_ok()
    }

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
        diagnostics::log(&output.stderr);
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
    let diagnose = args.next_if(|arg| arg == DIAGNOSE).is_some();
    let edit_error_code = args.next_if(|arg| arg == EDIT_ERROR_CODE).is_some();
    let user_error_code = args.next_if(|arg| arg == USER_ERROR_CODE).is_some();
    let bot_error_code = args.next_if(|arg| arg == BOT_ERROR_CODE).is_some();
    let structured = edit_error_code || user_error_code || bot_error_code;
    let args: Vec<_> = args.collect();
    let operation = diagnose.then(|| diagnostics::operation(&args));
    let mut command = Command::new(program);
    command
        .args(args)
        .process_group(0)
        .stdout(Stdio::piped())
        .stderr(if diagnose || structured {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    let child = command.spawn()?;
    let deadline = Instant::now() + limit;
    let mut stdout = io::stdout().lock();
    // spawn has confirmed exec. A lost Server pipe must not cancel cleanup.
    let started = stdout.write_all(&[STARTED]).and_then(|()| stdout.flush());
    let mut stderr = Stderr::new(structured);
    let (status, output) = match wait(
        child,
        deadline,
        grace,
        &mut stderr,
        diagnose.then_some(RESPONSE_LIMIT),
    ) {
        Ok(result) => result,
        Err((phase, error)) => {
            if let Some(operation) = &operation
                && error.kind() == ErrorKind::TimedOut
            {
                diagnostics::send(
                    operation,
                    phase,
                    &format!("timeout_ms={}", limit.as_millis()),
                    &stderr,
                );
            }
            return Err(error);
        }
    };
    if !status.success()
        && let Some(operation) = &operation
    {
        let outcome = status.code().map_or_else(
            || format!("signal={}", status.signal().unwrap_or_default()),
            |code| format!("exit_code={code}"),
        );
        diagnostics::send(operation, "exit", &outcome, &stderr);
    }
    started?;
    let output = output.ok_or(ErrorKind::InvalidData)?;
    if status.success() {
        stdout.write_all(&output)?;
    } else if user_error_code || bot_error_code {
        let identity = if user_error_code { "user" } else { "bot" };
        let code = error_code(stderr.structured_response(&output), identity)
            .ok_or(ErrorKind::InvalidData)?;
        serde_json::to_writer(
            &mut stdout,
            &serde_json::json!({"ok":false,"identity":identity,"error":{"code":code}}),
        )?;
    } else if let Some(code) = edit_error_code
        .then(|| message_edit_code(stderr.structured_response(&output)))
        .flatten()
    {
        serde_json::to_writer(
            &mut stdout,
            &serde_json::json!({"ok":false,"identity":"bot","error":{"code":code}}),
        )?;
    } else {
        return Err(io::Error::other("Feishu CLI failed"));
    }
    stdout.flush()
}

// Derived structs otherwise accept positional arrays as well as maps.
fn deserialize_object<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    struct Object<T>(PhantomData<T>);

    impl<'de, T: serde::Deserialize<'de>> serde::de::Visitor<'de> for Object<T> {
        type Value = T;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a JSON object")
        }

        fn visit_map<M: serde::de::MapAccess<'de>>(self, map: M) -> Result<T, M::Error> {
            T::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }

    deserializer.deserialize_map(Object(PhantomData))
}

fn error_code(output: &[u8], identity: &str) -> Option<i64> {
    #[derive(serde::Deserialize)]
    struct Envelope<'a> {
        ok: bool,
        #[serde(borrow)]
        identity: Cow<'a, str>,
        #[serde(deserialize_with = "deserialize_object")]
        error: ProviderError,
    }

    #[derive(serde::Deserialize)]
    struct ProviderError {
        code: i64,
    }

    // Validate the complete JSON without constructing a Value tree of the
    // provider's potentially large or sensitive ancillary fields.
    let mut json = serde_json::Deserializer::from_str(std::str::from_utf8(output).ok()?);
    let failure: Envelope<'_> = deserialize_object(&mut json).ok()?;
    json.end().ok()?;
    (!failure.ok && failure.identity == identity).then_some(failure.error.code)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum MessageEditRefusal {
    Missing,
    Limited,
}

pub(crate) fn message_edit_refusal(code: i64) -> Option<MessageEditRefusal> {
    // These codes are specific to PUT /im/v1/messages/:message_id.
    match code {
        230011 | 230110 => Some(MessageEditRefusal::Missing),
        230072 | 230075 => Some(MessageEditRefusal::Limited),
        _ => None,
    }
}

fn message_edit_code(output: &[u8]) -> Option<i64> {
    error_code(output, "bot").filter(|&code| message_edit_refusal(code).is_some())
}

/// Wait with one deadline for both pipe output and the actual CLI exit. The
/// child owns a new process group and this function is its sole reaper.
fn wait(
    mut child: Child,
    deadline: Instant,
    grace: Duration,
    stderr: &mut Stderr,
    stdout_limit: Option<usize>,
) -> Result<(ExitStatus, Option<Vec<u8>>), (&'static str, io::Error)> {
    let mut stdout = child.stdout.take().expect("provider stdout must be piped");
    let mut stderr_pipe = child.stderr.take();
    let result = read_pipes(
        &mut stdout,
        stderr_pipe.as_mut(),
        stderr,
        stdout_limit,
        deadline,
    )
    .map_err(|error| ("read_output", error))
    .and_then(|bytes| {
        wait_for_exit(&mut child, deadline)
            .map(|status| (status, bytes))
            .map_err(|error| ("wait_exit", error))
    });
    if let Err((_, error)) = &result {
        // Do not reap the leader before signaling its group, even if it has
        // already exited and a descendant is still holding a pipe open.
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

fn read_pipes(
    stdout: &mut (impl Read + AsRawFd),
    stderr_pipe: Option<&mut (impl Read + AsRawFd)>,
    stderr: &mut Stderr,
    stdout_limit: Option<usize>,
    deadline: Instant,
) -> io::Result<Option<Vec<u8>>> {
    let mut pipes = [
        libc::pollfd {
            fd: stdout.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: stderr_pipe.as_ref().map_or(-1, |r| r.as_raw_fd()),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let mut readers: [Option<&mut dyn Read>; 2] =
        [Some(stdout), stderr_pipe.map(|r| r as &mut dyn Read)];
    for fd in pipes.iter().map(|pipe| pipe.fd).filter(|&fd| fd >= 0) {
        // SAFETY: Each descriptor is owned by the caller and remains live.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1
        {
            return Err(io::Error::last_os_error());
        }
    }
    let mut output = Some(Vec::new());
    let mut buffer = [0; 8192];
    while pipes.iter().any(|pipe| pipe.fd >= 0) {
        let millis = remaining(deadline)?.as_millis().clamp(1, i32::MAX as u128) as i32;
        // SAFETY: the array describes the live readers and outlives poll.
        if unsafe { libc::poll(pipes.as_mut_ptr(), pipes.len() as libc::nfds_t, millis) } == -1 {
            let error = io::Error::last_os_error();
            if error.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        for (index, (pipe, reader)) in pipes.iter_mut().zip(&mut readers).enumerate() {
            if pipe.revents == 0 {
                continue;
            }
            // One bounded read per ready pipe. A continuous writer on one
            // stream cannot starve the other or bypass the same deadline.
            remaining(deadline)?;
            match reader
                .as_mut()
                .expect("polled pipe has a reader")
                .read(&mut buffer)
            {
                Ok(0) => pipe.fd = -1,
                Ok(n) if index == 0 => {
                    if let Some(bytes) = &mut output {
                        if stdout_limit.is_some_and(|limit| n > limit - bytes.len()) {
                            // Continue draining both streams, but never treat
                            // a partial response as success or as an API error.
                            output = None;
                        } else {
                            bytes.extend_from_slice(&buffer[..n]);
                        }
                    }
                }
                Ok(n) => stderr.push(&buffer[..n]),
                Err(error)
                    if matches!(error.kind(), ErrorKind::Interrupted | ErrorKind::WouldBlock) =>
                {
                    ()
                }
                Err(error) => return Err(error),
            }
        }
    }
    Ok(output)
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
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    #[test]
    fn only_explicit_bot_edit_limits_or_missing_messages_are_classified() {
        use MessageEditRefusal::{Limited, Missing};
        for (code, expected) in [
            (230072, Limited),
            (230075, Limited),
            (230011, Missing),
            (230110, Missing),
        ] {
            let error = serde_json::json!({"ok":false,"identity":"bot","error":{"code":code,"message":"private provider details"}});
            assert_eq!(
                message_edit_code(&serde_json::to_vec(&error).unwrap()),
                Some(code)
            );
            assert_eq!(message_edit_refusal(code), Some(expected));
        }
        for (identity, code) in [("user", 230075), ("bot", 232014)] {
            let error = serde_json::json!({"ok":false,"identity":identity,"error":{"code":code}});
            assert!(message_edit_code(&serde_json::to_vec(&error).unwrap()).is_none());
        }
        assert!(message_edit_code(b"230075").is_none());
    }

    #[test]
    fn structured_error_requires_complete_utf8_json_and_the_expected_identity() {
        let envelope = br#"{"ok":false,"identity":"user","error":{"code":232006}}"#;
        assert_eq!(error_code(envelope, "user"), Some(232006));
        assert!(error_code(envelope, "bot").is_none());
        let escaped = br#"{"ok":false,"identity":"\u0075ser","error":{"code":232006}}"#;
        assert_eq!(error_code(escaped, "user"), Some(232006));
        let mut incomplete = envelope.to_vec();
        incomplete.pop();
        assert!(error_code(&incomplete, "user").is_none());
        let mut bad_utf8 = incomplete.clone();
        bad_utf8.extend_from_slice(b",\"details\":\"\xff\"}");
        assert!(error_code(&bad_utf8, "user").is_none());
        let mut extra = envelope.to_vec();
        extra.extend_from_slice(b"true");
        assert!(error_code(&extra, "user").is_none());
    }

    #[test]
    fn drains_both_streams_and_returns_cli_exit_status() {
        let mut stderr = Stderr::new(false);
        let (status, bytes) = wait(
            cli("head -c 131072 /dev/zero; head -c 1048576 /dev/zero >&2; exit 42"),
            Instant::now() + Duration::from_secs(5),
            Duration::ZERO,
            &mut stderr,
            Some(RESPONSE_LIMIT),
        )
        .unwrap();
        assert_eq!(status.code(), Some(42));
        assert_eq!(bytes.unwrap(), vec![0; 131072]);
    }

    #[test]
    fn oversized_stdout_is_drained_but_not_returned() {
        let (status, bytes) = wait(
            cli("head -c 131072 /dev/zero"),
            Instant::now() + Duration::from_secs(5),
            Duration::ZERO,
            &mut Stderr::new(false),
            Some(8192),
        )
        .unwrap();
        assert!(status.success());
        assert!(bytes.is_none());
    }

    #[test]
    fn deadline_covers_exit_and_both_pipes_even_when_busy() {
        for (script, phase) in [
            ("exec 1>&- 2>&-; exec sleep 30", "wait_exit"),
            ("sleep 30 & exit 0", "read_output"),
            ("exec 1>&-; sleep 30 & exit 0", "read_output"),
            ("exec cat /dev/zero >&2", "read_output"),
            ("exec cat /dev/zero", "read_output"),
        ] {
            let child = cli(script);
            let pid = child.id() as libc::pid_t;
            let started = Instant::now();
            let (actual_phase, error) = wait(
                child,
                started + Duration::from_millis(200),
                Duration::from_millis(10),
                &mut Stderr::new(false),
                Some(8192),
            )
            .unwrap_err();
            assert_eq!(actual_phase, phase);
            assert_eq!(error.kind(), ErrorKind::TimedOut);
            assert!(started.elapsed() < Duration::from_secs(2));
            // SAFETY: signal 0 only probes the original child PID, it does not signal it.
            assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
            assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
        }
    }
}
