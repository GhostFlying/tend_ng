mod feishu;
mod implementation_usage;
mod maintenance;
mod token_usage;

use anyhow::{Context, Result, bail, ensure};
use protocol::{
    ApiError, Attention, BackfillReportRevision, DEFAULT_LISTEN, FindPull, IssueMessagePage,
    LinkPull, MessagePage, NotificationPage, PullDiscovery, PullLinkReceipt, REPORT_REVISIONS_PATH,
    Receipt, SendMessage, TOKEN_ENV,
};
use std::{env, io, time::Duration};

const USAGE: &str = "Usage:\n  tend chat send <chat-id> <text> [operation-id] [--reply-to <message-id>] [--attachment <upload-id>]...\n  tend chat upload main <file> [upload-operation-id]\n  tend chat read <chat-id> [before]\n  tend chat channels main [delivery-id retry|received <provider-message-id>...]\n  tend chat list --archived\n  tend maintenance-suggestions --help\n  tend feishu-suggestions --help\n  tend attention list <chat-id>\n  tend attention read <chat-id> <attention-id>\n  tend attention approve <chat-id> <attention-id> <version> [--from-issue]\n  tend notification list <chat-id> [before]\n  tend issue create <prompt> [operation-id] [--title <title>] [--category <category>] [--repo <repo-id>]... [--model MODEL] [--reasoning-effort EFFORT] [--backlog] [--feishu-group] [--telegram-topic]\n  tend issue list\n  tend issue list --scope=all|--scope=roots [board-cursor]\n  tend issue list <chat-id> [board-cursor]\n  tend schedule list\n  tend issue schedules <issue-id|#number>\n  tend issue schedule-history <issue-id|#number> <schedule-id> [before]\n  tend issue read <issue-id|#number>\n  tend issue feishu-group <issue-id|#number> [create|bind <oc_chat_id>|stop [<oc_chat_id>]] [operation-id]\n  tend issue telegram-topic <issue-id|#number> [create|stop] [operation-id]\n  tend issue telegram-topic <issue-id|#number> reconcile progress <run-id> received <message-id|private-message-link>|absent [operation-id]\n  tend issue telegram-topic <issue-id|#number> reconcile part <delivery-id> <part> received <message-id|private-message-link>|retry [operation-id]\n  tend issue rename <issue-id|#number> <title> [operation-id]\n  tend issue title-history <issue-id|#number> [before]\n  tend report backfill <old-report-id> <new-report-id> [operation-id] [--old-message <message-id>] [--new-message <message-id>]\n  tend issue assign <issue-id|#number> [operation-id] [--agent AGENT] [--category CATEGORY] [--model MODEL] [--reasoning-effort EFFORT] [--prompt TEXT] [--no-start]\n  tend issue start <issue-id|#number> [operation-id] [--agent AGENT] [--category CATEGORY] [--model MODEL] [--reasoning-effort EFFORT]\n  tend issue backlog <issue-id|#number> [operation-id]\n  tend issue answer <issue-id|#number> <attention-id> <text> [operation-id]\n  tend issue attention-replies <issue-id|#number> [before]\n  tend issue reviews <issue-id|#number>\n  tend issue token-usage <issue-id|#number>\n  tend token-usage --help\n  tend issue close <issue-id|#number> <review-attention-id>\n  tend issue cancel <issue-id|#number> <reason> [operation-id]\n  tend issue reopen <issue-id|#number> <reason> [operation-id]\n  tend pr link <issue-id|#number> <url> [operation-id]\n  tend pr list <issue-id|#number>\n  tend pr watches <issue-id|#number>\n  tend pr require <message-id> <condition-json> [operation-id]\n  tend pr find <issue-id|#number> <task-id> [operation-id]\n  tend pr discoveries <issue-id|#number> [operation-id]\n  tend issue activity <issue-id|#number> [before]\n  tend issue messages <issue-id|#number> [before]\n  tend issue message <issue-id|#number> <text> [operation-id] [--reply-to <message-id>]\n  tend agent list\n  tend agent categories\n  tend agent implementation-usage --help\n  tend agent candidates <category> [requirements-json]\n  tend runner list\n  tend runner activity\n  tend runner replace <predecessor-id> <successor-id> [--predecessor-workspace-root <absolute-path>]\n  tend runner retire <runner-id>\n  tend runner retirement <runner-id>\n  tend server upgrade-check <target-protocol>\n  tend workspace reclaim <issue-id|#number> [operation-id]\n  tend workspace status <operation-id>\n  tend workspace preview <issue-id|#number>\n  tend workspace stats\n  tend task stop <task-id> [operation-id]\n  tend run steer <run-id> <text> [operation-id]\n  tend control read <operation-id>\n  tend control queue <operation-id>\n  tend run rollout <run-id>\n  tend artifact download <file-id>\n\nTEND_URL sets the Server address. TEND_TOKEN authenticates the request.";

