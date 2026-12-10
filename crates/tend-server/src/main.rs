mod artifacts;
mod chat_uploads;
mod codebase;
mod codebase_comments;
mod cq;
mod feishu;
mod github;
mod http;
mod http_cache;
mod implementation_usage_api;
mod inspect;
mod main_channels;
mod maintenance;
mod pull_worker;
mod retention_api;
mod router;
mod routes;
mod runner_api;
mod store;
mod token_usage_api;
mod web;
mod web_session;

use crate::http::Request;
use anyhow::{Context, Result, anyhow, bail, ensure};
use protocol::{ApiError, DEFAULT_LISTEN, SendMessage, TOKEN_ENV};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::OsString,
    io::{Cursor, Read},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        mpsc::{self, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};
use store::{Accepted, Store};
use tiny_http::{Header, Method, Response};

const USAGE: &str = "Usage: tend-server --db <sqlite-file> [--listen <addr>] [--router-cwd <dir>] [--router-name <name>] --router-config <json-file> [--router-model <model>] [--router-effort <effort>] [--web-dir <dist-dir>] [--web-origin <https-origin>] [--github-cli <program>] [--codebase-cli <program>] [--cq-cli <program>] [--agent-categories <json-file>] [--main-channels-config <json-file>] [--feishu-suggestions-config <json-file>] [--feishu-issue-groups-config <json-file>]\n       tend-server reconcile-feishu-usage --db <migrated-sqlite-file> [--apply]\n\nTEND_TOKEN authenticates users of the API.";
const MAX_REQUEST_BYTES: u64 = protocol::MAX_REQUEST_BYTES as u64;

