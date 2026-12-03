mod artifacts;
mod chat_uploads;
mod codebase;
mod codebase_comments;
mod cq;
mod discussion;
mod feishu;
mod github;
mod http_cache;
mod implementation_usage_api;
mod inspect;
mod main_channels;
mod maintenance;
mod pull_worker;
mod retention_api;
mod router;
mod runner_api;
mod store;
mod token_usage_api;
mod web;
mod web_session;

use anyhow::{Context, Result, anyhow, bail, ensure};
use protocol::{ApiError, DEFAULT_LISTEN, SendMessage, TOKEN_ENV};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::OsString,
    io::{Cursor, Read},
    path::{Path, PathBuf},
    sync::mpsc::TrySendError,
    thread,
    time::{Duration, Instant},
};
use store::{Accepted, Store};
use tiny_http::{Header, Method, Request, Response, Server};

const USAGE: &str = "Usage: tend-server --db <sqlite-file> [--listen <addr>] [--router-cwd <dir>] [--router-name <name>] [--router-app-server-id <id>] [--router-model <model>] [--router-effort <effort>] [--web-dir <dist-dir>] [--web-origin <https-origin>] [--github-cli <program>] [--codebase-cli <program>] [--cq-cli <program>] [--agent-categories <json-file>] [--main-channels-config <json-file>] [--discussion-config <json-file>] [--feishu-suggestions-config <json-file>] [--feishu-issue-groups-config <json-file>] [--app-server <program> <args>...]\n       tend-server reconcile-feishu-usage --db <migrated-sqlite-file> [--apply]\n\nTEND_TOKEN authenticates users of the API.";
const MAX_REQUEST_BYTES: u64 = protocol::MAX_REQUEST_BYTES as u64;

