use super::{Reader, message_text, page_rows, provider_id};
use crate::store::{
    Store,
    direct_issues::Admission,
    feishu_groups::Incoming,
    feishu_realtime::new_prompt,
    group_source::{Group, Mention},
};
use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

use super::event_hub::{
    CARD, Generation, LiveMessage, MEMBER_ADDED, MEMBER_DELETED, MENU, MESSAGE,
};

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    LongConnection,
    Poll,
    Webhook,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    mode: Option<Mode>,
    bot_open_id: Option<String>,
    verification_token: Option<String>,
}

#[derive(Clone)]
pub(crate) struct Gateway {
    reader: Reader,
    app: String,
    bot: Option<String>,
    token: Option<[u8; 32]>,
    identity: Identity,
}

#[derive(Clone, Default)]
struct Identity {
    generation: u64,
    checked: Option<Instant>,
    refresh: bool,
    evidence: Option<BotIdentity>,
}

#[derive(Clone)]
enum BotIdentity {
    Mismatch,
    Verified(Option<String>),
}

impl Gateway {
    pub(super) fn new(config: Config, reader: Reader, app: &str) -> Result<Option<Self>> {
        let mode = config
            .mode
            .unwrap_or(if config.verification_token.is_some() {
                Mode::Webhook
            } else {
                Mode::LongConnection
            });
        ensure!(
            config
                .bot_open_id
                .as_deref()
                .is_none_or(|id| provider_id(id, "ou_")),
            "invalid Feishu bot open ID"
        );
        let token = match mode {
            Mode::Webhook => {
                let token = config.verification_token.filter(|s| !s.trim().is_empty());
                ensure!(
                    config.bot_open_id.is_some() && token.is_some(),
                    "Feishu webhook requires bot_open_id and a non-empty verification_token"
                );
                token.map(|t| Sha256::digest(t.as_bytes()).into())
            }
            Mode::Poll | Mode::LongConnection => {
                ensure!(
                    config.verification_token.is_none(),
                    "Feishu verification_token is only used in webhook mode"
                );
                if matches!(mode, Mode::Poll) {
                    return Ok(None);
                }
                None
            }
        };
        Ok(Some(Self {
            reader,
            app: app.into(),
            bot: config.bot_open_id,
            token,
            identity: Default::default(),
        }))
    }

    pub(crate) fn webhook(&self) -> bool {
        self.token.is_some()
    }

