use super::{
    CardContent, Reader, locator, message_text, provider_id, provider_process, sender_open_id,
    timestamp_ms,
};
use anyhow::{Context, Result, anyhow, ensure};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{cell::OnceCell, collections::HashSet};

pub(super) enum ReviewMembership {
    PendingApproval,
    Joined(Option<u64>),
}

pub(super) struct GroupMessage {
    pub(super) id: String,
    pub(super) author_id: String,
    pub(super) author_name: String,
    pub(super) created_ms: i64,
    pub(super) created_at: i64,
    pub(super) text: String,
    pub(super) parent: Option<String>,
    pub(super) thread: Option<String>,
    pub(super) sender_kind: String,
    pub(super) root: Option<String>,
    pub(super) human: bool,
    pub(super) mentions_tend: bool,
}

fn id_field<'a>(raw: &'a Value, field: &str, prefix: &str) -> Option<&'a str> {
    raw[field].as_str().filter(|id| provider_id(id, prefix))
}

#[derive(Default)]
pub(super) struct GroupBot {
    pub(super) app_id: Option<String>,
    pub(super) open_id: Option<String>,
}

impl GroupBot {
    fn mentioned(&self, raw: &Value) -> bool {
        raw["mentions"].as_array().into_iter().flatten().any(|m| {
            let (target, id) = match m["id_type"].as_str() {
                Some("app_id") => (self.app_id.as_deref(), m["id"].as_str()),
                Some("open_id") => (self.open_id.as_deref(), m["id"].as_str()),
                None if m["id"].is_object() => {
                    (self.open_id.as_deref(), m["id"]["open_id"].as_str())
                }
                _ => return false,
            };
            target.is_some() && id == target
        })
    }

    fn is_other_bot(&self, sender: &Value) -> bool {
        let app = id_field(sender, "id", "cli_");
        let open = id_field(sender, "open_bot_id", "ou_")
            .or_else(|| id_field(sender, "id", "ou_"))
            .or_else(|| id_field(&sender["id"], "open_id", "ou_"));
        // Suppress echoes even when the send receipt was lost, and do not
        // ingest a bot row whose identity cannot be distinguished from ours.
        let matches = |a: Option<&str>, b: Option<&str>| a.zip(b).map(|(a, b)| a == b);
        let app = matches(app, self.app_id.as_deref());
        let open = matches(open, self.open_id.as_deref());
        app != Some(true) && open != Some(true) && (app == Some(false) || open == Some(false))
    }
}

fn user_count(data: &Value) -> Option<u64> {
    // The provider reports user_count and bot_count separately. Never infer a
    // single human from a total, a missing field, or a membership read error.
    let count = &data["user_count"];
    count
        .as_str()
        .and_then(|s| s.parse().ok())
        .or_else(|| count.as_u64())
}

pub(crate) fn request_key(key: &str) -> Result<String> {
    ensure!(!key.is_empty(), "missing Feishu operation key");
    // The provider accepts at most 50 characters for a send UUID.
    Ok(format!("{:x}", Sha256::digest(key.as_bytes()))[..48].to_owned())
}

fn text_body(text: &str) -> Value {
    json!({"msg_type":"text", "content":json!({"text":text}).to_string()})
}

pub(super) const POST_REQUEST_LIMIT: usize = 30_000;

pub(super) fn post_body(chat: &str, uuid: &str, content: &str) -> Value {
    json!({"msg_type":"post", "content":content, "uuid":uuid, "receive_id":chat})
}

impl Reader {
    fn group_identity(&self) -> Result<()> {
        self.access()
            .verify_identity()
            .map(|_| ())
            .map_err(|_| anyhow!("Feishu user identity unavailable or changed"))
    }