fn main() -> Result<()> {
    let mut args = env::args_os().skip(1).peekable();
    if args
        .peek()
        .is_some_and(|arg| arg == feishu::provider_process::MODE)
    {
        args.next();
        return feishu::provider_process::supervise(args).context("supervise Feishu CLI");
    }
    if args
        .peek()
        .is_some_and(|arg| arg == "reconcile-feishu-usage")
    {
        args.next();
        return store::feishu_usage::command(args);
    }
    let mut db = None;
    let mut listen = DEFAULT_LISTEN.to_owned();
    let mut cwd = env::current_dir()?;
    let mut web_dir = None;
    let mut web_origin = None;
    let mut router_effort = None;
    let mut router_name = None;
    let mut router_app_server_id = None;
    let mut discussion_config = None;
    let mut category_config = None;
    let mut main_channels_config = None;
    let mut feishu_config = None;
    let mut feishu_groups_config = None;
    let mut router_model = None;
    let mut program = OsString::from("codex");
    let mut github_cli = OsString::from("gh");
    let mut codebase_cli = OsString::from("bytedcli");
    let mut cq_cli = OsString::from("cq");
    let mut app_args = ["app-server", "--listen", "stdio://"]
        .map(OsString::from)
        .to_vec();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--db") => db = Some(PathBuf::from(args.next().context("--db needs a path")?)),
            Some("--listen") => {
                listen = args
                    .next()
                    .context("--listen needs an address")?
                    .into_string()
                    .map_err(|_| anyhow!("invalid listen address"))?;
            }
            Some("--router-cwd") => {
                cwd = PathBuf::from(args.next().context("--router-cwd needs a directory")?)
            }
            Some("--router-effort") => {
                let effort = args
                    .next()
                    .context("--router-effort needs a value")?
                    .into_string()
                    .map_err(|_| anyhow!("invalid Router effort"))?;
                ensure!(!effort.trim().is_empty(), "Router effort must not be empty");
                router_effort = Some(effort);
            }
            Some("--router-model") => {
                let model = args
                    .next()
                    .context("--router-model needs a value")?
                    .into_string()
                    .map_err(|_| anyhow!("invalid Router model"))?;
                ensure!(!model.trim().is_empty(), "Router model must not be empty");
                router_model = Some(model);
            }
            Some("--router-app-server-id") => {
                let id = args
                    .next()
                    .context("--router-app-server-id needs a value")?
                    .into_string()
                    .map_err(|_| anyhow!("invalid Router App Server ID"))?;
                ensure!(protocol::valid_id(&id), "invalid Router App Server ID");
                router_app_server_id = Some(id);
            }
            Some("--router-name") => {
                let name = args
                    .next()
                    .context("--router-name needs a value")?
                    .into_string()
                    .map_err(|_| anyhow!("invalid Router name"))?;
                ensure!(!name.trim().is_empty(), "Router name must not be empty");
                router_name = Some(name.trim().to_owned());
            }
            Some("--web-dir") => {
                let directory = PathBuf::from(args.next().context("--web-dir needs a directory")?);
                ensure!(
                    directory.join("index.html").is_file(),
                    "--web-dir needs a built Web app"
                );
                web_dir = Some(directory.canonicalize()?);
            }
            Some("--web-origin") => {
                web_origin = Some(
                    args.next()
                        .context("--web-origin needs an HTTPS origin")?
                        .into_string()
                        .map_err(|_| anyhow!("invalid --web-origin"))?,
                );
            }
            Some("--main-channels-config") => {
                main_channels_config = Some(PathBuf::from(
                    args.next()
                        .context("--main-channels-config needs a JSON file")?,
                ));
            }
            Some("--agent-categories") => {
                category_config = Some(PathBuf::from(
                    args.next()
                        .context("--agent-categories needs a JSON file")?,
                ));
            }
            Some("--discussion-config") => {
                discussion_config = Some(PathBuf::from(
                    args.next()
                        .context("--discussion-config needs a JSON file")?,
                ));
            }
            Some("--feishu-suggestions-config") => {
                feishu_config = Some(PathBuf::from(
                    args.next()
                        .context("--feishu-suggestions-config needs a JSON file")?,
                ));
            }
            Some("--feishu-issue-groups-config") => {
                feishu_groups_config = Some(PathBuf::from(
                    args.next()
                        .context("--feishu-issue-groups-config needs a JSON file")?,
                ));
            }
            Some("--codebase-cli") => {
                codebase_cli = args.next().context("--codebase-cli needs a program")?
            }
            Some("--cq-cli") => cq_cli = args.next().context("--cq-cli needs a program")?,
            Some("--github-cli") => {
                github_cli = args.next().context("--github-cli needs a program")?
            }
            Some("--app-server") => {
                program = args.next().context("--app-server needs a program")?;
                app_args = args.collect();
                break;
            }
            Some("--help") => {
                println!("{USAGE}");
                return Ok(());
            }
            _ => bail!("{USAGE}"),
        }
    }
    let db = db.context(USAGE)?;
    let cwd = cwd
        .canonicalize()
        .context("resolve Router working directory")?;
    let router_home = codex_app::prepare_home(Path::new(
        &env::var_os("CODEX_HOME").context("set Router CODEX_HOME to a dedicated path")?,
    ))?;
    let token = env::var(TOKEN_ENV).context("set TEND_TOKEN before starting Server")?;
    ensure!(!token.is_empty(), "TEND_TOKEN is empty");
    let auth = format!("Bearer {token}");
    let sessions = web_session::Sessions::new(web_origin.as_deref(), &token)?;
    let mut store = Store::initialize(&db)?;
    let optional_path = category_config.is_none();
    let category_path =
        category_config.unwrap_or_else(|| db.with_extension("agent-categories.json"));
    if let Err(error) = store.refresh_agent_categories(&category_path, optional_path) {
        if !store.has_saved_category_snapshot()? {
            return Err(error);
        }
        eprintln!("Agent category configuration: using the last valid catalogue ({error:#})");
    }
    let reload = protocol::AgentConfigReload::from_env()?;
    store.enable_foreground_writes()?;
    let server = Server::http(&listen).map_err(|error| anyhow!("{error}"))?;
    sessions.prepare(&store)?;
    let placement = Store::open(&db)?;
    let artifact_root = db.with_extension("artifacts");
    let start_main_channels =
        main_channels::prepare(&db, main_channels_config.as_deref(), web_origin.as_deref())?;
    let transfers = artifacts::serve(&db)?;
    let inspections = inspect::serve(Store::open(&db)?, auth.clone());
    let retention = store::retention::Policy::from_env()?;
    let retention_stats = retention_api::serve(Store::open(&db)?);
    let synchronization = runner_api::serve(&db, codebase_cli.clone(), retention)?;
    let pull_links = serve_pull_links(&db, codebase_cli.clone())?;
    let mut discussion = discussion::Service::new(
        discussion_config.as_deref(),
        &db,
        github_cli.clone(),
        auth.clone(),
    )?;
    let discussion_home = discussion.codex_home();
    let feishu = feishu::load(
        feishu_config.as_deref(),
        &router_home,
        discussion_home.as_deref(),
    )?;
    if let Some(home) = feishu.as_ref().and_then(feishu::Config::private_home) {
        discussion.protect_feishu_home(home.to_owned())?;
    }
    let feishu_owner = feishu.as_ref().map(|config| config.owner().to_owned());
    let feishu_api = feishu::serve(
        feishu,
        feishu_groups_config.as_deref(),
        &db,
        web_origin.as_deref(),
    )?;
    let discussion = std::sync::Arc::new(discussion);
    let history = store::agent_metering::spawn_history(&db, router_home.clone(), discussion_home)?;
    let token_usage_maintenance = token_usage_api::serve(&db, history)?;
    let discussion_api = discussion.serve_api(&db)?;
    let maintenance_api = maintenance::serve(&db, feishu_owner)?;
    thread::spawn(move || schedule(placement, category_path, optional_path, reload));
    pull_worker::spawn(
        Store::open(&db)?,
        protocol::PullProvider::GitHub,
        github_cli.clone(),
    );
    pull_worker::spawn(
        Store::open(&db)?,
        protocol::PullProvider::Codebase,
        codebase_cli.clone(),
    );
    pull_worker::spawn_comments(Store::open(&db)?, codebase_cli.clone());
    pull_worker::spawn_cq(Store::open(&db)?, cq_cli);
    pull_worker::spawn_discovery(
        Store::open(&db)?,
        protocol::PullProvider::GitHub,
        github_cli.clone(),
        codebase_cli.clone(),
    );
    pull_worker::spawn_discovery(
        Store::open(&db)?,
        protocol::PullProvider::Codebase,
        github_cli,
        codebase_cli,
    );
    let mut router_profile =
        json!({"id": "router", "model": &router_model, "reasoning_effort": &router_effort});
    if let Some(id) = router_app_server_id {
        router_profile["app_server"] = json!(id);
    }
    if let Some(name) = &router_name {
        router_profile["name"] = json!(name);
    }
    router::spawn(router::Config {
        db,
        cwd,
        codex_home: router_home,
        program,
        args: app_args,
        effort: router_effort,
        model: router_model,
        name: router_name,
        discussion,
    });
    eprintln!("Tend Server listening on {}", server.server_addr());
    start_main_channels()?;

    for mut request in server.incoming_requests() {
        if let Some(root) = &web_dir
            && let Some(response) = web::asset(root, &request)
        {
            if let Err(error) = request.respond(response) {
                eprintln!("Send Web asset: {error}");
            }
            continue;
        }
        let session_route = request.url().split('?').next() == Some(web_session::PATH);
        let checked = if session_route {
            sessions.handle(&mut store, &mut request, &auth).map(Some)
        } else {
            sessions.authorize(&store, &request, &auth)
        };
        let response = match checked {
            Ok(response) => response,
            Err(error) => {
                eprintln!("Web session operation failed: {error:#}");
                let (_, body) = api_error(500, "Server could not check the request");
                Some(json_response(500, &body)?.boxed())
            }
        };
        if let Some(response) = response {
            if let Err(error) = request.respond(response) {
                eprintln!("Send authentication response: {error}");
            }
            continue;
        }
        let route = request.url().split('?').next().unwrap_or_default();
        if request.method() == &Method::Post
            && let Some(issue) = route
                .strip_prefix("/api/v1/issues/")
                .and_then(|p| p.strip_suffix("/pulls"))
            && (protocol::valid_id(issue) || pull_issue_number(issue).is_some())
        {
            let issue = issue.to_owned();
            if let Err(
                TrySendError::Full((request, _)) | TrySendError::Disconnected((request, _)),
            ) = pull_links.try_send((request, issue))
            {
                let (_, body) = api_error(503, "Pull association API is busy");
                let _ = request.respond(json_response(503, &body)?);
            }
            continue;
        }
        if route == retention_api::STATS_PATH && request.method() == &Method::Get {
            if let Err(TrySendError::Full(request) | TrySendError::Disconnected(request)) =
                retention_stats.try_send(request)
            {
                let (_, body) = api_error(503, "Workspace statistics API is busy");
                let _ = request.respond(json_response(503, &body)?);
            }
            continue;
        }
        if token_usage_api::matches(route) {
            if let Err(TrySendError::Full(request) | TrySendError::Disconnected(request)) =
                token_usage_maintenance.try_send(request)
            {
                let (_, body) = api_error(503, "Token history API is busy");
                let _ = request.respond(json_response(503, &body)?);
            }
            continue;
        }
        if route == protocol::FEISHU_SUGGESTIONS_PATH
            || route.starts_with("/api/v1/feishu-suggestions/")
        {
            if let Err(TrySendError::Full(request) | TrySendError::Disconnected(request)) =
                feishu_api.try_send(request)
            {
                let (_, body) = api_error(503, "Feishu suggestions API is busy");
                let _ = request.respond(json_response(503, &body)?);
            }
            continue;
        }
        if route == protocol::DISCUSSIONS_PATH || route.starts_with("/api/v1/discussions/") {
            if let Err(TrySendError::Full(request) | TrySendError::Disconnected(request)) =
                discussion_api.try_send(request)
            {
                let (_, body) = api_error(503, "Discussion API is busy");
                let _ = request.respond(json_response(503, &body)?);
            }
            continue;
        }
        if maintenance::matches(route) {
            if let Err(TrySendError::Full(request) | TrySendError::Disconnected(request)) =
                maintenance_api.try_send(request)
            {
                let (_, body) = api_error(503, "Maintenance suggestions API is busy");
                let _ = request.respond(json_response(503, &body)?);
            }
            continue;
        }
        let (status, body) = if let Some(run) = protocol::rollout_id(request.url()) {
            if request.method() != &Method::Get {
                let (_, body) = api_error(405, "method not allowed");
                let _ = request.respond(json_response(405, &body)?);
                continue;
            }
            let run = run.to_owned();
            if let Err(
                TrySendError::Full((request, _)) | TrySendError::Disconnected((request, _)),
            ) = inspections.try_send((request, run))
            {
                let (_, body) = api_error(503, "Rollout reader is busy");
                let _ = request.respond(json_response(503, &body)?);
            }
            continue;
        } else if let Some(endpoint) = artifacts::Endpoint::parse(request.url()) {
            if let Err(
                TrySendError::Full((request, _)) | TrySendError::Disconnected((request, _)),
            ) = transfers.try_send((request, endpoint))
            {
                let (_, body) = api_error(503, "File transfer worker is busy");
                let _ = request.respond(json_response(503, &body)?);
            }
            continue;
        } else if let Some(endpoint) = runner_api::Endpoint::parse(request.url()) {
            if let Err(
                TrySendError::Full((request, _)) | TrySendError::Disconnected((request, _)),
            ) = synchronization.try_send((request, endpoint))
            {
                let (_, body) = api_error(503, "Runner sync workers are busy");
                let _ = request.respond(json_response(503, &body)?);
            }
            continue;
        } else {
            handle(
                &mut store,
                &mut request,
                &auth,
                &router_profile,
                &artifact_root,
                retention,
            )
            .unwrap_or_else(|error| {
                eprintln!("User API failed: {error:#}");
                api_error(500, "Server could not process the request")
            })
        };
        let response = if status == 200
            && request.method() == &Method::Get
            && request.url() == "/api/v1/chats/main/messages"
        {
            main_chat_response(&request, &body)?
        } else {
            json_response(status, &body)?.boxed()
        };
        if let Err(error) = request.respond(response) {
            eprintln!("Send user API response: {error}");
        }
    }
    Ok(())
}