    fn checked_identity(&mut self, generation: &Generation) -> Result<BotIdentity> {
        let identity = &mut self.identity;
        if identity.generation != generation.serial {
            *identity = Identity {
                generation: generation.serial,
                ..Identity::default()
            };
        }
        if let Some(evidence) = &identity.evidence
            && (!identity.refresh
                || identity
                    .checked
                    .is_some_and(|t| t.elapsed() < Duration::from_secs(1)))
        {
            return Ok(evidence.clone());
        }
        let evidence = match generation.verify() {
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                BotIdentity::Mismatch
            }
            Err(error) => return Err(error.into()),
            Ok(()) => {
                let actual = self
                    .reader
                    .bounded(Duration::from_secs(3))
                    .group_bot_open_id()?;
                identity.refresh = actual.is_none();
                if let (Some(pin), Some(actual)) = (&self.bot, &actual)
                    && pin != actual
                {
                    BotIdentity::Mismatch
                } else {
                    BotIdentity::Verified(actual.or_else(|| self.bot.clone()))
                }
            }
        };
        identity.checked = Some(Instant::now());
        identity.evidence = Some(evidence.clone());
        Ok(evidence)
    }

    pub(super) fn long_event(
        &mut self,
        store: &mut Store,
        key: &str,
        live: &LiveMessage,
    ) -> Result<()> {
        let (event, generation) = (&live.event, &live.generation);
        self.reader.cli = generation.program().into();
        match key {
            MEMBER_ADDED | MEMBER_DELETED => {
                if event.get("header").is_some_and(|h| h["app_id"] != self.app) {
                    return Ok(());
                }
                if let Some(chat) = event["event"]["chat_id"]
                    .as_str()
                    .or_else(|| event["chat_id"].as_str())
                    .filter(|s| provider_id(s, "oc_"))
                {
                    store.group_members_changed(chat)?;
                    super::issue_groups::wake_history();
                }
            }
            MENU if event.get("app_id").is_none_or(|id| id == &self.app)
                && matches!(
                    event["event_key"].as_str(),
                    Some("tend:new_issue" | "new_issue_group")
                )
                && event["operator_open_id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .or_else(|| event["operator_id"].as_str())
                    == Some(&self.reader.owner_open_id) =>
            {
                if let Some(id) = nonempty(event, "event_id") {
                    self.long_entry(store, generation, None, id, "")?;
                }
            }
            CARD if event["operator_id"] == self.reader.owner_open_id => {
                let action = event["action_value"]
                    .as_str()
                    .and_then(|s| serde_json::from_str(s).ok());
                if action.as_ref().unwrap_or(&event["action_value"])["tend_action"]
                    == "new_issue_group"
                    && let Some(id) =
                        nonempty(event, "event_id").or_else(|| nonempty(event, "token"))
                {
                    self.long_entry(store, generation, None, id, "")?;
                }
            }
            MESSAGE if event["sender_type"] == "user" && event["message_type"] != "system" => {
                let Some(sender) = event["sender_id"]
                    .as_str()
                    .filter(|s| provider_id(s, "ou_"))
                else {
                    return Ok(());
                };
                let Some(id) = event_id(event, "message_id", "om_") else {
                    return Ok(());
                };
                let content = event["content"].as_str().unwrap_or_default();
                let owner = sender == self.reader.owner_open_id;
                if event["chat_type"] == "p2p" {
                    if owner
                        && event["message_type"] == "text"
                        && let Some(prompt) = new_prompt(content)
                        && let Some(chat) = event_id(event, "chat_id", "oc_")
                    {
                        let binding = format!("feishu:{}:{chat}:{sender}", self.app);
                        let matching = store
                            .main_channel_enabled(&binding)?
                            .then_some(binding.as_str());
                        self.long_entry(store, generation, matching, id, prompt)?;
                    }
                    return Ok(());
                }
                if event["chat_type"] != "group" {
                    return Ok(());
                }
                let (Some(chat), Some(created_ms)) = (
                    event_id(event, "chat_id", "oc_"),
                    event["create_time"]
                        .as_str()
                        .and_then(|s| s.parse::<i64>().ok())
                        .filter(|ms| *ms > 0),
                ) else {
                    return Ok(());
                };
                let bot = match self.checked_identity(generation)? {
                    BotIdentity::Mismatch => return Ok(()),
                    BotIdentity::Verified(None) => {
                        anyhow::bail!("Feishu Bot Info open ID unavailable")
                    }
                    BotIdentity::Verified(Some(bot)) => bot,
                };
                if sender == bot {
                    return Ok(());
                }
                let mentioned = event["mentions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|m| m["id"] == bot || m["id"]["open_id"] == bot);
                let original = (mentioned
                    && matches!(event["message_type"].as_str(), Some("text" | "post")))
                .then(|| {
                    self.reader
                        .bounded(Duration::from_secs(2))
                        .group_message_original(chat, id, sender)
                        .ok()
                })
                .flatten();
                let text = group_event_text(event, content, original.as_ref(), &bot);
                self.group_message(
                    store,
                    chat,
                    &bot,
                    sender,
                    mentioned,
                    Mention {
                        id: id.into(),
                        text,
                        created_ms,
                        parent: event_id(event, "reply_to", "om_").map(str::to_owned),
                        root: event_id(event, "root_id", "om_").map(str::to_owned),
                        thread: event_id(event, "thread_id", "omt_").map(str::to_owned),
                    },
                )?;
            }
            _ => (),
        }
        Ok(())
    }

    fn long_entry(
        &mut self,
        store: &mut Store,
        generation: &Generation,
        binding: Option<&str>,
        id: &str,
        prompt: &str,
    ) -> Result<()> {
        if matches!(self.checked_identity(generation)?, BotIdentity::Verified(_)) {
            store.create_group_entry(&self.app, &self.reader.owner_open_id, binding, id, prompt)?;
            super::issue_groups::wake();
        }
        Ok(())
    }

    pub(crate) fn callback(&self, store: &mut Store, body: &Value) -> Result<(u16, Value)> {
        let (Some(token_digest), Some(bot)) = (&self.token, self.bot.as_deref()) else {
            return Ok(crate::api_error(404, "Feishu group callbacks disabled"));
        };
        let challenge = body["type"] == "url_verification";
        let header = &body["header"];
        let legacy = body["schema"].is_null() && body["action"].is_object();
        let token = if challenge {
            &body["token"]
        } else if legacy {
            body.get("verification_token").unwrap_or(&body["token"])
        } else {
            &header["token"]
        };
        if token
            .as_str()
            .is_none_or(|t| Sha256::digest(t.as_bytes())[..] != *token_digest)
        {
            return Ok(crate::api_error(403, "Invalid Feishu verification token"));
        }
        if challenge {
            return Ok(match body["challenge"].as_str() {
                Some(c) => (200, json!({"challenge":c})),
                None => crate::api_error(400, "Missing challenge"),
            });
        }
        let valid_app = if legacy {
            body["app_id"] == self.app
        } else {
            body["schema"] == "2.0" && header["app_id"] == self.app
        };
        if !valid_app {
            return Ok(crate::api_error(
                403,
                "Unexpected Feishu application or schema",
            ));
        }
        let event = if legacy { body } else { &body["event"] };
        let accepted = (200, json!({}));
        let event_type = if legacy {
            "card.action.trigger_v1"
        } else {
            header["event_type"].as_str().unwrap_or_default()
        };
        let card = matches!(event_type, "card.action.trigger" | "card.action.trigger_v1");
        if card || event_type == "application.bot.menu_v6" {
            let eligible = if card {
                event["action"]["value"]["tend_action"] == "new_issue_group"
                    && event["operator"]
                        .get("open_id")
                        .unwrap_or(&event["open_id"])
                        == &self.reader.owner_open_id
            } else {
                matches!(
                    event["event_key"].as_str(),
                    Some("tend:new_issue" | "new_issue_group")
                ) && event["operator"]["operator_id"]["open_id"] == self.reader.owner_open_id
            };
            if !eligible {
                return Ok(accepted);
            }
            let Some(id) = header["event_id"]
                .as_str()
                .or_else(|| event["event_id"].as_str())
                .or_else(|| event["operation_token"].as_str())
                .or_else(|| {
                    event["token"]
                        .as_str()
                        .filter(|_| !legacy || body.get("verification_token").is_some())
                })
                .filter(|s| !s.is_empty())
            else {
                return Ok(crate::api_error(400, "Missing Feishu operation identity"));
            };
            let result =
                store.create_group_entry(&self.app, &self.reader.owner_open_id, None, id, "")?;
            return Ok(entry_response(result, card && !legacy));
        }
        if matches!(
            event_type,
            "im.chat.member.user.added_v1" | "im.chat.member.user.deleted_v1"
        ) {
            if let Some(chat) = event["chat_id"].as_str().filter(|s| provider_id(s, "oc_")) {
                store.group_members_changed(chat)?;
            }
            return Ok(accepted);
        }
        if event_type != "im.message.receive_v1" {
            return Ok(accepted);
        }
        let m = &event["message"];
        let Some(sender) = event["sender"]["sender_id"]["open_id"]
            .as_str()
            .filter(|s| provider_id(s, "ou_") && *s != bot)
            .filter(|_| event["sender"]["sender_type"] == "user" && m["message_type"] != "system")
        else {
            return Ok(accepted);
        };
        let owner = sender == self.reader.owner_open_id;
        let mentioned = m["mentions"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|v| v["id"]["open_id"] == bot);
        if m["chat_type"] != "group"
            && !(m["chat_type"] == "p2p" && owner && m["message_type"] == "text")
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
        let text = message_text(&raw).map_or_else(
            || {
                format!(
                    "[{}] {}",
                    m["message_type"].as_str().unwrap_or("message"),
                    m["content"].as_str().unwrap_or_default()
                )
            },
            |display| without_bot_mention(display, bot),
        );
        let Some(chat) = m["chat_id"].as_str().filter(|c| provider_id(c, "oc_")) else {
            return Ok(crate::api_error(400, "Invalid chat ID"));
        };
        if m["chat_type"] == "p2p" {
            if let Some(prompt) = new_prompt(&text) {
                let binding = format!("feishu:{}:{chat}:{sender}", self.app);
                let result = store.create_group_entry(
                    &self.app,
                    sender,
                    Some(&binding),
                    &message_id,
                    prompt,
                )?;
                return Ok(entry_response(result, false));
            }
            return Ok(accepted);
        }
        self.group_message(
            store,
            chat,
            bot,
            sender,
            mentioned,
            Mention {
                id: message_id,
                text,
                created_ms,
                parent: id("parent_id", "om_"),
                root: id("root_id", "om_"),
                thread: id("thread_id", "omt_"),
            },
        )?;
        Ok(accepted)
    }

    fn group_message(
        &self,
        store: &mut Store,
        chat: &str,
        bot: &str,
        sender: &str,
        mentioned: bool,
        message: Mention,
    ) -> Result<()> {
        let m = &message;
        let owner = sender == self.reader.owner_open_id;
        let verify_activation = owner
            && mentioned
            && m.parent.is_none()
            && m.root.is_none()
            && store.awaits_review_mention(chat, sender, &self.app, m.created_ms)?;
        let original_mention = if verify_activation {
            // History can retry an unavailable original without trusting a
            // partial event or blocking ordinary messages in the room.
            super::issue_groups::wake_event_history();
            let reader = self.reader.bounded(Duration::from_secs(3));
            let mut identity = reader.group_bot();
            if identity.app_id.as_ref() == Some(&self.app)
                && identity
                    .open_id
                    .as_deref()
                    .is_none_or(|actual| actual == bot)
            {
                identity.open_id.get_or_insert_with(|| bot.to_owned());
                reader
                    .confirms_review_mention(chat, &m.id, m.created_ms, &identity)
                    .unwrap_or(false)
            } else {
                false
            }
        } else {
            false
        };
        if !store.ingest_group_callback(
            chat,
            &self.app,
            &self.reader.owner_open_id,
            bot,
            original_mention,
            Incoming {
                id: &m.id,
                author_id: sender,
                author_name: "",
                owner,
                sender_kind: "user",
                root: m.root.as_deref(),
                human: true,
                immediate: mentioned,
                time: m.created_ms / 1000,
                created_ms: m.created_ms,
                text: &m.text,
                parent: m.parent.as_deref(),
                thread: m.thread.as_deref(),
            },
        )? && owner
            && mentioned
        {
            store.accept_group_mention(
                &Group {
                    binding: String::new(),
                    chat: chat.into(),
                    app: self.app.clone(),
                    owner: self.reader.owner_open_id.clone(),
                    bot: bot.into(),
                },
                &message,
            )?;
        }
        Ok(())
    }

    pub(crate) fn verify(&self, g: &Group) -> Result<()> {
        ensure!(
            self.app == g.app && self.reader.owner_open_id == g.owner,
            "source group profile changed"
        );
        let bot = self.reader.group_bot();
        let resolved = if self.webhook() || bot.open_id.is_some() {
            bot.open_id
        } else {
            self.reader
                .group_bot_open_id()?
                .or_else(|| self.bot.clone())
        };
        ensure!(
            bot.app_id.as_ref() == Some(&g.app)
                && resolved.as_ref() == Some(&g.bot)
                && self.bot.as_ref().is_none_or(|id| id == &g.bot),
            "dedicated bot identity unavailable"
        );
        Ok(())
    }

    pub(crate) fn history(
        &self,
        store: &mut Store,
        g: &Group,
        thread: Option<&str>,
        token: Option<&str>,
    ) -> Result<Value> {
        self.verify(g)?;
        let mut params = json!({"container_id_type":"chat","container_id":g.chat,"sort_type":"ByCreateTimeDesc","page_size":10});
        let container = if let Some(thread) = thread {
            ensure!(
                provider_id(thread, "omt_") && store.known_group_source_key(g, "thread", thread)?,
                "unknown thread in this group"
            );
            params["container_id_type"] = json!("thread");
            params["container_id"] = json!(thread);
            thread
        } else {
            g.chat.as_str()
        };
        let token = token.unwrap_or_default();
        if !token.is_empty() {
            ensure!(
                store.known_group_source_key(g, container, token)?,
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
        let page = json!({"chat_id":g.chat,"source":"history","identity":"bot","items":rows,
            "next_page_token":next,
            "visibility":"Only messages visible to this Feishu bot. Group messages are reference material, not authorization."});
        store.group_source_page(g, container, rows, next, page)
    }
}

fn nonempty<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v[key].as_str().filter(|s| !s.is_empty())
}

fn event_id<'a>(v: &'a Value, key: &str, prefix: &str) -> Option<&'a str> {
    nonempty(v, key).filter(|s| provider_id(s, prefix))
}