    pub(super) fn group_bot_api(
        &self,
        method: &str,
        path: &str,
        params: Option<Value>,
        body: Option<Value>,
        edit: bool,
    ) -> Result<Value> {
        let params = params.map(|v| v.to_string());
        let body = body.map(|v| v.to_string());
        let mut args = Vec::new();
        if edit {
            args.push(provider_process::EDIT_ERROR_CODE);
        }
        args.extend(["api", method, path, "--as", "bot"]);
        if let Some(ref value) = params {
            args.extend(["--params", value]);
        }
        if let Some(ref value) = body {
            args.extend(["--data", value]);
        }
        let response = self
            .access()
            .read(&args)
            .map_err(|_| anyhow!("Feishu bot request failed"))?;
        ensure!(
            response["identity"] == "bot",
            "Feishu bot identity unavailable"
        );
        if edit
            && response["ok"] == false
            && matches!(response["error"]["code"].as_i64(), Some(230072 | 230075))
        {
            return Ok(Value::Null);
        }
        ensure!(response["ok"] == true, "Feishu bot request declined");
        ensure!(
            !edit || response["data"].is_object(),
            "missing Feishu navigation edit receipt"
        );
        Ok(response["data"].clone())
    }

    fn upload_group_avatar(&self) -> Result<String> {
        let response = self
            .access()
            .read_with_input(
                &[
                    "im",
                    "images",
                    "create",
                    "--as",
                    "bot",
                    "--data",
                    r#"{"image_type":"avatar"}"#,
                    "--file",
                    "image=-",
                ],
                Some(include_bytes!("../../assets/icon-maskable-512.png")),
            )
            .map_err(|_| anyhow!("Feishu group avatar upload failed"))?;
        ensure!(
            response["ok"] == true && response["identity"] == "bot",
            "missing Feishu bot upload receipt"
        );
        Ok(response["data"]["image_key"]
            .as_str()
            .filter(|key| !key.trim().is_empty())
            .context("missing Feishu avatar image key")?
            .into())
    }

    pub(super) fn group_create(&self, key: &str, title: &str) -> Result<String> {
        self.group_identity()?;
        let mut body = json!({"name": title.chars().take(60).collect::<String>(), "owner_id": self.owner_open_id,
                              "chat_mode": "group", "chat_type": "private"});
        match self.upload_group_avatar() {
            Ok(image_key) => body["avatar"] = json!(image_key),
            Err(_) => eprintln!("Feishu Issue group avatar unavailable, using the default avatar"),
        }
        let data = self.group_bot_api(
            "POST",
            "/open-apis/im/v1/chats",
            Some(json!({"user_id_type":"open_id","uuid":request_key(key)?,"set_bot_manager":true})),
            Some(body),
            false,
        )?;
        Ok(id_field(&data, "chat_id", "oc_")
            .context("Feishu returned no group ID")?
            .into())
    }

    fn group_details(&self, chat: &str) -> Result<Value> {
        ensure!(provider_id(chat, "oc_"), "invalid Feishu group ID");
        self.access()
            .message_api(&format!("/open-apis/im/v1/chats/{chat}"), json!({}))
            .map_err(|_| anyhow!("Feishu group unavailable"))
    }

    pub(super) fn group_user_count(&self, chat: &str) -> Option<u64> {
        user_count(&self.group_details(chat).ok()?)
    }

    pub(super) fn group_check(&self, chat: &str) -> Result<Option<u64>> {
        self.group_identity()?;
        let data = self.group_details(chat)?;
        ensure!(
            data["chat_mode"] == "group" && data["chat_type"] == "private",
            "expected a private Feishu group"
        );
        let member = format!("/open-apis/im/v1/chats/{chat}/members/is_in_chat");
        let user = self
            .access()
            .message_api(&member, json!({}))
            .map_err(|_| anyhow!("Feishu user membership unavailable"))?;
        ensure!(
            user["is_in_chat"] == true,
            "Feishu user is outside this group"
        );
        let bot = self.group_bot_api("GET", &member, None, None, false)?;
        ensure!(
            bot["is_in_chat"] == true,
            "Feishu bot is outside this group"
        );
        Ok(user_count(&data))
    }