fn schedule(
    mut store: Store,
    category_path: PathBuf,
    optional_path: bool,
    mut reload: protocol::AgentConfigReload,
) {
    let mut after = 0;
    let mut category_error = None;
    loop {
        if reload.due(Instant::now()) {
            let error = store
                .refresh_agent_categories(&category_path, optional_path)
                .err()
                .map(|error| format!("{error:#}"));
            if error != category_error {
                if let Some(error) = &error {
                    eprintln!(
                        "Agent category refresh (retaining the last valid catalogue): {error}"
                    );
                }
                category_error = error;
            }
        }
        if let Err(error) = store.release_external() {
            eprintln!("Release external facts: {error:#}");
        }
        if let Err(error) = store.release_due_timers() {
            eprintln!("Release due timers: {error:#}");
        }
        if let Err(error) = store.release_codebase_comments() {
            eprintln!("Release Codebase review comments: {error:#}");
        }
        if let Err(error) = store.release_external_routes() {
            eprintln!("Release routed external facts: {error:#}");
        }
        if let Err(error) = store.release_child_windows() {
            eprintln!("Release child update windows: {error:#}");
        }
        if let Err(error) = store.schedule_assignments(&mut after) {
            eprintln!("Schedule Runner assignments: {error:#}");
        }
        thread::sleep(Duration::from_millis(250));
    }
}

fn json_response(status: u16, body: &Value) -> Result<Response<Cursor<Vec<u8>>>> {
    Ok(Response::from_string(serde_json::to_string(body)?)
        .with_status_code(status)
        .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
        .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap()))
}

fn main_chat_response(request: &Request, body: &Value) -> Result<tiny_http::ResponseBox> {
    // Validate the actual representation, not the newest message sequence:
    // receipts, attachments, links and Attention state can change in place.
    let bytes = serde_json::to_vec(body)?;
    let tag = format!("\"{:x}\"", Sha256::digest(&bytes));
    let status = if http_cache::not_modified(request, &tag) {
        304
    } else {
        200
    };
    // tiny_http suppresses the 304 body and retains the length of the 200
    // representation in the headers.
    Ok(Response::from_data(bytes)
        .with_status_code(status)
        .with_chunked_threshold(usize::MAX)
        .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
        .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap())
        .with_header(Header::from_bytes("ETag", tag).unwrap())
        .boxed())
}

