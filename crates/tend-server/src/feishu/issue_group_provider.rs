use super::{
    CardContent, Reader, locator, message_text, provider_id, provider_process, sender_open_id,
    timestamp_ms,
};
use crate::store::feishu_realtime::{
    EntryHistoryCursor, EntryLookup, EntryNotice, GroupPostLocation, ProgressRecovery,
};
use anyhow::{Context, Result, anyhow, ensure};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    cell::OnceCell,
    collections::HashSet,
    time::{Duration, Instant},
};

pub(super) enum ReviewMembership {
    PendingApproval,
    Joined(Option<u64>),
}

#[derive(PartialEq, Eq)]
pub(super) enum GroupEdit {
    Applied,
    Missing,
    Rejected,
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
    pub(super) fn mentioned(&self, raw: &Value) -> bool {
        raw["mentions"].as_array().into_iter().flatten().any(|m| {
            let (target, id) = match m["id_type"].as_str() {
                Some("app_id") => (self.app_id.as_deref(), m["id"].as_str()),
                Some("open_id") => (self.open_id.as_deref(), m["id"].as_str()),
                None if m["id"].is_object() => {
                    (self.open_id.as_deref(), m["id"]["open_id"].as_str())
                }
                None => (self.open_id.as_deref(), m["id"].as_str()),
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

pub(super) struct GroupPostReceipt {
    pub(super) id: String,
    pub(super) location: Option<GroupPostLocation>,
    pub(super) sent_ms: Option<i64>,
}

impl GroupPostReceipt {
    fn read(message: &Value) -> Option<Self> {
        Some(Self {
            id: id_field(message, "message_id", "om_")?.into(),
            location: group_message_location(message).ok(),
            sent_ms: timestamp_ms(&message["create_time"]).filter(|&ms| ms > 0),
        })
    }
}

fn group_message_location(message: &Value) -> Result<GroupPostLocation> {
    match &message["thread_id"] {
        Value::Null => Ok(GroupPostLocation::Chat),
        Value::String(id) if id.is_empty() => Ok(GroupPostLocation::Chat),
        Value::String(id) if provider_id(id, "omt_") => Ok(GroupPostLocation::Thread(id.clone())),
        _ => anyhow::bail!("invalid Feishu topic ID"),
    }
}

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
            && response["error"]["code"]
                .as_i64()
                .and_then(provider_process::message_edit_refusal)
                .is_some()
        {
            // Preserve the difference between a missing original and a post
            // that still exists but cannot be edited.
            return Ok(response["error"]["code"].clone());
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
        let mut body = json!({"name": title, "owner_id": self.owner_open_id,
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

    pub(super) fn group_rename(&self, chat: &str, title: &str) -> Result<()> {
        ensure!(provider_id(chat, "oc_"), "invalid Feishu group ID");
        self.group_bot_api(
            "PUT",
            &format!("/open-apis/im/v1/chats/{chat}"),
            None,
            Some(json!({"name": title})),
            false,
        )?;
        Ok(())
    }

    pub(super) fn group_has_title(&self, chat: &str, title: &str) -> Result<bool> {
        Ok(self.group_details(chat)?["name"].as_str() == Some(title))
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

    // Called only by the history sweep after its profile identity check.
    pub(super) fn review_group_check_verified(
        &self,
        chat: &str,
        app: &str,
        pending: bool,
    ) -> Result<ReviewMembership> {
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
        GroupBot {
            app_id: Some(app.to_owned()),
            open_id: self.group_bot_open_id().ok().flatten(),
        }
    }

    pub(super) fn group_bot_open_id(&self) -> Result<Option<String>> {
        let data = self.group_bot_api("GET", "/open-apis/bot/v3/info", None, None, false)?;
        // Older CLIs omit this field. A failed request is not evidence that
        // the field is absent and must not activate the configured fallback.
        let value = data["bot"].get("open_id").or_else(|| data.get("open_id"));
        value
            .filter(|id| !id.is_null())
            .map(|id| {
                id.as_str()
                    .filter(|id| provider_id(id, "ou_"))
                    .map(str::to_owned)
                    .context("invalid Feishu Bot Info identity")
            })
            .transpose()
    }

    pub(super) fn group_message_original(
        &self,
        chat: &str,
        id: &str,
        sender: &str,
    ) -> Result<Value> {
        let data = self.group_bot_api(
            "GET",
            &format!("/open-apis/im/v1/messages/{id}"),
            None,
            None,
            false,
        )?;
        let raw = data["items"].get(0).unwrap_or(&data);
        ensure!(
            raw["message_id"] == id
                && raw["chat_id"] == chat
                && raw["sender"]["id"] == sender
                && raw["sender"]["sender_type"] == "user"
                && raw["deleted"] != true,
            "unexpected Feishu message original"
        );
        Ok(raw.clone())
    }

    // Called only by the history sweep after its profile identity check.
    pub(super) fn group_messages_verified(
        &self,
        chat: &str,
        start_seconds: i64,
        end_seconds: i64,
        page: Option<&str>,
        bot: &OnceCell<GroupBot>,
        mut skip_search_detail: impl FnMut(&str) -> Result<bool>,
    ) -> Result<(Vec<GroupMessage>, Option<String>)> {
        ensure!(
            provider_id(chat, "oc_") && start_seconds <= end_seconds,
            "invalid Feishu group window"
        );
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
                    let id = id_field(meta, "message_id", "om_")
                        .context("missing Feishu search result ID")?;
                    if !skip_search_detail(id)? {
                        ids.insert(id);
                    }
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

    // Called only by the history sweep after its profile identity check.
    pub(super) fn review_originals_verified(
        &self,
        chat: &str,
        ids: &[String],
        bot: &OnceCell<GroupBot>,
    ) -> Result<Vec<GroupMessage>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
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

    pub(super) fn group_send(&self, chat: &str, key: &str, text: &str) -> Result<String> {
        let mut body = text_body(text);
        body["uuid"] = json!(request_key(key)?);
        body["receive_id"] = json!(chat);
        Ok(self.send_group_body(chat, body)?.id)
    }

    pub(super) fn group_send_post(&self, chat: &str, key: &str, content: &str) -> Result<String> {
        Ok(self.group_post_receipt(chat, key, content)?.id)
    }

    pub(super) fn group_post_receipt(
        &self,
        chat: &str,
        key: &str,
        content: &str,
    ) -> Result<GroupPostReceipt> {
        let body = post_body(chat, &request_key(key)?, content);
        ensure!(
            body.to_string().len() < POST_REQUEST_LIMIT,
            "Feishu group post exceeds request budget"
        );
        self.send_group_body(chat, body)
    }

    // Only prepared pre-v116 deliveries carry a provider reply placement.
    pub(super) fn retry_group_reply(
        &self,
        parent: &str,
        in_thread: bool,
        key: &str,
        post: bool,
        text: &str,
    ) -> Result<GroupPostReceipt> {
        ensure!(
            provider_id(parent, "om_"),
            "invalid legacy Feishu reply target"
        );
        let mut body = if post {
            let mut body = post_body("", &request_key(key)?, text);
            body.as_object_mut().unwrap().remove("receive_id");
            body
        } else {
            let mut body = text_body(text);
            body["uuid"] = json!(request_key(key)?);
            body
        };
        body["reply_in_thread"] = json!(in_thread);
        let data = self.group_bot_api(
            "POST",
            &format!("/open-apis/im/v1/messages/{parent}/reply"),
            None,
            Some(body),
            false,
        )?;
        GroupPostReceipt::read(&data).context("missing original-route Feishu delivery ID")
    }

    fn send_group_body(&self, chat: &str, body: Value) -> Result<GroupPostReceipt> {
        ensure!(provider_id(chat, "oc_"), "invalid Feishu group ID");
        let data = self.group_bot_api(
            "POST",
            "/open-apis/im/v1/messages",
            Some(json!({"receive_id_type":"chat_id"})),
            Some(body),
            false,
        )?;
        GroupPostReceipt::read(&data).context("missing delivered Feishu message ID")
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
        if data.is_number() {
            return Ok(false);
        }
        ensure!(data["message_id"] == id, "missing edited Feishu message ID");
        Ok(true)
    }

    pub(super) fn group_edit_post(&self, id: &str, content: &str) -> Result<GroupEdit> {
        ensure!(provider_id(id, "om_"), "invalid Feishu progress message ID");
        let data = self.group_bot_api(
            "PUT",
            &format!("/open-apis/im/v1/messages/{id}"),
            None,
            Some(json!({"msg_type":"post","content":content})),
            true,
        )?;
        match data
            .as_i64()
            .and_then(provider_process::message_edit_refusal)
        {
            Some(provider_process::MessageEditRefusal::Missing) => return Ok(GroupEdit::Missing),
            Some(provider_process::MessageEditRefusal::Limited) => return Ok(GroupEdit::Rejected),
            _ => (),
        }
        ensure!(data["message_id"] == id, "missing Feishu post edit receipt");
        Ok(GroupEdit::Applied)
    }

    pub(crate) fn group_entry_card(
        &self,
        notice: &crate::store::feishu_realtime::EntryNotice,
        interactive: bool,
    ) -> Result<String> {
        let body = json!({"receive_id":notice.owner,"msg_type":"interactive",
            "content":notice.content(interactive).to_string(),"uuid":request_key(&notice.key())?});
        let mut command = provider_process::command(
            &self.cli,
            std::time::Duration::from_secs(5),
            std::time::Duration::from_millis(250),
        )
        .map_err(|_| EntryNotDispatched)?;
        command.args([
            provider_process::BOT_ERROR_CODE,
            "api",
            "POST",
            "/open-apis/im/v1/messages",
            "--as",
            "bot",
            "--params",
            r#"{"receive_id_type":"open_id"}"#,
            "--data",
            &body.to_string(),
        ]);
        if let Some(profile) = &self.profile {
            command.args(["--profile", profile]);
        }
        let child = provider_process::start(command).map_err(|_| EntryNotDispatched)?;
        let dispatched = child.dispatched();
        let output = child.output(None);
        if !dispatched {
            return Err(EntryNotDispatched.into());
        }
        let response: Value = serde_json::from_slice(&output?)?;
        ensure!(
            response["identity"] == "bot",
            "missing group entry bot identity"
        );
        // Explicit validation/authorization errors mean the provider did not
        // create a message. A timeout, duplicate UUID or missing receipt does not.
        if response["ok"] == false
            && matches!(
                response["error"]["code"].as_i64(),
                Some(230001 | 230002 | 230006 | 230013)
            )
        {
            return Err(EntryNotDispatched.into());
        }
        ensure!(response["ok"] == true, "Feishu entry card declined");
        Ok(id_field(&response["data"], "message_id", "om_")
            .context("missing Feishu group entry card receipt")?
            .into())
    }

    pub(crate) fn find_group_entry(
        &self,
        notice: &EntryNotice,
        chat: Option<&str>,
    ) -> Result<EntryLookup> {
        let reader = self.bounded(std::time::Duration::from_secs(4));
        let saved = notice.scan.as_ref();
        if let Some(scan) = saved
            && chat.is_some_and(|chat| chat != scan.chat)
        {
            return Ok(EntryLookup::Restart);
        }
        let chat = if let Some(chat) = chat.or_else(|| saved.map(|s| s.chat.as_str())) {
            chat
        } else {
            reader.group_identity()?;
            let bot = reader.group_bot();
            ensure!(
                bot.app_id.as_deref() == Some(&notice.app),
                "unexpected group entry bot"
            );
            let bot = bot.open_id.context("missing group entry bot open ID")?;
            let response = reader
                .access()
                .read(&[
                    "api",
                    "POST",
                    "/open-apis/im/v1/chat_p2p/batch_query",
                    "--as",
                    "user",
                    "--params",
                    r#"{"chatter_id_type":"open_id"}"#,
                    "--data",
                    &json!({"chatter_ids":[bot]}).to_string(),
                ])
                .map_err(|_| anyhow!("Feishu entry DM lookup failed"))?;
            ensure!(
                response["ok"] == true && response["identity"] == "user",
                "Feishu entry DM unavailable"
            );
            let rooms = response["data"]["p2p_chats"]
                .as_array()
                .context("missing Feishu entry DM lookup")?;
            let room = match rooms.as_slice() {
                [] => return Ok(EntryLookup::Absent),
                [room] => room,
                _ => anyhow::bail!("ambiguous Feishu entry DM lookup"),
            };
            // Commit the authenticated destination even when history is slow.
            // An empty page token starts the fixed window at its first page.
            return Ok(EntryLookup::More(EntryHistoryCursor {
                chat: id_field(room, "chat_id", "oc_")
                    .context("missing Feishu entry DM ID")?
                    .to_owned(),
                until: super::now() + 1,
                page: String::new(),
            }));
        };

        // Checkpoint each successful page. The provider token belongs to this
        // exact chat, window and sort order, even across a Server restart.
        Ok(reader
            .marker_history_page(
                chat,
                None,
                &notice.app,
                "interactive",
                &notice.marker(),
                notice.started.context("notice was not attempted")?,
                saved.map_or(super::now() + 1, |s| s.until),
                saved.map_or("", |s| s.page.as_str()),
            )?
            .map(|receipt| receipt.id))
    }

    pub(super) fn marker_history_page(
        &self,
        chat: &str,
        thread: Option<&str>,
        app: &str,
        kind: &str,
        marker: &str,
        started: i64,
        until: i64,
        prior: &str,
    ) -> Result<EntryLookup<GroupPostReceipt>> {
        let mut params = if let Some(thread) = thread {
            ensure!(provider_id(thread, "omt_"), "invalid Feishu recovery topic");
            json!({"container_id_type":"thread","container_id":thread,"page_size":50,
                "card_msg_content_type":"raw_card_content"})
        } else {
            let mut params = chat_recovery_params(chat, started)?;
            params["end_time"] = json!(until.to_string());
            params
        };
        if !prior.is_empty() {
            params["page_token"] = json!(prior);
        }
        let response = self
            .access()
            .read(&[
                provider_process::BOT_ERROR_CODE,
                "api",
                "GET",
                "/open-apis/im/v1/messages",
                "--as",
                "bot",
                "--params",
                &params.to_string(),
            ])
            .map_err(|_| anyhow!("Feishu message history unavailable"))?;
        ensure!(
            response["identity"] == "bot",
            "Feishu message history identity unavailable"
        );
        if !prior.is_empty() && response["ok"] == false && response["error"]["code"] == 230001 {
            // A rejected continuation is not evidence of absence.
            return Ok(EntryLookup::Restart);
        }
        ensure!(response["ok"] == true, "Feishu message history declined");
        let data = &response["data"];
        if !prior.is_empty() && data["has_more"] == true && data["page_token"] == prior {
            return Ok(EntryLookup::Restart);
        }
        let (rows, next) = page_rows(data, prior)?;
        if let Some(receipt) = own_marker(rows, chat, app, kind, marker) {
            Ok(EntryLookup::Found(receipt))
        } else if let Some(page) = next {
            Ok(EntryLookup::More(EntryHistoryCursor {
                chat: chat.into(),
                until,
                page: page.into(),
            }))
        } else {
            Ok(EntryLookup::Absent)
        }
    }

    fn group_message(&self, chat: &str, id: &str) -> Result<Value> {
        ensure!(provider_id(id, "om_"), "invalid Feishu message ID");
        let data = self.group_bot_api(
            "GET",
            &format!("/open-apis/im/v1/messages/{id}"),
            None,
            None,
            false,
        )?;
        data["items"]
            .as_array()
            .and_then(|rows| rows.as_slice().first().filter(|_| rows.len() == 1))
            .filter(|m| m["message_id"] == id && m["chat_id"] == chat && m["deleted"] != true)
            .cloned()
            .context("Feishu message unavailable")
    }

    pub(super) fn group_has_post(&self, chat: &str, id: &str, content: &str) -> Result<bool> {
        let message = self.group_message(chat, id)?;
        let Some(body) = message["body"]["content"].as_str() else {
            return Ok(false);
        };
        let current: Value = serde_json::from_str(body)?;
        let desired: Value = serde_json::from_str(content)?;
        Ok(message["msg_type"] == "post"
            && current.get("zh_cn").unwrap_or(&current) == desired.get("zh_cn").unwrap_or(&desired))
    }

    pub(super) fn group_message_location(&self, chat: &str, id: &str) -> Result<GroupPostLocation> {
        group_message_location(&self.group_message(chat, id)?)
    }

    pub(super) fn find_own_message(
        &self,
        chat: &str,
        route: ProgressRecovery<'_>,
        app: &str,
        started: i64,
        marker: &str,
    ) -> Result<Option<GroupPostReceipt>> {
        let inbox_topic = route.inbox_thread.map(GroupPostLocation::Thread);
        let first_topic = match route.attempt {
            Some(location @ GroupPostLocation::Thread(_)) => Some(location),
            Some(GroupPostLocation::Chat) => None,
            // Legacy quoted sends always requested a topic.
            None => inbox_topic.as_ref(),
        };
        let later_topic = inbox_topic
            .as_ref()
            .filter(|location| Some(*location) != first_topic);
        let unresolved_parent = route.reply.filter(|_| inbox_topic.is_none());
        // Reserve time for every distinct container. Parent resolution gets
        // its own slice and reserves another for a newly discovered topic.
        let mut remaining_reads = 1
            + u32::from(first_topic.is_some())
            + u32::from(later_topic.is_some())
            + 2 * u32::from(unresolved_parent.is_some());
        let deadline = Instant::now() + Duration::from_secs(2);
        let deadline = self.deadline.map_or(deadline, |outer| outer.min(deadline));
        let next_slice = |remaining_reads: &mut u32| {
            let budget = deadline.saturating_duration_since(Instant::now()) / *remaining_reads;
            *remaining_reads -= 1;
            self.bounded(budget)
        };
        let mut incomplete = None;
        let mut scan = |location: &GroupPostLocation, remaining_reads: &mut u32| {
            let reader = next_slice(remaining_reads);
            let result = match location {
                GroupPostLocation::Chat => chat_recovery_params(chat, started),
                GroupPostLocation::Thread(thread) => Ok(json!({"container_id_type":"thread",
                    "container_id":thread,"page_size":50,"card_msg_content_type":"raw_card_content"})),
            }
            .and_then(|params| reader.scan_own_progress(chat, app, marker, params));
            match result {
                Ok(receipt) => receipt.map(|mut receipt| {
                    receipt.location = Some(location.clone());
                    receipt
                }),
                Err(err) => {
                    incomplete = Some(err);
                    None
                }
            }
        };
        if let Some(location) = first_topic
            && let Some(found) = scan(location, &mut remaining_reads)
        {
            return Ok(Some(found));
        }
        if let Some(found) = scan(&GroupPostLocation::Chat, &mut remaining_reads) {
            return Ok(Some(found));
        }
        if let Some(location) = later_topic
            && let Some(found) = scan(location, &mut remaining_reads)
        {
            return Ok(Some(found));
        }
        // A main-timeline target can gain a topic after our first POST, and
        // Feishu may have used an existing topic even for a false request.
        // Never count those receipts absent until both plausible containers
        // have completed a scan.
        if let Some(parent) = unresolved_parent {
            let location = next_slice(&mut remaining_reads).group_message_location(chat, parent)?;
            if location.in_thread()
                && Some(&location) != first_topic
                && let Some(found) = scan(&location, &mut remaining_reads)
            {
                return Ok(Some(found));
            }
        }
        incomplete.map_or(Ok(None), Err)
    }

    fn scan_own_progress(
        &self,
        chat: &str,
        app: &str,
        marker: &str,
        mut params: Value,
    ) -> Result<Option<GroupPostReceipt>> {
        let mut cursor = String::new();
        for _ in 0..20 {
            if !cursor.is_empty() {
                params["page_token"] = json!(cursor);
            }
            let data = self.group_bot_api(
                "GET",
                "/open-apis/im/v1/messages",
                Some(params.clone()),
                None,
                false,
            )?;
            let (rows, next) = page_rows(&data, &cursor)?;
            if let Some(receipt) = own_marker(rows, chat, app, "post", marker) {
                return Ok(Some(receipt));
            }
            let Some(next) = next else {
                return Ok(None);
            };
            cursor = next.into();
        }
        anyhow::bail!("incomplete Feishu recovery history")
    }

    pub(super) fn group_processing(
        &self,
        target: &str,
        app: &str,
        add: bool,
        still_wants_add: impl FnOnce() -> Result<bool>,
    ) -> Result<()> {
        ensure!(provider_id(target, "om_"), "invalid Feishu reaction target");
        let path = format!("/open-apis/im/v1/messages/{target}/reactions");
        let mut token = None;
        let mut seen = std::collections::HashSet::new();
        loop {
            let mut params = json!({"reaction_type":"OnIt","page_size":50});
            if let Some(t) = &token {
                params["page_token"] = json!(t);
            }
            let data = self.group_bot_api("GET", &path, Some(params), None, false)?;
            let (rows, next) = page_rows(&data, token.as_deref().unwrap_or_default())?;
            if let Some(own) = rows.iter().find(|r| {
                r["operator"]["operator_type"] == "app"
                    && r["operator"]["operator_id"] == app
                    && r["reaction_type"]["emoji_type"] == "OnIt"
            }) {
                if !add {
                    let id = own["reaction_id"]
                        .as_str()
                        .filter(|s| protocol::valid_id(s))
                        .context("invalid Feishu reaction ID")?;
                    self.group_bot_api("DELETE", &format!("{path}/{id}"), None, None, false)?;
                }
                return Ok(());
            }
            let Some(next) = next else { break };
            ensure!(
                seen.insert(next.to_owned()),
                "Feishu repeated a reaction page cursor"
            );
            token = Some(next.to_owned());
        }
        if add && still_wants_add()? {
            self.group_bot_api(
                "POST",
                &path,
                None,
                Some(json!({"reaction_type":{"emoji_type":"OnIt"}})),
                false,
            )?;
        }
        Ok(())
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

#[derive(Debug)]
pub(crate) struct EntryNotDispatched;
impl std::fmt::Display for EntryNotDispatched {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Feishu entry card was not dispatched")
    }
}
impl std::error::Error for EntryNotDispatched {}

fn chat_recovery_params(chat: &str, started: i64) -> Result<Value> {
    ensure!(provider_id(chat, "oc_"), "invalid Feishu recovery chat");
    Ok(
        json!({"container_id_type":"chat","container_id":chat,"page_size":50,
              "card_msg_content_type":"raw_card_content", "sort_type":"ByCreateTimeAsc",
              "start_time":(started-3).max(0).to_string()}),
    )
}

fn own_marker(
    rows: &[Value],
    chat: &str,
    app: &str,
    kind: &str,
    marker: &str,
) -> Option<GroupPostReceipt> {
    rows.iter().find_map(|m| {
        (m["chat_id"].as_str().is_none_or(|id| id == chat)
            && m["sender"]["sender_type"] == "app"
            && m["sender"]["id"] == app
            && m["deleted"] != true
            && m["msg_type"] == kind
            && m["body"]["content"]
                .as_str()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .is_some_and(|v| has_marker(&v, marker)))
        .then(|| GroupPostReceipt::read(m))
        .flatten()
    })
}

fn has_marker(v: &Value, marker: &str) -> bool {
    match v {
        Value::String(s) => s == marker,
        Value::Array(a) => a.iter().any(|v| has_marker(v, marker)),
        Value::Object(o) => o.values().any(|v| has_marker(v, marker)),
        _ => false,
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
