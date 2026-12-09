use crate::{
    Server,
    store::{Store, run::LocalRun},
};
use anyhow::{Context, Result, ensure};
use codex_app::ToolOutput;
use protocol::{IssueInputCause, OwnerHistorySnapshot, OwnerMessageHistory, owner_history_path};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const ATTACHMENTS: &str = "issue-attachments";

#[derive(Clone, Copy)]
struct AttachmentTimeouts {
    connect: Duration,
    idle: Duration,
    total: Duration,
}

const ATTACHMENT_TIMEOUTS: AttachmentTimeouts = AttachmentTimeouts {
    connect: Duration::from_secs(5),
    idle: Duration::from_secs(8),
    total: Duration::from_secs(90),
};

struct AttachmentBody<R> {
    source: R,
    deadline: Instant,
}

impl<R: Read> Read for AttachmentBody<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let available = || {
            if Instant::now() >= self.deadline {
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Issue attachment exceeded its total transfer budget",
                ))
            } else {
                Ok(())
            }
        };
        available()?;
        let read = self.source.read(buf)?;
        available()?;
        Ok(read)
    }
}

pub(crate) fn read_issue_attachment(
    store: &Store,
    run: &LocalRun,
    server: &Server,
    originals: &Originals,
    args: Value,
) -> Result<ToolOutput> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ReadAttachment {
        message_id: String,
        artifact_id: String,
    }
    let fail = |error| ToolOutput {
        success: false,
        body: json!({"error": error}),
    };
    let Ok(args) = serde_json::from_value::<ReadAttachment>(args) else {
        return Ok(fail(
            "Expected the received Issue message ID and its attachment ID",
        ));
    };
    let Some(file) = store.received_issue_attachment(run, &args.message_id, &args.artifact_id)?
    else {
        return Ok(fail(
            "Attachment is not registered on that Issue message received by this assignment",
        ));
    };
    match originals.issue_attachment(server, &run.id, &file, ATTACHMENT_TIMEOUTS) {
        Ok(path) => Ok(ToolOutput {
            success: true,
            body: json!({"id":file.id,"name":file.name,"bytes":file.bytes,"read_only_file":path}),
        }),
        Err(error) => {
            // Do not expose transport diagnostics or credentials to the App Server.
            eprintln!(
                "Cannot prepare Issue attachment {} for Run {}: {error:#}",
                file.id, run.id
            );
            Ok(fail(
                "Could not finish reading the Issue attachment. Try again; if it keeps failing, check the Runner connection or the original file.",
            ))
        }
    }
}

#[derive(Default)]
pub(crate) struct History {
    pub messages: Vec<OwnerMessageHistory>,
    pub external_handoff: bool,
    pub coverage: Option<&'static str>,
    pub unverified: Vec<UnverifiedHistoryReference>,
    original: Option<(String, Option<PathBuf>)>,
}

#[derive(Serialize)]
pub(crate) struct UnverifiedHistoryReference {
    pub input_id: String,
    pub issue_message_id: String,
    pub run_id: String,
}