fn handle(
    store: &mut Store,
    request: &mut Request,
    auth: &str,
    router: &Value,
    artifact_root: &Path,
    retention: store::retention::Policy,
) -> Result<(u16, Value)> {
    let (path, query) = request.url().split_once('?').unwrap_or((request.url(), ""));
    let normalized;
    let path = if let Some(rest) = path.strip_prefix("/api/v1/issues/") {
        let reference = rest.split('/').next().unwrap_or_default();
        // A number with a literal '#' is a URL fragment in clients.
        let decoded = reference
            .strip_prefix("%23")
            .map(|digits| format!("#{digits}"));
        let lookup = decoded.as_deref().unwrap_or(reference);
        if protocol::parse_issue_number(lookup).is_some() {
            let Some(id) = store.resolve_issue(lookup)? else {
                return Ok(api_error(404, "Issue not found"));
            };
            normalized = format!("/api/v1/issues/{id}{}", &rest[reference.len()..]);
            normalized.as_str()
        } else {
            path
        }
    } else {
        path
    };
    if path == "/health" && request.method() == &Method::Get {
        return Ok((200, json!({ "status": "ok" })));
    }
    if let Some(issue) = path
        .strip_prefix("/api/v1/issues/")
        .and_then(|p| p.strip_suffix("/feishu-group"))
        .filter(|id| protocol::valid_id(id))
    {
        let issue = issue.to_owned();
        return match request.method() {
            Method::Get => Ok(match store.group_status(&issue)? {
                Some(status) => (200, status),
                None => api_error(404, "Issue not found"),
            }),
            Method::Post => {
                let Some(bytes) = request_bytes(request)? else {
                    return Ok(api_error(413, "request too large"));
                };
                let Ok(command) =
                    serde_json::from_slice::<protocol::ChangeIssueFeishuGroup>(&bytes)
                else {
                    return Ok(api_error(400, "invalid Feishu group command"));
                };
                if !protocol::valid_id(&command.operation_id) || !command.change.valid() {
                    return Ok(api_error(400, "invalid Feishu group action or chat ID"));
                }
                let result = if web_session::bearer(request, auth) == Some(true) {
                    store.change_group(
                        &issue,
                        &command.operation_id,
                        command.change.action.as_str(),
                        command.change.chat_id.as_deref(),
                    )?
                } else if command.change.action == protocol::FeishuGroupAction::Create {
                    store.create_group_from_web(&issue, &command.operation_id)?
                } else {
                    return Ok(api_error(
                        403,
                        "binding or stopping a group requires a Tend token",
                    ));
                };
                Ok((
                    if result.get("error").is_some() {
                        409
                    } else {
                        200
                    },
                    result,
                ))
            }
            _ => Ok(api_error(405, "method not allowed")),
        };
    }
    if path == "/api/v1/chats/main/channels" && request.method() == &Method::Get {
        return Ok((200, store.main_channel_status()?));
    }
    if let Some(seq) = path
        .strip_prefix("/api/v1/chats/main/channels/deliveries/")
        .and_then(|n| n.parse::<i64>().ok())
        && request.method() == &Method::Post
    {
        let Some(bytes) = request_bytes(request)? else {
            return Ok(api_error(413, "request too large"));
        };
        let Ok(action) = serde_json::from_slice::<main_channels::ResolveDelivery>(&bytes) else {
            return Ok(api_error(
                400,
                "expected retry, received with provider_id, or received_album with ordered provider_ids",
            ));
        };
        return Ok(if store.resolve_channel_delivery(seq, action)? {
            (200, json!({"resolved":true}))
        } else {
            api_error(
                409,
                "delivery is not awaiting reconciliation or receipt does not match",
            )
        });
    }
    if path == protocol::REPORT_REVISIONS_PATH {
        if request.method() != &Method::Post {
            return Ok(api_error(405, "method not allowed"));
        }
        let Some(bytes) = request_bytes(request)? else {
            return Ok(api_error(413, "request too large"));
        };
        let Ok(input) = serde_json::from_slice::<protocol::BackfillReportRevision>(&bytes) else {
            return Ok(api_error(
                400,
                "expected operation_id, old_report_id and new_report_id",
            ));
        };
        use store::report_revisions::Rejection;
        return match store.backfill_report_revision(&input) {
            Ok(receipt) => Ok((200, serde_json::to_value(receipt)?)),
            Err(error) => match error.downcast::<Rejection>() {
                Ok(Rejection::Invalid(message)) => Ok(api_error(400, message)),
                Ok(Rejection::Missing(message)) => Ok(api_error(404, message)),
                Ok(Rejection::Conflict(message)) => Ok(api_error(409, message)),
                Err(error) => Err(error),
            },
        };
    }
    if path == protocol::AGENT_CATEGORIES_PATH && request.method() == &Method::Get {
        return Ok((200, json!({"categories": store.agent_categories()?})));
    }
    if path == "/api/v1/agent-candidates" {
        if request.method() != &Method::Post {
            return Ok(api_error(405, "method not allowed"));
        }
        let Some(bytes) = request_bytes(request)? else {
            return Ok(api_error(413, "candidate query too large"));
        };
        let Ok(query) = serde_json::from_slice::<protocol::AgentQuery>(&bytes) else {
            return Ok(api_error(400, "invalid candidate query"));
        };
        if !query.valid() {
            return Ok(api_error(400, "invalid category or task requirements"));
        }
        return Ok(match store.agent_candidates(&query, false) {
            Ok(result) => (200, result),
            Err(error) => match error.downcast::<store::categories::Unavailable>() {
                Ok(error) => api_error(400, &error.0),
                Err(error) => return Err(error),
            },
        });
    }
    if let Some(message) = path
        .strip_prefix("/api/v1/messages/")
        .and_then(|path| path.strip_suffix("/required-facts"))
        .filter(|id| protocol::valid_id(id))
    {
        return require_external(store, &message.to_owned(), request);
    }
    if let Some(issue) = path
        .strip_prefix("/api/v1/issues/")
        .and_then(|path| path.strip_suffix("/workspace-retention"))
        .filter(|id| protocol::valid_id(id))
        && request.method() == &Method::Get
    {
        return Ok(match store.retention_status(issue, retention)? {
            Some(result) => (200, result),
            None => api_error(404, "Issue not found"),
        });
    }
    if let Some(id) = path
        .strip_prefix("/api/v1/workspace-reclaims/")
        .filter(|id| protocol::valid_id(id))
        && request.method() == &Method::Get
    {
        return Ok(match store.workspace_reclaim(id)? {
            Some(receipt) => (200, receipt),
            None => api_error(404, "workspace reclaim not found"),
        });
    }
    if let Some(issue) = path
        .strip_prefix("/api/v1/issues/")
        .and_then(|path| path.strip_suffix("/reclaim"))
        .filter(|id| protocol::valid_id(id))
    {
        let issue = issue.to_owned();
        if request.method() != &Method::Post {
            return Ok(api_error(405, "method not allowed"));
        }
        let Some(body) = request_bytes(request)? else {
            return Ok(api_error(413, "request too large"));
        };
        let Ok(input) = serde_json::from_slice::<protocol::ControlRequest>(&body) else {
            return Ok(api_error(400, "expected operation ID"));
        };
        if !protocol::valid_id(&input.operation_id) {
            return Ok(api_error(400, "valid operation ID required"));
        }
        return control_response(store.reclaim_workspace(&issue, &input.operation_id)?);
    }
    if path == protocol::EXECUTION_HOSTS_PATH && request.method() == &Method::Get {
        return Ok((200, serde_json::to_value(store.execution_hosts()?)?));
    }
    if path == protocol::IMPLEMENTATION_USAGE_PATH {
        return implementation_usage_api::read(store, request.method(), query);
    }
    if path == protocol::TOKEN_OVERVIEW_PATH {
        return token_usage_api::overview(store, request.method(), query);
    }
    if path == "/api/v1/runners" && request.method() == &Method::Get {
        return Ok((200, serde_json::to_value(store.runner_instances()?)?));
    }
    if path == "/api/v1/agents" && request.method() == &Method::Get {
        let assignment = if query.is_empty() {
            None
        } else if let Some(id) = query
            .strip_prefix("assignment=")
            .filter(|id| protocol::valid_id(id))
        {
            Some(id)
        } else {
            return Ok(api_error(400, "invalid agent source assignment"));
        };
        return Ok((200, store.agent_directory(router, assignment)?));
    }
    if let Some(version) = path
        .strip_prefix("/api/v1/upgrade-check/")
        .and_then(|version| version.parse::<u32>().ok())
        .filter(|version| *version > 0)
        && request.method() == &Method::Get
    {
        let compatible = runner_api::compatible_protocols(version);
        let blockers = store.upgrade_blockers(&compatible)?;
        return Ok((
            200,
            json!({
                "target_protocol": version,
                "compatible_range": {"min": compatible.start(), "max": compatible.end()},
                "allowed": blockers.is_empty(),
                "blockers": blockers
            }),
        ));
    }
    if let Some((runner, operation)) = path
        .strip_prefix("/api/v1/runners/")
        .and_then(|path| path.split_once('/'))
        .filter(|(id, operation)| {
            protocol::valid_id(id) && matches!(*operation, "replace" | "retire" | "retirement")
        })
    {
        if operation == "retirement" && request.method() == &Method::Get {
            return Ok(match store.runner_retirement(runner, artifact_root)? {
                Some(proof) => (200, serde_json::to_value(proof)?),
                None => api_error(404, "Runner not found"),
            });
        }
        if operation == "retirement" || request.method() != &Method::Post {
            return Ok(api_error(405, "method not allowed"));
        }
        let runner = runner.to_owned();
        if operation == "retire" {
            return Ok(if store.retire_runner(&runner, artifact_root)? {
                (200, json!({"runner_id": runner, "state": "retired"}))
            } else {
                api_error(
                    409,
                    "Runner requires an acknowledged drain and all original deliveries",
                )
            });
        }
        let Some(bytes) = request_bytes(request)? else {
            return Ok(api_error(413, "request too large"));
        };
        let Ok(replacement) = serde_json::from_slice::<protocol::ReplaceRunner>(&bytes) else {
            return Ok(api_error(400, "expected successor Runner ID"));
        };
        if !protocol::valid_id(&replacement.successor) {
            return Ok(api_error(400, "valid successor Runner ID required"));
        }
        return Ok(
            match store.replace_runner(
                &runner,
                &replacement.successor,
                replacement.predecessor_workspace_root.as_deref(),
            )? {
                Some(receipt) => (200, receipt),
                None => api_error(
                    409,
                    "replacement requires two live Runners on the same Host with the same workspace root, an unused successor and no unfinished incoming replacement",
                ),
            },
        );
    }
    if let Some(rest) = path.strip_prefix("/api/v1/controls/") {
        if let Some(id) = rest
            .strip_suffix("/queue")
            .filter(|id| protocol::valid_id(id))
        {
            if request.method() != &Method::Post {
                return Ok(api_error(405, "method not allowed"));
            }
            return control_response(store.queue_steer(id)?);
        }
        if protocol::valid_id(rest) && request.method() == &Method::Get {
            return Ok(match store.control(rest)? {
                Some(view) => (200, serde_json::to_value(view)?),
                None => api_error(404, "control not found"),
            });
        }
    }
    if let Some((id, stop)) = path
        .strip_prefix("/api/v1/tasks/")
        .and_then(|tail| tail.strip_suffix("/stop"))
        .map(|id| (id, true))
        .or_else(|| {
            path.strip_prefix("/api/v1/runs/")
                .and_then(|tail| tail.strip_suffix("/steer"))
                .map(|id| (id, false))
        })
        .filter(|(id, _)| protocol::valid_id(id))
    {
        let id = id.to_owned();
        return request_control(store, request, &id, stop);
    }
    if let Some(issue) = path
        .strip_prefix("/api/v1/issues/")
        .and_then(|path| path.strip_suffix("/reviews"))
        .filter(|id| protocol::valid_id(id))
    {
        return if request.method() == &Method::Get {
            Ok((200, serde_json::to_value(store.issue_reviews(issue)?)?))
        } else {
            Ok(api_error(405, "method not allowed"))
        };
    }
    if let Some(issue) = path
        .strip_prefix("/api/v1/issues/")
        .and_then(|path| path.strip_suffix("/title-history"))
        .filter(|id| protocol::valid_id(id))
    {
        if request.method() != &Method::Get {
            return Ok(api_error(405, "method not allowed"));
        }
        let Some(before) = page_cursor(query) else {
            return Ok(api_error(400, "invalid Issue title history cursor"));
        };
        return Ok(match store.issue_title_history(issue, before)? {
            Some(history) => (200, serde_json::to_value(history)?),
            None => api_error(404, "Issue not found"),
        });
    }
    if let Some(issue) = path
        .strip_prefix("/api/v1/issues/")
        .and_then(|path| path.strip_suffix("/title"))
        .filter(|id| protocol::valid_id(id))
    {
        if request.method() != &Method::Post {
            return Ok(api_error(405, "method not allowed"));
        }
        let issue = issue.to_owned();
        let Some(bytes) = request_bytes(request)? else {
            return Ok(api_error(413, "request too large"));
        };
        let Ok(mut input) = serde_json::from_slice::<protocol::RenameIssue>(&bytes) else {
            return Ok(api_error(400, "expected operation_id and title"));
        };
        let Some(title) = protocol::normalize_issue_title(&input.title) else {
            return Ok(api_error(
                400,
                &format!(
                    "a nonempty single-line Issue title of at most {} UTF-8 bytes is required",
                    protocol::MAX_ISSUE_TITLE_BYTES,
                ),
            ));
        };
        if !protocol::valid_id(&input.operation_id) {
            return Ok(api_error(400, "invalid operation ID"));
        }
        input.title = title.to_owned();
        use store::control::ResultState;
        return Ok(match store.rename_issue(&issue, &input)? {
            ResultState::Found(receipt) => (200, serde_json::to_value(receipt)?),
            ResultState::Missing => api_error(404, "Issue not found"),
            ResultState::Conflict => {
                api_error(409, "operation ID already used for another Issue rename")
            }
        });
    }
    if let Some(issue) = path
        .strip_prefix("/api/v1/issues/")
        .and_then(|path| path.strip_suffix("/state"))
        .filter(|id| protocol::valid_id(id))
    {
        let issue = issue.to_owned();
        if request.method() != &Method::Post {
            return Ok(api_error(405, "method not allowed"));
        }
        let Some(bytes) = request_bytes(request)? else {
            return Ok(api_error(413, "request too large"));
        };
        let Ok(input) = serde_json::from_slice::<protocol::IssueTransition>(&bytes) else {
            return Ok(api_error(400, "expected operation_id, state and reason"));
        };
        if !protocol::valid_id(&input.operation_id)
            || !matches!(input.state.as_str(), "open" | "cancelled")
            || input.reason.trim().is_empty()
        {
            return Ok(api_error(
                400,
                "a valid issue transition and reason are required",
            ));
        }
        return control_response(match store.transition_issue(&issue, &input)? {
            store::control::ResultState::Found(()) => store::control::ResultState::Found(input),
            store::control::ResultState::Conflict => store::control::ResultState::Conflict,
            store::control::ResultState::Missing => store::control::ResultState::Missing,
        });
    }
    if path == protocol::ISSUE_BOARD_VIEW_PATH {
        if request.method() != &Method::Get {
            return Ok(api_error(405, "method not allowed"));
        }
        return Ok(match store.issue_board_view(query)? {
            Some(view) => (200, view),
            None => api_error(400, "invalid Issue board view parameters"),
        });
    }
    let issue_chat = path
        .strip_prefix("/api/v1/chats/")
        .and_then(|path| path.strip_suffix("/issues"))
        .filter(|id| protocol::valid_id(id));
    let roots_only = path == protocol::TOP_LEVEL_BOARD_PATH;
    if roots_only || path == protocol::ISSUE_BOARD_PATH || issue_chat.is_some() {
        if request.method() != &Method::Get {
            return Ok(api_error(405, "method not allowed"));
        }
        let before = if query.is_empty() {
            None
        } else {
            let Some(cursor) = query
                .strip_prefix("before=")
                .and_then(protocol::IssueBoardCursor::decode)
            else {
                return Ok(api_error(
                    400,
                    "invalid Issue board cursor; restart at the first page",
                ));
            };
            Some(cursor)
        };
        return Ok((
            200,
            serde_json::to_value(store.issue_board(issue_chat, before.as_ref(), roots_only)?)?,
        ));
    }
    if let Some(issue) = path
        .strip_prefix("/api/v1/issues/")
        .and_then(|path| path.strip_suffix("/watches"))
        .filter(|id| protocol::valid_id(id))
    {
        return if request.method() == &Method::Get {
            Ok((200, serde_json::to_value(store.external_watches(issue)?)?))
        } else {
            Ok(api_error(405, "method not allowed"))
        };
    }
    if let Some(issue_id) = path
        .strip_prefix("/api/v1/issues/")
        .and_then(|path| path.strip_suffix("/pull-discoveries"))
        .filter(|id| protocol::valid_id(id))
    {
        return match request.method() {
            Method::Get => {
                let operation = query
                    .strip_prefix("operation=")
                    .filter(|id| protocol::valid_id(id));
                if !query.is_empty() && operation.is_none() {
                    return Ok(api_error(400, "invalid discovery operation ID"));
                }
                Ok(match store.discoveries(issue_id, operation)? {
                    Some(jobs) => (200, serde_json::to_value(jobs)?),
                    None => api_error(404, "Issue not found"),
                })
            }
            Method::Post => find_pull(store, &issue_id.to_owned(), request),
            _ => Ok(api_error(405, "method not allowed")),
        };
    }
    if let Some(issue_id) = path
        .strip_prefix("/api/v1/issues/")
        .and_then(|path| path.strip_suffix("/token-usage"))
        .filter(|id| protocol::valid_id(id))
    {
        if request.method() != &Method::Get {
            return Ok(api_error(405, "method not allowed"));
        }
        return Ok(match store.issue_token_usage(issue_id)? {
            Some(usage) => (200, serde_json::to_value(usage)?),
            None => api_error(404, "Issue not found"),
        });
    }
    if let Some(issue_id) = path
        .strip_prefix("/api/v1/issues/")
        .and_then(|path| path.strip_suffix("/overview"))
        .filter(|id| protocol::valid_id(id))
    {
        if request.method() != &Method::Get {
            return Ok(api_error(405, "method not allowed"));
        }
        return Ok(match store.issue_overview(issue_id)? {
            Some(issue) => {
                let mut value = serde_json::to_value(issue)?;
                value["feishu_group"] = store.issue_group_view(issue_id)?;
                if query == "agent_roster=1" {
                    value["agent_roster"] = json!({
                        "runners": store.agent_preview_roster()?,
                        "router": router_agent_preview(router),
                    });
                }
                (200, value)
            }
            None => api_error(404, "Issue not found"),
        });
    }
    if let Some((issue, attention)) = path
        .strip_prefix("/api/v1/issues/")
        .and_then(|path| path.strip_suffix("/answer"))
        .and_then(|path| path.split_once("/attentions/"))
        .filter(|(issue, attention)| protocol::valid_id(issue) && protocol::valid_id(attention))
    {
        if request.method() != &Method::Post {
            return Ok(api_error(405, "method not allowed"));
        }
        let (issue, attention) = (issue.to_owned(), attention.to_owned());
        let Some(bytes) = request_bytes(request)? else {
            return Ok(api_error(413, "Attention reply is too large"));
        };
        let Ok(input) = serde_json::from_slice::<protocol::AnswerIssueAttention>(&bytes) else {
            return Ok(api_error(400, "expected operation_id and text"));
        };
        if !protocol::valid_id(&input.operation_id) || input.text.trim().is_empty() {
            return Ok(api_error(
                400,
                "a valid operation ID and non-empty reply are required",
            ));
        }
        use store::attention::IssueReply;
        return Ok(
            match store.answer_issue_attention(&issue, &attention, &input)? {
                IssueReply::Recorded(receipt) => (200, serde_json::to_value(receipt)?),
                IssueReply::NotFound => {
                    api_error(404, "ordinary Attention not found on this Issue")
                }
                IssueReply::Conflict(message) => api_error(409, message),
            },
        );
    }
    if let Some(issue) = path
        .strip_prefix("/api/v1/issues/")
        .and_then(|path| path.strip_suffix("/attention-replies"))
        .filter(|id| protocol::valid_id(id))
    {
        if request.method() != &Method::Get {
            return Ok(api_error(405, "method not allowed"));
        }
        let Some(before) = page_cursor(query) else {
            return Ok(api_error(400, "invalid Attention reply cursor"));
        };
        return Ok(match store.issue_attention_history(issue, before)? {
            Some(page) => (200, serde_json::to_value(page)?),
            None => api_error(404, "Issue not found"),
        });
    }
    if let Some(issue_id) = path
        .strip_prefix("/api/v1/issues/")
        .and_then(|path| path.strip_suffix("/pulls"))
        .filter(|id| protocol::valid_id(id))
    {
        return match request.method() {
            Method::Get => Ok(match store.issue_pulls(issue_id)? {
                Some(pulls) => (200, serde_json::to_value(pulls)?),
                None => api_error(404, "Issue not found"),
            }),
            _ => Ok(api_error(405, "method not allowed")),
        };
    }
    if let Some((issue_id, action)) = path
        .strip_prefix("/api/v1/issues/")
        .and_then(|path| path.split_once('/'))
        .filter(|(id, action)| protocol::valid_id(id) && matches!(*action, "start" | "backlog"))
    {
        if request.method() != &Method::Post {
            return Ok(api_error(405, "method not allowed"));
        }
        let (issue_id, action) = (issue_id.to_owned(), action.to_owned());
        let Some(bytes) = request_bytes(request)? else {
            return Ok(api_error(413, "request too large"));
        };
        let input = if bytes.is_empty() {
            protocol::IssueAdmission::default()
        } else if let Ok(input) = serde_json::from_slice::<protocol::IssueAdmission>(&bytes) {
            input
        } else {
            return Ok(api_error(400, "expected an operation ID"));
        };
        if input
            .operation_id
            .as_deref()
            .is_some_and(|id| !protocol::valid_id(id))
        {
            return Ok(api_error(400, "invalid operation ID"));
        }
        let result = if action == "backlog" {
            let Some(operation) = &input.operation_id else {
                return Ok(api_error(400, "a valid operation ID is required"));
            };
            store.return_to_backlog(&issue_id, None, operation)?
        } else {
            match store.start_issue(&issue_id, None, input.operation_id.as_deref()) {
                Ok(result) => result,
                Err(error) => match error.downcast::<store::categories::Unavailable>() {
                    Ok(error) => return Ok(api_error(409, &error.0)),
                    Err(error) => return Err(error),
                },
            }
        };
        use store::control::ResultState;
        return Ok(match result {
            ResultState::Found(receipt) => (200, receipt),
            ResultState::Missing => api_error(404, "Issue not found"),
            ResultState::Conflict => api_error(
                409,
                "Issue admission conflict: verify its state, subtree stop receipts and operation ID",
            ),
        });
    }
    if let Some(issue_id) = path
        .strip_prefix("/api/v1/issues/")
        .filter(|id| protocol::valid_id(id))
    {
        if request.method() != &Method::Get {
            return Ok(api_error(405, "method not allowed"));
        }
        if query == "include=reports" {
            return Ok(match store.issue_with_reports(issue_id)? {
                Some(issue) => (200, issue),
                None => api_error(404, "issue not found"),
            });
        }
        return Ok(match store.issue(issue_id)? {
            Some(issue) => (200, serde_json::to_value(issue)?),
            None => api_error(404, "issue not found"),
        });
    }
    if let Some((chat, attention)) = path
        .strip_prefix("/api/v1/chats/")
        .and_then(|path| path.strip_suffix("/approve"))
        .and_then(|path| path.split_once("/attentions/"))
        .filter(|(chat, id)| protocol::valid_id(chat) && protocol::valid_id(id))
    {
        if request.method() != &Method::Post {
            return Ok(api_error(405, "method not allowed"));
        }
        let (chat, attention) = (chat.to_owned(), attention.to_owned());
        let Ok(input) =
            serde_json::from_reader::<_, protocol::ApproveProposal>(request.as_reader())
        else {
            return Ok(api_error(400, "expected a proposal version"));
        };
        if input.version == 0 {
            return Ok(api_error(400, "invalid proposal version"));
        }
        use store::proposals::Approval;
        return Ok(match store.approve_proposal(&chat, &attention, &input)? {
            Approval::Recorded(decision) => (200, serde_json::to_value(decision)?),
            Approval::NotFound => api_error(404, "structured proposal not found in this Chat"),
            Approval::ArchivedChat => archived_chat_error(),
            Approval::Conflict => api_error(
                409,
                "proposal changed or is not available for approval; reload it before deciding",
            ),
        });
    }
    if let Some((chat, attention)) = path
        .strip_prefix("/api/v1/chats/")
        .and_then(|path| path.split_once("/attentions/"))
        .filter(|(chat, id)| protocol::valid_id(chat) && protocol::valid_id(id))
    {
        if request.method() != &Method::Get {
            return Ok(api_error(405, "method not allowed"));
        }
        return Ok(match store.attention(chat, attention)? {
            Some(attention) => (200, serde_json::to_value(attention)?),
            None => api_error(404, "Attention not found in this Chat"),
        });
    }
    if let Some(chat_id) = path
        .strip_prefix("/api/v1/chats/")
        .and_then(|path| path.strip_suffix("/attentions"))
        .filter(|id| protocol::valid_id(id))
    {
        if request.method() != &Method::Get {
            return Ok(api_error(405, "method not allowed"));
        }
        return Ok((
            200,
            serde_json::to_value(store.attentions(chat_id, false)?)?,
        ));
    }
    if let Some(chat_id) = path
        .strip_prefix("/api/v1/chats/")
        .and_then(|path| path.strip_suffix("/notifications"))
        .filter(|id| protocol::valid_id(id))
    {
        if request.method() != &Method::Get {
            return Ok(api_error(405, "method not allowed"));
        }
        let Some(before) = page_cursor(query) else {
            return Ok(api_error(400, "invalid notification cursor"));
        };
        return Ok((
            200,
            serde_json::to_value(store.notifications(chat_id, before)?)?,
        ));
    }
    if path == protocol::ARCHIVED_CHATS_PATH {
        if request.method() != &Method::Get {
            return Ok(api_error(405, "method not allowed"));
        }
        return Ok((200, json!({"chat_ids": store.archived_chats()?})));
    }
    if let Some((issue, rest)) = path
        .strip_prefix("/api/v1/issues/")
        .and_then(|tail| tail.split_once("/deliveries/"))
        .filter(|(issue, _)| protocol::valid_id(issue))
    {
        if request.method() != &Method::Get {
            return Ok(api_error(405, "method not allowed"));
        }
        let after = if query.is_empty() {
            Some(0)
        } else {
            query
                .strip_prefix("after=")
                .and_then(|value| value.parse::<i64>().ok())
                .filter(|n| *n >= 0)
        };
        let Some(after) = after else {
            return Ok(api_error(400, "invalid delivery evidence cursor"));
        };
        if let Some(id) = rest.strip_prefix("message/").filter(|id| {
            protocol::valid_id(id)
                || id
                    .strip_prefix("title-change-")
                    .and_then(|v| v.split_once("%3A").or_else(|| v.split_once(':')))
                    .is_some_and(|(actor, op)| {
                        matches!(actor, "owner" | "user") && protocol::valid_id(op)
                    })
        }) {
            if !query.is_empty() {
                return Ok(api_error(400, "invalid message anchor"));
            }
            let id = id.replace("%3A", ":");
            let resolved = store.issue_delivery_anchor(issue, &id)?;
            let before = store.activity_anchor_cursor(issue, resolved.as_deref().unwrap_or(&id))?;
            return Ok((200, json!({"message_id":resolved,"before":before})));
        }
        let cohort = rest
            .strip_prefix("batch/")
            .map(|seed| (seed, false))
            .or_else(|| rest.strip_prefix("flush/").map(|seed| (seed, true)));
        let evidence =
            if let Some((seed, flush)) = cohort.filter(|(seed, _)| protocol::valid_id(seed)) {
                store.issue_delivery_batch(issue, seed, after, flush)?
            } else if let Ok(entry) = rest.parse::<i64>() {
                store.issue_delivery_evidence(issue, entry, after)?
            } else {
                None
            };
        return Ok(match evidence {
            Some(evidence) => (200, serde_json::to_value(evidence)?),
            None => api_error(404, "Issue delivery not found"),
        });
    }
    let target = path
        .strip_suffix("/messages")
        .and_then(|path| {
            path.strip_prefix("/api/v1/chats/")
                .map(|id| (id, false))
                .or_else(|| path.strip_prefix("/api/v1/issues/").map(|id| (id, true)))
        })
        .filter(|(id, _)| protocol::valid_id(id));
    let Some((id, issue)) = target else {
        return Ok(api_error(404, "endpoint not found"));
    };

    match request.method() {
        Method::Get => {
            let activity =
                issue && (query == "timeline=activity" || query.starts_with("timeline=activity&"));
            let delivery_cursor = issue
                .then(|| {
                    if activity {
                        Some(query.strip_prefix("timeline=activity&").unwrap_or(""))
                    } else if query == "timeline=deliveries" {
                        Some("")
                    } else {
                        query.strip_prefix("timeline=deliveries&")
                    }
                })
                .flatten();
            let Some(before) = page_cursor(delivery_cursor.unwrap_or(query)) else {
                return Ok(api_error(400, "invalid message cursor"));
            };
            if issue {
                let page = if activity {
                    store.activity_page(id, before)?
                } else if delivery_cursor.is_some() {
                    store.issue_delivery_page(id, before)?
                } else {
                    store.issue_messages(id, before)?
                };
                return Ok(match page {
                    Some(mut page) => {
                        if let Some(preview) = router_agent_preview(router) {
                            let name = preview.name();
                            for message in &mut page.messages {
                                if let Some(protocol::DispatchProvenance::MainChat {
                                    agent_name: Some(original),
                                }) = &message.dispatch_provenance
                                    && original == name
                                {
                                    message.agent_link =
                                        Some(protocol::AgentDefinitionLink::Router {
                                            name: name.to_owned(),
                                        });
                                    message.agent_preview = Some(Box::new(preview.clone()));
                                }
                            }
                        }
                        (200, serde_json::to_value(page)?)
                    }
                    None => api_error(404, "Issue not found"),
                });
            }
            Ok(match store.messages(id, before)? {
                Some(page) => (200, serde_json::to_value(page)?),
                None => unknown_chat_error(),
            })
        }
        Method::Post => {
            let id = id.to_owned();
            let Some(bytes) = request_bytes(request)? else {
                return Ok(api_error(413, "message request too large"));
            };
            let Ok(message) = serde_json::from_slice::<SendMessage>(&bytes) else {
                return Ok(api_error(400, "expected operation_id and text"));
            };
            if !protocol::valid_id(&message.operation_id)
                || (message.text.trim().is_empty() && message.attachment_ids.is_empty())
            {
                return Ok(api_error(
                    400,
                    "valid operation ID and message text required",
                ));
            }
            if message
                .reply_to
                .as_ref()
                .is_some_and(|id| !protocol::valid_id(id))
            {
                return Ok(api_error(400, "valid reply message ID required"));
            }
            if !message.attachment_ids.is_empty() && (issue || id != "main") {
                return Ok(api_error(400, "File uploads require the main Chat"));
            }
            let accepted = if issue {
                let Some(accepted) = store.post_issue_message(&id, &message)? else {
                    return Ok(api_error(404, "Issue or assigned Task not found"));
                };
                accepted
            } else {
                let client = request
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("X-Tend-Chat-Client"))
                    .map(|h| h.value.as_str());
                store.accept_from_client(&id, &message, client)?
            };
            match accepted {
                Accepted::Received(receipt) => Ok((200, serde_json::to_value(receipt)?)),
                Accepted::Conflict => Ok(api_error(
                    409,
                    "operation ID is already used for a different message",
                )),
                Accepted::InvalidAttachment => {
                    Ok(api_error(400, "Unknown or duplicate Chat attachment"))
                }
                Accepted::InvalidReply => Ok(api_error(
                    404,
                    "Quoted message not found in this conversation",
                )),
                Accepted::UnknownChat => Ok(unknown_chat_error()),
                Accepted::ArchivedChat => Ok(archived_chat_error()),
            }
        }
        _ => Ok(api_error(405, "method not allowed")),
    }
}