fn main() -> Result<()> {
    let mut args = env::args_os().skip(1).peekable();
    if args
        .peek()
        .is_some_and(|arg| arg == feishu::provider_process::event_consumer::MODE)
    {
        args.next();
        std::process::exit(
            feishu::provider_process::event_consumer::supervise(args)
                .context("supervise Feishu event consumer")?,
        );
    }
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
    let mut router_file = None;
    let mut category_config = None;
    let mut main_channels_config = None;
    let mut feishu_config = None;
    let mut feishu_groups_config = None;
    let mut router_model = None;
    let mut github_cli = OsString::from("gh");
    let mut codebase_cli = OsString::from("bytedcli");
    let mut cq_cli = OsString::from("cq");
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
            Some("--router-config") => {
                router_file = Some(PathBuf::from(
                    args.next().context("--router-config needs a JSON file")?,
                ))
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
    let router_file = router_file.context("--router-config needs a Server-local JSON file")?;
    let deployment = router::launcher::Deployment::read(&router_file)?;
    let launch = deployment.select()?;
    let router_home = &launch.codex_home;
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
    let guidance_path = db.with_extension("repo-guidance.json");
    if let Err(error) = store.refresh_repo_guidance(&guidance_path) {
        eprintln!("Repo guidance refresh (retaining the last valid version): {error:#}");
    }
    let reload = protocol::AgentConfigReload::from_env()?;
    store.enable_foreground_writes()?;
    let listener = std::net::TcpListener::bind(&listen)?;
    sessions.prepare(&store)?;
    let placement = Store::open(&db)?;
    let artifact_root = db.with_extension("artifacts");
    let mut feishu_events = feishu::event_hub::Hub::default();
    let start_main_channels = main_channels::prepare(
        &db,
        main_channels_config.as_deref(),
        web_origin.as_deref(),
        &mut feishu_events,
    )?;
    let transfers = artifacts::serve(&db)?;
    let inspections = inspect::serve(Store::open(&db)?, auth.clone());
    let retention = store::retention::Policy::from_env()?;
    let retention_stats = retention_api::serve(Store::open(&db)?);
    let pull_links = serve_pull_links(&db, codebase_cli.clone())?;
    let feishu = feishu::load(feishu_config.as_deref(), router_home)?;
    codex_app::prepare_home(router_home)?;
    let feishu_paths = feishu.as_ref().and_then(feishu::Config::private_paths);
    let feishu_owner = feishu.as_ref().map(|config| config.owner().to_owned());
    let rule_gate = feishu::RuleGate::default();
    let feishu_reader = feishu.as_ref().map(|c| c.reader(&rule_gate));
    let (feishu_api, source_access) = feishu::serve(
        feishu,
        rule_gate,
        feishu_groups_config.as_deref(),
        &db,
        web_origin.as_deref(),
        &mut feishu_events,
    )?;
    let group_gateway = source_access.gateway.clone();
    let synchronization = runner_api::serve(&db, codebase_cli.clone(), retention, source_access)?;
    let history = store::agent_metering::spawn_history(&db, router_home.clone())?;
    let token_usage_maintenance = token_usage_api::serve(&db, history)?;
    let maintenance_api = maintenance::serve(&db, feishu_owner)?;
    thread::spawn(move || {
        schedule(
            placement,
            category_path,
            optional_path,
            guidance_path,
            reload,
        )
    });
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
    let router_profile = router::spawn(router::Config {
        db: db.clone(),
        cwd,
        feishu_reader,
        launch,
        router_file,
        deployment: Arc::new(deployment),
        feishu_paths,
        effort: router_effort,
        model: router_model,
        name: router_name,
    })?;
    let foreground = Arc::new(Foreground {
        group_gateway,
        sessions,
        auth: auth.clone(),
        web_dir,
        pull_links,
        retention_stats,
        token_usage_maintenance,
        feishu_api,
        maintenance_api,
        inspections,
        transfers,
        router_profile,
        artifact_root,
        retention,
    });
    const WORKERS: usize = 4;
    let (tx, rx) = mpsc::sync_channel(8);
    let rx = Arc::new(Mutex::new(rx));
    let mut stores = vec![store];
    for _ in 1..WORKERS {
        let store = Store::open(&db)?;
        store.enable_foreground_writes()?;
        stores.push(store);
    }
    for mut store in stores {
        let rx = rx.clone();
        let foreground = foreground.clone();
        thread::spawn(move || {
            loop {
                let job = rx.lock().expect("foreground HTTP queue").recv();
                let Ok(request) = job else { return };
                if let Err(error) = foreground.process(&mut store, request) {
                    eprintln!("Foreground HTTP request: {error:#}");
                }
            }
        });
    }
    eprintln!("Tend Server listening on {}", listener.local_addr()?);
    start_main_channels()?;
    let _feishu_consumers = feishu_events.start()?;
    http::serve(listener, move |request, connection| {
        if let Some(endpoint) = runner_api::Endpoint::parse(request.url()) {
            if web_session::bearer(&request, &auth) == Some(true) {
                enqueue(
                    &synchronization,
                    (request, endpoint),
                    "Runner sync workers are busy",
                );
            } else {
                request.reject(401, "valid Tend token required");
            }
        } else if !connection.admit_foreground() {
            request.reject(503, "Foreground connections are busy");
        } else if let Err(
            mpsc::TrySendError::Full(request) | mpsc::TrySendError::Disconnected(request),
        ) = tx.try_send(request)
        {
            request.reject(503, "Foreground API is busy");
        }
    })
}

struct Foreground {
    group_gateway: Option<feishu::group_intake::Gateway>,
    auth: String,
    sessions: web_session::Sessions,
    web_dir: Option<PathBuf>,
    router_profile: router::PublicProfile,
    artifact_root: PathBuf,
    retention: store::retention::Policy,
    pull_links: SyncSender<(Request, String)>,
    retention_stats: SyncSender<Request>,
    token_usage_maintenance: SyncSender<Request>,
    feishu_api: SyncSender<(Request, feishu::api::Endpoint)>,
    maintenance_api: SyncSender<(Request, maintenance::Endpoint)>,
    inspections: SyncSender<(Request, String)>,
    transfers: SyncSender<(Request, artifacts::Endpoint)>,
}

fn enqueue<T>(queue: &SyncSender<(Request, T)>, job: (Request, T), busy: &str) {
    if let Err(
        mpsc::TrySendError::Full((request, _)) | mpsc::TrySendError::Disconnected((request, _)),
    ) = queue.try_send(job)
    {
        request.reject(503, busy);
    }
}

impl Foreground {
    fn process(&self, store: &mut Store, mut request: Request) -> Result<()> {
        use routes::Endpoint::*;
        if request.method() == &Method::Post && request.url() == "/api/v1/feishu/group-events" {
            let Some(gateway) = self.group_gateway.as_ref().filter(|g| g.webhook()) else {
                request.reject(404, "Feishu group callbacks disabled");
                return Ok(());
            };
            let Some(bytes) = request_bytes(&mut request)? else {
                request.reject(413, "Event too large");
                return Ok(());
            };
            let Ok(body) = serde_json::from_slice(&bytes) else {
                request.reject(400, "Invalid JSON");
                return Ok(());
            };
            let (status, body) = gateway.callback(store, &body)?;
            request.respond(json_response(status, &body)?)?;
            return Ok(());
        }
        if let Some(root) = &self.web_dir
            && let Some(response) = web::asset(root, &request)
        {
            request.respond(response)?;
            return Ok(());
        }
        let url = request.url().to_owned();
        let route = routes::Route::parse(request.method(), &url);
        let checked = if matches!(route.endpoint, Session) {
            self.sessions
                .handle(store, &mut request, &self.auth)
                .map(Some)
        } else {
            self.sessions
                .authorize(store, &request, &self.auth, route.cookie)
        };
        match checked {
            Ok(Some(response)) => {
                request.respond(response)?;
                return Ok(());
            }
            Err(error) => {
                eprintln!("Web session operation failed: {error:#}");
                request.reject(500, "Server could not check the request");
                return Ok(());
            }
            Ok(None) => {}
        }
        match route.endpoint {
            Session => unreachable!("session handler returns a response"),
            Pull(id) => enqueue(
                &self.pull_links,
                (request, id.to_owned()),
                "Pull association API is busy",
            ),
            Stats | TokenMaintenance => {
                let (queue, busy) = if matches!(route.endpoint, Stats) {
                    (&self.retention_stats, "Workspace statistics API is busy")
                } else {
                    (&self.token_usage_maintenance, "Token history API is busy")
                };
                if let Err(
                    mpsc::TrySendError::Full(request) | mpsc::TrySendError::Disconnected(request),
                ) = queue.try_send(request)
                {
                    request.reject(503, busy);
                }
            }
            Feishu(e) => enqueue(
                &self.feishu_api,
                (request, e),
                "Feishu suggestions API is busy",
            ),
            Maintenance(e) => enqueue(
                &self.maintenance_api,
                (request, e),
                "Maintenance suggestions API is busy",
            ),
            Rollout(run) if request.method() == &Method::Get => enqueue(
                &self.inspections,
                (request, run.to_owned()),
                "Rollout reader is busy",
            ),
            Rollout(_) => request.reject(405, "method not allowed"),
            Transfer(e) => enqueue(
                &self.transfers,
                (request, e),
                "File transfer worker is busy",
            ),
            User(e) => {
                let main_chat = matches!(
                    e,
                    routes::User::Messages {
                        id: "main",
                        issue: false,
                        write: false
                    }
                ) && !url.contains('?');
                let (status, body) =
                    self.handle(store, &mut request, e, &url)
                        .unwrap_or_else(|error| {
                            eprintln!("User API failed: {error:#}");
                            api_error(500, "Server could not process the request")
                        });
                let response = if status == 200 && main_chat {
                    main_chat_response(&request, &body)?
                } else {
                    json_response(status, &body)?.boxed()
                };
                request.respond(response)?;
            }
        }
        Ok(())
    }
}

fn schedule(
    mut store: Store,
    category_path: PathBuf,
    optional_path: bool,
    guidance_path: PathBuf,
    mut reload: protocol::AgentConfigReload,
) {
    let mut after = 0;
    let mut category_error = None;
    loop {
        if reload.due(Instant::now()) {
            if let Err(error) = store.refresh_repo_guidance(&guidance_path) {
                eprintln!("Repo guidance refresh (retaining the last valid version): {error:#}");
            }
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
        if let Err(error) = store.release_due_schedules() {
            eprintln!("Release Issue schedules: {error:#}");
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
    // HEAD and 304 retain the length of the selected representation.
    Ok(Response::from_data(bytes)
        .with_status_code(status)
        .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
        .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap())
        .with_header(Header::from_bytes("ETag", tag).unwrap())
        .boxed())
}

impl Foreground {
    fn handle(
        &self,
        store: &mut Store,
        request: &mut Request,
        endpoint: routes::User<'_>,
        url: &str,
    ) -> Result<(u16, Value)> {
        use routes::{Issue as I, User::*};
        let query = url.split_once('?').map_or("", |(_, q)| q);
        let router = &self.router_profile.read().unwrap().clone();
        let resolved;
        let number = match endpoint {
            Issue(id, _)
            | Messages {
                id, issue: true, ..
            } => pull_issue_number(id),
            _ => None,
        };
        let endpoint = if let Some(number) = number {
            let Some(id) = store.resolve_issue(&number)? else {
                return Ok(api_error(404, "Issue not found"));
            };
            resolved = id.into_owned();
            match endpoint {
                Issue(_, action) => Issue(&resolved, action),
                Messages { write, .. } => Messages {
                    id: &resolved,
                    issue: true,
                    write,
                },
                _ => unreachable!(),
            }
        } else {
            endpoint
        };
        match endpoint {
            CreateIssue => {
                use store::direct_issues::Admission;
                let Some(bytes) = request_bytes(request)? else {
                    return Ok(api_error(413, "request too large"));
                };
                let Ok(input) = serde_json::from_slice::<protocol::CreateIssue>(&bytes) else {
                    return Ok(api_error(400, "expected an Issue creation request"));
                };
                let admission = match store.create_issue(input) {
                    Ok(result) => result,
                    Err(error) if error.is::<protocol::SelectionError>() => {
                        return Ok((409, json!(error.downcast_ref::<protocol::SelectionError>())));
                    }
                    Err(error) => return Err(error),
                };
                Ok(match admission {
                    Admission::Created(receipt) => (200, serde_json::to_value(receipt)?),
                    Admission::Invalid(reason) => api_error(400, &reason),
                    Admission::Conflict => {
                        api_error(409, "operation ID already used for a different Issue")
                    }
                })
            }
            Issue(issue, I::TelegramTopicStatus) => {
                Ok(match store.issue_telegram_topic(issue)? {
                    Some(status) => (200, status),
                    None => api_error(404, "Issue not found"),
                })
            }
            Issue(issue, I::ChangeTelegramTopic) => {
                let Some(bytes) = request_bytes(request)? else {
                    return Ok(api_error(413, "request too large"));
                };
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Command {
                    operation_id: String,
                    action: String,
                    resolution: Option<store::telegram_topics::DeliveryResolution>,
                }
                let Ok(command) = serde_json::from_slice::<Command>(&bytes) else {
                    return Ok(api_error(400, "invalid Telegram topic command"));
                };
                if !protocol::valid_id(&command.operation_id) {
                    return Ok(api_error(400, "invalid Telegram topic operation or action"));
                }
                let result = match (command.action.as_str(), command.resolution.as_ref()) {
                    ("create" | "stop", None) => store.change_telegram_topic(
                        issue,
                        &command.operation_id,
                        &command.action,
                    )?,
                    ("reconcile", Some(resolution)) => store.resolve_telegram_topic_delivery(
                        issue,
                        &command.operation_id,
                        resolution,
                    )?,
                    _ => return Ok(api_error(400, "invalid Telegram topic operation or action")),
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
            Issue(issue, I::GroupStatus) => Ok(match store.group_status(issue)? {
                Some(status) => (200, status),
                None => api_error(404, "Issue not found"),
            }),
            Issue(issue, I::ChangeGroup) => {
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
                let result = if web_session::bearer(request, &self.auth) == Some(true) {
                    store.change_group(
                        issue,
                        &command.operation_id,
                        command.change.action.as_str(),
                        command.change.chat_id.as_deref(),
                    )?
                } else if command.change.action == protocol::FeishuGroupAction::Create {
                    store.create_group_from_web(issue, &command.operation_id)?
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
            Schedules => Ok((200, json!(store.schedules(None)?))),
            Issue(id, I::Schedules) => Ok((200, json!(store.schedules(Some(id))?))),
            Issue(id, I::ScheduleHistory(name)) => {
                let Some(before) = page_cursor(query) else {
                    return Ok(api_error(400, "invalid history cursor"));
                };
                Ok((200, store.schedule_history(id, name, before)?))
            }
            Hosts => Ok((200, serde_json::to_value(store.execution_hosts()?)?)),
            ImplementationUsage => implementation_usage_api::read(store, request.method(), query),
            Usage => token_usage_api::overview(store, request.method(), query),
            Runners => Ok((200, serde_json::to_value(store.runner_instances()?)?)),
            Agents => {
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
                Ok((200, store.agent_directory(router, assignment)?))
            }
            BoardView => Ok(match store.issue_board_view(query)? {
                Some(view) => (200, view),
                None => api_error(400, "invalid Issue board view parameters"),
            }),
            Issue(issue, I::TitleHistory) => {
                let Some(before) = page_cursor(query) else {
                    return Ok(api_error(400, "invalid Issue title history cursor"));
                };
                Ok(match store.issue_title_history(issue, before)? {
                    Some(history) => (200, serde_json::to_value(history)?),
                    None => api_error(404, "Issue not found"),
                })
            }
            Issue(issue, I::State) => {
                let issue = issue.to_owned();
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
                control_response(match store.transition_issue(&issue, &input)? {
                    store::control::ResultState::Found(()) => {
                        store::control::ResultState::Found(input)
                    }
                    store::control::ResultState::Conflict => store::control::ResultState::Conflict,
                    store::control::ResultState::Missing => store::control::ResultState::Missing,
                })
            }
            Issue(issue, I::Close) => {
                let issue = issue.to_owned();
                let Some(bytes) = request_bytes(request)? else {
                    return Ok(api_error(413, "request too large"));
                };
                let Ok(input) = serde_json::from_slice::<protocol::IssueUserClose>(&bytes) else {
                    return Ok(api_error(400, "expected attention_id"));
                };
                if !protocol::valid_id(&input.attention_id) {
                    return Ok(api_error(400, "a valid Attention ID is required"));
                }
                use protocol::IssueCloseAvailability::*;
                use store::issue_user_close::CloseResult;
                Ok(match store.user_close_issue(&issue, &input.attention_id)? {
                    CloseResult::Missing => api_error(404, "Issue not found"),
                    CloseResult::Recorded(receipt) => (200, serde_json::to_value(receipt)?),
                    CloseResult::Blocked(availability) => {
                        let error = match availability {
                            Closed => "Issue 已结案。",
                            Cancelled => "Issue 已取消。",
                            Running => "仍有工作正在运行，暂不能结案。",
                            Queued => "仍有待执行或正在停止的工作，暂不能结案。",
                            ReviewChanged => "当前评阅已变更，请查看最新评阅后再试。",
                            NotReviewing | Available { .. } => "当前没有已交付、等待你评阅的报告。",
                        };
                        (409, json!({ "error": error, "user_close": availability }))
                    }
                })
            }
            Issue(issue_id, I::Usage) => Ok(match store.issue_token_usage(issue_id)? {
                Some(usage) => (200, serde_json::to_value(usage)?),
                None => api_error(404, "Issue not found"),
            }),
            Issue(issue_id, I::Overview) => Ok(match store.issue_overview(issue_id)? {
                Some(issue) => {
                    let mut value = serde_json::to_value(issue)?;
                    value["schedules"] = json!(store.schedules(Some(issue_id))?);
                    value["feishu_group"] = store.issue_group_view(issue_id)?;
                    store.include_telegram_topic(issue_id, &mut value)?;
                    if query == "agent_roster=1" {
                        value["agent_roster"] = json!({
                            "runners": store.agent_preview_roster()?,
                            "router": router_agent_preview(router),
                        });
                    }
                    (200, value)
                }
                None => api_error(404, "Issue not found"),
            }),
            Issue(issue, I::Answer(attention)) => {
                let (issue, attention) = (issue.to_owned(), attention.to_owned());
                let Some(bytes) = request_bytes(request)? else {
                    return Ok(api_error(413, "Attention reply is too large"));
                };
                let Ok(input) = serde_json::from_slice::<protocol::AnswerIssueAttention>(&bytes)
                else {
                    return Ok(api_error(400, "expected operation_id and text"));
                };
                if !protocol::valid_id(&input.operation_id) || input.text.trim().is_empty() {
                    return Ok(api_error(
                        400,
                        "a valid operation ID and non-empty reply are required",
                    ));
                }
                use store::attention::IssueReply;
                Ok(
                    match store.answer_issue_attention(&issue, &attention, &input)? {
                        IssueReply::Recorded(receipt) => (200, serde_json::to_value(receipt)?),
                        IssueReply::NotFound => {
                            api_error(404, "ordinary Attention not found on this Issue")
                        }
                        IssueReply::Conflict(message) => api_error(409, message),
                    },
                )
            }
            Issue(issue, I::Replies) => {
                let Some(before) = page_cursor(query) else {
                    return Ok(api_error(400, "invalid Attention reply cursor"));
                };
                Ok(match store.issue_attention_history(issue, before)? {
                    Some(page) => (200, serde_json::to_value(page)?),
                    None => api_error(404, "Issue not found"),
                })
            }
            Approve(chat, attention) => {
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
                Ok(match store.approve_proposal(&chat, &attention, &input)? {
                    Approval::Recorded(decision) => (200, serde_json::to_value(decision)?),
                    Approval::NotFound => {
                        api_error(404, "structured proposal not found in this Chat")
                    }
                    Approval::ArchivedChat => archived_chat_error(),
                    Approval::Conflict => api_error(
                        409,
                        "proposal changed or is not available for approval; reload it before deciding",
                    ),
                })
            }
            Attentions(chat_id) => Ok((
                200,
                serde_json::to_value(store.attentions(chat_id, false)?)?,
            )),
            Notifications(chat_id) => {
                let Some(before) = page_cursor(query) else {
                    return Ok(api_error(400, "invalid notification cursor"));
                };
                Ok((
                    200,
                    serde_json::to_value(store.notifications(chat_id, before)?)?,
                ))
            }
            Board {
                chat: issue_chat,
                roots: roots_only,
            } => {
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
                    serde_json::to_value(store.issue_board(
                        issue_chat,
                        before.as_ref(),
                        roots_only,
                    )?)?,
                ));
            }
            Issue(issue_id, I::Assign { start }) => {
                let Some(bytes) = request_bytes(request)? else {
                    return Ok(api_error(413, "request too large"));
                };
                let Ok(input) = serde_json::from_slice::<protocol::AssignIssue>(&bytes) else {
                    return Ok(api_error(
                        400,
                        "Expected an operation ID and assignment changes",
                    ));
                };
                if !protocol::valid_id(&input.operation_id) || !input.change.valid() {
                    return Ok(api_error(
                        400,
                        "Specify a valid operation ID and an Agent, category, model, reasoning effort, or prompt",
                    ));
                }
                issue_assignment_response(store.assign_issue(
                    issue_id,
                    false,
                    &input.operation_id,
                    &input.change,
                    start,
                ))
            }
            Issue(issue_id, I::Admission { backlog }) => {
                let issue_id = issue_id.to_owned();
                let Some(bytes) = request_bytes(request)? else {
                    return Ok(api_error(413, "request too large"));
                };
                let input = if bytes.is_empty() {
                    protocol::IssueAdmission::default()
                } else if let Ok(input) = serde_json::from_slice::<protocol::IssueAdmission>(&bytes)
                {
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
                if !input.requirements.valid() || backlog && input.requirements.requested() {
                    return Ok(api_error(
                        400,
                        "model and reasoning_effort must be nonempty first-start requirements",
                    ));
                }
                if let Ok(explicit) = serde_json::from_slice::<protocol::AssignIssue>(&bytes)
                    && (explicit.change.agent_id.is_some() || explicit.change.category.is_some())
                {
                    if backlog
                        || !explicit.change.valid()
                        || !protocol::valid_id(&explicit.operation_id)
                        || explicit.change.prompt.is_some()
                        || explicit.change.start_now.is_some()
                    {
                        return Ok(api_error(400, "Invalid Agent or category for Issue start"));
                    }
                    return issue_assignment_response(store.assign_issue(
                        &issue_id,
                        false,
                        &explicit.operation_id,
                        &explicit.change,
                        true,
                    ));
                }
                let result = if backlog {
                    let Some(operation) = &input.operation_id else {
                        return Ok(api_error(400, "a valid operation ID is required"));
                    };
                    store.return_to_backlog(&issue_id, None, operation)?
                } else {
                    match store.start_issue(
                        &issue_id,
                        None,
                        input.operation_id.as_deref(),
                        &input.requirements,
                    ) {
                        Ok(store::control::ResultState::Conflict)
                            if input.requirements.requested() && input.operation_id.is_some() =>
                        {
                            let change = protocol::IssueAssignmentChange {
                                requirements: input.requirements,
                                ..Default::default()
                            };
                            return issue_assignment_response(store.assign_issue(
                                &issue_id,
                                false,
                                input.operation_id.as_deref().unwrap(),
                                &change,
                                true,
                            ));
                        }
                        Ok(result) => result,
                        Err(error) if error.is::<protocol::SelectionError>() => {
                            return Ok((
                                409,
                                json!(error.downcast_ref::<protocol::SelectionError>()),
                            ));
                        }
                        Err(error) => match error.downcast::<store::categories::Unavailable>() {
                            Ok(error) => return Ok(api_error(409, &error.0)),
                            Err(error) => return Err(error),
                        },
                    }
                };
                use store::control::ResultState;
                Ok(match result {
                    ResultState::Found(receipt) => (200, receipt),
                    ResultState::Missing => api_error(404, "Issue not found"),
                    ResultState::Conflict => api_error(
                        409,
                        "Issue admission conflict: verify its state, subtree stop receipts and operation ID",
                    ),
                })
            }
            Issue(issue_id, I::Detail) => {
                if query == "include=reports" {
                    return Ok(match store.issue_with_reports(issue_id)? {
                        Some(mut issue) => {
                            store.include_telegram_topic(issue_id, &mut issue)?;
                            (200, issue)
                        }
                        None => api_error(404, "issue not found"),
                    });
                }
                Ok(match store.issue(issue_id)? {
                    Some(issue) => {
                        let mut body = serde_json::to_value(issue)?;
                        store.include_telegram_topic(issue_id, &mut body)?;
                        (200, body)
                    }
                    None => api_error(404, "issue not found"),
                })
            }
            Attention(chat, attention) => Ok(match store.attention(chat, attention)? {
                Some(attention) => (200, serde_json::to_value(attention)?),
                None => api_error(404, "Attention not found in this Chat"),
            }),
            Issue(issue, I::Delivery(delivery)) => {
                if let routes::Delivery::Anchor(id) = delivery {
                    let snapshot = if query.is_empty() {
                        None
                    } else if let Some(version) = query
                        .strip_prefix("snapshot=")
                        .and_then(|value| value.parse::<i64>().ok())
                        .filter(|n| *n >= 0)
                    {
                        Some(version)
                    } else {
                        return Ok(api_error(400, "invalid message anchor snapshot"));
                    };
                    let id = id.replace("%3A", ":");
                    let resolved = store.issue_delivery_anchor(issue, &id)?;
                    let before = store.activity_anchor_cursor(
                        issue,
                        resolved.as_deref().unwrap_or(&id),
                        snapshot,
                    )?;
                    return Ok((200, json!({"message_id":resolved,"before":before})));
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
                let evidence = match delivery {
                    routes::Delivery::Cohort(seed, flush) => {
                        store.issue_delivery_batch(issue, seed, after, flush)?
                    }
                    routes::Delivery::Entry(entry) => {
                        store.issue_delivery_evidence(issue, entry, after)?
                    }
                    _ => None,
                };
                Ok(match evidence {
                    Some(evidence) => (200, serde_json::to_value(evidence)?),
                    None => api_error(404, "Issue delivery not found"),
                })
            }
            Messages {
                id,
                issue,
                write: false,
            } => {
                let activity = issue
                    && (query == "timeline=activity" || query.starts_with("timeline=activity&"));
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
                let (mut snapshot, mut since, mut after) = (None, None, None);
                let mut dialogue = false;
                let before = if activity {
                    let mut before = None;
                    for field in query.split('&').skip(1) {
                        let Some((key, value)) = field.split_once('=') else {
                            return Ok(api_error(400, "invalid activity cursor"));
                        };
                        let Some(value) = value.parse::<i64>().ok() else {
                            return Ok(api_error(400, "invalid activity cursor"));
                        };
                        match key {
                            "before" if before.is_none() && value != 0 && value != i64::MIN => {
                                before = Some(value)
                            }
                            "snapshot" if snapshot.is_none() && value >= 0 => {
                                snapshot = Some(value)
                            }
                            "since" if since.is_none() && value >= 0 => since = Some(value),
                            "after" if after.is_none() && value < 0 && value != i64::MIN => {
                                after = Some(value)
                            }
                            "dialogue" if !dialogue && value == 1 => dialogue = true,
                            _ => return Ok(api_error(400, "invalid activity cursor")),
                        }
                    }
                    if since.is_some() && (before.is_some() || snapshot.is_some()) {
                        None
                    } else if after.is_some()
                        && (since.is_some()
                            || snapshot.is_none()
                            || dialogue
                            || before.is_none_or(|value| value == i64::MAX))
                    {
                        None
                    } else {
                        Some(before.unwrap_or(i64::MAX))
                    }
                } else {
                    page_cursor(delivery_cursor.unwrap_or(query))
                };
                let Some(before) = before else {
                    return Ok(api_error(400, "invalid message cursor"));
                };
                if issue {
                    let page = if activity
                        && dialogue
                        && before == i64::MAX
                        && snapshot.is_none()
                        && since.is_none()
                    {
                        store.activity_dialogue_page(id)?
                    } else if let Some((after, snapshot)) = after.zip(snapshot) {
                        store.activity_gap_page(id, before, after, snapshot)?
                    } else if activity {
                        store.activity_page(id, before, snapshot, since)?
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
            Messages {
                id,
                issue,
                write: true,
            } => {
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
                if !message.attachment_ids.is_empty() && !issue && id != "main" {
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
                    Accepted::InvalidAttachment => Ok(api_error(
                        400,
                        if issue {
                            "Issue attachments must be available uploads for this discussion, up to 8 files and 32 MiB total. Reselect expired files before sending."
                        } else {
                            "Unknown or duplicate Chat attachment"
                        },
                    )),
                    Accepted::InvalidReply => Ok(api_error(
                        404,
                        "Quoted message not found in this conversation",
                    )),
                    Accepted::UnknownChat => Ok(unknown_chat_error()),
                    Accepted::ArchivedChat => Ok(archived_chat_error()),
                }
            }
            Admin => admin(store, request, &self.artifact_root, self.retention),
            Issue(_, I::MethodNotAllowed) | MethodNotAllowed => {
                Ok(api_error(405, "method not allowed"))
            }
            MissingUpload => Ok(api_error(404, "endpoint not found")),
        }
    }
}

fn admin(
    store: &mut Store,
    request: &mut Request,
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
        let (categories, capabilities) = store.selection_directory()?;
        return Ok((
            200,
            json!({"categories": categories, "capabilities": capabilities}),
        ));
    }
    if path == "/api/v1/agent-candidates" || path == "/api/v1/agent-candidates/with-requirements" {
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
            Err(error) if error.is::<protocol::SelectionError>() => {
                (400, json!(error.downcast_ref::<protocol::SelectionError>()))
            }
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
    if path == protocol::ARCHIVED_CHATS_PATH {
        if request.method() != &Method::Get {
            return Ok(api_error(405, "method not allowed"));
        }
        return Ok((200, json!({"chat_ids": store.archived_chats()?})));
    }
    Ok(api_error(404, "endpoint not found"))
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

fn issue_assignment_response(
    result: Result<store::control::ResultState<Value>>,
) -> Result<(u16, Value)> {
    use store::control::ResultState;
    Ok(match result {
        Ok(ResultState::Found(receipt)) => (200, receipt),
        Ok(ResultState::Missing) => api_error(404, "Issue not found"),
        Ok(ResultState::Conflict) => api_error(409, store::reassign::CONFLICT),
        Err(error) if error.is::<protocol::SelectionError>() => {
            (409, json!(error.downcast_ref::<protocol::SelectionError>()))
        }
        Err(error) => match error.downcast::<store::categories::Unavailable>() {
            Ok(error) => api_error(409, &error.0),
            Err(error) => return Err(error),
        },
    })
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
