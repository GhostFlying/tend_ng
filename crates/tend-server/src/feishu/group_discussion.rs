use super::{Reader, page_rows, provider_id, visible_message_text};
use crate::store::{
    Store,
    group_discussion::{Group, Mention},
};
use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    bot_open_id: String,
    verification_token: String,
}

#[derive(Clone)]
pub(crate) struct Gateway {
    reader: Reader,
    app: String,
    bot: String,
    token: [u8; 32],
}

impl Gateway {
    pub(super) fn new(config: Config, reader: Reader, app: &str) -> Result<Self> {
        ensure!(
            provider_id(&config.bot_open_id, "ou_") && !config.verification_token.trim().is_empty(),
            "invalid Discussion bot identity or verification token"
        );
        Ok(Self {
            reader,
            app: app.into(),
            bot: config.bot_open_id,
            token: Sha256::digest(config.verification_token.as_bytes()).into(),
        })
    }
    pub(crate) fn callback(&self, store: &mut Store, body: &Value) -> Result<(u16, Value)> {
        let challenge = body["type"] == "url_verification";
        let header = &body["header"];
        let token = if challenge {
            &body["token"]
        } else {
            &header["token"]
        };
        if !token
            .as_str()
            .is_some_and(|t| Sha256::digest(t.as_bytes())[..] == self.token)
        {
            return Ok(crate::api_error(403, "Invalid Feishu verification token"));
        }
        if challenge {
            return Ok(match body["challenge"].as_str() {
                Some(c) => (200, json!({"challenge":c})),
                None => crate::api_error(400, "Missing challenge"),
            });
        }
        if body["schema"] != "2.0" || header["app_id"] != self.app {
            return Ok(crate::api_error(
                403,
                "Unexpected Feishu application or schema",
            ));
        }
        let event = &body["event"];
        let accepted = (200, json!({}));
        let (chat, name, mention) = match header["event_type"].as_str() {
            Some("im.chat.member.bot.added_v1") => (
                &event["chat_id"],
                event["name"].as_str().unwrap_or_default(),
                None,
            ),
            Some("im.message.receive_v1") => {
                let m = &event["message"];
                if m["chat_type"] != "group"
                    || event["sender"]["sender_type"] != "user"
                    || event["sender"]["sender_id"]["open_id"] != self.reader.owner_open_id
                    || !m["mentions"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|v| v["id"]["open_id"] == self.bot)
                {
                    return Ok(accepted);
                }
                let id = |field: &str, prefix: &str| {
                    m[field]
                        .as_str()
                        .filter(|s| provider_id(s, prefix))
                        .map(str::to_owned)
                };
                let Some(message_id) = id("message_id", "om_") else {
                    return Ok(crate::api_error(400, "Missing message ID"));
                };
                let Some(created_ms) = m["create_time"]
                    .as_str()
                    .and_then(|s| s.parse::<i64>().ok())
                    .filter(|ms| *ms > 0)
                else {
                    return Ok(crate::api_error(400, "Missing message time"));
                };
                let raw = json!({"msg_type":m["message_type"],"body":{"content":m["content"]},"mentions":m["mentions"]});
                let text = visible_message_text(&raw).unwrap_or_else(|| {
                    format!(
                        "[{}] {}",
                        m["message_type"].as_str().unwrap_or("message"),
                        m["content"].as_str().unwrap_or_default()
                    )
                });
                (
                    &m["chat_id"],
                    "",
                    Some(Mention {
                        id: message_id,
                        sender: self.reader.owner_open_id.clone(),
                        text,
                        created_ms,
                        parent: id("parent_id", "om_"),
                        root: id("root_id", "om_"),
                        thread: id("thread_id", "omt_"),
                    }),
                )
            }
            _ => return Ok(accepted),
        };
        let Some(chat) = chat.as_str().filter(|c| provider_id(c, "oc_")) else {
            return Ok(crate::api_error(400, "Invalid group ID"));
        };
        store.feishu_discussion_event(
            &Group {
                chat: chat.into(),
                app: self.app.clone(),
                owner: self.reader.owner_open_id.clone(),
                bot: self.bot.clone(),
            },
            name,
            mention.as_ref(),
        )?;
        Ok(accepted)
    }

    pub(crate) fn verify(&self, g: &Group) -> Result<()> {
        ensure!(
            self.app == g.app && self.bot == g.bot && self.reader.owner_open_id == g.owner,
            "source group profile changed"
        );
        let bot = self.reader.group_bot();
        ensure!(
            bot.app_id.as_ref() == Some(&g.app) && bot.open_id.as_ref() == Some(&g.bot),
            "dedicated bot identity unavailable"
        );
        Ok(())
    }

    pub(crate) fn send(&self, g: &Group, key: &str, target: &str, text: &str) -> Result<String> {
        self.verify(g)?;
        self.reader.group_send(&g.chat, Some(target), key, text)
    }

    pub(crate) fn history(&self, store: &mut Store, g: &Group, args: &Value) -> Result<Value> {
        self.verify(g)?;
        let mut params = json!({"container_id_type":"chat","container_id":g.chat,"sort_type":"ByCreateTimeDesc","page_size":10});
        let container = if let Some(thread) = args["thread_id"].as_str() {
            ensure!(
                provider_id(thread, "omt_")
                    && store.known_group_history_key(&g.chat, "thread", thread)?,
                "unknown thread in this group"
            );
            params["container_id_type"] = json!("thread");
            params["container_id"] = json!(thread);
            thread
        } else {
            g.chat.as_str()
        };
        let token = args["page_token"].as_str().unwrap_or_default();
        if !token.is_empty() {
            ensure!(
                store.known_group_history_key(&g.chat, container, token)?,
                "unknown page cursor for this container"
            );
            params["page_token"] = json!(token);
        }
        let data = self.reader.group_bot_api(
            "GET",
            "/open-apis/im/v1/messages",
            Some(params),
            None,
            false,
        )?;
        let (rows, next) = page_rows(&data, token)?;
        ensure!(
            rows.iter()
                .all(|r| r["chat_id"].as_str().is_none_or(|chat| chat == g.chat)),
            "unexpected history container"
        );
        store.save_group_history_page(&g.chat, container, rows, next)?;
        Ok(
            json!({"chat_id":g.chat,"identity":"bot","items":rows,"next_page_token":next,
            "visibility":"仅含飞书对该 Bot 开放的记录。群设置、入群时间和话题权限可能限制历史范围。"}),
        )
    }
}
