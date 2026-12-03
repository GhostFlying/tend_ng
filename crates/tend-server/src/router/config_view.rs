//! Keep the native reader's accepted TOML layers at their original paths while
//! a compatible writer finishes its turn. Rollouts and account storage remain
//! in the configured service home. Nothing is written to the deployment files.
use super::Config;
use anyhow::{Context, Result};
use codex_app::Client;
use codex_app::router_session::ConfigFiles;
use std::process::Command;

#[cfg(target_os = "linux")]
pub(super) fn connect(config: &Config, layers: &ConfigFiles) -> Result<Option<Client>> {
    use std::fs::File;
    use std::io::{Seek, Write};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    use std::sync::OnceLock;

    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    if layers.is_empty()
        || !AVAILABLE.get_or_init(|| {
            Command::new("bwrap")
                .args(["--dev-bind", "/", "/", "--", "/bin/true"])
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        })
    {
        return Ok(None);
    }

    fn anonymous_file() -> Result<File> {
        // SAFETY: the kernel returns an owned descriptor on success.
        let fd = unsafe { libc::memfd_create(c"router-config".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(unsafe { File::from_raw_fd(fd) })
    }
    let mut info = anonymous_file()?;
    let mut files = vec![info.try_clone()?];
    // Hand bwrap the descriptor owned by the pre-exec closure.
    let info_fd = files[0].as_raw_fd();
    let mut child = Command::new("bwrap");
    child
        .args(["--die-with-parent", "--dev-bind", "/", "/", "--info-fd"])
        .arg(info_fd.to_string());
    for (path, bytes) in layers {
        let mut file = anonymous_file()?;
        let fd = file.as_raw_fd();
        file.write_all(bytes)?;
        file.rewind()?;
        child
            .args(["--perms", "0400", "--ro-bind-data"])
            .arg(fd.to_string())
            .arg(path);
        files.push(file);
    }
    child.arg("--").arg(&config.program);
    // SAFETY: files owns these descriptors through spawn; only async-signal-safe
    // fcntl runs in the child. Other concurrently spawned processes keep CLOEXEC.
    unsafe {
        child.pre_exec(move || {
            for file in &files {
                if libc::fcntl(file.as_raw_fd(), libc::F_SETFD, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let mut client = super::connect_router_app(child, config, false)?;
    info.rewind()?;
    let status: serde_json::Value = serde_json::from_reader(info)?;
    let pid = status["child-pid"]
        .as_u64()
        .context("missing native Router writer PID")?;
    client.bind_writer_process(pid.try_into()?)?;
    Ok(Some(client))
}

#[cfg(not(target_os = "linux"))]
pub(super) fn connect(_: &Config, _: &ConfigFiles) -> Result<Option<Client>> {
    Ok(None)
}
