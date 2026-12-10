//! Recognition and the static Web credential policy share one endpoint.
//! Query semantics and body-dependent permissions belong to the selected handler.
use crate::{artifacts, feishu, maintenance, retention_api, token_usage_api, web_session};
use protocol::valid_id;
use tiny_http::Method;

pub struct Route<'a> {
    pub endpoint: Endpoint<'a>,
    pub cookie: bool,
}

pub enum Endpoint<'a> {
    Session,
    Pull(&'a str),
    Stats,
    TokenMaintenance,
    Maintenance(maintenance::Endpoint),
    Feishu(feishu::api::Endpoint),
    Rollout(&'a str),
    Transfer(artifacts::Endpoint),
    User(User<'a>),
}

pub enum User<'a> {
    CreateIssue,
    Schedules,
    BoardView,
    Board {
        chat: Option<&'a str>,
        roots: bool,
    },
    Hosts,
    Usage,
    ImplementationUsage,
    Runners,
    Agents,
    Issue(&'a str, Issue<'a>),
    Messages {
        id: &'a str,
        issue: bool,
        write: bool,
    },
    Attention(&'a str, &'a str),
    Approve(&'a str, &'a str),
    Attentions(&'a str),
    Notifications(&'a str),
    MissingUpload,
    Admin,
    MethodNotAllowed,
}

pub enum Issue<'a> {
    Detail,
    GroupStatus,
    ChangeGroup,
    TelegramTopicStatus,
    ChangeTelegramTopic,
    MethodNotAllowed,
    Schedules,
    ScheduleHistory(&'a str),
    TitleHistory,
    State,
    Close,
    Usage,
    Overview,
    Answer(&'a str),
    Replies,
    Admission { backlog: bool },
    Assign { start: bool },
    Delivery(Delivery<'a>),
}

pub enum Delivery<'a> {
    Anchor(&'a str),
    Cohort(&'a str, bool),
    Entry(i64),
    Missing,
}

impl<'a> Route<'a> {
    pub fn parse(method: &Method, url: &'a str) -> Self {
        use Endpoint::*;
        use Method::{Get, Post, Put};
        let path = url.split('?').next().unwrap_or_default();
        let family = |root: &str| {
            path.strip_prefix(root)
                .filter(|s| s.is_empty() || s.starts_with('/'))
        };
        let (endpoint, cookie) = if path == web_session::PATH {
            (Session, false)
        } else if let Some(rest) = family(protocol::FEISHU_SUGGESTIONS_PATH) {
            let (e, c) = feishu::api::Endpoint::parse(method, rest);
            (Feishu(e), c)
        } else if let Some(rest) = family(protocol::MAINTENANCE_SUGGESTIONS_PATH) {
            let (e, c) = maintenance::Endpoint::parse(method, rest);
            (Maintenance(e), c)
        } else if path == retention_api::STATS_PATH && method == &Get {
            (Stats, false)
        } else if token_usage_api::matches(path) {
            (TokenMaintenance, false)
        } else if let Some(run) = protocol::rollout_id(url) {
            (Rollout(run), method == &Get)
        } else if let Some(e) = artifacts::Endpoint::parse(url) {
            let cookie = match &e {
                artifacts::Endpoint::Download(_) => method == &Get,
                artifacts::Endpoint::ChatUpload { key, issue, .. } => {
                    (method == &Put || method == &Get && issue.is_some()) && valid_id(key)
                }
                artifacts::Endpoint::Upload { .. } => false,
            };
            (Transfer(e), cookie)
        } else if method == &Post
            && let Some(issue) = path
                .strip_prefix("/api/v1/issues/")
                .and_then(|tail| tail.strip_suffix("/pulls"))
                .filter(|id| valid_id(id) || crate::pull_issue_number(id).is_some())
        {
            (Pull(issue), false)
        } else {
            let (user, cookie) = self::User::parse(method, path);
            (User(user), cookie)
        };
        Self { endpoint, cookie }
    }
}

impl<'a> User<'a> {
    fn parse(method: &Method, path: &'a str) -> (Self, bool) {
        use Method::{Get, Post, Put};
        use User::*;
        let get = method == &Get;
        let post = method == &Post;
        let web = |endpoint, allowed| {
            if allowed {
                (endpoint, true)
            } else {
                (MethodNotAllowed, false)
            }
        };
        let fixed = match path {
            protocol::CREATE_ISSUE_PATH | protocol::CREATE_ISSUE_WITH_REQUIREMENTS_PATH if post => {
                return web(CreateIssue, true);
            }
            "/api/v1/schedules" => Some(Schedules),
            protocol::ISSUE_BOARD_VIEW_PATH => Some(BoardView),
            protocol::TOP_LEVEL_BOARD_PATH | protocol::ISSUE_BOARD_PATH => Some(Board {
                chat: None,
                roots: path == protocol::TOP_LEVEL_BOARD_PATH,
            }),
            protocol::EXECUTION_HOSTS_PATH if get => Some(Hosts),
            protocol::TOKEN_OVERVIEW_PATH => Some(Usage),
            protocol::IMPLEMENTATION_USAGE_PATH => Some(ImplementationUsage),
            "/api/v1/runners" if get => Some(Runners),
            "/api/v1/agents" if get => Some(Agents),
            _ => None,
        };
        if let Some(endpoint) = fixed {
            return web(endpoint, get);
        }
        let Some(rest) = path.strip_prefix("/api/v1/") else {
            return (Admin, false);
        };
        let parts: Vec<_> = rest.split('/').collect();
        match parts.as_slice() {
            ["chats", "main", "uploads", key] if valid_id(key) => (MissingUpload, method == &Put),
            ["chats", chat, tail @ ..] if valid_id(chat) => match tail {
                ["issues"] => web(
                    Board {
                        chat: Some(chat),
                        roots: false,
                    },
                    get,
                ),
                ["messages"] => web(
                    Messages {
                        id: chat,
                        issue: false,
                        write: post,
                    },
                    get || post,
                ),
                ["attentions"] => web(Attentions(chat), get),
                ["notifications"] => web(Notifications(chat), get),
                ["attentions", id] if valid_id(id) => web(Attention(chat, id), get),
                ["attentions", id, "approve"] if valid_id(id) => web(Approve(chat, id), post),
                _ => (Admin, false),
            },
            ["issues", id, tail @ ..] if valid_id(id) || crate::pull_issue_number(id).is_some() => {
                use self::Issue as I;
                let (action, supported) = match tail {
                    [] => (I::Detail, get),
                    ["messages"] if get || post => {
                        return (
                            Messages {
                                id,
                                issue: true,
                                write: post,
                            },
                            !id.starts_with('#'),
                        );
                    }
                    ["messages"] => (I::MethodNotAllowed, false),
                    ["telegram-topic"] if get => return (Issue(id, I::TelegramTopicStatus), false),
                    ["telegram-topic"] => (I::ChangeTelegramTopic, post),
                    ["feishu-group"] if get => return (Issue(id, I::GroupStatus), false),
                    ["feishu-group"] => (I::ChangeGroup, post),
                    ["overview"] => (I::Overview, get),
                    ["schedules"] => (I::Schedules, get),
                    ["schedules", name, "history"] if valid_id(name) => {
                        (I::ScheduleHistory(name), get)
                    }
                    ["title-history"] => (I::TitleHistory, get),
                    ["state"] => (I::State, post),
                    ["close"] => (I::Close, post),
                    ["token-usage"] => (I::Usage, get),
                    ["attention-replies"] => (I::Replies, get),
                    ["attentions", att, "answer"] if valid_id(att) => (I::Answer(att), post),
                    ["assign" | "start-with-assignment"] => (
                        I::Assign {
                            start: tail[0] != "assign",
                        },
                        post,
                    ),
                    ["start" | "start-with-requirements" | "backlog"] => (
                        I::Admission {
                            backlog: tail[0] == "backlog",
                        },
                        post,
                    ),
                    ["deliveries", rest @ ..] if !rest.is_empty() => {
                        let (delivery, allowed) = match rest {
                            ["message", anchor] if valid_id(anchor) => {
                                (Delivery::Anchor(anchor), true)
                            }
                            ["message", anchor]
                                if anchor
                                    .strip_prefix("title-change-")
                                    .and_then(|v| v.split_once("%3A").or_else(|| v.split_once(':')))
                                    .is_some_and(|(actor, op)| {
                                        matches!(actor, "owner" | "user") && valid_id(op)
                                    }) =>
                            {
                                (Delivery::Anchor(anchor), false)
                            }
                            [kind @ ("batch" | "flush"), seed] if valid_id(seed) => {
                                (Delivery::Cohort(seed, *kind == "flush"), true)
                            }
                            [entry] => entry
                                .parse::<i64>()
                                .map(|n| (Delivery::Entry(n), n > 0))
                                .unwrap_or((Delivery::Missing, false)),
                            _ => (Delivery::Missing, false),
                        };
                        if get {
                            return (
                                Issue(id, I::Delivery(delivery)),
                                allowed && !id.starts_with('#'),
                            );
                        }
                        (I::MethodNotAllowed, false)
                    }
                    _ => return (Admin, false),
                };
                if supported {
                    (Issue(id, action), !id.starts_with('#'))
                } else {
                    (Issue(id, I::MethodNotAllowed), false)
                }
            }
            _ => (Admin, false),
        }
    }
}
