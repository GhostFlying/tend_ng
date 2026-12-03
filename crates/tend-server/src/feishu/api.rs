use super::{RuleGate, lock_rules};
use crate::{
    api_error, json_response, request_bytes,
    store::{Store, discussion::Change},
};
use anyhow::Result;
use protocol::{
    FEISHU_SUGGESTIONS_PATH, FeishuChatIgnoreRequest, FeishuDiscussionRequest,
    FeishuHandoffRequest, FeishuIgnoreRequest, valid_feishu_chat_id, valid_id,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::mpsc::{self, SyncSender, TrySendError},
    thread,
};
use tiny_http::{Method, Request};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoveTodo {
    revision: i64,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Mute {
    duration: String,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    member_threshold: i64,
}

type Reply = (u16, Value);

pub fn serve(
    db: &Path,
    owner: Option<String>,
    assessor: Option<String>,
    scan: Option<SyncSender<()>>,
    gate: RuleGate,
) -> Result<SyncSender<Request>> {
    let (tx, rx) = mpsc::sync_channel::<Request>(16);
    let mut store = Store::open(db)?;
    store.enable_foreground_writes()?;
    thread::spawn(move || {
        for mut request in rx {
            let (status, body) = handle(
                &mut store,
                owner.as_deref(),
                assessor.as_deref(),
                scan.as_ref(),
                &gate,
                &mut request,
            )
            .unwrap_or_else(|_| {
                eprintln!("Feishu suggestions API failed");
                api_error(500, "Feishu suggestions could not process the request")
            });
            if let Ok(response) = json_response(status, &body) {
                let _ = request.respond(response);
            }
        }
    });
    Ok(tx)
}

fn handle(
    store: &mut Store,
    owner: Option<&str>,
    agent: Option<&str>,
    scan: Option<&SyncSender<()>>,
    gate: &RuleGate,
    request: &mut Request,
) -> Result<Reply> {
    let (path, query) = request.url().split_once('?').unwrap_or((request.url(), ""));
    let query: std::collections::HashMap<_, _> = url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect();
    let method = request.method().clone();
    let rest = path
        .strip_prefix(FEISHU_SUGGESTIONS_PATH)
        .unwrap_or_default()
        .to_owned();
    let limit = match query.get("limit") {
        None => 50,
        Some(limit) => match limit.parse::<usize>() {
            Ok(n @ 1..=100) => n,
            _ => return Ok(api_error(400, "Invalid board page size")),
        },
    };
    if (rest == "/boards" || rest.is_empty()) && method == Method::Get {
        let before = if let Some(raw) = query.get("before") {
            let mut values = raw.splitn(3, ':');
            let (Some(priority @ 0..=2), Some(at), Some(chat)) = (
                values.next().and_then(|s| s.parse::<i64>().ok()),
                values.next().and_then(|s| s.parse::<i64>().ok()),
                values.next().filter(|s| valid_feishu_chat_id(s)),
            ) else {
                return Ok(api_error(400, "Invalid board page cursor"));
            };
            Some((priority, at, chat))
        } else {
            None
        };
        let mut body = match owner {
            Some(owner) => store.board_list(
                query.get("view").is_none_or(|v| v != "all"),
                owner,
                before,
                limit,
            )?,
            None => json!({"boards":[],"next_before":null}),
        };
        body["member_threshold"] = json!(owner.map(|o| store.member_threshold(o)).transpose()?);
        body["scan"] = store.feishu_status(owner)?;
        body["ignored_chats"] = match owner {
            Some(owner) => json!(store.feishu_ignored_chats(owner)?),
            None => json!([]),
        };
        body["assessor"] = agent.map_or(
            Value::Null,
            |id| json!({"id":id,"category":super::agent::category()}),
        );
        return Ok((200, body));
    }
    if rest == "/sync" && method == Method::Post {
        let Some(scan) = scan else {
            return Ok(api_error(409, "Feishu scanning is not configured"));
        };
        return Ok(match scan.try_send(()) {
            Ok(()) | Err(TrySendError::Full(())) => (202, json!({"requested":true})),
            Err(TrySendError::Disconnected(())) => api_error(503, "Feishu scanner is unavailable"),
        });
    }
    let Some(owner) = owner else {
        return Ok(api_error(404, "Feishu suggestions are not configured"));
    };
    let parts: Vec<_> = rest.trim_start_matches('/').split('/').collect();
    if let ["boards", group, "items", item, "todos", todo, "handoff"] = parts.as_slice() {
        if !valid_feishu_chat_id(group) || !valid_id(item) || !valid_id(todo) {
            return Ok(invalid());
        }
        return Ok(match method {
            Method::Get => {
                let Some(revision) = query
                    .get("revision")
                    .and_then(|n| n.parse::<i64>().ok())
                    .filter(|n| *n > 0)
                else {
                    return Ok(invalid());
                };
                change(
                    store.board_todo_preview(owner, group, item, revision, todo)?,
                    |row| row,
                )
            }
            Method::Post => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Delivery {
                    revision: i64,
                    mode: String,
                }
                let req = match input::<Delivery>(request)? {
                    Ok(req) if req.revision > 0 && matches!(req.mode.as_str(), "work" | "sync") => {
                        req
                    }
                    Ok(_) => return Ok(invalid()),
                    Err(reply) => return Ok(reply),
                };
                change(
                    store.deliver_board_todo(owner, group, item, req.revision, todo, &req.mode)?,
                    |row| json!(row),
                )
            }
            _ => api_error(405, "Use GET or POST"),
        });
    }
    if let ["handoff-inputs", message] = parts.as_slice() {
        if !valid_id(message) {
            return Ok(invalid());
        }
        return Ok(match method {
            Method::Get => store.board_router_input(message, Some(owner))?.map_or_else(
                || api_error(404, "Board handoff input not found"),
                |row| (200, json!(row)),
            ),
            Method::Post => {
                let req = match input::<protocol::FeishuRouterRetry>(request)? {
                    Ok(req) if req.input_seq > 0 && req.generation > 0 => req,
                    Ok(_) => return Ok(invalid()),
                    Err(reply) => return Ok(reply),
                };
                match store.retry_board_router_input(
                    owner,
                    message,
                    req.input_seq,
                    req.generation,
                )? {
                    Change::Conflict => api_error(
                        409,
                        "Input identity, state or failure generation does not permit retry",
                    ),
                    other => change(other, |row| json!(row)),
                }
            }
            _ => api_error(405, "Use GET or POST"),
        });
    }
    if let [
        "boards",
        group,
        "items",
        item,
        action @ ("handoff" | "discussions"),
    ] = parts.as_slice()
    {
        if !valid_feishu_chat_id(group) || !valid_id(item) {
            return Ok(api_error(400, "Invalid group or board item identifier"));
        }
        return match (*action, method) {
            ("discussions", Method::Post) => {
                let req = match input::<FeishuDiscussionRequest>(request)? {
                    Ok(req) => req,
                    Err(reply) => return Ok(reply),
                };
                if req.revision <= 0 || req.chat_id.as_deref().is_some_and(|id| !valid_id(id)) {
                    return Ok(invalid());
                }
                Ok(change(
                    store.board_discuss(
                        owner,
                        group,
                        item,
                        req.revision,
                        req.chat_id.as_deref(),
                    )?,
                    |chat| json!({"chat_id":chat}),
                ))
            }
            ("handoff", Method::Post) => {
                let req = match input::<FeishuHandoffRequest>(request)? {
                    Ok(req) => req,
                    Err(reply) => return Ok(reply),
                };
                if req.revision <= 0 || req.retry_generation.is_some_and(|n| n <= 0) {
                    return Ok(invalid());
                }
                Ok(change(
                    store.board_handoff(owner, group, item, req.revision, req.retry_generation)?,
                    |receipt| json!(receipt),
                ))
            }
            ("handoff", Method::Get) => {
                let Some(revision) = query
                    .get("revision")
                    .and_then(|n| n.parse::<i64>().ok())
                    .filter(|n| *n > 0)
                else {
                    return Ok(invalid());
                };
                Ok((
                    200,
                    json!(store.board_handoff_receipt(owner, group, item, revision)?),
                ))
            }
            _ => Ok(api_error(405, "Method not allowed")),
        };
    }
    if rest == "/ignored-chats" {
        return match method {
            Method::Get => Ok((
                200,
                json!({"ignored_chats":store.feishu_ignored_chats(owner)?}),
            )),
            Method::Post => {
                let input = match input::<FeishuChatIgnoreRequest>(request)? {
                    Ok(input) => input,
                    Err(reply) => return Ok(reply),
                };
                if !valid_feishu_chat_id(&input.chat_id) {
                    return Ok(api_error(400, "A stable Feishu oc_ chat ID is required"));
                }
                {
                    let _guard = lock_rules(gate)?;
                    store.set_feishu_chat_ignored(owner, &input.chat_id, input.ignored)?;
                }
                Ok((
                    200,
                    json!({"chat_id":input.chat_id,"ignored":input.ignored}),
                ))
            }
            _ => Ok(api_error(405, "Method not allowed")),
        };
    }
    let before = query.get("before").map(String::as_str);
    if before.is_some_and(|id| Store::board_item_cursor(id).is_none()) {
        return Ok(api_error(400, "Invalid item page cursor"));
    }
    match (method, parts.as_slice()) {
        (Method::Get, ["boards", chat]) if valid_feishu_chat_id(chat) => Ok(store
            .board_detail(
                query.get("view").is_some_and(|v| v == "personal"),
                owner,
                chat,
                before,
                limit,
            )?
            .map_or_else(
                || api_error(404, "Feishu board not found"),
                |board| (200, board),
            )),
        (Method::Get, ["boards", chat, "items", id])
            if valid_feishu_chat_id(chat) && valid_id(id) =>
        {
            let before_revision = match query.get("before_revision") {
                None => None,
                Some(raw) => match raw.parse::<i64>() {
                    Ok(n) if n > 0 => Some(n),
                    _ => return Ok(api_error(400, "Invalid history cursor")),
                },
            };
            Ok(store
                .board_item_history(owner, chat, id, before_revision, limit)?
                .map_or_else(
                    || api_error(404, "Board item not found"),
                    |item| (200, item),
                ))
        }
        (Method::Get, ["name-rules"]) => Ok((200, json!({"rules":store.list_name_rules(owner)?}))),
        (Method::Post, ["name-rules"]) => {
            let rule = match input::<crate::store::feishu::name_rules::NameRule>(request)? {
                Ok(rule) => rule,
                Err(reply) => return Ok(reply),
            };
            let _guard = lock_rules(gate)?;
            if let Err(message) = store.add_name_rule(owner, rule)? {
                return Ok(api_error(400, &message));
            }
            Ok((200, json!({"rules":store.list_name_rules(owner)?})))
        }
        (Method::Post, ["name-rules", id, "remove"]) => {
            let Some(id) = id.parse::<i64>().ok().filter(|id| *id > 0) else {
                return Ok(api_error(400, "Invalid rule ID"));
            };
            let _guard = lock_rules(gate)?;
            store.remove_name_rule(owner, id)?;
            Ok((200, json!({"rules":store.list_name_rules(owner)?})))
        }
        (Method::Post, ["settings"]) => {
            let req = match input::<Settings>(request)? {
                Ok(req) => req,
                Err(reply) => return Ok(reply),
            };
            if !(1..=i32::MAX as i64).contains(&req.member_threshold) {
                return Ok(api_error(400, "Expected a positive member threshold"));
            }
            let _guard = lock_rules(gate)?;
            store.set_member_threshold(owner, req.member_threshold)?;
            Ok((200, json!({"member_threshold":req.member_threshold})))
        }
        (Method::Post, ["boards", chat, "mute"]) if valid_feishu_chat_id(chat) => {
            let req = match input::<Mute>(request)? {
                Ok(req) => req,
                Err(reply) => return Ok(reply),
            };
            let duration = match req.duration.as_str() {
                "1h" => 1,
                "2h" => 2,
                "4h" => 4,
                "8h" => 8,
                "1d" => 24,
                "3d" => 72,
                "7d" => 168,
                "forever" => -1,
                "off" => 0,
                _ => return Ok(invalid()),
            };
            let until = match duration {
                0 => None,
                -1 => Some(-1),
                hours => Some(
                    i64::try_from(
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)?
                            .as_millis(),
                    )? + hours * 3600000,
                ),
            };
            let _guard = lock_rules(gate)?;
            Ok(change(
                store.board_mute(owner, chat, until)?,
                |()| json!({"mute_until_ms":until}),
            ))
        }
        (Method::Post, ["boards", chat, "items", item, "todos", todo, "remove"])
            if valid_feishu_chat_id(chat) && valid_id(item) && valid_id(todo) =>
        {
            let req = match input::<RemoveTodo>(request)? {
                Ok(req) => req,
                Err(reply) => return Ok(reply),
            };
            if req.revision <= 0 {
                return Ok(invalid());
            }
            let _guard = lock_rules(gate)?;
            Ok(change(
                store.board_remove_todo(owner, chat, item, todo, req.revision)?,
                |()| json!({"removed":true}),
            ))
        }
        (Method::Post, ["boards", chat, "items", id, "ignore"])
            if valid_feishu_chat_id(chat) && valid_id(id) =>
        {
            let req = match input::<FeishuIgnoreRequest>(request)? {
                Ok(req) => req,
                Err(reply) => return Ok(reply),
            };
            if req.revision <= 0 {
                return Ok(invalid());
            }
            let _guard = lock_rules(gate)?;
            Ok(change(
                store.board_ignore_item(owner, chat, id, req.revision, req.ignored)?,
                |()| json!({"ignored":req.ignored}),
            ))
        }
        (_, [id] | [id, "ignore" | "discussions" | "handoff"])
            if valid_id(id) && *id != "boards" =>
        {
            Ok(api_error(
                410,
                "This legacy Feishu suggestion has been cleared. Open the group boards.",
            ))
        }
        _ => Ok(api_error(404, "Feishu board endpoint not found")),
    }
}

fn invalid() -> Reply {
    api_error(
        400,
        "A valid Feishu suggestion revision and target are required",
    )
}

fn input<T: DeserializeOwned>(request: &mut Request) -> Result<std::result::Result<T, Reply>> {
    let Some(bytes) = request_bytes(request)? else {
        return Ok(Err(api_error(413, "Request too large")));
    };
    Ok(serde_json::from_slice(&bytes).map_err(|_| api_error(400, "Invalid Feishu action")))
}

fn change<T>(value: Change<T>, body: impl FnOnce(T) -> Value) -> Reply {
    match value {
        Change::Ok(value) => (200, body(value)),
        Change::Missing => api_error(404, "Feishu suggestion or discussion not found"),
        Change::Conflict => api_error(
            409,
            "Feishu suggestion changed. Read the current revision or original receipt.",
        ),
        Change::Invalid => invalid(),
    }
}