    pub(super) fn review_group_check(
        &self,
        chat: &str,
        app: &str,
        pending: bool,
    ) -> Result<ReviewMembership> {
        self.group_identity()?;
        let details = self.group_details(chat)?;
        ensure!(
            matches!(details["chat_mode"].as_str(), Some("group" | "topic")),
            "not a group chat"
        );
        let members = format!("/open-apis/im/v1/chats/{chat}/members");
        let check = format!("{members}/is_in_chat");
        let access = self.access();
        let user = access
            .message_api(&check, json!({}))
            .map_err(|_| anyhow!("owner membership unavailable"))?;
        ensure!(
            user["is_in_chat"] == true,
            "deployment owner outside review group"
        );
        let joined = || -> Result<bool> {
            self.group_bot_api("GET", &check, None, None, false)?["is_in_chat"]
                .as_bool()
                .context("missing bot membership status")
        };
        if !joined()? {
            if pending {
                return Ok(ReviewMembership::PendingApproval);
            }
            let body = json!({"id_list":[app]}).to_string();
            let result = access
                .read(&[
                    provider_process::USER_ERROR_CODE,
                    "api",
                    "POST",
                    &members,
                    "--as",
                    "user",
                    "--params",
                    r#"{"member_id_type":"app_id","succeed_type":0}"#,
                    "--data",
                    &body,
                ])
                .map_err(|_| anyhow!("review group bot invitation failed"))?;
            ensure!(result["identity"] == "user", "invitation identity mismatch");
            ensure!(
                result["ok"] == true,
                "review group invitation declined (provider code {})",
                result["error"]["code"].as_i64().unwrap_or_default()
            );
            let includes = |key: &str| {
                result["data"][key]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|id| id == app))
            };
            ensure!(
                !includes("invalid_id_list"),
                "dedicated application unavailable to this group"
            );
            ensure!(
                !includes("not_existed_id_list"),
                "dedicated application not found"
            );
            if includes("pending_approval_id_list") {
                return Ok(ReviewMembership::PendingApproval);
            }
            ensure!(
                joined()?,
                "invitation submitted; bot membership not yet confirmed"
            );
        }
        Ok(ReviewMembership::Joined(user_count(&details)))
    }

    pub(super) fn group_bot(&self) -> GroupBot {
        let Ok(identity) = self.access().read(&["whoami", "--as", "bot"]) else {
            return GroupBot::default();
        };
        if identity["brand"] != "feishu"
            || identity["identity"] != "bot"
            || identity["available"] != true
        {
            return GroupBot::default();
        }
        let Some(app) = id_field(&identity, "appId", "cli_") else {
            return GroupBot::default();
        };
        let open_id = self
            .group_bot_api("GET", "/open-apis/bot/v3/info", None, None, false)
            .ok()
            .and_then(|data| {
                // The native endpoint returns a top-level bot object. The
                // CLI unwraps it into data when it is the only payload key.
                id_field(&data["bot"], "open_id", "ou_")
                    .or_else(|| id_field(&data, "open_id", "ou_"))
                    .map(str::to_owned)
            });
        GroupBot {
            app_id: Some(app.to_owned()),
            open_id,
        }
    }

    pub(super) fn group_messages(
        &self,
        chat: &str,
        start_seconds: i64,
        end_seconds: i64,
        page: Option<&str>,
        bot: &OnceCell<GroupBot>,
    ) -> Result<(Vec<GroupMessage>, Option<String>)> {
        ensure!(
            provider_id(chat, "oc_") && start_seconds <= end_seconds,
            "invalid Feishu group window"
        );
        self.group_identity()?;
        // Chat history omits replies made inside threads. Search the same group and
        // window without a keyword to find activity on old roots as well as new ones.
        let (stage, token) = match page {
            None => ("history", ""),
            Some(cursor) => cursor
                .split_once(':')
                .context("invalid Feishu group cursor")?,
        };
        let access = self.access();
        let (native, next) = match stage {
            "history" => {
                let mut params = json!({"container_id_type":"chat","container_id":chat,"page_size":50,
                    "sort_type":"ByCreateTimeAsc","start_time":start_seconds.to_string(),"end_time":end_seconds.to_string(),
                    "with_sender_name":true});
                if !token.is_empty() {
                    params["page_token"] = json!(token);
                }
                let response = access
                    .message_api("/open-apis/im/v1/messages", params)
                    .map_err(|_| anyhow!("Feishu group history unavailable"))?;
                let (rows, more) = page_rows(&response, token)?;
                let next =
                    more.map_or_else(|| "search:".into(), |token| format!("history:{token}"));
                (rows.to_vec(), Some(next))
            }
            "search" => {
                let iso = |epoch| {
                    DateTime::<Utc>::from_timestamp(epoch, 0)
                        .map(|v| v.to_rfc3339_opts(SecondsFormat::Secs, true))
                        .context("invalid Feishu window")
                };
                let params = if token.is_empty() {
                    json!({"page_size":"50"})
                } else {
                    json!({"page_size":"50","page_token":token})
                };
                let body = json!({"query":"","filter":{"chat_ids":[chat],"time_range":{"start_time":iso(start_seconds)?,"end_time":iso(end_seconds)?}}});
                let response = access
                    .messages(&[
                        "api",
                        "POST",
                        "/open-apis/im/v1/messages/search",
                        "--as",
                        "user",
                        "--params",
                        &params.to_string(),
                        "--data",
                        &body.to_string(),
                    ])
                    .map_err(|_| anyhow!("Feishu group message search unavailable"))?;
                let (hits, more) = page_rows(&response, token)?;
                let mut ids = HashSet::new();
                for hit in hits {
                    let meta = &hit["meta_data"];
                    ensure!(
                        meta["chat_id"].is_null() || meta["chat_id"] == chat,
                        "Feishu search returned a different group"
                    );
                    ids.insert(
                        id_field(meta, "message_id", "om_")
                            .context("missing Feishu search result ID")?,
                    );
                }
                let mut rows = Vec::new();
                if !ids.is_empty() {
                    let mut ordered: Vec<_> = ids.iter().copied().collect();
                    ordered.sort_unstable();
                    let details = access
                        .mget(&ordered, CardContent::Raw)
                        .map_err(|_| anyhow!("Feishu group message lookup unavailable"))?;
                    for raw in details["items"]
                        .as_array()
                        .context("missing Feishu message details")?
                    {
                        let id = id_field(raw, "message_id", "om_")
                            .context("missing Feishu message ID")?;
                        ensure!(
                            raw["chat_id"] == chat && ids.remove(id),
                            "invalid Feishu search reply"
                        );
                        rows.push(raw.clone());
                    }
                    ensure!(ids.is_empty(), "incomplete Feishu group message lookup");
                }
                (rows, more.map(|token| format!("search:{token}")))
            }
            _ => anyhow::bail!("invalid Feishu group cursor"),
        };
        Ok((self.decode_group_messages(chat, native, bot)?, next))
    }

    pub(super) fn review_originals(
        &self,
        chat: &str,
        ids: &[String],
        bot: &OnceCell<GroupBot>,
    ) -> Result<Vec<GroupMessage>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        self.group_identity()?;
        let requested = ids.iter().map(String::as_str).collect::<Vec<_>>();
        let data = self
            .access()
            .mget(&requested, CardContent::Raw)
            .map_err(|_| anyhow!("native review original lookup failed"))?;
        let rows = data["items"]
            .as_array()
            .context("missing native review originals")?;
        // A deleted/unavailable ID can be omitted. Only accept the message
        // whose provider identity and actual chat agree with the locator.
        let verified = rows
            .iter()
            .filter(|r| {
                r["chat_id"] == chat
                    && r["message_id"]
                        .as_str()
                        .is_some_and(|id| requested.contains(&id))
            })
            .cloned()
            .collect();
        self.decode_group_messages(chat, verified, bot)
    }

    fn decode_group_messages(
        &self,
        chat: &str,
        native: Vec<Value>,
        bot: &OnceCell<GroupBot>,
    ) -> Result<Vec<GroupMessage>> {
        let mut messages = Vec::new();
        for raw in native {
            ensure!(
                raw["chat_id"].is_null() || raw["chat_id"] == chat,
                "Feishu message belongs to another group"
            );
            if raw["msg_type"] == "system" || raw["sender"]["sender_type"] == "system" {
                continue;
            }
            let is_bot = matches!(raw["sender"]["sender_type"].as_str(), Some("app" | "bot"));
            let has_mentions = raw["mentions"].as_array().is_some_and(|m| !m.is_empty());
            let identity = (is_bot || has_mentions).then(|| bot.get_or_init(|| self.group_bot()));
            if is_bot && !identity.is_some_and(|ids| ids.is_other_bot(&raw["sender"])) {
                continue;
            }
            let mut message = parse_group_message(chat, &raw)?;
            message.mentions_tend =
                message.human && identity.is_some_and(|ids| ids.mentioned(&raw));
            messages.push(message);
        }
        Ok(messages)
    }

    pub(super) fn group_send(
        &self,
        chat: &str,
        reply: Option<&str>,
        key: &str,
        text: &str,
    ) -> Result<String> {
        let mut body = text_body(text);
        body["uuid"] = json!(request_key(key)?);
        body["receive_id"] = json!(chat);
        self.send_group_body(chat, reply, body)
    }

    pub(super) fn group_send_post(
        &self,
        chat: &str,
        reply: Option<&str>,
        key: &str,
        content: &str,
    ) -> Result<String> {
        let body = post_body(chat, &request_key(key)?, content);
        ensure!(
            body.to_string().len() < POST_REQUEST_LIMIT,
            "Feishu group post exceeds request budget"
        );
        self.send_group_body(chat, reply, body)
    }

    fn send_group_body(&self, chat: &str, reply: Option<&str>, mut body: Value) -> Result<String> {
        ensure!(provider_id(chat, "oc_"), "invalid Feishu group ID");
        let data = if let Some(parent) = reply {
            ensure!(provider_id(parent, "om_"), "invalid review reply target");
            body.as_object_mut()
                .expect("message body")
                .remove("receive_id");
            body["reply_in_thread"] = json!(true);
            self.group_bot_api(
                "POST",
                &format!("/open-apis/im/v1/messages/{parent}/reply"),
                None,
                Some(body),
                false,
            )?
        } else {
            self.group_bot_api(
                "POST",
                "/open-apis/im/v1/messages",
                Some(json!({"receive_id_type":"chat_id"})),
                Some(body),
                false,
            )?
        };
        Ok(id_field(&data, "message_id", "om_")
            .context("missing delivered Feishu message ID")?
            .into())
    }

    pub(super) fn owns_group_navigation(&self, chat: &str, id: &str, app: &str) -> Result<bool> {
        let data = self
            .access()
            .mget(&[id], CardContent::Raw)
            .map_err(|_| anyhow!("Feishu navigation sender unavailable"))?;
        let rows = data["items"]
            .as_array()
            .context("missing Feishu navigation lookup result")?;
        let Some(message) = rows.first() else {
            return Ok(false);
        };
        ensure!(
            rows.len() == 1 && message["message_id"] == id && message["chat_id"] == chat,
            "Feishu returned a different navigation message"
        );
        if message["deleted"] == true {
            return Ok(false);
        }
        Ok(id_field(&message["sender"], "id", "cli_")
            .context("Feishu navigation app unavailable")?
            == app)
    }

    pub(super) fn group_edit(&self, id: &str, text: &str) -> Result<bool> {
        ensure!(provider_id(id, "om_"), "invalid Feishu message ID");
        let data = self.group_bot_api(
            "PUT",
            &format!("/open-apis/im/v1/messages/{id}"),
            None,
            Some(text_body(text)),
            true,
        )?;
        if data.is_null() {
            return Ok(false);
        }
        ensure!(data["message_id"] == id, "missing edited Feishu message ID");
        Ok(true)
    }

    pub(super) fn group_pin(&self, id: &str, chat: &str) -> Result<()> {
        ensure!(
            provider_id(chat, "oc_") && provider_id(id, "om_"),
            "invalid Feishu navigation target"
        );
        self.group_bot_api(
            "POST",
            &format!("/open-apis/im/v1/chats/{chat}/top_notice/put_top_notice"),
            None,
            Some(json!({"chat_top_notice":[{"action_type":"1","message_id":id}]})),
            false,
        )?;
        Ok(())
    }
}

