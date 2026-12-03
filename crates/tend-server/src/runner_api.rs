use crate::http::Request;
use crate::{api_error, json_response, request_bytes, store::Store};
use anyhow::Result;
use protocol::{RUNNER_PROTOCOL, RUNNER_SYNC_BATCH, RunnerSync, valid_id};
use serde_json::Value;
use std::{
    ffi::{OsStr, OsString},
    ops::RangeInclusive,
    path::Path,
    sync::{
        Arc, Mutex,
        mpsc::{self, SyncSender},
    },
    thread,
};
use tiny_http::Method;

pub(crate) fn compatible_protocols(server_protocol: u32) -> RangeInclusive<u32> {
    server_protocol.saturating_sub(1).max(1)..=server_protocol
}

pub struct Endpoint {
    runner: String,
    task: Option<String>,
    retention: bool,
    owner_history: Option<(String, Option<String>)>,
    group_source: Option<(String, String, i64, usize)>,
}

impl Endpoint {
    pub fn parse(url: &str) -> Option<Self> {
        let path = url.split('?').next()?.strip_prefix("/api/v1/runners/")?;
        if let Some(runner) = path.strip_suffix("/sync").filter(|id| valid_id(id)) {
            return Some(Self {
                runner: runner.to_owned(),
                task: None,
                retention: false,
                owner_history: None,
                group_source: None,
            });
        }
        if let Some(runner) = path
            .strip_suffix("/workspace-retention")
            .filter(|id| valid_id(id))
        {
            return Some(Self {
                runner: runner.to_owned(),
                task: None,
                retention: true,
                owner_history: None,
                group_source: None,
            });
        }
        if let Some((runner, rest)) = path.split_once("/group-source/") {
            let mut parts = rest.split('/');
            let (assignment, source, before) = (
                parts.next()?,
                parts.next()?,
                parts.next()?.parse::<i64>().ok()?,
            );
            let offset = parts.next().map_or(Some(0), |n| n.parse::<usize>().ok())?;
            return (parts.next().is_none()
                && valid_id(runner)
                && valid_id(assignment)
                && matches!(source, "history" | "discussion")
                && before > 0)
                .then(|| Self {
                    runner: runner.to_owned(),
                    task: None,
                    retention: false,
                    owner_history: None,
                    group_source: Some((assignment.to_owned(), source.to_owned(), before, offset)),
                });
        }
        if let Some((runner, path)) = path.split_once("/owner-history/") {
            let (assignment, input) = path
                .split_once('/')
                .map_or((path, None), |(a, i)| (a, Some(i)));
            return (valid_id(runner) && valid_id(assignment) && input.is_none_or(valid_id)).then(
                || Self {
                    runner: runner.to_owned(),
                    task: None,
                    retention: false,
                    owner_history: Some((assignment.to_owned(), input.map(str::to_owned))),
                    group_source: None,
                },
            );
        }
        let (runner, task) = path.split_once("/reconcile/")?;
        (valid_id(runner) && valid_id(task)).then(|| Self {
            runner: runner.to_owned(),
            task: Some(task.to_owned()),
            retention: false,
            owner_history: None,
            group_source: None,
        })
    }
}

pub fn serve(
    db: &Path,
    codebase_cli: OsString,
    retention: crate::store::retention::Policy,
) -> Result<SyncSender<(Request, Endpoint)>> {
    let (sender, receiver) = mpsc::sync_channel::<(Request, Endpoint)>(8);
    let receiver = Arc::new(Mutex::new(receiver));
    let root = db.with_extension("artifacts");
    for _ in 0..2 {
        let mut store = Store::open(db)?;
        let receiver = Arc::clone(&receiver);
        let root = root.clone();
        let codebase_cli = codebase_cli.clone();
        thread::spawn(move || {
            loop {
                let job = receiver.lock().expect("Runner sync request queue").recv();
                let Ok((mut request, endpoint)) = job else {
                    return;
                };
                let (status, body) = handle(
                    &mut store,
                    &mut request,
                    endpoint,
                    &root,
                    &codebase_cli,
                    retention,
                )
                .unwrap_or_else(|error| {
                    eprintln!("Runner sync request: {error:#}");
                    api_error(500, "Server could not process Runner sync")
                });
                if let Ok(response) = json_response(status, &body) {
                    let _ = request.respond(response);
                }
            }
        });
    }
    Ok(sender)
}