fn unknown_chat_error() -> (u16, Value) {
    api_error(404, "Chat not found; use main for new ordinary messages")
}

fn archived_chat_error() -> (u16, Value) {
    api_error(
        403,
        "Chat is archived and read-only; use main for new ordinary messages",
    )
}

fn request_control(
    store: &mut Store,
    request: &mut Request,
    id: &str,
    stop: bool,
) -> Result<(u16, Value)> {
    if request.method() != &Method::Post {
        return Ok(api_error(405, "method not allowed"));
    }
    let Some(bytes) = request_bytes(request)? else {
        return Ok(api_error(413, "request too large"));
    };
    let Ok(input) = serde_json::from_slice::<protocol::ControlRequest>(&bytes) else {
        return Ok(api_error(400, "expected a control operation ID"));
    };
    if !protocol::valid_id(&input.operation_id) {
        return Ok(api_error(400, "valid operation ID required"));
    }
    let action = if stop {
        protocol::ControlAction::Stop
    } else {
        let Some(text) = input.text.filter(|text| !text.trim().is_empty()) else {
            return Ok(api_error(400, "Steer requires complete message text"));
        };
        protocol::ControlAction::Steer { text }
    };
    control_response(store.new_control(&input.operation_id, id, &action)?)
}

fn control_response<T: serde::Serialize>(
    result: store::control::ResultState<T>,
) -> Result<(u16, Value)> {
    use store::control::ResultState;
    Ok(match result {
        ResultState::Found(value) => (200, serde_json::to_value(value)?),
        ResultState::Conflict => api_error(409, "control conflicts with saved intent or outcome"),
        ResultState::Missing => api_error(404, "control target not found"),
    })
}