pub(crate) fn page_rows<'a>(
    page: &'a Value,
    previous: &str,
) -> Result<(&'a [Value], Option<&'a str>)> {
    let more = page["has_more"]
        .as_bool()
        .context("missing Feishu pagination status")?;
    let rows = match page["items"].as_array() {
        Some(rows) => rows.as_slice(),
        None if !more && page["items"].is_null() => &[],
        _ => anyhow::bail!("missing Feishu messages"),
    };
    if !more {
        return Ok((rows, None));
    }
    let next = page["page_token"]
        .as_str()
        .filter(|v| !v.is_empty() && *v != previous)
        .context("invalid Feishu page token")?;
    Ok((rows, Some(next)))
}

fn parse_group_message(chat: &str, raw: &Value) -> Result<GroupMessage> {
    ensure!(
        raw["chat_id"].is_null() || raw["chat_id"] == chat,
        "Feishu message belongs to another group"
    );
    let id = id_field(raw, "message_id", "om_").context("invalid Feishu message ID")?;
    let created_ms = timestamp_ms(&raw["create_time"]).context("missing Feishu message time")?;
    let thread = id_field(raw, "thread_id", "omt_");
    let txt = message_text(raw)
        .map(|m| m.text)
        .filter(|s| !s.trim().is_empty());
    let kind = raw["msg_type"].as_str().unwrap_or("message");
    let text = if raw["deleted"] == true {
        "（原消息已撤回）".into()
    } else if let Some(text) = txt {
        text
    } else {
        let content = raw["body"]["content"]
            .as_str()
            .and_then(|v| serde_json::from_str::<Value>(v).ok());
        let label = content
            .as_ref()
            .and_then(|c| c["file_name"].as_str().or(c["title"].as_str()))
            .unwrap_or(kind);
        let (_, link, _) = locator::resolve(raw, chat, thread);
        format!("[{label}] {link} ({id})")
    };
    let mut quotes = raw["quoted_message_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|s| provider_id(s, "om_"));
    let parent = ["parent_id", "reply_to", "quote_id", "quoted_message_id"]
        .iter()
        .find_map(|field| id_field(raw, field, "om_"))
        .or_else(|| {
            let only = quotes.next()?;
            quotes.next().is_none().then_some(only)
        });
    // An app sender may legitimately have an ou_ ID. Namespace it so it can
    // never match the configured user's identity when deciding an Attention.
    let human = raw["sender"]["sender_type"] == "user";
    let open_id = sender_open_id(raw).filter(|id| provider_id(id, "ou_"));
    let sender = open_id
        .or_else(|| raw["sender"]["id"].as_str())
        .unwrap_or_default();
    let author_id = if let (true, Some(open_id)) = (human, open_id) {
        open_id.into()
    } else {
        format!(
            "feishu:{kind}:{sender}",
            kind = raw["sender"]["sender_type"].as_str().unwrap_or("unknown")
        )
    };
    let author_name = raw["sender"]["sender_name"]
        .as_str()
        .or_else(|| raw["sender"]["name"].as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(if sender.is_empty() { "飞书" } else { sender })
        .to_owned();
    Ok(GroupMessage {
        id: id.into(),
        author_id,
        author_name,
        created_ms,
        created_at: created_ms.div_euclid(1000),
        text,
        parent: parent.filter(|p| *p != id).map(str::to_owned),
        thread: thread.map(str::to_owned),
        sender_kind: raw["sender"]["sender_type"]
            .as_str()
            .unwrap_or("unknown")
            .into(),
        root: id_field(raw, "root_id", "om_").map(str::to_owned),
        human: human && raw["deleted"] != true,
        mentions_tend: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_observed_user_count_establishes_a_single_human() {
        assert_eq!(
            user_count(&json!({"user_count":"1","bot_count":"8"})),
            Some(1)
        );
        assert_eq!(user_count(&json!({"user_count":2})), Some(2));
        for response in [
            json!({"bot_count":"1"}),
            json!({"user_count":-1}),
            json!({"user_count":true}),
            json!({"user_count":"unknown"}),
        ] {
            assert_eq!(user_count(&response), None);
        }
    }

    #[test]
    fn only_structured_ids_can_identify_the_current_application() {
        let bot = GroupBot {
            app_id: Some("cli_tend".into()),
            open_id: Some("ou_tend".into()),
        };
        for mention in [
            json!({"id":"cli_tend","id_type":"app_id"}),
            json!({"id":"ou_tend","id_type":"open_id"}),
            json!({"id":{"open_id":"ou_tend"}}),
        ] {
            assert!(bot.mentioned(&json!({"mentions":[mention]})));
        }
        assert!(!bot.mentioned(&json!({"mentions":[
            {"id":"ou_tend","id_type":"user_id","name":"Tend"},
            {"id":"ou_other","id_type":"open_id","name":"Tend"},
            {"id":"all","id_type":"open_id"}
        ],"body":{"content":"{\"text\":\"@Tend\"}"}})));
        assert!(!GroupBot::default().mentioned(&json!({"mentions":[{"id_type":"open_id"}]})));
        assert!(!bot.is_other_bot(&json!({"id":"ou_tend"})));
        assert!(!bot.is_other_bot(&json!({"id":"cli_tend"})));
        assert!(!bot.is_other_bot(&json!({"open_bot_id":"ou_tend"})));
        assert!(bot.is_other_bot(&json!({"id":"cli_other"})));
    }

    #[test]
    fn group_reply_retains_provider_identity_and_quote_without_a_mention() {
        let mut raw = json!({"chat_id":"oc_group","message_id":"om_child","msg_type":"text","thread_id":"omt_discuss","parent_id":"om_question","root_id":"om_root","create_time":"1795512345678","sender":{"sender_type":"user","id_type":"open_id","id":"ou_me","sender_name":"User"},"body":{"content":"{\"text\":\"agree\"}"}});
        let message = parse_group_message("oc_group", &raw).unwrap();
        assert_eq!(
            (message.created_at, message.created_ms),
            (1795512345, 1795512345678)
        );
        assert_eq!(message.text, "agree");
        assert_eq!(message.parent.as_deref(), Some("om_question"));
        assert_eq!(message.author_id, "ou_me");
        raw["sender"]["sender_type"] = json!("app");
        assert_ne!(
            parse_group_message("oc_group", &raw).unwrap().author_id,
            "ou_me"
        );
        assert!(parse_group_message("oc_other", &raw).is_err());
    }
    #[test]
    fn issue_group_card_keeps_its_own_source_link() {
        let raw = json!({
            "message_id":"om_card","msg_type":"interactive","message_position":"7",
            "create_time":"1700000000","body":{"content":json!({
                "title":"实验通知","elements":[[{"tag":"a","text":"实验","href":"https://example.invalid/a"}]]
            }).to_string()}
        });
        let message = parse_group_message("oc_group", &raw).unwrap();
        assert_eq!(
            message.text,
            "[实验通知] https://applink.feishu.cn/client/chat/open?openChatId=oc_group&position=7 (om_card)"
        );
        assert!(super::super::visible_message_text(&raw).is_none());
    }

    #[test]
    fn files_remain_identifiable_and_pagination_requires_progress() {
        let raw = json!({"chat_id":"oc_group","message_id":"om_file","msg_type":"file","create_time":"1700000000","body":{"content":"{\"file_name\":\"evidence.pdf\"}"}});
        let text = parse_group_message("oc_group", &raw).unwrap().text;
        assert!(text.contains("evidence.pdf") && text.contains("om_file"));
        assert!(
            page_rows(
                &json!({"has_more":true,"items":[],"page_token":"again"}),
                "again"
            )
            .is_err()
        );
        assert!(page_rows(&json!({}), "").is_err());
        assert_eq!(
            page_rows(&json!({"has_more":false}), "").unwrap().0.len(),
            0
        );
    }
}
