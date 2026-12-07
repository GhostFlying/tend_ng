use crate::{
    Server,
    store::{Store, run::LocalRun},
};
use anyhow::{Result, ensure};
use codex_app::ToolOutput;
use protocol::{IssueInputCause, OwnerHistorySnapshot, OwnerMessageHistory, owner_history_path};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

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

    fn write(&self, run: &str, text: &str) -> Result<PathBuf> {
        ensure!(protocol::valid_id(run), "invalid Owner original Run ID");
        private_directory(&self.root, true)?;
        private_directory(&self.directory, true)?;
        let directory = self.directory.join(run);
        private_directory(&directory, true)?;
        let path = directory.join("original.txt");
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o400)
            .open(&path)?
            .write_all(text.as_bytes())?;
        Ok(path)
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
