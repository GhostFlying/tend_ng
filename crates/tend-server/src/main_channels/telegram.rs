use super::{
    AlbumRejected, DeliveryUncertain, DeliveryUnsupported, Incoming, IncomingFile, IncomingKind,
    Outgoing, Part, Photo, Provider,
};
use crate::store::telegram_topics::RoomAttachment;
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    time::Duration,
};
use url::Url;

const CLOUD_DOWNLOAD_LIMIT: u64 = 20 * 1024 * 1024;
const CLOUD_UPLOAD_LIMIT: u64 = 50 * 1024 * 1024;
const PHOTO_LIMIT: u64 = 10 * 1024 * 1024;
pub(crate) const ALBUM_LIMIT: usize = 10;
mod topics;

const NEW_ISSUE: &str = "tend:new_issue";
const WELCOME: &str = "已连接 Tend 主会话。在这里发消息或引用回复，即可接着聊。";
const APPROVAL_PREFIX: &str = "tend:approve:";

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    token_file: PathBuf,
    user_id: i64,
    chat_id: i64,
    #[serde(default = "default_base")]
    api_base: String,
    proxy_url: Option<String>,
    forum_chat_id: Option<i64>,
}

fn default_base() -> String {
    "https://api.telegram.org".into()
}

#[derive(Clone)]
struct Telegram {
    config: Config,
    token: String,
    http: ureq::Agent,
    bot_id: i64,
    verified_username: Option<String>,
    forum_verified: bool,
}