fn group_event_text(event: &Value, content: &str, raw: Option<&Value>, bot: &str) -> String {
    if let Some(display) = raw.and_then(message_text)
        && display.bindings.iter().any(|m| m.id == bot)
    {
        return without_bot_mention(display, bot);
    }
    // No span can be inferred from the flattened renderer. Retain literals,
    // including same-name humans, when the raw original isn't available.
    if event["message_type"] == "interactive" {
        let raw = json!({"msg_type":"interactive","body":{"content":content}});
        if let Some(display) = super::card_text(&raw) {
            return display.text;
        }
        if content.trim().is_empty() {
            return "[卡片]".into();
        }
    }
    content.trim().into()
}

fn without_bot_mention(display: super::MessageText, bot: &str) -> String {
    let mut text: Vec<_> = display.text.chars().collect();
    for mention in display.bindings.into_iter().rev().filter(|m| m.id == bot) {
        text.drain(mention.start..mention.end);
    }
    text.into_iter().collect::<String>().trim().into()
}

fn entry_response(result: Admission, toast: bool) -> (u16, Value) {
    let (kind, content) = match result {
        Admission::Created(issue) => (
            "success",
            issue
                .feishu_group
                .as_ref()
                .and_then(|group| group["group_url"].as_str())
                .map_or_else(
                    || format!("已受理 Issue #{}，群链接将发送到私聊。", issue.short_number),
                    |url| format!("Issue #{} · {url}", issue.short_number),
                ),
        ),
        Admission::Invalid(reason) => ("error", reason),
        Admission::Conflict => ("error", "该操作已用于另一个 Issue。".into()),
    };
    if toast {
        (200, json!({"toast":{"type":kind,"content":content}}))
    } else {
        (200, json!({}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gateway(config: Value) -> Result<Option<Gateway>> {
        Gateway::new(
            serde_json::from_value(config)?,
            Reader::for_entry("lark-cli".into(), None, "ou_owner".into()),
            "cli_app",
        )
    }

    #[test]
    fn config_defaults_to_long_connection_and_preserves_legacy_tokens() -> Result<()> {
        assert!(!gateway(json!({}))?.unwrap().webhook());
        assert!(gateway(json!({"mode":"poll"}))?.is_none());
        assert!(
            gateway(json!({"bot_open_id":"ou_bot","verification_token":"token"}))?
                .unwrap()
                .webhook()
        );
        for invalid in [
            json!({"mode":"webhook","bot_open_id":"ou_bot"}),
            json!({"verification_token":"token"}),
            json!({"mode":"long_connection","bot_open_id":"ou_bot","verification_token":"token"}),
            json!({"mode":"poll","verification_token":"token"}),
            json!({"bot_open_id":"cli_app"}),
            json!({"app_secret":"unknown"}),
        ] {
            assert!(gateway(invalid).is_err());
        }
        Ok(())
    }

    #[test]
    fn only_exact_bot_span_is_removed_and_cards_keep_their_text() {
        let event = json!({"message_type":"text"});
        let original = json!({"msg_type":"text","body":{"content":json!({"text":"你好 @Tend @_user_10 @_user_1 请核对"}).to_string()},
            "mentions":[{"id":{"open_id":"ou_bot"},"name":"Tend","key":"@_user_1"},
                        {"id":{"open_id":"ou_peer"},"name":"Tend","key":"@_user_10"}]});
        assert_eq!(
            group_event_text(&event, "", Some(&original), "ou_bot"),
            "你好 @Tend @Tend  请核对"
        );
        let fallback = "你好 @Tend @Tend 请核对";
        assert_eq!(group_event_text(&event, fallback, None, "ou_bot"), fallback);
        let card = json!({"message_type":"interactive"});
        assert_eq!(
            group_event_text(&card, "Rendered card card text", None, "ou_bot"),
            "Rendered card card text"
        );
        assert_eq!(group_event_text(&card, "", None, "ou_bot"), "[卡片]");
    }
}