impl History {
    pub(crate) fn prepare(
        store: &Store,
        run: &LocalRun,
        reused: bool,
        server: &Server,
        originals: &Originals,
    ) -> Result<Self> {
        if !run.assignment.uses_owner_input()
            || reused
                && run.inputs.iter().any(|input| match &input.cause {
                    IssueInputCause::IssueMessage { message } => {
                        message.owner_instruction_source().is_some()
                    }
                    _ => false,
                })
            || (run.assignment.handoff.is_none()
                && run.assignment.followup.is_none()
                && !store.has_earlier_run(run)?)
        {
            return Ok(Self::default());
        }

        let path = owner_history_path(
            &run.assignment.placement.runner_id,
            &run.assignment.placement.assignment_id,
        );
        let snapshot: Option<OwnerHistorySnapshot> = server.read_owner_input(&path);
        let (mut messages, unverified) = store.owner_history_context(run, snapshot.as_ref())?;
        if reused {
            // Reuse the thread, but do not depend on historic words surviving
            // compaction when a new turn only carries a fact or decision.
            messages = messages.pop().into_iter().collect();
        }
        let original =
            if let Some(selected) = messages.last().filter(|record| record.text.is_none()) {
                let record = store.owner_original(run, selected)?.or_else(|| {
                    server
                        .read_owner_input::<OwnerMessageHistory>(&format!(
                            "{path}/{}",
                            selected.input_id
                        ))
                        .filter(|original| {
                            original.input_id == selected.input_id
                                && original.issue_message_id == selected.issue_message_id
                                && original.source == selected.source
                        })
                });
                let file = record.and_then(|record| record.text).and_then(|text| {
                    match originals.write(&run.id, &text) {
                        Ok(file) => Some(file),
                        Err(error) => {
                            eprintln!(
                                "Cannot materialize original Owner input {}: {error:#}",
                                selected.input_id
                            );
                            None
                        }
                    }
                });
                Some((selected.input_id.clone(), file))
            } else {
                None
            };
        Ok(Self {
            external_handoff: snapshot.as_ref().is_some_and(|s| {
                !run.inputs.is_empty()
                    && run
                        .inputs
                        .iter()
                        .all(|i| s.external_handoff_inputs.contains(&i.input_id))
            }),
            messages,
            coverage: Some(if !unverified.is_empty() {
                "unverified_local_tail"
            } else if snapshot.is_some() {
                "verified_with_server"
            } else {
                "local_only"
            }),
            unverified,
            original,
        })
    }

    pub(crate) fn guidance(&self) -> [Option<&'static str>; 2] {
        let original = self.original.as_ref().map(|(_, file)| match file {
            Some(_) => "Read the oversized original at original_owner_message.read_only_file during this turn.",
            None => "original_unavailable means the latest original could not be retrieved. Earlier wording may be out of date.",
        });
        let coverage = match self.coverage {
            Some("local_only") => Some(
                "local_only history may omit earlier relays whose source is unverified locally.",
            ),
            Some("unverified_local_tail") => Some(
                "unverified_local_tail references identify local inputs with unconfirmed provenance. Earlier verified wording may be out of date.",
            ),
            _ => None,
        };
        [original, coverage]
    }

    pub(crate) fn original_reference(&self) -> Option<Value> {
        self.original.as_ref().map(|(input, file)| match file {
            Some(file) => json!({"input_id": input, "read_only_file": file}),
            None => json!({"input_id": input, "status": "original_unavailable"}),
        })
    }
}

impl Server {
    pub(crate) fn read_owner_input<T: DeserializeOwned>(&self, path: &str) -> Option<T> {
        self.read_owner_input_query(path, &[], Duration::from_secs(2))
    }