fn find_pull(store: &mut Store, issue: &str, request: &mut Request) -> Result<(u16, Value)> {
    let Some(bytes) = request_bytes(request)? else {
        return Ok(api_error(413, "pull request discovery request too large"));
    };
    let Ok(find) = serde_json::from_slice::<protocol::FindPull>(&bytes) else {
        return Ok(api_error(400, "expected operation_id and task_id"));
    };
    if !protocol::valid_id(&find.operation_id) || !protocol::valid_id(&find.task_id) {
        return Ok(api_error(400, "valid operation and Task IDs required"));
    }
    Ok(match store.find_pull(issue, &find)? {
        store::discovery::Accepted::Saved => (200, serde_json::to_value(find)?),
        store::discovery::Accepted::Conflict => {
            api_error(409, "operation ID is already used for another discovery")
        }
        store::discovery::Accepted::Missing => api_error(404, "Issue not found"),
    })
}

fn pull_issue_number(issue: &str) -> Option<String> {
    let decoded = issue.strip_prefix("%23").map(|digits| format!("#{digits}"));
    let number = decoded.as_deref().unwrap_or(issue);
    protocol::parse_issue_number(number).map(|_| number.to_owned())
}

fn serve_pull_links(
    db: &Path,
    program: OsString,
) -> Result<std::sync::mpsc::SyncSender<(Request, String)>> {
    use std::sync::{Arc, Mutex, mpsc};
    let (send, receive) = mpsc::sync_channel::<(Request, String)>(8);
    let receive = Arc::new(Mutex::new(receive));
    for _ in 0..2 {
        let mut store = Store::open(db)?;
        let receive = Arc::clone(&receive);
        let program = program.clone();
        thread::spawn(move || {
            loop {
                let job = receive
                    .lock()
                    .expect("Pull association request queue")
                    .recv();
                let Ok((mut request, issue)) = job else {
                    return;
                };
                let (status, body) = link_pull(&mut store, &issue, &mut request, &program)
                    .unwrap_or_else(|error| {
                        eprintln!("Link pull request: {error:#}");
                        api_error(500, "Server could not process pull association")
                    });
                if let Ok(response) = json_response(status, &body) {
                    let _ = request.respond(response);
                }
            }
        });
    }
    Ok(send)
}

