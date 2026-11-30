use super::{
    Reader, locator, message_text, provider_id, provider_process, sender_open_id, timestamp_ms,
};
use anyhow::{Context, Result, anyhow, ensure};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

pub(super) struct GroupMessage {
    pub(super) id: String,
    pub(super) author_id: String,
    pub(super) author_name: String,
    pub(super) created_ms: i64,
    pub(super) created_at: i64,
    pub(super) text: String,
    pub(super) parent: Option<String>,
    pub(super) thread: Option<String>,
}

fn id_field<'a>(raw: &'a Value, field: &str, prefix: &str) -> Option<&'a str> {
    raw[field].as_str().filter(|id| provider_id(id, prefix))
}

fn request_key(key: &str) -> Result<String> {
    ensure!(!key.is_empty(), "missing Feishu operation key");
    // The provider accepts at most 50 characters for a send UUID.
    Ok(format!("{:x}", Sha256::digest(key.as_bytes()))[..48].to_owned())
}

fn text_body(text: &str) -> Value {
    json!({"msg_type":"text", "content":json!({"text":text}).to_string()})
}

impl Reader {
    fn group_identity(&self) -> Result<()> {
        self.access()
            .verify_identity()
            .map(|_| ())
            .map_err(|_| anyhow!("Feishu user identity unavailable or changed"))
    }

    fn group_bot_api(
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

    pub(super) fn group_check(&self, chat: &str) -> Result<()> {
        ensure!(provider_id(chat, "oc_"), "invalid Feishu group ID");
        self.group_identity()?;
        let path = format!("/open-apis/im/v1/chats/{chat}");
        let data = self
            .access()
            .message_api(&path, json!({}))
            .map_err(|_| anyhow!("Feishu group unavailable"))?;
        ensure!(
            data["chat_mode"] == "group" && data["chat_type"] == "private",
            "expected a private Feishu group"
        );
        let member = format!("{path}/members/is_in_chat");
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
        Ok(())
    }

    pub(super) fn group_messages(
        &self,
        chat: &str,
        start_seconds: i64,
        end_seconds: i64,
        page: Option<&str>,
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
        let (mut native, next) = match stage {
            "history" => {
                let mut params = json!({"container_id_type":"chat","container_id":chat,"page_size":50,
                    "sort_type":"ByCreateTimeAsc","start_time":start_seconds.to_string(),"end_time":end_seconds.to_string()});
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
                        .mget(&ordered)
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
        // A response can be lost after the bot successfully sent it. Suppress
        // our own app on the provider identity even before a message receipt exists.
        if native.iter().any(|r| r["sender"]["sender_type"] == "app") {
            let identity = access
                .read(&["whoami", "--as", "bot"])
                .map_err(|_| anyhow!("Feishu bot identity unavailable"))?;
            ensure!(
                identity["brand"] == "feishu"
                    && identity["identity"] == "bot"
                    && identity["available"] == true,
                "Feishu bot unavailable"
            );
            let app = id_field(&identity, "appId", "cli_").context("Feishu bot app ID missing")?;
            let needs_open_id = native.iter().any(|r| {
                r["sender"]["sender_type"] == "app"
                    && sender_open_id(r).is_some_and(|id| provider_id(id, "ou_"))
            });
            let bot = if needs_open_id {
                let data =
                    self.group_bot_api("GET", "/open-apis/bot/v3/info", None, None, false)?;
                Some(
                    id_field(&data, "open_id", "ou_")
                        .context("Feishu bot Open ID missing")?
                        .to_owned(),
                )
            } else {
                None
            };
            native.retain(|raw| {
                let sender = sender_open_id(raw);
                raw["sender"]["sender_type"] != "app"
                    || !(sender == Some(app) || bot.as_deref().is_some_and(|id| sender == Some(id)))
            });
        }
        let messages = native
            .iter()
            .map(|raw| parse_group_message(chat, raw))
            .collect::<Result<Vec<_>>>()?;
        Ok((messages, next))
    }

    pub(super) fn group_send(&self, chat: &str, key: &str, text: &str) -> Result<String> {
        ensure!(provider_id(chat, "oc_"), "invalid Feishu group ID");
        let mut body = text_body(text);
        body["uuid"] = json!(request_key(key)?);
        body["receive_id"] = json!(chat);
        let data = self.group_bot_api(
            "POST",
            "/open-apis/im/v1/messages",
            Some(json!({"receive_id_type":"chat_id"})),
            Some(body),
            false,
        )?;
        Ok(id_field(&data, "message_id", "om_")
            .context("missing delivered Feishu message ID")?
            .into())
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

fn page_rows<'a>(page: &'a Value, previous: &str) -> Result<(&'a [Value], Option<&'a str>)> {
    let more = page["has_more"]
        .as_bool()
        .context("missing Feishu pagination status")?;
    let rows = match page["items"].as_array() {
        Some(rows) => rows.as_slice(),
        None if !more && page["items"].is_null() => &[],
        _ => anyhow::bail!("missing Feishu group messages"),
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
    let sender = sender_open_id(raw).unwrap_or_default();
    let author_id = if raw["sender"]["sender_type"] == "user" && provider_id(sender, "ou_") {
        sender.into()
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
    })
}

#[cfg(test)]
mod tests {
    use super::*;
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