    fn read_owner_input_query<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
        timeout: Duration,
    ) -> Option<T> {
        let request = self.read_request(path, query, timeout);
        match request.call() {
            Ok(response) => match decode_read(response) {
                Ok(value) => Some(value),
                Err(error) => {
                    eprintln!("Cannot decode delivered Owner history: {error:#}");
                    None
                }
            },
            // Older Servers and not-yet-confirmed local claims may have no
            // readable snapshot. The original offline execution still works.
            Err(ureq::Error::Status(404, _)) => None,
            Err(error) => {
                eprintln!("Cannot read delivered Owner history: {error:#}");
                None
            }
        }
    }

    pub(crate) fn read_group_source(
        &self,
        placement: &protocol::Placement,
        args: Value,
    ) -> ToolOutput {
        let path = format!(
            "/api/v1/runners/{}/group-source/{}",
            placement.runner_id, placement.assignment_id,
        );
        let response = self
            .http
            .post(&format!("{}{path}", self.base))
            .timeout(Duration::from_secs(24))
            .set("Authorization", &self.auth)
            .send_json(&args);
        self.group_read_output(response, |status, body| {
            // Before the JSON route existed, this exact 404 meant the
            // endpoint was absent, not that the assignment was inactive.
            if status == 404 && body["error"] == "endpoint not found" && body.get("code").is_none()
            {
                return self.read_legacy_group_source(&path, args);
            }
            None
        })
    }

    fn read_legacy_group_source(&self, path: &str, args: Value) -> Option<ToolOutput> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Legacy {
            source: String,
            before: Option<i64>,
            offset: Option<usize>,
            chat_id: Option<String>,
            thread_id: Option<String>,
            page_token: Option<String>,
        }
        let args: Legacy = serde_json::from_value(args).ok()?;
        let before = args.before.unwrap_or(i64::MAX);
        let offset = args.offset.unwrap_or_default();
        if !matches!(args.source.as_str(), "history" | "discussion") || before < 1 {
            return None;
        }
        let query: Vec<_> = [
            ("chat_id", args.chat_id.as_deref()),
            ("thread_id", args.thread_id.as_deref()),
            ("page_token", args.page_token.as_deref()),
        ]
        .into_iter()
        .filter_map(|(key, value)| value.map(|v| (key, v)))
        .collect();
        let path = format!("{path}/{}/{before}/{offset}", args.source);
        let response = self
            .read_request(&path, &query, Duration::from_secs(20))
            .call();
        Some(self.group_read_output(response, |_, _| None))
    }

    fn group_read_output(
        &self,
        response: Result<ureq::Response, ureq::Error>,
        legacy: impl FnOnce(u16, &Value) -> Option<ToolOutput>,
    ) -> ToolOutput {
        let failure = |code, error| ToolOutput {
            success: false,
            body: json!({"code":code,"error":error}),
        };
        match response {
            Ok(response) => match decode_read(response) {
                Ok(body) => ToolOutput {
                    success: true,
                    body,
                },
                Err(_) => failure(
                    "server_response_invalid",
                    "Could not decode the Feishu read response from Tend Server.",
                ),
            },
            Err(ureq::Error::Status(status, response)) => match decode_read::<Value>(response) {
                Ok(body) if body["error"].is_string() => {
                    legacy(status, &body).unwrap_or(ToolOutput {
                        success: false,
                        body,
                    })
                }
                _ => failure(
                    "server_response_invalid",
                    "Tend Server could not complete the Feishu read.",
                ),
            },
            Err(ureq::Error::Transport(err))
                if matches!(
                    err.kind(),
                    ureq::ErrorKind::Dns | ureq::ErrorKind::Io | ureq::ErrorKind::ConnectionFailed
                ) =>
            {
                failure(
                    "assignment_not_ready",
                    "If this Run has just started or Server sync is reconnecting, retry after the assignment is acknowledged.",
                )
            }
            Err(_) => failure(
                "server_response_invalid",
                "Could not read the Feishu response from Tend Server.",
            ),
        }
    }

    pub(crate) fn read_issue(&self, placement: &protocol::Placement, args: Value) -> ToolOutput {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Read {
            issue_id: String,
            section: Option<String>,
            before: Option<i64>,
            limit: Option<usize>,
            report_part: Option<String>,
        }
        let fail = |message: &str| ToolOutput {
            success: false,
            body: json!({"error":message}),
        };
        let Ok(args) = serde_json::from_value::<Read>(args) else {
            return fail("Supply the Issue UUID or #number and a supported read section");
        };
        let mut query = vec![("issue_id", args.issue_id.as_str())];
        if let Some(section) = args.section.as_deref() {
            query.push(("section", section));
        }
        let before = args.before.map(|n| n.to_string());
        if let Some(before) = before.as_deref() {
            query.push(("before", before));
        }
        let limit = args.limit.map(|n| n.to_string());
        if let Some(limit) = limit.as_deref() {
            query.push(("limit", limit));
        }
        if let Some(part) = args.report_part.as_deref() {
            query.push(("report_part", part));
        }
        let path = format!(
            "/api/v1/runners/{}/issue-read/{}",
            placement.runner_id, placement.assignment_id
        );
        match self
            .read_request(&path, &query, Duration::from_secs(5))
            .call()
        {
            Ok(response) => match decode_read(response) {
                Ok(body) => ToolOutput {
                    success: true,
                    body,
                },
                Err(error) => {
                    eprintln!("Cannot decode Runner Issue read: {error:#}");
                    fail(
                        "Could not read this Issue response. For discussion or reports, retry with a smaller limit.",
                    )
                }
            },
            Err(ureq::Error::Status(status, response)) => {
                if let Ok(body) = decode_read::<Value>(response)
                    && body["error"].is_string()
                {
                    return ToolOutput {
                        success: false,
                        body,
                    };
                }
                fail(if status == 404 {
                    "Issue read unavailable on this Server"
                } else {
                    "Server could not complete the read-only Issue request"
                })
            }
            Err(error) => {
                eprintln!("Cannot reach Server for Runner Issue read: {error:#}");
                fail("Issue read unavailable while the Runner cannot reach Tend Server")
            }
        }
    }

    fn read_request(&self, path: &str, query: &[(&str, &str)], timeout: Duration) -> ureq::Request {
        let mut request = self
            .http
            .get(&format!("{}{path}", self.base))
            .timeout(timeout)
            .set("Authorization", &self.auth);
        for (key, value) in query {
            request = request.query(key, value);
        }
        request
    }
}