fn link_pull(
    store: &mut Store,
    issue: &str,
    request: &mut Request,
    codebase_cli: &std::ffi::OsStr,
) -> Result<(u16, Value)> {
    let resolved;
    let issue = if let Some(number) = pull_issue_number(issue) {
        let Some(id) = store.resolve_issue(&number)? else {
            return Ok(api_error(404, "Issue not found"));
        };
        resolved = id.into_owned();
        &resolved
    } else {
        issue
    };
    let Some(bytes) = request_bytes(request)? else {
        return Ok(api_error(413, "pull request association request too large"));
    };
    let Ok(link) = serde_json::from_slice::<protocol::LinkPull>(&bytes) else {
        return Ok(api_error(400, "expected operation_id and url"));
    };
    if !protocol::valid_id(&link.operation_id) {
        return Ok(api_error(400, "valid operation ID required"));
    }
    let Some(pull) = protocol::PullRef::parse(&link.url) else {
        return Ok(api_error(
            400,
            "valid GitHub PR or Codebase MR URL required",
        ));
    };
    Ok(
        match store.link_pull(issue, &link, &pull, Some(codebase_cli))? {
            store::pull::Linked::Saved(receipt) => (200, serde_json::to_value(receipt)?),
            store::pull::Linked::Conflict => {
                api_error(409, "operation ID is already used for another association")
            }
            store::pull::Linked::Missing => api_error(404, "Issue not found"),
        },
    )
}