fn handle(
    store: &mut Store,
    request: &mut Request,
    endpoint: Endpoint,
    artifact_root: &Path,
    codebase_cli: &OsStr,
    retention: crate::store::retention::Policy,
) -> Result<(u16, Value)> {
    let runner_id = &endpoint.runner;
    if let Some((assignment, source, before, offset)) = &endpoint.group_source {
        if request.method() != &Method::Get {
            return Ok(api_error(405, "method not allowed"));
        }
        return Ok(store
            .read_group_source(runner_id, assignment, source, *before, *offset)?
            .map(|page| (200, page))
            .unwrap_or_else(|| {
                api_error(404, "No active source group under this Owner assignment")
            }));
    }
    if let Some((assignment, input)) = &endpoint.owner_history {
        if request.method() != &Method::Get {
            return Ok(api_error(405, "method not allowed"));
        }
        let original = match input {
            Some(input) => store
                .read_owner_original(runner_id, assignment, input)?
                .map(serde_json::to_value),
            None => store
                .read_owner_history(runner_id, assignment)?
                .map(serde_json::to_value),
        };
        return Ok(match original {
            Some(body) => (200, body?),
            None => api_error(404, "No readable Owner input under this assignment"),
        });
    }
    if request.method() != &Method::Post {
        return Ok(api_error(405, "method not allowed"));
    }
    let Some(bytes) = request_bytes(request)? else {
        return Ok(api_error(413, "Runner sync too large"));
    };
    if endpoint.retention {
        let Ok(input) = serde_json::from_slice::<protocol::RetentionRequest>(&bytes) else {
            return Ok(api_error(400, "invalid workspace retention request"));
        };
        return Ok(match store.retention_runner(runner_id, input, retention)? {
            Some(response) => (200, response),
            None => api_error(409, "workspace retention identity or receipt did not match"),
        });
    }
    let Ok(sync) = serde_json::from_slice::<RunnerSync>(&bytes) else {
        return Ok(api_error(400, "invalid Runner sync"));
    };
    if !compatible_protocols(RUNNER_PROTOCOL).contains(&sync.protocol) {
        return Ok(api_error(426, "unsupported Runner protocol"));
    }
    if sync.profile.runner_id != *runner_id
        || !sync.profile.valid()
        || sync.receipts.len() > RUNNER_SYNC_BATCH
        || sync.runs.len() > RUNNER_SYNC_BATCH
        || sync.records.len() > RUNNER_SYNC_BATCH
        || sync.token_usage.len() > RUNNER_SYNC_BATCH
        || sync.commentary.len() > protocol::RUN_COMMENTARY_BATCH
        || sync.reclaim_receipts.len() > RUNNER_SYNC_BATCH
        || sync.token_backfill.as_ref().is_some_and(|feature| {
            endpoint.task.is_some() || feature.page.as_ref().is_some_and(|page| !page.valid())
        })
    {
        return Ok(api_error(400, "invalid Runner profile or receipt batch"));
    }
    if let Some(task) = &endpoint.task {
        if !store.reconcile_scope(task, &sync)? {
            return Ok(api_error(
                409,
                "Task is not registered for these Runner records",
            ));
        }
        store.reconcile_artifacts(artifact_root, task, runner_id, sync.repair_host_artifacts)?;
    }
    Ok(
        match store.sync_runner(sync, endpoint.task.as_deref(), Some(codebase_cli))? {
            Some(reply) => (200, serde_json::to_value(reply)?),
            None => api_error(
                409,
                "Runner identity, assignment receipt, or Run observation conflicts with saved facts",
            ),
        },
    )
}