fn decode_read<T: DeserializeOwned>(response: ureq::Response) -> Result<T> {
    const READ_LIMIT: u64 = protocol::MAX_OWNER_READ_BYTES as u64;
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(READ_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= READ_LIMIT,
        "Runner read exceeds response limit"
    );
    Ok(serde_json::from_slice(&bytes)?)
}

#[derive(Clone)]
pub(crate) struct Originals {
    root: PathBuf,
    directory: PathBuf,
    runner: String,
}

impl Originals {
    pub(crate) fn new(database: &Path, runner: &str) -> Self {
        let mut root = database.as_os_str().to_owned();
        root.push(".owner-originals");
        let root = PathBuf::from(root);
        let directory = root.join(runner);
        Self {
            root,
            directory,
            runner: runner.to_owned(),
        }
    }

    fn run_directory(&self, run: &str) -> Result<PathBuf> {
        ensure!(protocol::valid_id(run), "invalid Owner original Run ID");
        private_directory(&self.root, true)?;
        private_directory(&self.directory, true)?;
        let directory = self.directory.join(run);
        private_directory(&directory, true)?;
        Ok(directory)
    }

    fn write(&self, run: &str, text: &str) -> Result<PathBuf> {
        let directory = self.run_directory(run)?;
        let path = directory.join("original.txt");
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o400)
            .open(&path)?
            .write_all(text.as_bytes())?;
        Ok(path)
    }

    fn issue_attachment(
        &self,
        server: &Server,
        run: &str,
        file: &protocol::Artifact,
        timeouts: AttachmentTimeouts,
    ) -> Result<PathBuf> {
        ensure!(
            protocol::valid_issue_attachment_id(&file.id),
            "invalid Issue attachment identity"
        );
        let directory = self.run_directory(run)?.join(ATTACHMENTS);
        private_directory(&directory, true)?;
        let directory = directory.canonicalize()?;
        let extension = file
            .name
            .rsplit_once('.')
            .map(|(_, ext)| ext)
            .filter(|ext| {
                !ext.is_empty() && ext.len() <= 8 && ext.bytes().all(|b| b.is_ascii_alphanumeric())
            });
        let path = match extension {
            Some(ext) => directory.join(format!("{}.{ext}", file.id)),
            None => directory.join(&file.id),
        };
        match path.symlink_metadata() {
            Ok(meta) => {
                ensure!(
                    meta.is_file()
                        && meta.len() == file.bytes
                        && meta.permissions().mode() & 0o222 == 0,
                    "existing Issue attachment copy differs from receipt"
                );
                return Ok(path);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let deadline = Instant::now() + timeouts.total;
        // ureq's whole-request timeout overrides the socket idle timeout.
        // Keep idle checks on the socket and a separate monotonic body budget.
        let response = ureq::AgentBuilder::new()
            .redirects(0)
            .timeout_connect(timeouts.connect)
            .timeout_read(timeouts.idle)
            .timeout_write(timeouts.idle)
            .build()
            .get(&format!(
                "{}{}",
                server.base,
                protocol::artifact_path(&file.id)
            ))
            .set("Authorization", &server.auth)
            .call()?;
        let bytes: u64 = response
            .header(protocol::ARTIFACT_BYTES_HEADER)
            .context("missing attachment length")?
            .parse()?;
        ensure!(
            response.status() == 200 && bytes == file.bytes,
            "attachment receipt length or response differs"
        );
        let temporary = directory.join(format!("{}.part", protocol::new_id()));
        let mut target = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o400)
            .open(&temporary)?;
        let result = (|| {
            let mut body = AttachmentBody {
                source: response.into_reader().take(bytes + 1),
                deadline,
            };
            let size = io::copy(&mut body, &mut target)?;
            ensure!(size == bytes, "incomplete Issue attachment");
            target.sync_all()?;
            fs::rename(&temporary, &path)?;
            Ok(path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result
    }

    fn remove(&self, run: &str) -> io::Result<()> {
        if !protocol::valid_id(run) {
            return Ok(());
        }
        let directory = self.directory.join(run);
        for path in [&self.root, &self.directory, &directory] {
            if !private_directory(path, false)? {
                return Ok(());
            }
        }
        ignore_missing(fs::remove_file(directory.join("original.txt")))?;
        let attachments = directory.join(ATTACHMENTS);
        if private_directory(&attachments, false)? {
            ignore_missing(fs::remove_dir_all(&attachments))?;
        }
        ignore_missing(fs::remove_dir(directory))
    }

    pub(crate) fn remove_own(&self, run: &str) {
        if let Err(error) = self.remove(run) {
            eprintln!("Cannot clear temporary Owner original for Run {run}: {error}");
        }
    }

    pub(crate) fn clean_run_if_stopped(&self, store: &Store, run: &str) {
        if !self.directory.join(run).exists() {
            return;
        }
        match store.owner_original_stopped(&self.runner, run) {
            Ok(true) => self.remove_own(run),
            Ok(false) => {}
            Err(error) => eprintln!("Cannot check stop for Owner original of Run {run}: {error:#}"),
        }
    }

    pub(crate) fn clean_stopped(&self, store: &Store) {
        let result = (|| -> io::Result<()> {
            if !private_directory(&self.root, false)? || !private_directory(&self.directory, false)?
            {
                return Ok(());
            }
            for entry in fs::read_dir(&self.directory)? {
                let entry = entry?;
                if let Some(run) = entry
                    .file_name()
                    .to_str()
                    .filter(|id| protocol::valid_id(id))
                {
                    self.clean_run_if_stopped(store, run);
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            eprintln!(
                "Cannot scan stopped Owner originals for Runner {}: {error}",
                self.runner
            );
        }
    }
}

fn ignore_missing(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn private_directory(path: &Path, create: bool) -> io::Result<bool> {
    if create {
        match DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => return Ok(true),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() && meta.permissions().mode() & 0o077 == 0 => Ok(true),
        Ok(_) => Err(io::Error::other(
            "Owner original directory is not a private directory",
        )),
        Err(error) if !create && error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paced_attachment(
        request: tiny_http::Request,
        bytes: usize,
        pause: Duration,
    ) -> io::Result<()> {
        let mut response = request.into_writer();
        write!(
            response,
            "HTTP/1.1 200 OK\r\nContent-Length: {bytes}\r\n{}: {bytes}\r\nConnection: close\r\n\r\n",
            protocol::ARTIFACT_BYTES_HEADER
        )?;
        let chunk = vec![0xa5; 256 * 1024];
        let mut left = bytes;
        while left != 0 {
            let count = left.min(chunk.len());
            response.write_all(&chunk[..count])?;
            response.flush()?;
            left -= count;
            if left != 0 {
                std::thread::sleep(pause);
            }
        }
        Ok(())
    }

    #[test]
    fn issue_copy_distinguishes_sustained_stream_idle_socket_and_total_budget() -> Result<()> {
        let root = std::env::temp_dir().join(format!("tend-issue-transfer-{}", protocol::new_id()));
        fs::create_dir(&root)?;
        let originals = Originals::new(&root.join("runner.sqlite"), "runner");
        let http = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let server = Server {
            proposal_approval: Default::default(),
            stage_attention: Default::default(),
            legacy_token_server: Default::default(),
            base: format!("http://{}", http.server_addr()),
            auth: "Bearer fixture".into(),
            http: ureq::Agent::new(),
        };
        let bytes = 12 * 1024 * 1024;
        let file = protocol::Artifact {
            id: format!("{}{}", protocol::ISSUE_UPLOAD_PREFIX, "7".repeat(64)),
            name: "large.txt".into(),
            bytes: bytes as u64,
            available: true,
        };
        let served = std::thread::spawn(move || {
            std::thread::scope(|scope| {
                for (index, pause) in [250, 2000, 80].into_iter().enumerate() {
                    let request = http.recv_timeout(Duration::from_secs(15)).unwrap().unwrap();
                    scope.spawn(move || {
                        let result = paced_attachment(request, bytes, Duration::from_millis(pause));
                        if index == 0 {
                            result.unwrap();
                        }
                    });
                }
            });
        });

        let started = Instant::now();
        let path =
            originals.issue_attachment(&server, "progressing", &file, ATTACHMENT_TIMEOUTS)?;
        assert!(started.elapsed() > Duration::from_secs(8));
        let body = fs::read(path)?;
        assert_eq!(body.len(), bytes);
        assert!(body.iter().all(|&byte| byte == 0xa5));

        let idle = AttachmentTimeouts {
            idle: Duration::from_millis(480),
            total: Duration::from_secs(4),
            ..ATTACHMENT_TIMEOUTS
        };
        let stall = originals
            .issue_attachment(&server, "idle", &file, idle)
            .unwrap_err();
        assert!(
            matches!(
                stall.downcast_ref::<io::Error>().map(io::Error::kind),
                Some(io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock)
            ),
            "{stall:#}"
        );
        assert!(
            !stall.to_string().contains("total transfer budget"),
            "{stall:#}"
        );
        let limited = AttachmentTimeouts {
            total: Duration::from_millis(440),
            ..idle
        };
        let deadline = originals
            .issue_attachment(&server, "deadline", &file, limited)
            .unwrap_err();
        assert!(
            deadline.to_string().contains("total transfer budget"),
            "{deadline:#}"
        );
        for run in ["idle", "deadline"] {
            assert_eq!(
                fs::read_dir(originals.directory.join(run).join(ATTACHMENTS))?.count(),
                0
            );
        }
        served.join().unwrap();
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn issue_copy_is_not_published_until_registered_length_matches() -> Result<()> {
        let root = std::env::temp_dir().join(format!("tend-issue-original-{}", protocol::new_id()));
        fs::create_dir(&root)?;
        let originals = Originals::new(&root.join("runner.sqlite"), "runner");
        let http = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let server = Server {
            proposal_approval: Default::default(),
            stage_attention: Default::default(),
            legacy_token_server: Default::default(),
            base: format!("http://{}", http.server_addr()),
            auth: "Bearer fixture".into(),
            http: ureq::Agent::new(),
        };
        let file = protocol::Artifact {
            id: format!("{}{}", protocol::ISSUE_UPLOAD_PREFIX, "9".repeat(64)),
            name: "Screenshot.PNG".into(),
            bytes: 4,
            available: true,
        };
        let endpoint = protocol::artifact_path(&file.id);
        let served = std::thread::spawn(move || {
            for (length, content) in [("3", "raw"), ("4", "cut"), ("4", "data")] {
                let request = http.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
                assert_eq!(request.url(), endpoint);
                assert!(request.headers().iter().any(|header| {
                    header.field.equiv("Authorization") && header.value.as_str() == "Bearer fixture"
                }));
                let response = tiny_http::Response::from_string(content).with_header(
                    tiny_http::Header::from_bytes(protocol::ARTIFACT_BYTES_HEADER, length).unwrap(),
                );
                request.respond(response).unwrap();
            }
        });
        for _ in 0..2 {
            assert!(
                originals
                    .issue_attachment(&server, "run", &file, ATTACHMENT_TIMEOUTS)
                    .is_err()
            );
            let directory = originals.directory.join("run").join(ATTACHMENTS);
            assert_eq!(fs::read_dir(directory)?.count(), 0);
        }
        let path = originals.issue_attachment(&server, "run", &file, ATTACHMENT_TIMEOUTS)?;
        served.join().unwrap();
        assert_eq!(fs::read(&path)?, b"data");
        assert_eq!(path.extension().and_then(|ext| ext.to_str()), Some("PNG"));
        assert_eq!(
            originals.issue_attachment(&server, "run", &file, ATTACHMENT_TIMEOUTS)?,
            path
        );
        originals.remove("run")?;
        assert!(!path.exists());
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn source_read_keeps_structured_errors_and_only_falls_back_for_the_old_route() {
        let listener = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let server = Server {
            proposal_approval: Default::default(),
            stage_attention: Default::default(),
            legacy_token_server: Default::default(),
            base: format!("http://{}", listener.server_addr()),
            auth: "Bearer fixture".into(),
            http: ureq::AgentBuilder::new().build(),
        };
        let placement = serde_json::from_value(json!({
            "assignment_id":"assignment","runner_id":"runner","host_id":"host",
            "agent":{"id":"owner","category":"implementation","revision":"one","capabilities":[]}
        }))
        .unwrap();
        let auth = json!({"code":"feishu_user_auth_unavailable","error":"Renew on the Server","extra":"keep me"});
        let inactive = json!({"code":"assignment_not_ready","error":"Await sync"});
        let page = json!({"identity":"bot","items":[{"message_id":"om_fixture"}]});
        let path = "/api/v1/runners/runner/group-source/assignment";
        let original_path = format!("{path}/history/7/0?chat_id=oc_fixture");
        let replies = [
            (tiny_http::Method::Post, path, 503, auth.clone()),
            (tiny_http::Method::Post, path, 404, inactive.clone()),
            (
                tiny_http::Method::Post,
                path,
                404,
                json!({"error":"endpoint not found"}),
            ),
            (
                tiny_http::Method::Get,
                original_path.as_str(),
                200,
                page.clone(),
            ),
        ];
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for (method, path, status, reply) in replies {
                    let mut request = listener
                        .recv_timeout(Duration::from_secs(3))
                        .unwrap()
                        .unwrap();
                    assert_eq!((request.method(), request.url()), (&method, path));
                    io::copy(request.as_reader(), &mut io::sink()).unwrap();
                    request
                        .respond(
                            tiny_http::Response::from_string(reply.to_string())
                                .with_status_code(status),
                        )
                        .unwrap();
                }
            });
            for (expected_success, expected) in [(false, auth), (false, inactive), (true, page)] {
                let read = server.read_group_source(
                    &placement,
                    json!({"source":"history","before":7,"chat_id":"oc_fixture"}),
                );
                assert_eq!(read.success, expected_success);
                assert_eq!(read.body, expected);
            }
        });
    }

    #[test]
    fn original_guidance_matches_the_file_receipt() {
        let mut history = History::default();
        assert_eq!(history.guidance(), [None, None]);
        for file in [None, Some(PathBuf::from("original.txt"))] {
            let key = if file.is_some() {
                "read_only_file"
            } else {
                "original_unavailable"
            };
            history.original = Some(("input".into(), file));
            assert!(
                history
                    .original_reference()
                    .unwrap()
                    .to_string()
                    .contains(key)
            );
            assert!(history.guidance()[0].unwrap().contains(key));
            assert!(history.guidance()[1].is_none());
        }
    }
}
