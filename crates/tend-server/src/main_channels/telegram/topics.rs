use super::{
    ApiRejection, Cursor, DeliveryUncertain, Incoming, IncomingKind, Telegram, api_response,
    message_receipt,
};
use crate::Store;
use crate::main_channels::{EditUnavailable, NewSession, RoomInput};
use crate::store::telegram_topics::{Delivery, Hydration, RoomNoticeOutcome, TOPIC_SEND, Topic};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

// Only claim the first pending event for a physical room. Claims are
// process-local, so a restart can resume the durable queue immediately.
static ROOM_CLAIMS: Mutex<Vec<i64>> = Mutex::new(Vec::new());

struct RoomClaim(i64);

impl Drop for RoomClaim {
    fn drop(&mut self) {
        ROOM_CLAIMS.lock().unwrap().retain(|&seq| seq != self.0);
    }
}

pub(super) fn entry_keyboard(link: Option<&str>) -> Value {
    let mut rows = Vec::new();
    if let Some(link) = link {
        rows.push(json!([{"text":"打开 Issue 话题","url":link}]));
    }
    rows.push(json!([{"text":"+ 新建会话","callback_data":super::NEW_ISSUE}]));
    json!({"inline_keyboard":rows})
}

fn entity_text(text: &str, offset: usize, len: usize) -> Option<String> {
    let utf16 = text.encode_utf16().collect::<Vec<_>>();
    String::from_utf16(utf16.get(offset..offset.checked_add(len)?)?).ok()
}

fn bot_target(message: &Value, bot: i64, username: &str) -> bool {
    if message["reply_to_message"]["from"]["id"] == bot {
        return true;
    }
    let (text, entities) = if let Some(text) = message["text"].as_str() {
        (text, &message["entities"])
    } else if let Some(caption) = message["caption"].as_str() {
        (caption, &message["caption_entities"])
    } else {
        return false;
    };
    entities.as_array().into_iter().flatten().any(|e| {
        let slice = e["offset"]
            .as_u64()
            .zip(e["length"].as_u64())
            .and_then(|(start, len)| entity_text(text, start as usize, len as usize));
        let Some(slice) = slice.as_deref() else {
            return false;
        };
        let handle = match e["type"].as_str() {
            Some("mention") => slice.strip_prefix('@'),
            Some("bot_command") => slice
                .strip_prefix('/')
                .and_then(|s| s.split_once('@').map(|(_, u)| u)),
            _ => None,
        };
        handle.is_some_and(|target| target.eq_ignore_ascii_case(username))
    })
}

