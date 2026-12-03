use super::{Service, normalized_pull};
use crate::http::Request;
use crate::{
    api_error, json_response, request_bytes,
    store::{
        Store,
        discussion::{Change, valid_draft, valid_title},
    },
};
use anyhow::Result;
use protocol::{
    CreateDiscussion, DiscussionQuickRequest, DiscussionReference, DiscussionSend,
    DiscussionSource, UpdateDiscussion, valid_id,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        mpsc::{self, SyncSender},
    },
    thread,
};
use tiny_http::Method;

type Reply = (u16, Value);

pub(crate) enum Endpoint {
    List,
    Create,
    Candidates,
    Workspaces,
    Chat(String, ChatAction),
    Method,
    Missing,
}

pub(crate) enum ChatAction {
    Detail,
    Update,
    AddRef,
    RemoveRef,
    Draft,
    RequestDraft,
    Handoff,
    RequestHandoff,
    Send,
    Method,
    Missing,
}

impl Endpoint {
    pub fn parse(method: &Method, rest: &str) -> (Self, bool) {
        use ChatAction::{
            AddRef, Detail, Draft, Handoff, Missing, RemoveRef, RequestDraft, RequestHandoff, Send,
            Update,
        };
        match rest {
            "" => {
                return match method {
                    Method::Get => (Self::List, true),
                    Method::Post => (Self::Create, true),
                    _ => (Self::Method, false),
                };
            }
            "/candidates" | "/workspaces" => {
                return match method {
                    Method::Get if rest == "/candidates" => (Self::Candidates, true),
                    Method::Get => (Self::Workspaces, true),
                    // The original Cookie policy also accepted PATCH for these reserved chat IDs.
                    method => (Self::Method, method == &Method::Patch),
                };
            }
            _ => {}
        }
        let rest = rest.strip_prefix('/').unwrap_or(rest);
        let (chat, action) = rest.split_once('/').unwrap_or((rest, ""));
        if !valid_id(chat) {
            return (Self::Missing, false);
        }
        let endpoint = match (action, method) {
            ("", Method::Get) => Detail,
            ("", Method::Patch) => Update,
            ("references", Method::Post) => AddRef,
            ("references", Method::Delete) => RemoveRef,
            ("draft", Method::Get) => Draft,
            ("draft", Method::Post) => RequestDraft,
            ("handoff", Method::Get) => Handoff,
            ("handoff", Method::Post) => RequestHandoff,
            ("handoffs", Method::Post) => Send,
            ("" | "references" | "draft" | "handoff" | "handoffs", _) => ChatAction::Method,
            _ => Missing,
        };
        let cookie = !rest.ends_with('/') && !matches!(endpoint, ChatAction::Method | Missing);
        (Self::Chat(chat.to_owned(), endpoint), cookie)
    }
}