pub(super) fn connect(config: Config) -> Result<Box<dyn Provider>> {
    ensure!(
        config.user_id > 0 && config.chat_id == config.user_id,
        "Telegram private chat ID must match the bound user ID"
    );
    ensure!(
        config.forum_chat_id.is_none_or(|id| id < 0),
        "Telegram forum_chat_id must be negative"
    );
    let base = Url::parse(&config.api_base).context("invalid Telegram API origin")?;
    let local = match base.host() {
        Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    ensure!(
        base.host().is_some()
            && base.username().is_empty()
            && base.password().is_none()
            && base.query().is_none()
            && base.fragment().is_none()
            && (base.scheme() == "https" || (base.scheme() == "http" && local)),
        "Telegram API requires HTTPS (HTTP is supported on loopback)"
    );
    let token =
        std::fs::read_to_string(&config.token_file).context("read Telegram bot credential file")?;
    let (id, key) = token
        .trim()
        .split_once(':')
        .context("invalid Telegram bot token")?;
    let bot_id: i64 = id.parse().context("invalid Telegram bot ID")?;
    ensure!(
        bot_id > 0
            && !key.is_empty()
            && key
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
        "invalid Telegram bot token"
    );
    let http = telegram_http(local, config.proxy_url.as_deref())?;
    Ok(Box::new(Telegram {
        config,
        token: token.trim().to_owned(),
        http,
        bot_id,
        verified_username: None,
        forum_verified: false,
    }))
}

fn approval_keyboard(version: Option<u32>) -> Value {
    match version {
        Some(n) => {
            json!({"inline_keyboard":[[{"text":"批准此版本","callback_data":format!("{APPROVAL_PREFIX}{n}")}]]})
        }
        None => json!({"inline_keyboard":[]}),
    }
}

fn telegram_http(local: bool, proxy_url: Option<&str>) -> Result<ureq::Agent> {
    let mut builder = ureq::AgentBuilder::new()
        .try_proxy_from_env(!local)
        .redirects(0)
        .timeout_connect(Duration::from_secs(10))
        .timeout(Duration::from_secs(60));
    if let Some(raw) = proxy_url {
        let proxy = Url::parse(raw).context("invalid Telegram proxy URL")?;
        ensure!(
            proxy.scheme() == "http"
                && matches!(
                    proxy.host(),
                    Some(url::Host::Domain(_) | url::Host::Ipv4(_))
                )
                && proxy.path() == "/"
                && proxy.query().is_none()
                && proxy.fragment().is_none(),
            "Telegram proxy requires an HTTP CONNECT origin with a hostname or IPv4 address",
        );
        builder = builder.proxy(
            ureq::Proxy::new(proxy.as_str())
                .map_err(|_| anyhow!("invalid Telegram HTTP CONNECT proxy"))?,
        );
    }
    Ok(builder.build())
}

impl Telegram {
    fn verify_bot(&mut self) -> Result<()> {
        if self.verified_username.is_none() {
            let identity = self.call("getMe", json!({}))?;
            ensure!(
                identity["is_bot"] == true && identity["id"].as_i64() == Some(self.bot_id),
                "unexpected Telegram bot identity"
            );
            let webhook = self.call("getWebhookInfo", json!({}))?;
            ensure!(
                webhook["url"].as_str() == Some(""),
                "Telegram bot already uses a webhook; use a dedicated bot"
            );
            self.verified_username = Some(
                identity["username"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .context("Telegram bot username unavailable")?
                    .to_owned(),
            );
        }
        Ok(())
    }

    fn verify_forum(&mut self) -> Result<()> {
        let Some(chat) = self.config.forum_chat_id else {
            return Ok(());
        };
        if self.forum_verified {
            return Ok(());
        }
        let room = self.call("getChat", json!({"chat_id":chat}))?;
        ensure!(
            room["id"] == chat && room["type"] == "supergroup" && room["is_forum"] == true,
            "Telegram forum_chat_id must identify a forum supergroup"
        );
        let owner = self.call(
            "getChatMember",
            json!({"chat_id":chat,"user_id":self.config.user_id}),
        )?;
        ensure!(
            matches!(
                owner["status"].as_str(),
                Some("member" | "administrator" | "creator")
            ) || (owner["status"] == "restricted"
                && owner["is_member"] == true
                && owner["can_send_messages"] == true),
            "Telegram deployment owner cannot send messages in the configured forum"
        );
        let bot = self.call(
            "getChatMember",
            json!({"chat_id":chat,"user_id":self.bot_id}),
        )?;
        ensure!(
            bot["status"] == "creator"
                || (bot["status"] == "administrator" && bot["can_manage_topics"] == true),
            "Telegram bot needs can_manage_topics in the configured forum"
        );
        self.forum_verified = true;
        Ok(())
    }

    fn endpoint(&self, method: &str) -> String {
        format!(
            "{}/bot{}/{method}",
            self.config.api_base.trim_end_matches('/'),
            self.token
        )
    }

    fn call(&self, method: &str, body: Value) -> Result<Value> {
        let request = self.http.post(&self.endpoint(method)).send_json(body);
        api_response(request, method, false)
    }

    fn deliver_text(
        &self,
        mut args: Value,
        text: &str,
        entities: &[Value],
        editing: bool,
    ) -> Result<Value> {
        let native = if entities.is_empty() {
            super::markdown::telegram_body(&mut args, text)
        } else {
            args["text"] = json!(text);
            args["entities"] = json!(entities);
            args["link_preview_options"] = json!({"is_disabled":true});
            "sendMessage"
        };
        let method = if editing { "editMessageText" } else { native };
        let send = |method: &str, body: &Value| {
            api_response(
                self.http.post(&self.endpoint(method)).send_json(body),
                method,
                !editing,
            )
        };
        match send(method, &args) {
            Err(e)
                if native == "sendRichMessage"
                    && e.downcast_ref::<ApiRejection>()
                        .is_some_and(|r| r.code == 400 && r.formatting_rejected) =>
            {
                // Explicit content rejection guarantees the first attempt did not publish.
                super::markdown::telegram_plain(&mut args, text);
                send(
                    if editing {
                        "editMessageText"
                    } else {
                        "sendMessage"
                    },
                    &args,
                )
            }
            result => result,
        }
    }

    fn is_owner(&self, actor: &Value, chat: &Value) -> bool {
        actor["id"].as_i64() == Some(self.config.user_id)
            && actor["is_bot"] == false
            && chat["type"] == "private"
            && chat["id"].as_i64() == Some(self.config.chat_id)
    }

    fn parse(&self, raw: &Value, since_ms: i64, now_ms: i64) -> Result<Incoming> {
        let sequence = raw["update_id"]
            .as_i64()
            .context("Telegram update missing update ID")?;
        let mut event = Incoming {
            event_id: format!("update:{sequence}"),
            cursor: format!("since:{since_ms}:{sequence}:{now_ms}"),
            message_id: String::new(),
            kind: IncomingKind::Ignore,
        };
        if let Some(message) = raw.get("message") {
            if self.is_owner(&message["from"], &message["chat"])
                && message["date"]
                    .as_i64()
                    .is_some_and(|t| t >= since_ms / 1000)
            {
                event.message_id = message["message_id"]
                    .as_i64()
                    .context("Telegram message missing ID")?
                    .to_string();
                event.event_id = format!("message:{}", event.message_id);
                event.kind = if let Some(prompt) =
                    message["text"].as_str().and_then(|t| self.new_prompt(t))
                {
                    IncomingKind::NewTelegramIssue(super::NewSession {
                        prompt: prompt.into(),
                        chat: self.config.chat_id,
                        message: message["message_id"].as_i64(),
                    })
                } else {
                    self.read_message(message)?
                };
            }
        } else if let Some(callback) = raw.get("callback_query") {
            let target = &callback["message"];
            if self.is_owner(&callback["from"], &target["chat"])
                && target["from"]["id"].as_i64() == Some(self.bot_id)
                && callback["data"] == NEW_ISSUE
                && let Some(query) = callback["id"].as_str()
            {
                event.event_id = format!("callback:{query}");
                event.message_id = event.event_id.clone();
                event.kind = IncomingKind::NewTelegramIssue(super::NewSession {
                    prompt: String::new(),
                    chat: self.config.chat_id,
                    message: None,
                });
                return Ok(event);
            }
            if self.is_owner(&callback["from"], &target["chat"])
                && target["from"]["id"].as_i64() == Some(self.bot_id)
                && let Some(version) = callback["data"]
                    .as_str()
                    .and_then(|v| v.strip_prefix(APPROVAL_PREFIX))
                    .and_then(|v| v.parse().ok())
                && let (Some(id), Some(query)) =
                    (target["message_id"].as_i64(), callback["id"].as_str())
            {
                event.event_id = format!("callback:{query}");
                event.message_id = event.event_id.clone();
                event.kind = IncomingKind::Approve {
                    provider_message_id: id.to_string(),
                    version,
                };
            }
        }
        Ok(event)
    }

    fn download(&self, path: &str) -> Result<ureq::Response> {
        let url = format!(
            "{}/file/bot{}/{}",
            self.config.api_base.trim_end_matches('/'),
            self.token,
            path
        );
        let response = self
            .http
            .get(&url)
            .call()
            .map_err(|_| anyhow!("could not download Telegram attachment"))?;
        ensure!(response.status() == 200, "Telegram attachment unavailable");
        Ok(response)
    }

    // Telegram appends the deep-link argument to this command. Only inspect its first word.
    fn start_action(&self, text: &str) -> Option<IncomingKind> {
        let command = text.split_whitespace().next()?;
        if command != "/start" {
            let handle = command.strip_prefix("/start@")?;
            if handle.is_empty()
                || !handle
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_')
            {
                return None;
            }
            if !self
                .verified_username
                .as_deref()?
                .eq_ignore_ascii_case(handle)
            {
                return Some(IncomingKind::Ignore);
            }
        }
        Some(IncomingKind::LocalNotice {
            text: WELCOME.to_owned(),
        })
    }

    fn read_message(&self, message: &Value) -> Result<IncomingKind> {
        if let Some(control) = message["text"].as_str().and_then(|s| self.start_action(s)) {
            return Ok(control);
        }
        let text = message_text(message).to_owned();
        let mut files = Vec::new();
        let unsupported = |reason: &str| IncomingKind::Unsupported {
            reason: reason.into(),
            quote_original: true,
        };
        match message_attachment(message) {
            Ok(Some(attachment)) => {
                let Some(file) = self.read_attachment(&attachment)? else {
                    return Ok(unsupported(TOO_LARGE));
                };
                files.push(file);
            }
            Err(reason) => return Ok(unsupported(reason)),
            Ok(None) => (),
        }
        if text.trim().is_empty() && files.is_empty() {
            return Ok(IncomingKind::Ignore);
        }
        let reply_to = message["reply_to_message"]["message_id"]
            .as_i64()
            .map(|id| id.to_string());
        Ok(IncomingKind::Message {
            feishu_forward: false,
            individual_reaction: message["media_group_id"].is_null(),
            text,
            files,
            reply_to,
        })
    }

    fn read_attachment(&self, attachment: &RoomAttachment) -> Result<Option<IncomingFile>> {
        if attachment
            .file_size
            .is_some_and(|n| n > CLOUD_DOWNLOAD_LIMIT)
        {
            return Ok(None);
        }
        let info = match self.call("getFile", json!({"file_id":attachment.file_id})) {
            Ok(info) => info,
            Err(error)
                if error
                    .downcast_ref::<ApiRejection>()
                    .is_some_and(|r| r.code == 400 && r.too_large) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        if info["file_size"]
            .as_u64()
            .is_some_and(|n| n > CLOUD_DOWNLOAD_LIMIT)
        {
            return Ok(None);
        }
        let path = info["file_path"]
            .as_str()
            .context("Telegram file path unavailable")?;
        let valid = path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..");
        ensure!(
            valid && !path.contains(['?', '#', '\\']),
            "invalid Telegram file path"
        );
        let mut bytes = Vec::new();
        self.download(path)?
            .into_reader()
            .take(CLOUD_DOWNLOAD_LIMIT + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > CLOUD_DOWNLOAD_LIMIT {
            return Ok(None);
        }
        if let Some(expected) = info["file_size"].as_u64() {
            ensure!(bytes.len() as u64 == expected, "incomplete Telegram file");
        }
        Ok(Some(IncomingFile {
            name: attachment.file_name.clone(),
            bytes,
        }))
    }
}

const TOO_LARGE: &str = "文件超过 Telegram 机器人单次可下载的 20 MiB，请压缩或分拆后重发。";

fn message_text(message: &Value) -> &str {
    message
        .get("text")
        .or_else(|| message.get("caption"))
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn message_attachment(
    message: &Value,
) -> std::result::Result<Option<RoomAttachment>, &'static str> {
    // Classify primary content first. Telegram also supplies a compatibility
    // document for an animation and a static photo for a Live Photo.
    if !message["text"].is_string()
        && [
            "video",
            "audio",
            "voice",
            "sticker",
            "animation",
            "live_photo",
            "video_note",
            "contact",
            "location",
            "poll",
            "dice",
            "story",
            "venue",
            "paid_media",
            "game",
            "checklist",
            "widget",
            "rich_message",
            "invoice",
            "giveaway",
            "giveaway_winners",
        ]
        .iter()
        .any(|key| message.get(key).is_some())
    {
        return Err("Tend 支持文字、图片和普通文件。请将这个内容作为文件重新发送。");
    }
    let photo = message["photo"].as_array().and_then(|list| {
        list.iter().max_by_key(|p| {
            p["width"]
                .as_u64()
                .unwrap_or(0)
                .saturating_mul(p["height"].as_u64().unwrap_or(0))
        })
    });
    if let Some(file) = message.get("document").or(photo) {
        let file_size = file["file_size"].as_u64();
        if file_size.is_some_and(|n| n > CLOUD_DOWNLOAD_LIMIT) {
            return Err(TOO_LARGE);
        }
        let file_id = file["file_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or("Telegram 未提供附件标识，请重新发送。")?
            .to_owned();
        let is_photo = photo.is_some();
        let file_name = file["file_name"]
            .as_str()
            .and_then(|name| name.rsplit(['/', '\\']).next())
            .filter(|name| crate::chat_uploads::valid_name(name))
            .map(str::to_owned)
            .unwrap_or_else(|| {
                format!(
                    "telegram-{}.{}",
                    message["message_id"],
                    if is_photo { "jpg" } else { "bin" }
                )
            });
        return Ok(Some(RoomAttachment {
            file_id,
            file_name,
            file_size,
            is_photo,
        }));
    }
    Ok(None)
}

#[derive(Debug)]
struct ApiRejection {
    code: i64,
    sending: bool,
    too_large: bool,
    unmodified: bool,
    topic_closed: bool,
    edit_missing: bool,
    formatting_rejected: bool,
    album: AlbumError,
}

#[derive(Debug, PartialEq, Eq)]
enum AlbumError {
    Unconfirmed,
    MediaParse,
    FloodControl,
}

fn album_error(status: u16, body: &Value) -> AlbumError {
    let code = body["error_code"].as_i64();
    let description = body["description"].as_str();
    // The Bot API parses the media before starting any send. Do not extend
    // this to errors about an individual photo, even when the code is 400.
    if status == 400
        && code == Some(400)
        && description == Some("Bad Request: can't parse media JSON object")
    {
        return AlbumError::MediaParse;
    }
    // Telegram explicitly allows repeating a flood-control rejection.
    if status == 429
        && code == Some(429)
        && let Some(seconds) = body["parameters"]["retry_after"]
            .as_u64()
            .filter(|n| *n > 0)
        && description
            .and_then(|message| message.strip_prefix("Too Many Requests: retry after "))
            .and_then(|n| n.parse::<u64>().ok())
            == Some(seconds)
    {
        return AlbumError::FloodControl;
    }
    AlbumError::Unconfirmed
}

impl std::fmt::Display for ApiRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Telegram API rejected request ({})", self.code)
    }
}
impl std::error::Error for ApiRejection {}

pub(super) fn definitive_send_rejection(error: &anyhow::Error) -> Option<i64> {
    let rejection = error.downcast_ref::<ApiRejection>()?;
    (rejection.sending && (400..500).contains(&rejection.code) && rejection.code != 429)
        .then_some(rejection.code)
}

fn api_response(
    response: Result<ureq::Response, ureq::Error>,
    method: &str,
    sending: bool,
) -> Result<Value> {
    let uncertain = || -> anyhow::Error {
        if sending {
            anyhow!(DeliveryUncertain).context(format!("no Telegram {method} receipt"))
        } else {
            anyhow!("Telegram {method} response unavailable")
        }
    };
    let response = match response {
        Ok(r) | Err(ureq::Error::Status(_, r)) => r,
        Err(ureq::Error::Transport(e)) => {
            // Transport diagnostics contain the token in the URL; keep them out of error chains.
            match e.kind() {
                ureq::ErrorKind::Dns
                | ureq::ErrorKind::ConnectionFailed
                | ureq::ErrorKind::ProxyConnect
                | ureq::ErrorKind::ProxyUnauthorized => {
                    bail!("Telegram {method} connection unavailable")
                }
                _ => return Err(uncertain()),
            }
        }
    };
    let http_status = response.status();
    let json: Value = response.into_json().map_err(|_| uncertain())?;
    if json["ok"] == false {
        if sending
            && (http_status >= 500 || json["error_code"].as_i64().is_some_and(|code| code >= 500))
        {
            return Err(uncertain());
        }
        return Err(ApiRejection {
            code: json["error_code"]
                .as_i64()
                .unwrap_or(i64::from(http_status)),
            sending,
            formatting_rejected: json["description"].as_str().is_some_and(|s| {
                let s = s.to_ascii_lowercase();
                s.contains("can't parse")
                    || s.contains("rich message")
                    || s.contains("rich_message")
            }),
            unmodified: json["description"].as_str().is_some_and(|s| {
                let s = s.to_ascii_lowercase();
                s.contains("message is not modified")
                    || s.contains("topic_not_modified")
                    || s.contains("chat not modified")
                    || s.contains("chat is not modified")
                    || s.contains("topic is not modified")
            }),
            topic_closed: json["description"].as_str().is_some_and(|s| {
                let s = s.to_ascii_lowercase();
                s.contains("topic_closed") || s.contains("topic is closed")
            }),
            edit_missing: json["description"]
                .as_str()
                .is_some_and(|s| s.to_ascii_lowercase().contains("message to edit not found")),
            too_large: json["description"]
                .as_str()
                .is_some_and(|s| s.contains("file is too big")),
            album: album_error(http_status, &json),
        }
        .into());
    }
    if http_status != 200 || json["ok"] != true || json.get("result").is_none() {
        return Err(uncertain());
    }
    Ok(json["result"].clone())
}

struct Cursor {
    since_ms: i64,
    offset: Option<i64>,
}
impl Cursor {
    fn read(cursor: Option<&str>, now_ms: i64) -> Result<Self> {
        let Some(cursor) = cursor else {
            return Ok(Self {
                since_ms: now_ms,
                offset: None,
            });
        };
        let mut fields = cursor.split(':');
        ensure!(fields.next() == Some("since"), "invalid Telegram cursor");
        let since_ms = fields
            .next()
            .context("missing binding timestamp")?
            .parse::<i64>()?;
        match (fields.next(), fields.next(), fields.next()) {
            (None, None, None) => Ok(Self {
                since_ms,
                offset: None,
            }),
            (Some(update), Some(seen), None) => {
                let update = update.parse::<i64>()?;
                let seen = seen.parse::<i64>()?;
                // Telegram may restart update IDs from a random number after a week of inactivity.
                // Its unconfirmed queue expires after a day. No offset is needed by that point.
                let offset = if now_ms.saturating_sub(seen) < 86_400_000 {
                    update.checked_add(1)
                } else {
                    None
                };
                Ok(Self { since_ms, offset })
            }
            _ => bail!("invalid Telegram cursor"),
        }
    }
}

impl Provider for Telegram {
    fn reaction_client(&self) -> Box<dyn Provider> {
        Box::new(self.clone())
    }

    fn set_processing(
        &mut self,
        target: &str,
        add: bool,
        still_wants_add: &dyn Fn() -> Result<bool>,
    ) -> Result<()> {
        self.verify_bot()?;
        let message: i64 = target.parse().context("invalid Telegram reaction target")?;
        ensure!(message > 0, "invalid Telegram message ID");
        if add && !still_wants_add()? {
            return Ok(());
        }
        self.react(self.config.chat_id, message, add)
    }

    fn binding_id(&self) -> String {
        format!(
            "{}:{}:{}",
            self.bot_id, self.config.chat_id, self.config.user_id
        )
    }

    fn can_replay_send(&self) -> bool {
        false
    }

    fn receive(
        &mut self,
        cursor: Option<&str>,
        _received: &dyn Fn(&str) -> Result<bool>,
    ) -> Result<Vec<Incoming>> {
        self.poll_updates(cursor)
    }

    fn resolve_incoming(
        &mut self,
        event: &mut Incoming,
        store: &crate::Store,
        binding: &str,
    ) -> Result<()> {
        self.resolve_update(event, store, binding)
    }

    fn telegram_forum(&self) -> Option<i64> {
        self.config.forum_chat_id
    }

    fn telegram_topics(
        &mut self,
        store: &mut crate::Store,
        binding: &str,
        db: &Path,
        origin: Option<&str>,
    ) -> Result<Duration> {
        self.sync_topics(store, binding, db, origin)
    }

    fn telegram_react(&mut self, action: &super::Reaction) -> Result<()> {
        self.verify_bot()?;
        self.react(action.chat, action.message, action.add)
    }

    fn telegram_room_intake(
        &mut self,
        store: &mut crate::Store,
        binding: &str,
        db: &Path,
    ) -> Result<bool> {
        self.hydrate_room(store, binding, db)
    }

    fn telegram_entries(&mut self, store: &crate::Store, binding: &str) -> Result<()> {
        self.sync_entries(store, binding)
    }

    fn send(&mut self, out: &Outgoing) -> Result<Vec<String>> {
        self.verify_bot()?;
        let mut args = json!({"chat_id":self.config.chat_id,"disable_notification":out.silent});
        if let Some(target) = &out.reply_to {
            args["reply_parameters"] =
                json!({"message_id":target.parse::<i64>()?,"allow_sending_without_reply":true});
        }
        let result = match &out.part {
            Part::Edit {
                target,
                text,
                approval_version,
                telegram_entities,
            } => {
                let request = json!({"chat_id":self.config.chat_id,"message_id":target.parse::<i64>()?,
                    "reply_markup":approval_keyboard(*approval_version)});
                return match self.deliver_text(request, text, telegram_entities, true) {
                    Ok(result)
                        if result["message_id"]
                            .as_i64()
                            .map(|id| id.to_string())
                            .as_ref()
                            == Some(target) =>
                    {
                        Ok(vec![target.clone()])
                    }
                    Ok(_) => bail!("wrong Telegram edit receipt"),
                    Err(e)
                        if e.downcast_ref::<ApiRejection>()
                            .is_some_and(|r| r.unmodified) =>
                    {
                        Ok(vec![target.clone()])
                    }
                    Err(e)
                        if e.downcast_ref::<ApiRejection>()
                            .is_some_and(|r| r.code == 400) =>
                    {
                        Err(super::EditUnavailable.into())
                    }
                    Err(e) => Err(e),
                };
            }
            Part::Text {
                text,
                approval_version,
                telegram_entities,
            } => {
                if approval_version.is_some() {
                    args["reply_markup"] = approval_keyboard(*approval_version);
                } else if text == WELCOME {
                    args["reply_markup"] = topics::entry_keyboard(None);
                }
                self.deliver_text(args, text, telegram_entities, false)?
            }
            Part::File { name, path } => {
                let len = std::fs::metadata(path)?.len();
                if len == 0 || len > CLOUD_UPLOAD_LIMIT {
                    return Err(
                        DeliveryUnsupported("文件为空或超过 Telegram 上传限制".into()).into(),
                    );
                }
                if photo_compatible(name, len) {
                    match self.upload("sendPhoto", "photo", &args, name, path) {
                        Ok(result) => result,
                        Err(error)
                            if error
                                .downcast_ref::<ApiRejection>()
                                .is_some_and(|r| r.code == 400) =>
                        {
                            // Telegram rejects extreme aspect ratios and invalid photo dimensions.
                            // The explicit error means no upload was published; deliver the original.
                            self.upload("sendDocument", "document", &args, name, path)?
                        }
                        Err(error) => return Err(error),
                    }
                } else {
                    self.upload("sendDocument", "document", &args, name, path)?
                }
            }
            Part::Album(photos) => return self.send_album(&mut args, photos),
        };
        Ok(vec![message_receipt(&result)?])
    }

    fn accepted(&mut self, input: &Incoming, feedback: &str) {
        if let Some(id) = input.event_id.strip_prefix("callback:") {
            let text: String = feedback.chars().take(200).collect();
            if self
                .call(
                    "answerCallbackQuery",
                    json!({"callback_query_id":id,"text":text}),
                )
                .is_err()
            {
                // Feedback expires on Telegram. The canonical decision is already durable.
                eprintln!("could not acknowledge the Telegram button");
            }
        }
    }
}

fn message_receipt(result: &Value) -> Result<String> {
    result["message_id"]
        .as_i64()
        .filter(|id| *id > 0)
        .map(|id| id.to_string())
        .ok_or_else(|| anyhow!(DeliveryUncertain).context("Telegram returned no usable message ID"))
}

pub(crate) fn photo_compatible(name: &str, len: u64) -> bool {
    (1..=PHOTO_LIMIT).contains(&len) && image_mime(name).is_some()
}

fn image_mime(name: &str) -> Option<&'static str> {
    let ext = Path::new(name).extension()?.to_str()?;
    match ext.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" => Some("image/jpeg"),
        "png" => Some("image/png"),
        _ => None,
    }
}

impl Telegram {
    fn send_album(&self, args: &mut Value, photos: &[Photo]) -> Result<Vec<String>> {
        ensure!(
            (2..=ALBUM_LIMIT).contains(&photos.len()),
            "invalid Telegram album size"
        );
        let fields: Vec<_> = (0..photos.len()).map(|i| format!("photo{i}")).collect();
        args["media"] = json!(
            fields
                .iter()
                .map(|field| json!({"type":"photo","media":format!("attach://{field}")}))
                .collect::<Vec<_>>()
        );
        let result = match self.multipart(
            "sendMediaGroup",
            args,
            fields
                .iter()
                .zip(photos)
                .map(|(field, photo)| (field.as_str(), photo.name.as_str(), photo.path.as_path())),
        ) {
            Err(error) => match error.downcast_ref::<ApiRejection>().map(|r| &r.album) {
                Some(AlbumError::MediaParse) => return Err(AlbumRejected.into()),
                Some(AlbumError::Unconfirmed) => return Err(error.context(DeliveryUncertain)),
                // A documented flood rejection, a local file failure or a
                // pre-connection failure can use the existing retry path.
                _ => return Err(error),
            },
            Ok(result) => result,
        };
        let messages = result
            .as_array()
            .filter(|items| items.len() == photos.len())
            .ok_or_else(|| {
                anyhow!(DeliveryUncertain).context("incomplete Telegram album receipt")
            })?;
        // Bot API returns the sent messages in media order. Do not sort IDs or
        // guess positions from a short result.
        let group = messages[0]["media_group_id"]
            .as_str()
            .filter(|id| !id.is_empty());
        if group.is_none()
            || messages.iter().any(|item| {
                item["chat"]["id"].as_i64() != Some(self.config.chat_id)
                    || item["media_group_id"].as_str() != group
            })
        {
            return Err(anyhow!(DeliveryUncertain).context("inconsistent Telegram album receipt"));
        }
        messages.iter().map(message_receipt).collect()
    }

    fn upload(
        &self,
        method: &str,
        field: &str,
        args: &Value,
        name: &str,
        path: &Path,
    ) -> Result<Value> {
        self.multipart(method, args, [(field, name, path)])
    }

    fn multipart<'a>(
        &self,
        method: &str,
        args: &Value,
        files: impl IntoIterator<Item = (&'a str, &'a str, &'a Path)>,
    ) -> Result<Value> {
        let boundary = format!("tend-{}", protocol::new_id());
        let mut head = String::new();
        for (key, value) in args.as_object().context("invalid Telegram send form")? {
            head.push_str(&format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{key}\"\r\n\r\n{value}\r\n"
            ));
        }
        let mut content_length = head.len() as u64;
        let mut body: Box<dyn Read> = Box::new(io::Cursor::new(head.into_bytes()));
        for (field, name, path) in files {
            let file = File::open(path)?;
            let filename: String = name
                .chars()
                .map(|c| {
                    if c.is_control() || matches!(c, '"' | '\\' | '/') {
                        '_'
                    } else {
                        c
                    }
                })
                .collect();
            let mime = image_mime(name).unwrap_or("application/octet-stream");
            let header = format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"{filename}\"\r\nContent-Type: {mime}\r\n\r\n"
            );
            content_length += header.len() as u64 + file.metadata()?.len() + 2;
            body = Box::new(
                body.chain(io::Cursor::new(header.into_bytes()))
                    .chain(file)
                    .chain(&b"\r\n"[..]),
            );
        }
        let tail = format!("--{boundary}--\r\n");
        content_length += tail.len() as u64;
        let body = body.chain(io::Cursor::new(tail.into_bytes()));
        let response = self
            .http
            .post(&self.endpoint(method))
            .set(
                "Content-Type",
                &format!("multipart/form-data; boundary={boundary}"),
            )
            .set("Content-Length", &content_length.to_string())
            .send(body);
        api_response(response, method, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> Telegram {
        Telegram {
            config: Config {
                token_file: PathBuf::new(),
                user_id: 7,
                chat_id: 7,
                api_base: "http://127.0.0.1".into(),
                proxy_url: None,
                forum_chat_id: None,
            },
            token: "12:fixture".into(),
            http: ureq::AgentBuilder::new().build(),
            bot_id: 12,
            verified_username: Some("fixture_bot".into()),
            forum_verified: false,
        }
    }

    #[test]
    fn api_and_file_download_use_the_scoped_connect_tunnel() {
        let proxy = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let address = format!("http://{}", proxy.server_addr());
        let requests = std::thread::spawn(move || {
            for _ in 0..2 {
                let request = proxy
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap()
                    .expect("proxied request");
                assert_eq!(request.method(), &tiny_http::Method::Connect);
                assert_eq!(request.url(), "telegram.invalid:443");
                assert!(
                    request
                        .headers()
                        .iter()
                        .all(|h| !h.value.as_str().contains("12:fixture"))
                );
                request.respond(tiny_http::Response::empty(502)).unwrap();
            }
        });
        let mut client = client();
        client.config.api_base = "https://telegram.invalid".into();
        client.http = telegram_http(false, Some(&address)).unwrap();
        assert!(client.call("getUpdates", json!({})).is_err());
        assert!(client.download("photos/file.jpg").is_err());
        requests.join().unwrap();
    }

    #[test]
    fn refuses_another_private_chat_before_sending() {
        let mut config = client().config;
        config.chat_id += 1;
        let error = connect(config).err().expect("reject mismatched private ID");
        assert!(error.to_string().contains("bound user ID"));
    }

    #[test]
    fn only_bound_new_private_messages_enter_main() {
        let client = client();
        let mut event = json!({"update_id":91,"message":{"message_id":14,"date":1700,"from":{"id":7,"is_bot":false},"chat":{"id":7,"type":"private"},"text":"follow up","reply_to_message":{"message_id":10}}});
        let incoming = client.parse(&event, 1_700_000, 1_701_000).unwrap();
        assert_eq!(incoming.event_id, "message:14");
        assert_eq!(incoming.cursor, "since:1700000:91:1701000");
        assert!(
            matches!(incoming.kind,IncomingKind::Message {text,reply_to:Some(id),..} if id=="10" && text=="follow up")
        );
        for (path, value) in [
            ("/message/from/id", json!(8)),
            ("/message/chat/type", json!("group")),
            ("/message/date", json!(1699)),
        ] {
            let mut other = event.clone();
            *other.pointer_mut(path).unwrap() = value;
            assert!(matches!(
                client.parse(&other, 1_700_000, 1_701_000).unwrap().kind,
                IncomingKind::Ignore
            ));
        }
        event["update_id"] = json!(99);
        assert_eq!(
            client.parse(&event, 1_700_000, 1_702_000).unwrap().event_id,
            incoming.event_id
        );
    }

    #[test]
    fn start_acknowledges_binding_without_creating_a_router_turn() {
        let bot = client();
        let mut event = json!({"update_id":1,"message":{"message_id":1,"date":1,"from":{"id":7,"is_bot":false},"chat":{"id":7,"type":"private"}}});
        for text in [
            "/start",
            "/start pairing-fixture",
            "/start@Fixture_Bot",
            "/start@fixture_bot pairing-fixture",
        ] {
            event["message"]["text"] = json!(text);
            assert!(
                matches!(bot.parse(&event,0,1).unwrap().kind,IncomingKind::LocalNotice{text} if !text.contains("pairing-fixture"))
            );
        }
        event["message"]["text"] = json!("/start@elsewhere_bot pairing-fixture");
        assert!(matches!(
            bot.parse(&event, 0, 1).unwrap().kind,
            IncomingKind::Ignore
        ));
        for original in [
            "explain /start please",
            "/starter",
            "/start.txt file",
            "示例：/start@fixture_bot 参数",
        ] {
            event["message"]["text"] = json!(original);
            assert!(
                matches!(bot.parse(&event,0,1).unwrap().kind,IncomingKind::Message{text,..} if text==original)
            );
        }
    }

    #[test]
    fn button_binds_actor_original_bot_message_and_proposal_version() {
        let client = client();
        let mut event = json!({"update_id":2,"callback_query":{"id":"unique","data":"tend:approve:4","from":{"id":7,"is_bot":false},"message":{"chat":{"id":7,"type":"private"},"message_id":22,"from":{"id":12,"is_bot":true}}}});
        let input = client.parse(&event, 0, 1).unwrap();
        assert_eq!(input.event_id, "callback:unique");
        assert!(
            matches!(input.kind,IncomingKind::Approve {provider_message_id,version:4} if provider_message_id=="22")
        );
        event["callback_query"]["message"]["from"]["id"] = json!(37);
        assert!(matches!(
            client.parse(&event, 0, 1).unwrap().kind,
            IncomingKind::Ignore
        ));
    }

    #[test]
    fn unreachable_file_yields_native_notice_and_cursor_can_advance() {
        let client = client();
        let event = json!({"update_id":3,"message":{"message_id":15,"date":1700,"from":{"id":7,"is_bot":false},"chat":{"id":7,"type":"private"},"document":{"file_id":"too-large","file_size":CLOUD_DOWNLOAD_LIMIT+1}}});
        assert!(matches!(
            client.parse(&event, 0, 1).unwrap().kind,
            IncomingKind::Unsupported { .. }
        ));
    }

    #[test]
    fn native_animation_is_rejected_before_its_compatibility_document() {
        let file = json!({"file_id":"gif","file_name":"loop.gif","file_size":10});
        let message = json!({"animation":file,"document":file,"caption":"Native GIF"});
        assert!(matches!(
            client().read_message(&message).unwrap(),
            IncomingKind::Unsupported {
                quote_original: true,
                ..
            }
        ));
        let attached = message_attachment(&json!({"document":file}))
            .unwrap()
            .unwrap();
        assert_eq!(attached.file_id, "gif");
        assert_eq!(attached.file_name, "loop.gif");
    }

    #[test]
    fn live_photo_is_rejected_before_its_compatibility_still() {
        let still = json!({"file_id":"still","width":32,"height":32,"file_size":6});
        let message = json!({
            "live_photo":{"file_id":"motion","photo":[still]},
            "photo":[still],
            "caption":"Native Live Photo"
        });
        assert!(matches!(
            client().read_message(&message).unwrap(),
            IncomingKind::Unsupported {
                quote_original: true,
                ..
            }
        ));
        let photo = message_attachment(&json!({"message_id":4,"photo":[still]}))
            .unwrap()
            .unwrap();
        assert!(photo.is_photo);
        assert_eq!(photo.file_id, "still");
        for kind in ["game", "checklist"] {
            let mut message = json!({"caption":"Not a text request"});
            message[kind] = json!({});
            assert!(message_attachment(&message).is_err(), "{kind}");
        }
    }

    #[test]
    fn stale_offset_expires_when_telegram_may_reuse_update_numbers() {
        assert_eq!(
            Cursor::read(Some("since:12000:14:27000"), 30_000)
                .unwrap()
                .offset,
            Some(15)
        );
        assert_eq!(
            Cursor::read(Some("since:12000:14:27000"), 8 * 86_400_000)
                .unwrap()
                .offset,
            None
        );
    }

    #[test]
    fn only_definitive_send_rejections_are_terminal_for_automatic_notices() {
        for (code, sending, expected) in [
            (400, true, Some(400)),
            (403, true, Some(403)),
            (400, false, None),
            (429, true, None),
            (500, true, None),
        ] {
            let body = json!({"ok":false,"error_code":code}).to_string();
            let response = ureq::Response::new(code, "fixture", &body).unwrap();
            let error = api_response(Ok(response), "fixture", sending).unwrap_err();
            assert_eq!(definitive_send_rejection(&error), expected);
        }
        assert_eq!(
            definitive_send_rejection(&anyhow!("connection unavailable")),
            None
        );
    }

    #[test]
    fn only_uncertain_sends_lose_automatic_replay() {
        let unreadable = ureq::Response::new(502, "Bad Gateway", "proxy page").unwrap();
        assert!(
            api_response(Ok(unreadable), "sendMessage", true)
                .unwrap_err()
                .is::<DeliveryUncertain>()
        );
        let rejected =
            ureq::Response::new(429, "Too Many Requests", r#"{"ok":false,"error_code":429}"#)
                .unwrap();
        assert!(
            api_response(Ok(rejected), "sendMessage", true)
                .unwrap_err()
                .is::<ApiRejection>()
        );
    }
}