impl Telegram {
    pub(super) fn new_prompt<'a>(&self, text: &'a str) -> Option<&'a str> {
        let text = text.trim();
        let token = text.split_whitespace().next()?;
        if token == "/new"
            || token.strip_prefix("/new@").is_some_and(|name| {
                self.verified_username
                    .as_deref()
                    .is_some_and(|u| u.eq_ignore_ascii_case(name))
            })
        {
            Some(text[token.len()..].trim())
        } else {
            None
        }
    }

    pub(super) fn poll_updates(&mut self, cursor: Option<&str>) -> Result<Vec<Incoming>> {
        self.verify_bot()?;
        let time = || -> Result<i64> {
            Ok(i64::try_from(
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
            )?)
        };
        let cursor = Cursor::read(cursor, time()?)?;
        let mut params =
            json!({"limit":25,"timeout":20,"allowed_updates":["message","callback_query"]});
        if let Some(offset) = cursor.offset {
            params["offset"] = json!(offset);
        }
        let response = self.call("getUpdates", params)?;
        let now_ms = time()?;
        Ok(response
            .as_array()
            .context("Telegram updates missing")?
            .iter()
            .map(|raw| Incoming {
                event_id: String::new(),
                message_id: String::new(),
                cursor: String::new(),
                kind: IncomingKind::TelegramUpdate {
                    raw: raw.clone(),
                    since_ms: cursor.since_ms,
                    now_ms,
                },
            })
            .collect())
    }

    pub(super) fn resolve_update(
        &self,
        event: &mut Incoming,
        store: &Store,
        binding: &str,
    ) -> Result<()> {
        let IncomingKind::TelegramUpdate {
            raw,
            since_ms,
            now_ms,
        } = std::mem::replace(&mut event.kind, IncomingKind::Ignore)
        else {
            return Ok(());
        };
        *event = self.parse(&raw, since_ms, now_ms)?;
        if matches!(event.kind, IncomingKind::Ignore)
            && let Some(message) = raw.get("message")
        {
            self.parse_room(store, binding, message, since_ms, event)?;
        }
        Ok(())
    }

    fn parse_room(
        &self,
        store: &Store,
        binding: &str,
        message: &Value,
        since: i64,
        event: &mut Incoming,
    ) -> Result<()> {
        let chat = &message["chat"];
        let actor = &message["from"];
        let Some((id, time, author, mid)) = chat["id"]
            .as_i64()
            .zip(message["date"].as_i64())
            .zip(actor["id"].as_i64().zip(message["message_id"].as_i64()))
            .map(|((a, b), (c, d))| (a, b, c, d))
        else {
            return Ok(());
        };
        if id >= 0
            || author <= 0
            || mid <= 0
            || actor["is_bot"] != false
            || !message["sender_chat"].is_null()
            || !matches!(chat["type"].as_str(), Some("group" | "supergroup"))
            || time < since / 1000
        {
            return Ok(());
        }
        let thread = message["message_thread_id"].as_i64().unwrap_or(0);
        let owner = author == self.config.user_id;
        event.event_id = format!("room:{id}:{mid}");
        event.message_id = mid.to_string();
        if owner
            && self.config.forum_chat_id == Some(id)
            && let Some(prompt) = message["text"].as_str().and_then(|t| self.new_prompt(t))
        {
            event.kind = IncomingKind::NewTelegramIssue(NewSession {
                prompt: prompt.into(),
                chat: id,
                message: Some(mid),
            });
            return Ok(());
        }
        let targeted = bot_target(
            message,
            self.bot_id,
            self.verified_username.as_deref().unwrap_or_default(),
        );
        if !store.telegram_room_wanted(binding, id, thread, owner, targeted)? {
            return Ok(());
        }
        let (attachment, problem) = match super::message_attachment(message) {
            Ok(file) => (file, None),
            Err(reason) if owner => (None, Some(reason.to_owned())),
            Err(_) => return Ok(()),
        };
        let text = super::message_text(message).to_owned();
        if attachment.is_some() || problem.is_some() || !text.trim().is_empty() {
            event.kind = IncomingKind::TelegramRoom(RoomInput {
                chat: id,
                thread,
                message: mid,
                parent: message["reply_to_message"]["message_id"].as_i64(),
                actor: author,
                actor_name: actor["first_name"]
                    .as_str()
                    .or_else(|| actor["username"].as_str())
                    .unwrap_or("participant")
                    .to_owned(),
                owner,
                targeted,
                time,
                text,
                attachment,
                problem,
            });
        }
        Ok(())
    }

    pub(super) fn react(&self, chat: i64, message: i64, add: bool) -> Result<()> {
        let reaction = if add {
            json!([{"type":"emoji","emoji":"👀"}])
        } else {
            json!([])
        };
        ensure!(
            self.call(
                "setMessageReaction",
                json!({"chat_id":chat,"message_id":message,"reaction":reaction})
            )? == true,
            "missing Telegram reaction receipt"
        );
        Ok(())
    }

    fn topic_text(
        &self,
        topic: &Topic,
        reply: Option<i64>,
        existing: Option<i64>,
        text: &str,
        silent: bool,
    ) -> Result<i64> {
        let mut args = topic_args(topic);
        if let Some(message) = existing {
            args["message_id"] = json!(message);
        } else {
            args["disable_notification"] = json!(silent);
            if let Some(target) = reply {
                args["reply_parameters"] =
                    json!({"message_id":target,"allow_sending_without_reply":true});
            }
        }
        match self.deliver_text(args, text, &[], existing.is_some()) {
            Ok(result) => {
                let id = message_receipt(&result)?.parse::<i64>()?;
                ensure!(
                    existing.is_none_or(|old| old == id),
                    "wrong Telegram edit receipt"
                );
                Ok(id)
            }
            Err(error) if existing.is_some() => match error.downcast_ref::<ApiRejection>() {
                Some(e) if e.unmodified => Ok(existing.unwrap()),
                Some(e) if e.code == 400 && !e.topic_closed => Err(error.context(EditUnavailable)),
                _ => Err(error),
            },
            Err(error) => Err(error),
        }
    }

    fn topic_state(&self, method: &str, args: Value, closed: bool) -> Result<()> {
        match self.call(method, args) {
            Ok(result) => ensure_true(result),
            Err(error)
                if error
                    .downcast_ref::<ApiRejection>()
                    .is_some_and(|e| e.unmodified || (closed && e.topic_closed)) =>
            {
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    pub(super) fn hydrate_room(
        &mut self,
        store: &mut Store,
        channel: &str,
        db: &Path,
    ) -> Result<bool> {
        let (pending, _claim) = {
            let mut claims = ROOM_CLAIMS.lock().unwrap();
            let Some(pending) = store.next_telegram_room(channel, &claims)? else {
                return Ok(false);
            };
            let claim = RoomClaim(pending.seq);
            claims.push(pending.seq);
            (pending, claim)
        };
        if let Some(ref attachment) = pending.input.attachment {
            self.verify_bot()?;
            match self.read_attachment(attachment) {
                Ok(Some(file)) => {
                    let key = crate::main_channels::operation_key(channel, &pending.event, "0");
                    let upload = crate::chat_uploads::stage(db, &key, &file.name, &file.bytes)?;
                    store.finish_telegram_room(channel, pending, Hydration::Ready(&[upload.id]))?;
                }
                Ok(None) => store.finish_telegram_room(
                    channel,
                    pending,
                    Hydration::Rejected(super::TOO_LARGE),
                )?,
                Err(error) if pending.attempts < 3 => {
                    // Telegram may return the same 400 for an invalid ID and
                    // an original that is still being prepared.
                    store.defer_telegram_room(&pending)?;
                    eprintln!("Telegram room attachment deferred: {error}");
                }
                Err(error) => {
                    eprintln!("Telegram room attachment unavailable after retries: {error}");
                    let reason = format!(
                        "Telegram 附件「{}」暂无法下载，请重新发送。",
                        attachment.file_name
                    );
                    store.finish_telegram_room(
                        channel,
                        pending,
                        Hydration::Unavailable(&reason),
                    )?;
                }
            }
        } else {
            store.finish_telegram_room(channel, pending, Hydration::Ready(&[]))?;
        }
        Ok(true)
    }

    pub(super) fn sync_topics(
        &mut self,
        store: &mut Store,
        binding: &str,
        db: &Path,
        origin: Option<&str>,
    ) -> Result<Duration> {
        store.prune_telegram_early_rooms()?;
        self.verify_bot()?;
        self.sync_room_notices(store, binding)?;
        let mut next = Duration::from_secs(2);
        let was_verified = self.forum_verified;
        let forum = match self.verify_forum() {
            Ok(()) => {
                if !was_verified && let Some(chat) = self.config.forum_chat_id {
                    store.telegram_forum_error(binding, chat, None)?;
                }
                self.config.forum_chat_id
            }
            Err(error) => {
                if let Some(chat) = self.config.forum_chat_id {
                    store.telegram_forum_error(binding, chat, Some(&error.to_string()))?;
                }
                next = Duration::from_secs(5);
                None
            }
        };
        for mut topic in store.telegram_topics(binding, forum)? {
            if let Err(error) = self.sync_topic(store, &mut topic, db, origin, &mut next) {
                eprintln!("Telegram Issue {} topic: {error:#}", topic.issue);
            }
        }
        Ok(next)
    }

    fn sync_room_notices(&self, store: &Store, binding: &str) -> Result<()> {
        for _ in 0..16 {
            let Some(notice) = store.claim_telegram_room_notice(binding)? else {
                break;
            };
            let mut args = room_args(notice.chat, notice.thread);
            args["reply_parameters"] = json!({"message_id":notice.reply_to});
            let outcome = match self
                .deliver_text(args, &notice.text, &[], false)
                .and_then(|result| message_receipt(&result))
            {
                Ok(id) => RoomNoticeOutcome::Sent(id.parse()?),
                Err(error) if error.is::<DeliveryUncertain>() => {
                    eprintln!("Telegram room notice: {error}");
                    continue;
                }
                Err(error)
                    if error
                        .downcast_ref::<ApiRejection>()
                        .is_some_and(|e| e.code != 429) =>
                {
                    eprintln!("Telegram room notice: {error}");
                    RoomNoticeOutcome::Skipped
                }
                Err(error) => {
                    eprintln!("Telegram room notice: {error}");
                    RoomNoticeOutcome::Retry
                }
            };
            store.finish_telegram_room_notice(binding, &notice.event, outcome)?;
        }
        Ok(())
    }

    pub(super) fn sync_entries(&mut self, store: &Store, binding: &str) -> Result<()> {
        self.verify_bot()?;
        for _ in 0..16 {
            let Some(notice) = store.next_telegram_notice(binding)? else {
                break;
            };
            store.mark_telegram_notice(&notice, 1)?;
            let text = notice.url.as_ref().map_or_else(
                || notice.text.clone(),
                |url| format!("{}\n{url}", notice.text),
            );
            let args = json!({"chat_id":self.config.chat_id,"reply_markup":entry_keyboard(notice.url.as_deref())});
            match self
                .deliver_text(args, &text, &[], false)
                .and_then(|result| message_receipt(&result))
            {
                Ok(_) => store.mark_telegram_notice(&notice, 2)?,
                Err(error) if error.is::<DeliveryUncertain>() => {
                    eprintln!("Telegram Issue entry: {error}")
                }
                Err(error) => {
                    store.mark_telegram_notice(&notice, 0)?;
                    eprintln!("Telegram Issue entry: {error}");
                    break;
                }
            }
        }
        Ok(())
    }

    fn sync_topic(
        &self,
        store: &mut Store,
        topic: &mut Topic,
        db: &Path,
        origin: Option<&str>,
        next: &mut Duration,
    ) -> Result<()> {
        let milestone = topic
            .dedicated
            .then(|| store.group_milestone(&topic.issue))
            .transpose()?;
        if topic.create_state == "pending"
            && let Some(status) = &milestone
            && store.begin_telegram_topic_create(topic)?
        {
            let initial = if topic_completion_pending(store, topic, status)? {
                status.title_before_completion(128)
            } else {
                status.title(128)
            };
            let result = api_response(
                self.http
                    .post(&self.endpoint("createForumTopic"))
                    .send_json(json!({"chat_id":topic.chat,"name":initial})),
                "createForumTopic",
                true,
            );
            match result {
                Ok(value) => {
                    let thread = value["message_thread_id"]
                        .as_i64()
                        .filter(|id| *id > 0)
                        .context("missing Telegram topic receipt")?;
                    store.telegram_topic_created(topic, thread, &initial)?;
                    topic.thread = thread;
                    topic.title = Some(initial);
                    topic.create_state = "confirmed".into();
                }
                Err(error) => {
                    if !error.is::<DeliveryUncertain>() {
                        store.retry_telegram_topic_create(topic)?;
                    }
                    return Err(error);
                }
            }
        }
        if !store.telegram_topic_live(topic)? {
            return Ok(());
        }
        if let Some(status) = &milestone {
            let completion_pending = topic_completion_pending(store, topic, status)?;
            if completion_pending {
                self.sync_topic_title(store, topic, status.title_before_completion(128))?;
            } else if status.completion_run.is_none() {
                self.sync_topic_title(store, topic, status.title(128))?;
            }
            // A Runner report or artifact may arrive after the provider close
            // receipt. Reopen only the original topic to drain that work.
            if topic.closed
                && (!status.closed
                    || completion_pending
                    || store.telegram_deliveries_pending(topic)?)
            {
                self.topic_state("reopenForumTopic", topic_args(topic), false)
                    .context("reopen Telegram topic for delivery")?;
                store.sync_telegram_closed(topic, false)?;
                topic.closed = false;
            }
        }
        for _ in 0..32 {
            if !store.prepare_telegram_delivery(topic, origin)? {
                break;
            }
        }
        for _ in 0..32 {
            let Some(out) = store.next_telegram_delivery(topic)? else {
                break;
            };
            if let Some(run) = &out.final_run
                && let Some(id) = store.telegram_final_target(topic, run, &out)?
            {
                match self.topic_text(topic, None, Some(id), &out.text, false) {
                    Ok(provider) => {
                        store.finish_telegram_part(topic, &out, provider, true)?;
                        continue;
                    }
                    Err(error) if error.is::<EditUnavailable>() => (),
                    Err(error) => {
                        store.defer_telegram_part(&out)?;
                        if record_closed_topic(store, topic, &error)? {
                            return Ok(());
                        }
                        eprintln!("Telegram final edit: {error}");
                        continue;
                    }
                }
            }
            let _send = TOPIC_SEND.lock().unwrap();
            if !store.fence_telegram_delivery(topic, &out)? {
                break;
            }
            match self.send_topic_part(store, topic, &out, db) {
                Ok(provider) => store.finish_telegram_part(topic, &out, provider, false)?,
                Err(error) if error.is::<DeliveryUncertain>() => {
                    eprintln!("Telegram Issue outbox: {error}")
                }
                Err(error) => {
                    store.defer_telegram_part(&out)?;
                    if record_closed_topic(store, topic, &error)? {
                        return Ok(());
                    }
                    eprintln!("Telegram Issue outbox: {error}");
                }
            }
        }
        if !store.telegram_topic_live(topic)? {
            return Ok(());
        }
        if let Some(mut progress) = store.next_telegram_progress(topic)? {
            if progress.wait_ms > 0 {
                *next = (*next).min(Duration::from_millis(progress.wait_ms as u64));
            } else {
                let body = format!("正在处理\n{}", progress.text);
                let text = if body.encode_utf16().count() <= 4096 {
                    body
                } else {
                    crate::main_channels::markdown::chunks(&body)
                        .into_iter()
                        .next()
                        .unwrap_or_default()
                };
                let _send = TOPIC_SEND.lock().unwrap();
                if progress.provider.is_some()
                    || store.begin_telegram_progress(topic, &mut progress)?
                {
                    match self.topic_text(topic, progress.reply, progress.provider, &text, false) {
                        Ok(id) => store.telegram_progress_sent(topic, &progress, id)?,
                        Err(error) if error.is::<DeliveryUncertain>() => (),
                        Err(error) if edit_target_missing(&error) => {
                            store.finish_telegram_progress(topic, &progress.run)?
                        }
                        Err(error) => {
                            if progress.provider.is_none() {
                                store.telegram_progress_not_sent(topic, &progress.run)?;
                            }
                            if record_closed_topic(store, topic, &error)? {
                                return Ok(());
                            }
                            eprintln!("Telegram Issue progress: {error}");
                        }
                    }
                }
            }
        }
        for (run, id, report) in store.settled_telegram_progress(topic)? {
            let text = if report {
                "已更新报告"
            } else {
                "本轮已结束"
            };
            match self.topic_text(topic, None, Some(id), text, true) {
                Ok(_) => store.finish_telegram_progress(topic, &run)?,
                Err(error) if edit_target_missing(&error) => {
                    store.finish_telegram_progress(topic, &run)?
                }
                Err(error) => {
                    if record_closed_topic(store, topic, &error)? {
                        return Ok(());
                    }
                    eprintln!("Telegram Issue progress settlement: {error}");
                }
            }
        }
        if milestone.is_some() {
            let status = store.group_milestone(&topic.issue)?;
            let completion_pending = topic_completion_pending(store, topic, &status)?;
            if !completion_pending {
                self.sync_topic_title(store, topic, status.title(128))?;
            }
            if let Some(origin) = origin
                && store.telegram_topic_live(topic)?
            {
                let mut text = if completion_pending {
                    status.navigation_entry(origin)
                } else {
                    status.telegram_navigation(origin)
                };
                for pull in store.issue_pulls(&topic.issue)?.unwrap_or_default() {
                    text.push('\n');
                    text.push_str(&pull.url);
                }
                if let Some(run) = &status.completion_run
                    && store.telegram_completion_unknown(topic, run)?
                {
                    text.push_str("\n本话题有未确认的消息，请在原话题核对后通过 Tend CLI 对账。");
                }
                if let Err(error) = self.sync_nav(store, topic, &text) {
                    eprintln!("Telegram topic navigation: {error}");
                }
            }
            // Neither a live Run nor an unfinished settlement should be
            // made unwritable by closing the topic.
            if status.closed
                && !completion_pending
                && !topic.closed
                && store.telegram_topic_live(topic)?
                && !store.telegram_deliveries_pending(topic)?
                && !store.telegram_run_active(topic)?
            {
                match self.topic_state("closeForumTopic", topic_args(topic), true) {
                    Ok(()) => store.sync_telegram_closed(topic, true)?,
                    Err(error) => eprintln!("Telegram close topic: {error}"),
                }
            }
        }
        Ok(())
    }

    fn sync_topic_title(&self, store: &Store, topic: &mut Topic, desired: String) -> Result<()> {
        if topic.title.as_deref() != Some(&desired) || topic.rename_pending {
            let mut args = topic_args(topic);
            args["name"] = json!(desired);
            store.begin_telegram_title_update(topic, &desired)?;
            topic.rename_pending = true;
            match self.topic_state("editForumTopic", args, false) {
                Ok(()) => {
                    store.sync_telegram_title(topic, &desired)?;
                    topic.title = Some(desired);
                    topic.rename_pending = false;
                }
                Err(error) => eprintln!("Telegram topic title: {error}"),
            }
        }
        Ok(())
    }

    fn send_topic_part(
        &self,
        store: &Store,
        topic: &Topic,
        out: &Delivery,
        db: &Path,
    ) -> Result<i64> {
        if let Some(id) = &out.artifact {
            let file = store
                .artifact(id)?
                .context("Telegram delivery artifact unavailable")?;
            ensure!(
                file.available,
                "Telegram delivery artifact is still syncing"
            );
            if (1..=super::CLOUD_UPLOAD_LIMIT).contains(&file.bytes) {
                let path = db.with_extension("artifacts").join(id);
                ensure!(path.is_file(), "Telegram delivery original is missing");
                let mut args = topic_args(topic);
                if let Some(target) = out.reply {
                    args["reply_parameters"] =
                        json!({"message_id":target,"allow_sending_without_reply":true});
                }
                match self.upload("sendDocument", "document", &args, &file.name, &path) {
                    Ok(result) => return Ok(message_receipt(&result)?.parse()?),
                    Err(error)
                        if error
                            .downcast_ref::<ApiRejection>()
                            .is_some_and(|e| e.code == 400 && e.too_large) =>
                    {
                        ()
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        self.topic_text(topic, out.reply, None, &out.text, false)
    }

    fn sync_nav(&self, store: &Store, topic: &Topic, text: &str) -> Result<()> {
        let mut id = topic.nav_id;
        if let Some(existing) = id {
            if topic.nav_text.as_deref() != Some(text) {
                self.topic_text(topic, None, Some(existing), text, true)?;
                store.save_telegram_nav(topic, id, Some(text))?;
            }
        } else if !topic.nav_uncertain && store.begin_telegram_nav(topic)? {
            match self.topic_text(topic, None, None, text, true) {
                Ok(message) => {
                    id = Some(message);
                    store.save_telegram_nav(topic, id, Some(text))?;
                }
                Err(error) => {
                    if !error.is::<DeliveryUncertain>() {
                        store.save_telegram_nav(topic, None, None)?;
                    }
                    return Err(error);
                }
            }
        }
        if let Some(message) = id
            && !topic.nav_pinned
        {
            self.topic_state(
                "pinChatMessage",
                json!({"chat_id":topic.chat,"message_id":message,"disable_notification":true}),
                false,
            )?;
            store.pin_telegram_nav(topic)?;
        }
        Ok(())
    }
}

fn record_closed_topic(store: &Store, topic: &Topic, error: &anyhow::Error) -> Result<bool> {
    let closed = topic.dedicated
        && error
            .downcast_ref::<ApiRejection>()
            .is_some_and(|e| e.topic_closed);
    if closed {
        store.sync_telegram_closed(topic, true)?;
    }
    Ok(closed)
}

fn edit_target_missing(error: &anyhow::Error) -> bool {
    error.is::<EditUnavailable>()
        && error
            .downcast_ref::<ApiRejection>()
            .is_some_and(|e| e.edit_missing)
}

fn ensure_true(result: Value) -> Result<()> {
    ensure!(result == true, "missing Telegram operation receipt");
    Ok(())
}

fn topic_completion_pending(
    store: &Store,
    topic: &Topic,
    status: &crate::store::group_milestone::GroupStatus,
) -> Result<bool> {
    match &status.completion_run {
        Some(run) => store.telegram_completion_pending(topic, run),
        None => Ok(false),
    }
}

fn topic_args(topic: &Topic) -> Value {
    room_args(topic.chat, topic.thread)
}

fn room_args(chat: i64, thread: i64) -> Value {
    if thread > 0 {
        json!({"chat_id":chat,"message_thread_id":thread})
    } else {
        json!({"chat_id":chat})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_structured_utf16_mention_or_bot_reply_targets_the_bot() {
        let message = json!({"text":"🚀 @FiXtUrE_BoT now","entities":[{"type":"mention","offset":3,"length":12}]});
        assert!(bot_target(&message, 123, "fixture_bot"));
        assert!(!bot_target(
            &json!({"text":"@fixture_bot"}),
            123,
            "fixture_bot"
        ));
        assert!(bot_target(
            &json!({"reply_to_message":{"from":{"id":123}}}),
            123,
            "fixture_bot"
        ));
    }
}