pub(super) fn serve(service: &Arc<Service>, db: &Path) -> Result<SyncSender<(Request, Endpoint)>> {
    let (sender, receiver) = mpsc::sync_channel::<(Request, Endpoint)>(16);
    let receiver = Arc::new(Mutex::new(receiver));
    for _ in 0..3 {
        let rx = Arc::clone(&receiver);
        let service = Arc::clone(service);
        let mut store = Store::open(db)?;
        store.enable_foreground_writes()?;
        thread::spawn(move || {
            loop {
                let request = rx.lock().expect("Discussion API queue").recv();
                let Ok((mut request, endpoint)) = request else {
                    return;
                };
                let (status, body) = handle(&service, &mut store, &mut request, endpoint)
                    .unwrap_or_else(|error| {
                        eprintln!("Discussion API: {error:#}");
                        api_error(500, "Server could not process the Discussion request")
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
    service: &Service,
    store: &mut Store,
    request: &mut Request,
    endpoint: Endpoint,
) -> Result<Reply> {
    let query = request.query();
    let values: std::collections::HashMap<_, _> = url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect();
    let (chat, action) = match endpoint {
        Endpoint::List => {
            let archived = match values.get("archived").map(String::as_str) {
                None | Some("false") => false,
                Some("true") => true,
                Some(_) => return Ok(api_error(400, "archived must be true or false")),
            };
            return Ok(ok(json!({"discussions":store.discussion_list(archived)?})));
        }
        Endpoint::Create => {
            return match input::<CreateDiscussion>(request)? {
                Ok(input)
                    if valid_id(&input.operation_id)
                        && input.title.as_deref().is_none_or(valid_title) =>
                {
                    change(
                        store.create_discussion(&input)?,
                        |chat| json!({"chat_id":chat}),
                    )
                }
                Ok(_) => Ok(api_error(400, "Valid operation ID and title required")),
                Err(reply) => Ok(reply),
            };
        }
        Endpoint::Candidates => {
            let q = values.get("q").map_or("", String::as_str);
            let target = values.get("target").is_some_and(|v| v == "true");
            return Ok(ok(store.discussion_candidates(q, target)?));
        }
        Endpoint::Workspaces => {
            let Some(issue) = values
                .get("issue")
                .map(|id| store.resolve_issue(id))
                .transpose()?
                .flatten()
            else {
                return Ok(api_error(404, "Issue not found"));
            };
            if store.discussion_issue_ref(&issue)?.is_none() {
                return Ok(api_error(404, "Issue not found"));
            }
            let choices = store
                .workspace_choices(&issue)?
                .into_iter()
                .flat_map(|choice| {
                    let status =
                        match (&choice.runner, &choice.host, &choice.url, &service.settings) {
                            (None, _, _, _) => "workspace_not_assigned",
                            (_, _, _, None) => "server_host_not_configured",
                            (_, Some(host), _, Some(settings)) if *host != settings.host_id => {
                                "different_host"
                            }
                            (_, _, None, _) => "runner_inspection_not_configured",
                            _ => "check_on_selection",
                        };
                    let entries = choice.repos.clone();
                    entries.into_iter().map(move |repo| {
                        json!({"task_id":choice.task,"issue_id":choice.issue,
                "title":choice.title,"short_number":choice.number,"repo_id":repo,"status":status})
                    })
                })
                .collect::<Vec<_>>();
            return Ok(ok(json!({"choices":choices})));
        }
        Endpoint::Missing => return Ok(api_error(404, "Discussion not found")),
        Endpoint::Method => return Ok(method_error()),
        Endpoint::Chat(ref chat, action) => (chat.as_str(), action),
    };
    if !store.is_discussion(chat)? {
        return Ok(api_error(404, "Discussion not found"));
    }
    if !matches!(
        action,
        ChatAction::Detail | ChatAction::Draft | ChatAction::Handoff
    ) && store.discussion_group(chat)?.is_some()
    {
        return Ok(api_error(
            409,
            "Use the source Feishu group for this Discussion",
        ));
    }
    match action {
        ChatAction::Detail => {
            let Some(mut meta) = store.discussion_detail(chat)? else {
                return Ok(api_error(404, "Discussion not found"));
            };
            let registered = store.registered_repo_ids()?;
            let refs: Vec<_> = store
                .discussion_refs(chat)?
                .into_iter()
                .map(|reference| present(service, store, &registered, &reference))
                .collect();
            meta["references"] = json!(refs);
            meta["execution_configured"] = json!(service.settings.is_some());
            Ok(ok(meta))
        }
        ChatAction::Update => match input::<UpdateDiscussion>(request)? {
            Ok(input) => match (input.title.as_deref(), input.archived) {
                (Some(title), None) if valid_title(title) => {
                    if !store.rename_discussion(chat, title)? {
                        return Ok(api_error(404, "Discussion not found"));
                    }
                    Ok(ok(json!({"title":title.trim()})))
                }
                (None, Some(archived)) => {
                    store.set_discussion_archived(chat, archived)?;
                    Ok(ok(json!({"chat_id":chat,"archived":archived})))
                }
                _ => Ok(api_error(
                    400,
                    "Set either archived (boolean) or title (1 to 120 characters)",
                )),
            },
            Err(reply) => Ok(reply),
        },
        ChatAction::AddRef => match input::<DiscussionSource>(request)? {
            Ok(source) => {
                let registered = store.registered_repo_ids()?;
                let Some(reference) = build_ref(service, store, &registered, source)? else {
                    return Ok(api_error(
                        404,
                        "Reference source not found or unsupported link",
                    ));
                };
                store.add_discussion_ref(chat, &reference)?;
                Ok(ok(present(service, store, &registered, &reference)))
            }
            Err(reply) => Ok(reply),
        },
        ChatAction::RemoveRef => {
            let Some(id) = values.get("id") else {
                return Ok(api_error(400, "Reference ID is required"));
            };
            store.remove_discussion_ref(chat, id)?;
            Ok(ok(json!({"id":id})))
        }
        ChatAction::Draft => {
            let draft = store.discussion_draft(chat, values.get("id").map(String::as_str))?;
            Ok(ok(json!({"draft_request":draft})))
        }
        ChatAction::RequestDraft => match input::<Value>(request)? {
            Ok(input) => {
                let Some(id) = input["operation_id"].as_str().filter(|id| valid_id(id)) else {
                    return Ok(api_error(400, "Valid operation ID required"));
                };
                let source = match input.get("source_draft_id") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(id)) if valid_id(id) => Some(id.as_str()),
                    _ => return Ok(api_error(400, "Valid source draft ID required")),
                };
                change(
                    store.request_discussion_draft(
                        chat,
                        id,
                        input["manual"].as_bool().unwrap_or(false),
                        source,
                    )?,
                    |_| json!({"id":id}),
                )
            }
            Err(reply) => Ok(reply),
        },
        ChatAction::Handoff => {
            let operation = values.get("operation_id").map(String::as_str);
            if operation.is_some_and(|id| !valid_id(id)) {
                return Ok(api_error(400, "Valid handoff operation ID required"));
            }
            Ok(ok(json!(store.quick_handoff(chat, operation)?)))
        }
        ChatAction::RequestHandoff => match input::<DiscussionQuickRequest>(request)? {
            Ok(input)
                if valid_id(&input.operation_id)
                    && input.retry_generation.is_none_or(|n| n > 0) =>
            {
                match store.request_quick_handoff(chat, &input)? {
                    Change::Conflict => Ok(api_error(
                        409,
                        "Handoff request is stale or conflicts with an existing operation",
                    )),
                    result => change(result, |receipt| json!(receipt)),
                }
            }
            Ok(_) => Ok(api_error(
                400,
                "Valid handoff operation ID and retry generation required",
            )),
            Err(reply) => Ok(reply),
        },
        ChatAction::Send => match input::<DiscussionSend>(request)? {
            Ok(input)
                if valid_id(&input.operation_id)
                    && valid_id(&input.draft_id)
                    && input.target_issue_id.as_deref().is_none_or(valid_id)
                    && valid_draft(&input.draft) =>
            {
                change(store.send_discussion(chat, &input)?, |receipt| {
                    json!(receipt)
                })
            }
            Ok(_) => Ok(api_error(
                400,
                "Valid operation ID, draft ID, target and goal required",
            )),
            Err(reply) => Ok(reply),
        },
        ChatAction::Method => Ok(method_error()),
        ChatAction::Missing => Ok(api_error(404, "Discussion endpoint not found")),
    }
}

pub(super) fn build_ref(
    service: &Service,
    store: &Store,
    registered: &[String],
    source: DiscussionSource,
) -> Result<Option<DiscussionReference>> {
    let (id, label, href, source) = match source {
        DiscussionSource::Repo { repo_id } if registered.contains(&repo_id) => {
            let href = service
                .repo_root(&repo_id, registered)
                .and_then(|(path, _)| super::repo_link(&path))
                .or_else(|| Some("/hosts".into()));
            (
                format!("repo:{repo_id}"),
                repo_id.clone(),
                href,
                DiscussionSource::Repo { repo_id },
            )
        }
        DiscussionSource::Issue { issue_id } => return store.discussion_issue_ref(&issue_id),
        DiscussionSource::Pull { url } => {
            let Some((id, label, url)) = normalized_pull(&url) else {
                return Ok(None);
            };
            (id, label, Some(url.clone()), DiscussionSource::Pull { url })
        }
        DiscussionSource::Worktree {
            issue_id,
            task_id,
            repo_id,
        } => {
            let Some(choice) = store.workspace_choice(&issue_id, &task_id)? else {
                return Ok(None);
            };
            if !choice.repos.contains(&repo_id) {
                return Ok(None);
            }
            (
                format!("worktree:{task_id}:{repo_id}"),
                format!("#{} · {}", choice.number, repo_id),
                Some(format!("/issues/{}", choice.number)),
                DiscussionSource::Worktree {
                    issue_id,
                    task_id,
                    repo_id,
                },
            )
        }
        _ => return Ok(None),
    };
    Ok(Some(DiscussionReference {
        id,
        label,
        href,
        source,
    }))
}

fn present(
    service: &Service,
    store: &Store,
    registered: &[String],
    reference: &DiscussionReference,
) -> Value {
    let mut row = json!(reference);
    row["status"] = json!(service.resource(store, reference, registered, true).status);
    row
}

fn change<T>(result: Change<T>, body: impl FnOnce(T) -> Value) -> Result<Reply> {
    Ok(match result {
        Change::Ok(value) => ok(body(value)),
        Change::Missing => api_error(
            404,
            "Discussion source, draft, reference or execution target not found",
        ),
        Change::Conflict => api_error(
            409,
            "This operation ID or draft is already bound to another request",
        ),
        Change::Invalid => api_error(400, "Invalid Discussion input"),
    })
}
fn input<T: DeserializeOwned>(r: &mut Request) -> Result<std::result::Result<T, Reply>> {
    let Some(bytes) = request_bytes(r)? else {
        return Ok(Err(api_error(413, "Discussion request too large")));
    };
    Ok(serde_json::from_slice(&bytes).map_err(|_| api_error(400, "Invalid Discussion request")))
}
fn ok(value: Value) -> Reply {
    (200, value)
}
fn method_error() -> Reply {
    api_error(405, "method not allowed")
}