fn require_external(
    store: &mut Store,
    message: &str,
    request: &mut Request,
) -> Result<(u16, Value)> {
    use store::external_routing::Registration;
    if request.method() != &Method::Post {
        return Ok(api_error(405, "method not allowed"));
    }
    let Some(bytes) = request_bytes(request)? else {
        return Ok(api_error(413, "external watch request too large"));
    };
    let Ok(mut watch) = serde_json::from_slice::<protocol::RequireExternal>(&bytes) else {
        return Ok(api_error(400, "expected operation_id and condition"));
    };
    if !protocol::valid_id(&watch.operation_id) || !watch.condition.normalize() {
        return Ok(api_error(
            400,
            "valid operation ID and GitHub condition required",
        ));
    }
    Ok(
        match store.require_external(&watch.operation_id, message, &watch.condition)? {
            Registration::Saved(id) => (200, json!({"watch_id": id})),
            Registration::Missing => api_error(404, "original user message not found"),
            Registration::Conflict => api_error(
                409,
                "operation ID is already used for another external watch",
            ),
        },
    )
}

fn router_agent_preview(router: &Value) -> Option<protocol::AgentNamePreview> {
    Some(protocol::AgentNamePreview::Router {
        name: router["name"].as_str()?.to_owned(),
        current: protocol::AgentPreviewConfig {
            category: "router".into(),
            app_server: router["app_server"].as_str().map(str::to_owned),
            model: router["model"].as_str().map(str::to_owned),
            reasoning_effort: router["reasoning_effort"].as_str().map(str::to_owned),
        },
    })
}

fn page_cursor(query: &str) -> Option<i64> {
    if query.is_empty() {
        Some(i64::MAX)
    } else {
        query
            .strip_prefix("before=")?
            .parse::<i64>()
            .ok()
            .filter(|before| *before > 0)
    }
}

fn request_bytes(request: &mut Request) -> Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    request
        .as_reader()
        .take(MAX_REQUEST_BYTES + 1)
        .read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= MAX_REQUEST_BYTES).then_some(bytes))
}

fn api_error(status: u16, error: &str) -> (u16, Value) {
    (
        status,
        json!(ApiError {
            error: error.to_owned()
        }),
    )
}
