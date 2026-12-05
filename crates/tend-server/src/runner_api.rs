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
    issue_read: Option<String>,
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
                issue_read: None,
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
                issue_read: None,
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
                    issue_read: None,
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
                    issue_read: None,
                    group_source: None,
                },
            );
        }
        if let Some((runner, assignment)) = path.split_once("/issue-read/") {
            return (valid_id(runner) && valid_id(assignment)).then(|| Self {
                runner: runner.to_owned(),
                task: None,
                retention: false,
                owner_history: None,
                issue_read: Some(assignment.to_owned()),
                group_source: None,
            });
        }
        let (runner, task) = path.split_once("/reconcile/")?;
        (valid_id(runner) && valid_id(task)).then(|| Self {
            runner: runner.to_owned(),
            task: Some(task.to_owned()),
            retention: false,
            owner_history: None,
            issue_read: None,
            group_source: None,
        })
    }
}

pub fn serve(
    db: &Path,
    codebase_cli: OsString,
    retention: crate::store::retention::Policy,
    group_gateway: Option<crate::feishu::group_intake::Gateway>,
) -> Result<SyncSender<(Request, Endpoint)>> {
    let (sender, receiver) = mpsc::sync_channel::<(Request, Endpoint)>(8);
    let receiver = Arc::new(Mutex::new(receiver));
    let root = db.with_extension("artifacts");
    for _ in 0..2 {
        let mut store = Store::open(db)?;
        let receiver = Arc::clone(&receiver);
        let root = root.clone();
        let codebase_cli = codebase_cli.clone();
        let group_gateway = group_gateway.clone();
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
                    group_gateway.as_ref(),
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
    group_gateway: Option<&crate::feishu::group_intake::Gateway>,
) -> Result<(u16, Value)> {
    let runner_id = &endpoint.runner;
    if let Some(assignment) = &endpoint.issue_read {
        return read_issue(store, request, runner_id, assignment);
    }
    if let Some((assignment, source, before, offset)) = &endpoint.group_source {
        if request.method() != &Method::Get {
            return Ok(api_error(405, "method not allowed"));
        }
        let query: std::collections::HashMap<_, _> =
            url::form_urlencoded::parse(request.query().as_bytes()).collect();
        let chat = query.get("chat_id").map(|s| s.as_ref());
        let Some(group) = store.owner_source_group(runner_id, assignment, chat)? else {
            return Ok(api_error(
                404,
                "No active source group under this Owner assignment",
            ));
        };
        // Numeric continuations issued before cutover read already captured
        // bytes under the same binding. They do not require a provider fetch.
        if source == "history"
            && (*before != i64::MAX || *offset != 0)
            && let Some(page) = store.legacy_group_source_page(&group, *before, *offset)?
        {
            return Ok((200, page));
        }
        let Some(gateway) = group_gateway else {
            return Ok(api_error(503, "Dedicated Feishu bot is unavailable"));
        };
        if source == "discussion" {
            // The previous Runner may request this spelling. The live group is
            // now the source, not a separate Server conversation.
            return Ok((
                200,
                serde_json::json!({"chat_id":group.chat,"items":[],
                "visibility":"Use source=history for the original Feishu messages."}),
            ));
        }
        if *offset != 0 {
            return Ok(store
                .group_source_fragment(&group, *before, *offset)?
                .map_or_else(
                    || api_error(404, "Unknown group history fragment"),
                    |page| (200, page),
                ));
        }
        let mut thread = query.get("thread_id").map(|s| s.as_ref());
        let mut token = query.get("page_token").map(|s| s.as_ref());
        let cursor;
        if *before != i64::MAX {
            let Some(saved) = store.group_source_cursor(&group, *before)? else {
                return Ok(api_error(404, "Unknown group history cursor"));
            };
            cursor = saved;
            let saved_thread = (cursor.0 != group.chat).then_some(cursor.0.as_str());
            if (thread.is_some() && thread != saved_thread) || token.is_some_and(|t| t != cursor.1)
            {
                return Ok(api_error(
                    409,
                    "Group history cursor does not match this request",
                ));
            }
            thread = saved_thread;
            token = Some(cursor.1.as_str());
        }
        return Ok(match gateway.history(store, &group, thread, token) {
            Ok(page) => (200, page),
            Err(error) => api_error(409, &error.to_string()),
        });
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

fn read_issue(
    store: &Store,
    request: &Request,
    runner: &str,
    assignment: &str,
) -> Result<(u16, Value)> {
    if request.method() != &Method::Get {
        return Ok(api_error(405, "method not allowed"));
    }
    if !store.has_current_read_assignment(runner, assignment)? {
        return Ok(api_error(
            409,
            "Runner assignment is not current and accepted; retry after sync acknowledges the assignment",
        ));
    }
    let mut reference = None;
    let mut section = None;
    let mut before = None;
    let mut limit = None;
    let mut report_part = None;
    for (key, value) in url::form_urlencoded::parse(request.query().as_bytes()) {
        match key.as_ref() {
            "issue_id" if reference.is_none() => reference = Some(value),
            "section" if section.is_none() => section = Some(value),
            "before" if before.is_none() => before = Some(value),
            "limit" if limit.is_none() => limit = Some(value),
            "report_part" if report_part.is_none() => report_part = Some(value),
            _ => return Ok(api_error(400, "invalid Issue read parameters")),
        }
    }
    let Some(reference) = reference else {
        return Ok(api_error(400, "provide an Issue ID or number"));
    };
    let Some(issue) = store.resolve_issue(reference.trim())? else {
        return Ok(api_error(404, "Issue not found"));
    };
    let section = section.as_deref().unwrap_or("details");
    let part = if let Some(cursor) = report_part.as_deref() {
        let Some(part) = crate::store::ReportPartCursor::parse(cursor)
            .filter(|_| section == "reports" && before.is_none() && limit.is_none())
        else {
            return Ok(api_error(
                400,
                "invalid report part; use it with section=reports instead of before or limit",
            ));
        };
        Some(part)
    } else {
        None
    };
    let Some(before) = before.as_deref().map_or(Some(i64::MAX), |n| {
        n.parse::<i64>()
            .ok()
            .filter(|n| *n > 0 && section != "details")
    }) else {
        return Ok(api_error(400, "invalid Issue read cursor"));
    };
    let Some(limit) = limit.as_deref().map_or(Some(10), |n| {
        n.parse::<usize>()
            .ok()
            .filter(|n| (1..=10).contains(n) && section != "details")
    }) else {
        return Ok(api_error(400, "invalid Issue read page size"));
    };
    let result = match section {
        "details" => store
            .issue(&issue)?
            .map(|detail| {
                let mut value = serde_json::to_value(detail)?;
                store.include_telegram_topic(&issue, &mut value)?;
                Ok::<_, anyhow::Error>(value)
            })
            .transpose()?,
        "discussion" => store
            .read_issue_messages(&issue, before, limit)?
            .map(serde_json::to_value)
            .transpose()?,
        "reports" => store.authored_issue_reports(&issue, before, limit, part)?,
        _ => return Ok(api_error(400, "invalid Issue read section")),
    };
    Ok(match result {
        Some(body) if body.get("restart_before").is_some() => (409, body),
        Some(body) => (200, body),
        None if part.is_some() => api_error(404, "Published report part not found in this Issue"),
        None => api_error(404, "Issue not found"),
    })
}