fn main() -> Result<()> {
    let mut args: Vec<_> = env::args().skip(1).collect();
    if args == ["runner", "list"]
        || args == ["runner", "activity"]
        || args == ["agent", "list"]
        || args == ["agent", "categories"]
    {
        args.push("all".to_owned());
    }
    if args == ["schedule", "list"] {
        args.push("all".into());
    }
    if args == ["issue", "list"] {
        args.push("--scope=all".to_owned());
    }
    if args.is_empty() || args == ["--help"] {
        println!("{USAGE}");
        return Ok(());
    }
    if args
        .first()
        .is_some_and(|arg| arg == "maintenance-suggestions")
    {
        return maintenance::run(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "feishu-suggestions") {
        return feishu::run(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "token-usage") {
        return token_usage::run(&args[1..]);
    }
    if matches!(args.as_slice(), [namespace, command, ..]
        if namespace == "agent" && command == "implementation-usage")
    {
        return implementation_usage::run(&args[2..]);
    }
    let stats_args;
    let stats_requested = args == ["workspace", "stats"];
    let args = if stats_requested {
        stats_args = ["workspace".to_owned(), "stats".to_owned(), "180".to_owned()];
        &stats_args[..]
    } else {
        args.as_slice()
    };
    let [namespace, command, id, rest @ ..] = args else {
        bail!("{USAGE}");
    };
    if namespace == "issue" && command == "create" {
        if id == "--help" && rest.is_empty() {
            println!("{USAGE}");
            return Ok(());
        }
        return create_issue(id, rest);
    }
    let archived_chats = namespace == "chat" && command == "list" && id == "--archived";
    let issue_scope = namespace == "issue" && command == "list";
    let all_issues = issue_scope && id == "--scope=all";
    let root_issues = issue_scope && id == "--scope=roots";
    let issue_addressed = matches!(
        (namespace.as_str(), command.as_str()),
        (
            "issue",
            "read"
                | "schedules"
                | "schedule-history"
                | "rename"
                | "feishu-group"
                | "telegram-topic"
                | "title-history"
                | "assign"
                | "start"
                | "backlog"
                | "reviews"
                | "token-usage"
                | "activity"
                | "messages"
                | "message"
                | "close"
                | "cancel"
                | "reopen"
                | "answer"
                | "attention-replies"
        ) | ("pr", "link" | "list" | "watches" | "find" | "discoveries")
            | ("workspace", "reclaim" | "preview")
    );
    let id = match id.strip_prefix('#') {
        Some(digits) if issue_addressed && protocol::parse_issue_number(id).is_some() => digits,
        _ => id.as_str(),
    };
    ensure!(
        all_issues || root_issues || archived_chats || protocol::valid_id(id),
        "{USAGE}"
    );

    let base = env::var("TEND_URL").unwrap_or_else(|_| format!("http://{DEFAULT_LISTEN}"));
    let endpoint = match (namespace.as_str(), command.as_str()) {
        ("chat", "list") if archived_chats => protocol::ARCHIVED_CHATS_PATH.to_owned(),
        ("chat", "channels") if id == "main" => "/api/v1/chats/main/channels".to_owned(),
        ("chat", _) => protocol::messages_path(id),
        ("schedule", "list") if id == "all" => "/api/v1/schedules".into(),
        ("issue", "schedules") => format!("/api/v1/issues/{id}/schedules"),
        ("issue", "schedule-history") => {
            let [name, more @ ..] = rest else {
                bail!("{USAGE}")
            };
            ensure!(protocol::valid_id(name), "{USAGE}");
            let suffix = match more {
                [] => String::new(),
                [v] if v.parse::<i64>().is_ok_and(|n| n > 0) => format!("?before={v}"),
                _ => bail!("{USAGE}"),
            };
            format!("/api/v1/issues/{id}/schedules/{name}/history{suffix}")
        }
        ("issue", "rename") => protocol::issue_title_path(id),
        ("issue", "telegram-topic") => format!("/api/v1/issues/{id}/telegram-topic"),
        ("issue", "feishu-group") => format!("/api/v1/issues/{id}/feishu-group"),
        ("issue", "title-history") => protocol::issue_title_history_path(id),
        ("issue", "read") => format!("{}?include=reports", protocol::issue_path(id)),
        ("report", "backfill") => REPORT_REVISIONS_PATH.to_owned(),
        ("issue", "assign" | "start" | "backlog") => format!("/api/v1/issues/{id}/{command}"),
        ("issue", "reviews") => format!("/api/v1/issues/{id}/reviews"),
        ("issue", "token-usage") => format!("/api/v1/issues/{id}/token-usage"),
        ("issue", "list") if all_issues => protocol::ISSUE_BOARD_PATH.to_owned(),
        ("issue", "list") if root_issues => protocol::TOP_LEVEL_BOARD_PATH.to_owned(),
        ("issue", "list") => protocol::issue_board_path(id),
        ("pr", "require") => format!("/api/v1/messages/{id}/required-facts"),
        ("pr", "watches") => format!("/api/v1/issues/{id}/watches"),
        ("pr", "link" | "list") => protocol::issue_pulls_path(id),
        ("pr", "find" | "discoveries") => protocol::pull_discoveries_path(id),
        ("issue", "activity" | "messages" | "message") => protocol::issue_messages_path(id),
        ("issue", "attention-replies") => protocol::issue_attention_replies_path(id),
        ("issue", "answer") => {
            let Some(attention) = rest.first().filter(|value| protocol::valid_id(value)) else {
                bail!("a valid Attention ID is required");
            };
            protocol::answer_issue_attention_path(id, attention)
        }
        ("agent", "list") => "/api/v1/agents".to_owned(),
        ("agent", "categories") => protocol::AGENT_CATEGORIES_PATH.to_owned(),
        ("agent", "candidates") => "/api/v1/agent-candidates".to_owned(),
        ("runner", "list") => "/api/v1/runners".to_owned(),
        ("runner", "activity") => protocol::EXECUTION_HOSTS_PATH.to_owned(),
        ("runner", "replace" | "retire" | "retirement") => {
            format!("/api/v1/runners/{id}/{command}")
        }
        ("server", "upgrade-check") => format!("/api/v1/upgrade-check/{id}"),
        ("workspace", "reclaim") => format!("/api/v1/issues/{id}/reclaim"),
        ("workspace", "status") => format!("/api/v1/workspace-reclaims/{id}"),
        ("workspace", "preview") => format!("/api/v1/issues/{id}/workspace-retention"),
        ("workspace", "stats") if stats_requested => "/api/v1/workspace-retention/stats".to_owned(),
        ("task", "stop") => format!("/api/v1/tasks/{id}/stop"),
        ("run", "steer") => format!("/api/v1/runs/{id}/steer"),
        ("control", "read") => format!("/api/v1/controls/{id}"),
        ("control", "queue") => format!("/api/v1/controls/{id}/queue"),
        ("issue", "close") => protocol::issue_user_close_path(id),
        ("issue", "cancel" | "reopen") => format!("/api/v1/issues/{id}/state"),
        ("run", "rollout") => protocol::rollout_path(id),
        ("artifact", _) => protocol::artifact_path(id),
        ("attention", "read") => {
            let [attention] = rest else { bail!("{USAGE}") };
            ensure!(
                protocol::valid_id(attention),
                "a valid Attention ID is required"
            );
            format!("{}/{attention}", protocol::attentions_path(id))
        }
        ("attention", _) => protocol::attentions_path(id),
        ("notification", "list") => protocol::notifications_path(id),
        _ => bail!("{USAGE}"),
    };
    let path = format!("{}{}", base.trim_end_matches('/'), endpoint);
    let token = env::var(TOKEN_ENV).context("set TEND_TOKEN before calling Tend")?;
    ensure!(!token.is_empty(), "TEND_TOKEN is empty");
    let auth = format!("Bearer {token}");
    let http = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(5))
        .build();

    match (namespace.as_str(), command.as_str(), rest) {
        ("chat", "send", [text, arguments @ ..]) | ("issue", "message", [text, arguments @ ..]) => {
            let mut flags = arguments.iter().peekable();
            let operation_id = if flags.peek().is_some_and(|v| !v.starts_with("--")) {
                flags.next().unwrap().clone()
            } else {
                protocol::new_id()
            };
            ensure!(protocol::valid_id(&operation_id), "invalid operation ID");
            let mut reply_to = None;
            let mut attachment_ids = Vec::new();
            while let Some(flag) = flags.next() {
                let value = flags
                    .next()
                    .filter(|v| protocol::valid_id(v))
                    .context("option requires a valid ID")?
                    .clone();
                match flag.as_str() {
                    "--reply-to" if reply_to.is_none() => reply_to = Some(value),
                    "--attachment" if namespace == "chat" && id == "main" => {
                        attachment_ids.push(value)
                    }
                    _ => bail!("{USAGE}"),
                }
            }
            let request = SendMessage {
                attachment_ids,
                operation_id,
                text: text.clone(),
                reply_to,
            };
            let receipt: Receipt = send(&http, &path, &auth, &serde_json::to_value(&request)?)
                .and_then(|response| Ok(response.into_json()?))
                .with_context(|| format!("send operation {}", request.operation_id))?;
            println!("{}", serde_json::to_string(&receipt)?);
        }
        ("chat", "upload", [file] | [file, _]) if id == "main" => {
            let key = rest.get(1).cloned().unwrap_or_else(protocol::new_id);
            ensure!(
                protocol::valid_id(&key) && key.len() <= 120,
                "invalid upload operation ID"
            );
            let file = std::path::Path::new(file);
            let name = file
                .file_name()
                .and_then(|n| n.to_str())
                .context("a UTF-8 filename is required")?;
            let address = format!(
                "{}/api/v1/chats/main/uploads/{key}",
                base.trim_end_matches('/')
            );
            let original = std::fs::File::open(file)?;
            let result = checked(
                http.put(&address)
                    .query("name", name)
                    .set("Authorization", &auth)
                    .set("Content-Length", &original.metadata()?.len().to_string())
                    .send(original),
            )?;
            println!("{}", result.into_string()?);
        }
        ("chat", "channels", []) if id == "main" => {
            println!(
                "{}",
                checked(http.get(&path).set("Authorization", &auth).call())?.into_string()?
            );
        }
        ("chat", "channels", [seq, command, args @ ..]) if id == "main" => {
            let seq: i64 = seq.parse().context("invalid delivery ID")?;
            let action = match (command.as_str(), args) {
                ("retry", []) => serde_json::json!({"action":"retry"}),
                ("received", [provider]) => {
                    serde_json::json!({"action":"received","provider_id":provider})
                }
                ("received", providers) if providers.len() > 1 => {
                    serde_json::json!({"action":"received_album","provider_ids":providers})
                }
                _ => bail!("{USAGE}"),
            };
            println!(
                "{}",
                send(&http, &format!("{path}/deliveries/{seq}"), &auth, &action)?.into_string()?
            );
        }
        ("chat", "read", [] | [_])
        | (
            "issue",
            "activity" | "messages" | "list" | "attention-replies" | "title-history",
            [] | [_],
        )
        | ("notification", "list", [] | [_]) => {
            let mut request = http.get(&path).set("Authorization", &auth);
            if command == "activity" {
                request = request.query("timeline", "activity");
            }
            if let Some(before) = rest.first() {
                if command == "activity"
                    && let Some((before, snapshot)) = before.split_once('@')
                {
                    request = request
                        .query("before", &before.parse::<i64>()?.to_string())
                        .query("snapshot", &snapshot.parse::<i64>()?.to_string());
                } else if issue_scope {
                    // Also pass through legacy numeric cursors when talking to an older Server.
                    ensure!(
                        protocol::IssueBoardCursor::decode(before).is_some()
                            || before.parse::<i64>().is_ok_and(|value| value > 0),
                        "invalid Issue board cursor"
                    );
                    request = request.query("before", before);
                } else {
                    request = request.query("before", &before.parse::<i64>()?.to_string());
                }
            }
            let response = checked(request.call())?;
            let page = match command.as_str() {
                "messages" | "activity" => {
                    serde_json::to_string(&response.into_json::<IssueMessagePage>()?)?
                }
                "title-history" => {
                    serde_json::to_string(&response.into_json::<protocol::IssueTitleHistory>()?)?
                }
                "attention-replies" => serde_json::to_string(
                    &response.into_json::<protocol::IssueAttentionReplyPage>()?,
                )?,
                "list" if namespace == "issue" => {
                    // Preserve the Server's page shape across a client-only upgrade.
                    serde_json::to_string(&response.into_json::<serde_json::Value>()?)?
                }
                "list" => serde_json::to_string(&response.into_json::<NotificationPage>()?)?,
                _ => serde_json::to_string(&response.into_json::<MessagePage>()?)?,
            };
            println!("{page}");
        }
        ("chat", "list", []) if archived_chats => {
            let response = checked(http.get(&path).set("Authorization", &auth).call())?;
            io::copy(&mut response.into_reader(), &mut io::stdout().lock())?;
            println!();
        }
        ("agent" | "runner", "list", [])
        | ("agent", "categories", [])
        | ("runner", "activity" | "retirement", [])
        | ("server", "upgrade-check", [])
        | ("workspace", "status" | "preview" | "stats", []) => {
            let response = checked(http.get(&path).set("Authorization", &auth).call())?;
            io::copy(&mut response.into_reader(), &mut io::stdout().lock())?;
        }
        ("runner", "replace", [successor, arguments @ ..]) => {
            ensure!(protocol::valid_id(successor), "invalid successor Runner ID");
            let predecessor_workspace_root = match arguments {
                [] => None,
                [flag, path]
                    if flag == "--predecessor-workspace-root"
                        && std::path::Path::new(path).is_absolute() =>
                {
                    Some(path.clone())
                }
                _ => bail!(
                    "usage: tend runner replace <predecessor-id> <successor-id> [--predecessor-workspace-root <absolute-path>]"
                ),
            };
            let response = send(
                &http,
                &path,
                &auth,
                &serde_json::to_value(protocol::ReplaceRunner {
                    successor: successor.clone(),
                    predecessor_workspace_root,
                })?,
            )?;
            io::copy(&mut response.into_reader(), &mut io::stdout().lock())?;
        }
        ("runner", "retire", []) => {
            let response = send(&http, &path, &auth, &serde_json::Value::Null)?;
            io::copy(&mut response.into_reader(), &mut io::stdout().lock())?;
        }
        ("task", "stop", [] | [_]) | ("workspace", "reclaim", [] | [_]) => {
            let id = rest.first().cloned().unwrap_or_else(protocol::new_id);
            ensure!(protocol::valid_id(&id), "invalid operation ID");
            let body = serde_json::json!({"operation_id": id});
            let response = send(&http, &path, &auth, &body)
                .with_context(|| format!("control operation {id}"))?;
            io::copy(&mut response.into_reader(), &mut io::stdout().lock())?;
        }
        ("run", "steer", [text, operation @ ..])
        | ("issue", "cancel" | "reopen", [text, operation @ ..])
            if operation.len() <= 1 =>
        {
            let id = operation.first().cloned().unwrap_or_else(protocol::new_id);
            ensure!(protocol::valid_id(&id), "invalid operation ID");
            let body = if command == "steer" {
                serde_json::json!({"operation_id": id, "text": text})
            } else {
                let state = if command == "reopen" {
                    "open"
                } else {
                    "cancelled"
                };
                serde_json::json!({"operation_id": id, "reason": text, "state": state})
            };
            let response = send(&http, &path, &auth, &body)
                .with_context(|| format!("control operation {id}"))?;
            io::copy(&mut response.into_reader(), &mut io::stdout().lock())?;
        }
        ("control", "read" | "queue", []) => {
            let response = if command == "read" {
                checked(http.get(&path).set("Authorization", &auth).call())?
            } else {
                send(&http, &path, &auth, &serde_json::Value::Null)?
            };
            io::copy(&mut response.into_reader(), &mut io::stdout().lock())?;
        }
        ("pr", "link", [url, operation @ ..]) if operation.len() <= 1 => {
            let operation_id = operation.first().cloned().unwrap_or_else(protocol::new_id);
            ensure!(protocol::valid_id(&operation_id), "invalid operation ID");
            let request = LinkPull {
                operation_id,
                url: url.clone(),
            };
            let receipt: PullLinkReceipt =
                send(&http, &path, &auth, &serde_json::to_value(&request)?)
                    .and_then(|response| Ok(response.into_json()?))
                    .with_context(|| format!("link operation {}", request.operation_id))?;
            println!("{}", serde_json::to_string(&receipt)?);
        }
        ("pr", "find", [task_id, operation @ ..]) if operation.len() <= 1 => {
            let operation_id = operation.first().cloned().unwrap_or_else(protocol::new_id);
            ensure!(
                protocol::valid_id(task_id) && protocol::valid_id(&operation_id),
                "invalid Task or operation ID"
            );
            let request = FindPull {
                operation_id,
                task_id: task_id.clone(),
            };
            let receipt: FindPull = send(&http, &path, &auth, &serde_json::to_value(&request)?)
                .and_then(|response| Ok(response.into_json()?))
                .with_context(|| format!("discover operation {}", request.operation_id))?;
            println!("{}", serde_json::to_string(&receipt)?);
        }
        ("pr", "discoveries", [] | [_]) => {
            let mut request = http.get(&path).set("Authorization", &auth);
            if let Some(operation) = rest.first() {
                ensure!(protocol::valid_id(operation), "invalid operation ID");
                request = request.query("operation", operation);
            }
            let jobs: Vec<PullDiscovery> = checked(request.call())?.into_json()?;
            println!("{}", serde_json::to_string(&jobs)?);
        }
        ("pr", "require", [condition] | [condition, _]) => {
            let operation_id = rest.get(1).cloned().unwrap_or_else(protocol::new_id);
            ensure!(protocol::valid_id(&operation_id), "invalid operation ID");
            let mut condition: protocol::ExternalCondition = serde_json::from_str(condition)?;
            ensure!(condition.normalize(), "invalid GitHub condition");
            let request = protocol::RequireExternal {
                operation_id,
                condition,
            };
            let mut response =
                send(&http, &path, &auth, &serde_json::to_value(&request)?)?.into_reader();
            io::copy(&mut response, &mut io::stdout().lock())?;
        }
        ("agent", "candidates", [] | [_]) => {
            let mut requirements = rest
                .first()
                .map(|value| serde_json::from_str::<serde_json::Value>(value))
                .transpose()?
                .unwrap_or_else(|| serde_json::json!({}));
            ensure!(
                requirements.is_object(),
                "requirements must be a JSON object"
            );
            let path = if ["model", "reasoning_effort", "agent_id"]
                .iter()
                .any(|key| requirements.get(key).is_some())
            {
                format!("{path}/with-requirements")
            } else {
                path
            };
            requirements["category"] = serde_json::json!(id);
            let mut response = send(&http, &path, &auth, &requirements)?.into_reader();
            io::copy(&mut response, &mut io::stdout().lock())?;
        }
        ("pr", "list", []) => {
            // Keep both legacy and provider-aware Server responses lossless.
            let links: serde_json::Value =
                checked(http.get(&path).set("Authorization", &auth).call())?.into_json()?;
            println!("{links}");
        }
        ("schedule", "list", [])
        | ("issue", "schedules", [])
        | ("issue", "schedule-history", _)
        | ("pr", "watches", [])
        | ("issue", "reviews" | "token-usage" | "feishu-group" | "telegram-topic", []) => {
            let response = checked(http.get(&path).set("Authorization", &auth).call())?;
            io::copy(&mut response.into_reader(), &mut io::stdout().lock())?;
        }
        ("issue", "read", []) => {
            let response = checked(http.get(&path).set("Authorization", &auth).call())?;
            io::copy(&mut response.into_reader(), &mut io::stdout().lock())?;
            println!();
        }
        ("issue", "close", [attention_id]) => {
            ensure!(
                protocol::valid_id(attention_id),
                "invalid review Attention ID"
            );
            let body = serde_json::to_value(protocol::IssueUserClose {
                attention_id: attention_id.clone(),
            })?;
            let receipt: protocol::IssueUserCloseReceipt =
                send(&http, &path, &auth, &body)?.into_json()?;
            println!("{}", serde_json::to_string(&receipt)?);
        }
        ("issue", "answer", [_, text] | [_, text, _]) => {
            let operation_id = rest.get(2).cloned().unwrap_or_else(protocol::new_id);
            ensure!(protocol::valid_id(&operation_id), "invalid operation ID");
            ensure!(!text.trim().is_empty(), "reply must not be empty");
            let body = serde_json::to_value(protocol::AnswerIssueAttention {
                operation_id: operation_id.clone(),
                text: text.clone(),
            })?;
            let response = send(&http, &path, &auth, &body)
                .with_context(|| format!("Attention reply operation {operation_id}"))?;
            io::copy(&mut response.into_reader(), &mut io::stdout().lock())?;
            println!();
        }
        ("report", "backfill", [new, arguments @ ..]) => {
            let (operation, flags) = match arguments {
                [operation, flags @ ..] if !operation.starts_with("--") => {
                    (operation.clone(), flags)
                }
                _ => (protocol::new_id(), arguments),
            };
            ensure!(protocol::valid_id(new), "invalid new report ID");
            ensure!(protocol::valid_id(&operation), "invalid operation ID");
            let mut input = BackfillReportRevision {
                operation_id: operation,
                old_report_id: id.to_owned(),
                new_report_id: new.clone(),
                old_message_id: None,
                new_message_id: None,
            };
            let mut flags = flags;
            while let [flag, message, rest @ ..] = flags {
                ensure!(protocol::valid_id(message), "invalid message ID");
                let value = match flag.as_str() {
                    "--old-message" => &mut input.old_message_id,
                    "--new-message" => &mut input.new_message_id,
                    _ => bail!("{USAGE}"),
                };
                ensure!(value.is_none(), "duplicate {flag}");
                *value = Some(message.clone());
                flags = rest;
            }
            ensure!(flags.is_empty(), "{USAGE}");
            let receipt: protocol::ReportRevisionReceipt =
                send(&http, &path, &auth, &serde_json::to_value(&input)?)
                    .with_context(|| format!("backfill operation {}", input.operation_id))?
                    .into_json()?;
            println!("{}", serde_json::to_string(&receipt)?);
        }
        ("issue", "telegram-topic", [action, operation @ ..])
            if operation.len() <= 1 && matches!(action.as_str(), "create" | "stop") =>
        {
            let operation_id = operation.first().cloned().unwrap_or_else(protocol::new_id);
            let receipt: serde_json::Value = send(
                &http,
                &path,
                &auth,
                &serde_json::json!({"operation_id":operation_id,"action":action}),
            )?
            .into_json()?;
            println!("{receipt}");
        }
        ("issue", "telegram-topic", [action, target, args @ ..]) if action == "reconcile" => {
            let (mut resolution, absence_verb, verdict) = match (target.as_str(), args) {
                ("progress", [run_id, rest @ ..]) if protocol::valid_id(run_id) => (
                    serde_json::json!({"kind":"progress","run_id":run_id}),
                    "absent",
                    rest,
                ),
                ("part", [delivery_id, part, rest @ ..]) => (
                    serde_json::json!({
                        "kind":"part","delivery_id":delivery_id.parse::<i64>()?,"part":part.parse::<u32>()?
                    }),
                    "retry",
                    rest,
                ),
                _ => bail!("{USAGE}"),
            };
            let (observation, operation) = match verdict {
                [verb, message, rest @ ..] if verb == "received" && rest.len() <= 1 => {
                    let evidence = if message.starts_with("https://t.me/c/") {
                        serde_json::json!({"outcome":"received_link","message_link":message})
                    } else {
                        let id: i64 = message.parse()?;
                        ensure!(id > 0, "invalid Telegram message ID");
                        serde_json::json!({"outcome":"received","provider_id":id})
                    };
                    (evidence, rest)
                }
                [verb, rest @ ..] if verb == absence_verb && rest.len() <= 1 => {
                    (serde_json::json!({"outcome":"not_received"}), rest)
                }
                _ => bail!("{USAGE}"),
            };
            resolution["observation"] = observation;
            let operation_id = operation.first().cloned().unwrap_or_else(protocol::new_id);
            let receipt: serde_json::Value = send(
                &http,
                &path,
                &auth,
                &serde_json::json!({"operation_id":operation_id,"action":action,"resolution":resolution}),
            )?
            .into_json()?;
            println!("{receipt}");
        }
        ("issue", "feishu-group", args) => {
            let input = feishu::issue_group_change(args)?;
            let receipt: serde_json::Value =
                send(&http, &path, &auth, &serde_json::to_value(&input)?)
                    .with_context(|| {
                        format!("Issue Feishu group operation {}", input.operation_id)
                    })?
                    .into_json()?;
            println!("{receipt}");
        }
        ("issue", "rename", [title, operation @ ..]) if operation.len() <= 1 => {
            let operation_id = operation.first().cloned().unwrap_or_else(protocol::new_id);
            ensure!(protocol::valid_id(&operation_id), "invalid operation ID");
            let input = protocol::RenameIssue {
                operation_id,
                title: title.clone(),
            };
            let receipt: protocol::IssueTitleChange =
                send(&http, &path, &auth, &serde_json::to_value(&input)?)
                    .with_context(|| format!("Issue rename operation {}", input.operation_id))?
                    .into_json()?;
            println!("{}", serde_json::to_string(&receipt)?);
        }
        ("issue", "assign" | "start" | "backlog", options) => {
            let mut operation = None;
            let mut change = protocol::IssueAssignmentChange::default();
            let mut args = options.iter();
            while let Some(arg) = args.next() {
                let field = match arg.as_str() {
                    "--agent" if command != "backlog" => &mut change.agent_id,
                    "--category" if command != "backlog" => &mut change.category,
                    "--model" if command != "backlog" => &mut change.requirements.model,
                    "--reasoning-effort" if command != "backlog" => {
                        &mut change.requirements.reasoning_effort
                    }
                    "--prompt" if command == "assign" => &mut change.prompt,
                    "--no-start" if command == "assign" && change.start_now.is_none() => {
                        change.start_now = Some(false);
                        continue;
                    }
                    id if !id.starts_with("--") && operation.is_none() => {
                        operation = Some(id.to_owned());
                        continue;
                    }
                    _ => bail!("{USAGE}"),
                };
                ensure!(field.is_none(), "{arg} can only be specified once");
                *field = Some(
                    args.next()
                        .with_context(|| format!("{arg} requires a value"))?
                        .clone(),
                );
            }
            let id = operation.unwrap_or_else(protocol::new_id);
            ensure!(protocol::valid_id(&id), "invalid operation ID");
            let extended =
                command == "assign" || change.agent_id.is_some() || change.category.is_some();
            let path = if command == "start" && extended {
                format!("{path}-with-assignment")
            } else if command == "start" && change.requirements.requested() {
                format!("{path}-with-requirements")
            } else {
                path
            };
            let body = if extended {
                ensure!(
                    change.valid(),
                    "specify a valid Agent, category, model, reasoning effort, or prompt"
                );
                serde_json::to_value(protocol::AssignIssue {
                    operation_id: id.clone(),
                    change,
                })?
            } else {
                ensure!(
                    change.requirements.valid(),
                    "invalid model or reasoning effort"
                );
                serde_json::to_value(protocol::IssueAdmission {
                    operation_id: Some(id.clone()),
                    requirements: change.requirements,
                })?
            };
            let receipt: serde_json::Value = send(&http, &path, &auth, &body)
                .with_context(|| format!("Issue admission operation {id}"))?
                .into_json()?;
            println!("{}", serde_json::to_string(&receipt)?);
        }
        ("artifact", "download", []) | ("run", "rollout", []) => {
            let response = checked(http.get(&path).set("Authorization", &auth).call())?;
            io::copy(&mut response.into_reader(), &mut io::stdout().lock())?;
        }
        ("attention", "approve", [attention_id, version, options @ ..]) => {
            let from_issue = match options {
                [] => false,
                [flag] if flag == "--from-issue" => true,
                _ => bail!("{USAGE}"),
            };
            ensure!(protocol::valid_id(attention_id), "invalid Attention ID");
            let version = version
                .strip_prefix('v')
                .unwrap_or(version)
                .parse::<u32>()?;
            ensure!(version > 0, "invalid proposal version");
            let path = format!(
                "{}{}",
                base.trim_end_matches('/'),
                protocol::approve_proposal_path(id, attention_id)
            );
            let response = send(
                &http,
                &path,
                &auth,
                &serde_json::to_value(protocol::ApproveProposal {
                    version,
                    from_issue,
                })?,
            )?;
            io::copy(&mut response.into_reader(), &mut io::stdout().lock())?;
        }
        ("attention", "read", [_]) => {
            let attention: Attention =
                checked(http.get(&path).set("Authorization", &auth).call())?.into_json()?;
            println!("{}", serde_json::to_string(&attention)?);
        }
        ("attention", "list", []) => {
            let attentions: Vec<Attention> =
                checked(http.get(&path).set("Authorization", &auth).call())?.into_json()?;
            println!("{}", serde_json::to_string(&attentions)?);
        }
        _ => bail!("{USAGE}"),
    }

    Ok(())
}

fn create_issue(prompt: &str, args: &[String]) -> Result<()> {
    let mut flags = args.iter().peekable();
    let operation_id = if flags.peek().is_some_and(|arg| !arg.starts_with("--")) {
        flags.next().unwrap().clone()
    } else {
        protocol::new_id()
    };
    ensure!(protocol::valid_id(&operation_id), "invalid operation ID");
    let mut request = protocol::CreateIssue {
        operation_id,
        prompt: prompt.into(),
        title: None,
        category: None,
        repo_ids: Vec::new(),
        record_only: false,
        create_feishu_group: false,
        requirements: Default::default(),
        create_telegram_topic: false,
    };
    while let Some(flag) = flags.next() {
        match flag.as_str() {
            "--model" if request.requirements.model.is_none() => {
                request.requirements.model =
                    Some(flags.next().context("--model requires a value")?.clone());
            }
            "--reasoning-effort" if request.requirements.reasoning_effort.is_none() => {
                request.requirements.reasoning_effort = Some(
                    flags
                        .next()
                        .context("--reasoning-effort requires a value")?
                        .clone(),
                );
            }
            "--backlog" if !request.record_only => request.record_only = true,
            "--telegram-topic" if !request.create_telegram_topic => {
                request.create_telegram_topic = true
            }
            "--feishu-group" if !request.create_feishu_group => request.create_feishu_group = true,
            "--title" if request.title.is_none() => {
                request.title = Some(flags.next().context("--title requires a value")?.clone());
            }
            "--category" if request.category.is_none() => {
                request.category =
                    Some(flags.next().context("--category requires a value")?.clone());
            }
            "--repo" => request
                .repo_ids
                .push(flags.next().context("--repo requires a value")?.clone()),
            _ => bail!("{USAGE}"),
        }
    }
    let base = env::var("TEND_URL").unwrap_or_else(|_| format!("http://{DEFAULT_LISTEN}"));
    let token = env::var(TOKEN_ENV).context("set TEND_TOKEN before calling Tend")?;
    ensure!(!token.is_empty(), "TEND_TOKEN is empty");
    let http = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(5))
        .build();
    let receipt: protocol::CreateIssueReceipt = send(
        &http,
        &format!(
            "{}{}",
            base.trim_end_matches('/'),
            if request.requirements.requested() { protocol::CREATE_ISSUE_WITH_REQUIREMENTS_PATH } else { protocol::CREATE_ISSUE_PATH }
        ),
        &format!("Bearer {token}"),
        &serde_json::to_value(&request)?,
    )
    .with_context(|| format!("create Issue operation {}", request.operation_id))?
    .into_json()
    .with_context(|| {
        format!(
            "could not read the Issue creation receipt for operation {}. Replay tend issue create with the same prompt and options, passing {} as the operation ID after the prompt",
            request.operation_id, request.operation_id,
        )
    })?;
    println!("{}", serde_json::to_string(&receipt)?);
    Ok(())
}

fn send(
    http: &ureq::Agent,
    path: &str,
    auth: &str,
    body: &serde_json::Value,
) -> Result<ureq::Response> {
    let post = || {
        http.post(path)
            .set("Authorization", auth)
            .set("X-Tend-Chat-Client", "cli")
            .send_json(body)
    };
    checked(match post() {
        Err(ureq::Error::Transport(_)) => post(),
        result => result,
    })
}

fn checked(result: Result<ureq::Response, ureq::Error>) -> Result<ureq::Response> {
    match result {
        Ok(response) => Ok(response),
        Err(ureq::Error::Status(status, response)) => {
            let message = response
                .into_json::<ApiError>()
                .map(|error| error.error)
                .unwrap_or_else(|_| "request failed".to_owned());
            bail!("Server returned HTTP {status}: {message}");
        }
        Err(error) => Err(error.into()),
    }
}
