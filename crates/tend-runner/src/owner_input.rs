use crate::{
    Server,
    store::{Store, run::LocalRun},
};
use anyhow::{Result, ensure};
use protocol::{IssueInputCause, OwnerHistorySnapshot, OwnerMessageHistory, owner_history_path};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Default)]
pub(crate) struct History {
    pub messages: Vec<OwnerMessageHistory>,
    pub coverage: Option<&'static str>,
    original: Option<(String, Option<OriginalFile>)>,
}

impl History {
    pub(crate) fn prepare(
        store: &Store,
        run: &LocalRun,
        reused: bool,
        server: &Server,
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
        let mut messages = store.owner_message_history(run, snapshot.as_ref())?;
        if reused {
            // Reuse the thread, but do not depend on historic words surviving
            // compaction when a new turn only carries a fact or decision.
            messages = messages.pop().into_iter().collect();
        }
        let original = if let Some(selected) =
            messages.last().filter(|record| record.text.is_none())
        {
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
                match OriginalFile::open(&text) {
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
            messages,
            coverage: Some(if snapshot.is_some() {
                "verified_with_server"
            } else {
                "local_only"
            }),
            original,
        })
    }

    pub(crate) fn original_reference(&self) -> Option<Value> {
        self.original.as_ref().map(|(input, file)| match file {
            Some(file) => json!({"input_id": input, "read_only_file": file.path()}),
            None => json!({"input_id": input, "status": "original_unavailable"}),
        })
    }
}

impl Server {
    fn read_owner_input<T: DeserializeOwned>(&self, path: &str) -> Option<T> {
        fn decode<T: DeserializeOwned>(response: ureq::Response) -> Result<T> {
            // A normal original fits the user request limit plus JSON metadata.
            // Limit the independent read as well as the inline prompt.
            const READ_LIMIT: u64 = (protocol::MAX_REQUEST_BYTES as u64) * 4;
            let mut bytes = Vec::new();
            response
                .into_reader()
                .take(READ_LIMIT + 1)
                .read_to_end(&mut bytes)?;
            ensure!(
                bytes.len() as u64 <= READ_LIMIT,
                "Owner input read exceeds response limit"
            );
            Ok(serde_json::from_slice(&bytes)?)
        }

        match self
            .http
            .get(&format!("{}{path}", self.base))
            .timeout(Duration::from_secs(2))
            .set("Authorization", &self.auth)
            .call()
        {
            Ok(response) => match decode(response) {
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
}

struct OriginalFile {
    directory: PathBuf,
    path: PathBuf,
}

impl OriginalFile {
    fn open(text: &str) -> Result<Self> {
        let directory =
            std::env::temp_dir().join(format!("tend-owner-original-{}", protocol::new_id()));
        DirBuilder::new().mode(0o700).create(&directory)?;
        let original = Self {
            path: directory.join("original.txt"),
            directory,
        };
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o400)
            .open(&original.path)?
            .write_all(text.as_bytes())?;
        Ok(original)
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for OriginalFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_dir(&self.directory);
    }
}
