use super::{Accepted, Store, board, issue_links, proposals};
use crate::main_channels::markdown::chunks;
use crate::main_channels::{
    ALBUM_LIMIT, Incoming, IncomingKind, Outgoing, Part, Photo, operation_key, photo_compatible,
};
use anyhow::{Context, Result, ensure};
use protocol::{ApproveProposal, Author, Message, SendMessage};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    path::Path,
};

pub(super) fn migrate_feishu_references(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE main_channel_feishu_references(
        binding TEXT NOT NULL REFERENCES main_channel_bindings(id),
        event TEXT NOT NULL,
        target TEXT NOT NULL,
        first_seen_ms INTEGER NOT NULL,
        outbound_through INTEGER NOT NULL,
        body TEXT NOT NULL,
        PRIMARY KEY(binding,event)
    )",
    )?;
    Ok(())
}

pub(super) fn migrate_feishu_forwards(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "ALTER TABLE main_channel_map ADD COLUMN feishu_forward INTEGER NOT NULL DEFAULT 0",
    )?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
enum DeferredReference {
    Quote {
        text: String,
        attachments: Vec<String>,
        #[serde(default)]
        feishu_forward: bool,
    },
    Approval {
        version: u32,
    },
}

pub(super) fn origins_on_page(
    db: &Connection,
    chat: &str,
    first: i64,
    before: i64,
) -> Result<HashMap<i64, String>> {
    if chat != "main" {
        return Ok(HashMap::new());
    }
    let mut query = db.prepare_cached("SELECT m.seq,b.platform FROM chat_messages m
        JOIN main_channel_map x ON x.message=m.id AND x.incoming
        JOIN main_channel_bindings b ON b.id=x.binding
        WHERE m.chat_id='main' AND m.seq>=?1 AND m.seq<?2
        UNION ALL SELECT m.seq,c.client FROM chat_messages m JOIN main_chat_client_origins c ON c.message=m.id
        WHERE m.chat_id='main' AND m.seq>=?1 AND m.seq<?2")?;
    Ok(query
        .query_map(params![first, before], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

impl Store {
    pub(super) fn is_feishu_forward(&self, message: &str) -> Result<bool> {
        Ok(self
            .db
            .prepare_cached(
                "SELECT 1 FROM main_channel_map WHERE message=?1 AND incoming AND feishu_forward",
            )?
            .exists([message])?)
    }

    pub fn configure_main_channels(&mut self, active: &[(&str, String)]) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let enabled_ids: Vec<_> = active.iter().map(|(_, id)| id).collect();
        tx.execute(
            "UPDATE main_channel_bindings SET enabled=0 WHERE enabled AND id NOT IN (SELECT value FROM json_each(?1))",
            [serde_json::to_string(&enabled_ids)?],
        )?;
        tx.execute(
            "DELETE FROM main_channel_feishu_references WHERE binding IN
            (SELECT id FROM main_channel_bindings WHERE NOT enabled)",
            [],
        )?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis();
        for (platform, id) in active {
            let cursor = if *platform == "telegram" {
                format!("since:{now}")
            } else {
                now.to_string()
            };
            tx.execute(
                "INSERT INTO main_channel_bindings(id,platform,enabled,cursor) VALUES(?1,?2,1,?3)
                ON CONFLICT(id) DO UPDATE SET enabled=1,
                    cursor=CASE WHEN main_channel_bindings.enabled THEN main_channel_bindings.cursor ELSE excluded.cursor END",
                params![id, platform, cursor],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn channel_cursor(&self, id: &str) -> Result<Option<String>> {
        Ok(self.db.query_row(
            "SELECT cursor FROM main_channel_bindings WHERE id=?1 AND enabled",
            [id],
            |r| r.get(0),
        )?)
    }

    pub(crate) fn main_channel_enabled(&self, binding: &str) -> Result<bool> {
        Ok(self
            .db
            .prepare_cached("SELECT 1 FROM main_channel_bindings WHERE id=? AND enabled")?
            .exists([binding])?)
    }

    pub(crate) fn channel_event_seen(&self, binding: &str, event: &str) -> Result<bool> {
        Ok(self
            .db
            .prepare_cached("SELECT 1 FROM main_channel_received WHERE binding=?1 AND event=?2")?
            .exists(params![binding, event])?)
    }

    pub(crate) fn feishu_input_known(&self, binding: &str, id: &str) -> Result<bool> {
        Ok(self
            .db
            .prepare_cached(
                "SELECT 1 FROM main_channel_received WHERE binding=?1 AND event=?2
            UNION ALL SELECT 1 FROM main_channel_feishu_references WHERE binding=?1 AND event=?2",
            )?
            .exists(params![binding, id])?)
    }

    pub(crate) fn defer_feishu_reference(
        &mut self,
        binding: &str,
        input: &Incoming,
        attachments: &[String],
    ) -> Result<bool> {
        let (target, deferred) = match &input.kind {
            IncomingKind::Message {
                text,
                reply_to: Some(target),
                feishu_forward,
                ..
            } => (
                target,
                DeferredReference::Quote {
                    text: text.clone(),
                    attachments: attachments.to_vec(),
                    feishu_forward: *feishu_forward,
                },
            ),
            IncomingKind::Approve {
                provider_message_id,
                version,
            } => (
                provider_message_id,
                DeferredReference::Approval { version: *version },
            ),
            _ => return Ok(false),
        };
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if mapped(&tx, binding, target)?.is_some() {
            return Ok(false);
        }
        // Only an in-flight or unreconciled send can already have a provider
        // message ID without a Tend mapping. Future sends cannot be this parent.
        tx.execute("INSERT OR IGNORE INTO main_channel_feishu_references
            SELECT ?1,?2,?3,CAST(unixepoch('subsec')*1000 AS INTEGER),
                coalesce((SELECT max(p.seq) FROM main_channel_parts p
                    JOIN main_channel_events e ON e.seq=p.event
                    WHERE p.binding=?1 AND p.state IN ('sending','unknown') AND e.message IS NOT NULL
                        AND json_type(p.body,'$.content.Edit') IS NULL),0),?4",
            params![binding,input.event_id,target,serde_json::to_string(&deferred)?])?;
        tx.commit()?;
        Ok(true)
    }

    pub(crate) fn resolve_feishu_references(&mut self, binding: &str) -> Result<bool> {
        // A resolved parent can unlock its child in the same bounded
        // batch. Never use a snapshot that could finalize children before
        // the parent has reached an actual acceptance or rejection.
        for _ in 0..8 {
            let next = self.db.prepare_cached("SELECT q.event,q.target,q.body
                FROM main_channel_feishu_references q JOIN main_channel_bindings b ON b.id=q.binding
                WHERE q.binding=?1 AND (
                    EXISTS(SELECT 1 FROM main_channel_map m WHERE m.binding=q.binding AND m.provider_id=q.target)
                    OR (CAST(b.cursor AS INTEGER)>q.first_seen_ms AND NOT EXISTS(
                        SELECT 1 FROM main_channel_feishu_references parent
                        WHERE parent.binding=q.binding AND parent.event=q.target
                    ) AND NOT EXISTS(
                        SELECT 1 FROM main_channel_parts p JOIN main_channel_events e ON e.seq=p.event
                        WHERE p.binding=q.binding AND p.seq<=q.outbound_through AND e.message IS NOT NULL
                            AND p.state IN ('sending','unknown','ready')
                            AND json_type(p.body,'$.content.Edit') IS NULL)))
                ORDER BY q.first_seen_ms,q.event LIMIT 1")?
                .query_row([binding], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
                }).optional()?;
            let Some((id, target, body)) = next else {
                break;
            };
            let (kind, attachments) = match serde_json::from_str(&body)? {
                DeferredReference::Quote {
                    text,
                    attachments,
                    feishu_forward,
                } => (
                    IncomingKind::Message {
                        text,
                        reply_to: Some(target),
                        individual_reaction: true,
                        files: Vec::new(),
                        feishu_forward,
                    },
                    attachments,
                ),
                DeferredReference::Approval { version } => (
                    IncomingKind::Approve {
                        provider_message_id: target,
                        version,
                    },
                    Vec::new(),
                ),
            };
            self.accept_live_channel_event(
                binding,
                &Incoming {
                    event_id: id.clone(),
                    message_id: id,
                    cursor: String::new(),
                    kind,
                },
                attachments,
            )?;
            crate::main_channels::wake();
        }
        Ok(self
            .db
            .prepare_cached("SELECT 1 FROM main_channel_feishu_references WHERE binding=? LIMIT 1")?
            .exists([binding])?)
    }

    pub(crate) fn accept_live_channel_event(
        &mut self,
        binding: &str,
        input: &Incoming,
        attachments: Vec<String>,
    ) -> Result<String> {
        // Live events have no history page/window position. Accepting them
        // must never skip unread history or rewind an in-progress page.
        self.accept_channel_event_inner(binding, input, attachments, false)
    }

    pub fn accept_channel_event(
        &mut self,
        binding: &str,
        input: &Incoming,
        attachments: Vec<String>,
    ) -> Result<String> {
        self.accept_channel_event_inner(binding, input, attachments, true)
    }

    fn accept_channel_event_inner(
        &mut self,
        binding: &str,
        input: &Incoming,
        attachments: Vec<String>,
        advance_cursor: bool,
    ) -> Result<String> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let seen: Option<String> = tx
            .query_row(
                "SELECT feedback FROM main_channel_received WHERE binding=?1 AND event=?2",
                params![binding, input.event_id],
                |r| r.get(0),
            )
            .optional()?;
        let feedback = if let Some(existing) = seen {
            existing
        } else {
            let operation_id = operation_key(binding, &input.event_id, "input");
            let feedback = match &input.kind {
                IncomingKind::TelegramUpdate { .. } => anyhow::bail!("unresolved Telegram update"),
                IncomingKind::FeishuForward(_) => anyhow::bail!("unresolved Feishu forward"),
                IncomingKind::Ignore => String::new(),
                IncomingKind::Unsupported { reason, .. } => reason.clone(),
                IncomingKind::LocalNotice { text } => text.clone(),
                IncomingKind::Message {
                    text,
                    reply_to,
                    individual_reaction,
                    feishu_forward,
                    ..
                } => {
                    let reply = reply_to
                        .as_deref()
                        .map(|id| mapped(&tx, binding, id))
                        .transpose()?
                        .flatten();
                    if reply_to.is_some() && reply.is_none() {
                        "引用的消息没有关联到 Tend 主会话，请重新选择原消息或另发一条。".to_owned()
                    } else {
                        let request = SendMessage {
                            operation_id,
                            text: text.clone(),
                            reply_to: reply.map(|r| r.0),
                            attachment_ids: attachments,
                        };
                        if request.text.len() > protocol::MAX_REQUEST_BYTES
                            || (request.text.trim().is_empty() && request.attachment_ids.is_empty())
                        {
                            "消息为空或超过 Tend 单条消息上限。".to_owned()
                        } else if let Accepted::Received(receipt) =
                            Self::accept_in_transaction(&tx, "main", &request)?
                        {
                            tx.execute("INSERT INTO main_channel_map(binding,provider_id,message,incoming,individual_reaction,feishu_forward)
                                        VALUES(?1,?2,?3,1,?4,?5)",
                                params![binding,input.message_id,receipt.message_id,individual_reaction,feishu_forward])?;
                            // The INSERT trigger fires before the ingress receipt exists.
                            tx.execute("DELETE FROM main_channel_events WHERE binding=?1 AND message=?2 AND kind='message'",
                                params![binding,receipt.message_id])?;
                            String::new()
                        } else {
                            "Tend 没有受理这条消息，请核对引用或附件。".to_owned()
                        }
                    }
                }
                IncomingKind::NewTelegramIssue(session) => {
                    let feedback = super::telegram_topics::new_session(
                        &tx,
                        binding,
                        &input.event_id,
                        session,
                    )?;
                    board::refresh(&tx)?;
                    feedback
                }
                IncomingKind::TelegramRoom(room) => {
                    super::telegram_topics::intake::accept(&tx, binding, &input.event_id, room)?;
                    board::refresh(&tx)?;
                    String::new()
                }
                IncomingKind::NewIssueGroup { prompt } => {
                    match binding.split(':').collect::<Vec<_>>().as_slice() {
                        ["feishu", app, _, owner] => {
                            use super::direct_issues::Admission;
                            match super::feishu_realtime::create_entry(
                                &tx,
                                app,
                                owner,
                                Some(binding),
                                &input.message_id,
                                prompt,
                            )? {
                                Admission::Created(_) => {
                                    board::refresh(&tx)?;
                                    String::new()
                                }
                                Admission::Invalid(reason) => reason,
                                Admission::Conflict => "该消息已用于另一个 Issue。".into(),
                            }
                        }
                        _ => String::new(),
                    }
                }
                IncomingKind::Approve {
                    provider_message_id,
                    version,
                } => {
                    let target = mapped(&tx, binding, provider_message_id)?;
                    let mut outcome = "这条消息没有可批准的对应方案。";
                    if let Some((message, Some(exact))) = target {
                        outcome = "该版本已不能批准，请查看最新方案。";
                        if *version == exact {
                            let id:String=tx.query_row("SELECT a.id FROM attentions a JOIN chat_messages m ON m.seq=a.question_seq WHERE m.id=?1",
                                [message],|r|r.get(0))?;
                            let result = proposals::record_approval(
                                &tx,
                                "main",
                                &id,
                                &ApproveProposal {
                                    version: exact,
                                    from_issue: false,
                                },
                            )?;
                            if matches!(result, proposals::Approval::Recorded(_)) {
                                board::refresh(&tx)?;
                                outcome = "已批准";
                            } else {
                                outcome = "该版本已不能批准，请查看最新方案。";
                            }
                        }
                    }
                    outcome.to_owned()
                }
            };
            // Ignore cursors are polling checkpoints, not user operations.
            if !matches!(input.kind, IncomingKind::Ignore) {
                tx.execute(
                    "INSERT INTO main_channel_received(binding,event,feedback) VALUES(?1,?2,?3)",
                    params![binding, input.event_id, feedback],
                )?;
                if !feedback.is_empty() && feedback != "已批准" {
                    if matches!(
                        &input.kind,
                        IncomingKind::Unsupported {
                            quote_original: true,
                            ..
                        }
                    ) {
                        let detail = serde_json::to_string(&QuotedNotice {
                            text: feedback.clone(),
                            target: input.message_id.clone(),
                        })?;
                        tx.execute("INSERT INTO main_channel_events(binding,kind,detail) VALUES(?1,'quoted_notice',?2)",params![binding,detail])?;
                    } else {
                        tx.execute("INSERT INTO main_channel_events(binding,kind,detail) VALUES(?1,'notice',?2)",params![binding,feedback])?;
                    }
                }
            }
            feedback
        };
        if advance_cursor {
            tx.execute(
                "UPDATE main_channel_bindings SET cursor=?2 WHERE id=?1",
                params![binding, input.cursor],
            )?;
        }
        if !advance_cursor {
            tx.execute(
                "DELETE FROM main_channel_feishu_references WHERE binding=?1 AND event=?2",
                params![binding, input.event_id],
            )?;
        }
        tx.commit()?;
        if matches!(
            input.kind,
            IncomingKind::NewIssueGroup { .. }
                | IncomingKind::NewTelegramIssue(_)
                | IncomingKind::TelegramRoom(_)
                | IncomingKind::Approve { .. }
        ) {
            crate::feishu::wake_issue_groups();
        }
        Ok(feedback)
    }
}

fn mapped(db: &Connection, binding: &str, external: &str) -> Result<Option<(String, Option<u32>)>> {
    Ok(db
        .query_row(
            "SELECT message,version FROM main_channel_map WHERE binding=?1 AND provider_id=?2",
            params![binding, external],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

#[derive(Serialize, Deserialize)]
struct QuotedNotice {
    text: String,
    target: String,
}

#[derive(Serialize, Deserialize)]
enum Content {
    Text(String),
    QuotedNotice(QuotedNotice),
    Edit { target: String, text: String },
    File { id: String, name: String },
}
#[derive(Serialize, Deserialize)]
struct SavedPart {
    content: Content,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    telegram_entities: Vec<serde_json::Value>,
    parent: Option<String>,
    silent: bool,
    version: Option<u32>,
}

// Use the same public message and nested state as the Web main conversation.
// Lifecycle events only invalidate this projection; their payloads are private.
fn render_channel_message(
    db: &Connection,
    message: &Message,
    origin: Option<&str>,
    mirror_header: Option<&str>,
) -> Result<Vec<SavedPart>> {
    use protocol::AttentionState;
    let user = matches!(message.author, Author::User);
    let mut text = message.text.clone();
    let mut version = None;
    let mut issue_reply = None;
    if let Some(status) = &message.attention {
        if let Some(proposal) = &status.proposal {
            let url = origin.map(|o| format!("{o}/issues/{}", proposal.issue_id));
            let mut lines = Vec::new();
            if let Some(d) = &proposal.decision {
                lines.push(
                    if d.continuation_run_id.is_some() {
                        "Agent 已接续"
                    } else {
                        "已批准，等待接续"
                    }
                    .to_owned(),
                );
                lines.push(format!("你批准了 v{}", d.version));
                if let Some(url) = url {
                    lines.push(format!("查看批准记录 {url}#message-approval-{}", d.id));
                }
                if d.continuation_blocked {
                    lines.push(
                        "原 Task 未能开始接续。批准仍保存在原 Task，没有转交给其他 Task。".into(),
                    );
                }
            } else {
                lines.push("待你决定".to_owned());
                lines.push(proposal.question.clone());
                if proposal.can_approve {
                    lines.push(proposal.action.clone());
                    version = Some(proposal.version);
                } else {
                    lines.push("当前不可批准".into());
                }
                lines.push(format!(
                    "查看 v{} 报告{}",
                    proposal.version,
                    url.map(|u| format!(" {u}")).unwrap_or_default()
                ));
            }
            if proposal.decision.is_some() || text != proposal.question {
                lines.push(format!("原问题：{text}"));
            }
            text = lines.join("\n");
        } else {
            let label = match status.state {
                AttentionState::Withdrawn => "问题已撤回",
                AttentionState::Delivered => "Agent 已接续",
                AttentionState::Answered if status.issue_reply.is_some() => "答复已记录",
                AttentionState::Answered => "决定已转交",
                _ => "待你决定",
            };
            text = format!("{label}\n{text}");
            if let Some(reason) = status.withdrawal.as_ref().and_then(|w| w.reason.as_deref()) {
                text.push_str(&format!("\n撤回原因\n{reason}"));
            }
            issue_reply = status.issue_reply.as_deref();
        }
    }
    if !user && let Some(origin) = origin {
        text = issue_links::expand(db, issue_links::Scope::Chat(message), origin, text)?;
    }
    if let Some(reply) = issue_reply {
        text.push_str(&format!("\n在 Issue 页答复\n{reply}"));
    }
    if user && mirror_header.is_none() {
        let sender = match message.channel_origin.as_deref() {
            Some("telegram") => " Telegram",
            Some("feishu") => "飞书",
            Some("web") => " Web",
            Some("cli") => " CLI",
            _ => " Tend",
        };
        text = format!("你 · 来自{sender}\n{text}");
    } else if matches!(message.author, Author::Maintenance) {
        text = format!("Tend 维护\n{text}");
    }
    if mirror_header.is_none()
        && let Some(error) = &message.router_error
    {
        text = format!("{error}\n{text}");
    }
    if let Some(origin) = origin {
        for number in &message.issue_numbers {
            let link = format!("{origin}/issues/{number}");
            if !text.match_indices(&link).any(|(at, _)| {
                !text
                    .as_bytes()
                    .get(at + link.len())
                    .is_some_and(u8::is_ascii_digit)
            }) {
                text.push_str(&format!("\n{link}"));
            }
        }
    }
    let part = |content, version| SavedPart {
        content,
        telegram_entities: Vec::new(),
        parent: message.reply_to.clone(),
        silent: user,
        version,
    };
    let mut parts: Vec<_> = if let Some(header) = mirror_header {
        crate::main_channels::telegram_mirror::chunks(
            header,
            &text,
            message.router_error.as_deref(),
        )
        .into_iter()
        .map(|(text, telegram_entities)| SavedPart {
            telegram_entities,
            ..part(Content::Text(text), None)
        })
        .collect()
    } else {
        let mut bodies = chunks(text.trim());
        // Keep mutable question controls on one quotable native message.
        if message.attention.is_some() && bodies.len() > 1 {
            bodies.truncate(1);
            bodies[0].push('…');
            if let Some(o) = origin {
                bodies[0].push_str(&format!("\n{o}/#message-{}", message.id));
            }
        }
        bodies
            .into_iter()
            .map(|t| part(Content::Text(t), version))
            .collect()
    };
    for file in &message.artifacts {
        parts.push(part(
            if file.available {
                Content::File {
                    id: file.id.clone(),
                    name: file.name.clone(),
                }
            } else {
                Content::Text(format!("{} · 原件暂不可用", file.name))
            },
            None,
        ));
    }
    Ok(parts)
}

fn telegram_albums(parts: &[SavedPart], message: &Message) -> Vec<Range<usize>> {
    let photos: HashSet<_> = message
        .artifacts
        .iter()
        .filter(|f| f.available && photo_compatible(&f.name, f.bytes))
        .map(|f| f.id.as_str())
        .collect();
    let mut albums = Vec::new();
    let mut start = 0;
    for end in 0..=parts.len() {
        if matches!(parts.get(end).map(|p| &p.content), Some(Content::File { id, .. })
            if photos.contains(id.as_str()))
        {
            continue;
        }
        while end - start >= 2 {
            let remaining = end - start;
            // Avoid stranding one photo at the tail of a multi-photo run.
            let size = if remaining == ALBUM_LIMIT + 1 {
                ALBUM_LIMIT - 1
            } else {
                remaining.min(ALBUM_LIMIT)
            };
            albums.push(start..start + size);
            start += size;
        }
        start = end + 1;
    }
    albums
}

impl Store {
    fn channel_message(&self, id: &str) -> Result<Option<Message>> {
        let seq: Option<i64> = self
            .db
            .query_row(
                "SELECT seq FROM chat_messages WHERE id=?1 AND chat_id='main'",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(seq) = seq else {
            return Ok(None);
        };
        Ok(self
            .message_window("main", seq + 1, 1)?
            .and_then(|p| p.messages.into_iter().find(|m| m.id == id)))
    }

    fn telegram_mirror_header(&self, m: &Message, platform: &str) -> Result<Option<&'static str>> {
        if platform != "telegram" || !matches!(m.author, Author::User) {
            return Ok(None);
        }
        if self
            .db
            .prepare_cached("SELECT 1 FROM legacy_chat_handoffs WHERE message_id=? AND generated")?
            .exists([&m.id])?
        {
            return Ok(Some("Codex 代转".into()));
        }
        Ok(Some(match m.channel_origin.as_deref() {
            Some("web") => "你 · 来自 Web",
            Some("cli") => "你 · 来自 CLI",
            Some("feishu") => "你 · 来自飞书",
            _ => "你 · 来自 Tend",
        }))
    }

    fn prepare_channel_event(&mut self, binding: &str, origin: Option<&str>) -> Result<bool> {
        let event: Option<(i64, String, Option<String>, Option<String>, String)> = self
            .db
            .query_row(
                "SELECT e.seq,e.kind,e.detail,e.message,b.platform FROM main_channel_events e
             JOIN main_channel_bindings b ON b.id=e.binding
             WHERE e.binding=?1 AND e.prepared=0 ORDER BY e.seq LIMIT 1",
                [binding],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((event, kind, detail, id, platform)) = event else {
            return Ok(false);
        };
        let mut parts = Vec::new();
        let mut albums = Vec::new();
        if matches!(kind.as_str(), "notice" | "quoted_notice") {
            let detail = detail.context("missing channel notice")?;
            parts.push(SavedPart {
                content: if kind == "quoted_notice" {
                    Content::QuotedNotice(serde_json::from_str(&detail)?)
                } else {
                    Content::Text(detail)
                },
                telegram_entities: Vec::new(),
                parent: None,
                silent: false,
                version: None,
            });
        } else if let Some(id) = id
            && let Some(m) = self.channel_message(&id)?
        {
            if kind == "message" {
                parts = render_channel_message(
                    &self.db,
                    &m,
                    origin,
                    self.telegram_mirror_header(&m, &platform)?,
                )?;
                if platform == "telegram" {
                    albums = telegram_albums(&parts, &m);
                }
            } else {
                // Only the sent bot-owned copy of the public row is editable.
                let target:Option<(String, bool)>=self.db.query_row(
                    "SELECT p.remote, json_extract(p.body,'$.native_quote') IS 1 FROM main_channel_events e JOIN main_channel_parts p ON p.event=e.seq
                     WHERE e.binding=?1 AND e.message=?2 AND e.kind='message' AND p.state='sent'
                       AND NOT EXISTS (SELECT 1 FROM main_channel_map x
                           WHERE x.binding=p.binding AND x.provider_id=p.remote AND x.artifact_id IS NOT NULL)
                       AND p.seq=(SELECT min(first.seq) FROM main_channel_parts first WHERE first.event=e.seq)
                     LIMIT 1",params![binding,id],|r|Ok((r.get(0)?, r.get(1)?))).optional()?;
                if let Some((target, native_quote)) = target
                    && let Some(mut anchor) = render_channel_message(
                        &self.db,
                        &m,
                        origin,
                        if native_quote {
                            self.telegram_mirror_header(&m, &platform)?
                        } else {
                            None
                        },
                    )?
                    .into_iter()
                    .next()
                    && let Content::Text(text) = anchor.content
                {
                    anchor.content = Content::Edit { target, text };
                    anchor.parent = None;
                    anchor.silent = true;
                    parts.push(anchor);
                }
            }
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let empty = parts.is_empty();
        let mut albums = albums.into_iter().peekable();
        let mut anchor = None;
        for (index, part) in parts.into_iter().enumerate() {
            tx.execute(
                "INSERT INTO main_channel_parts (event,binding,send_key,body,album) VALUES(?1,?2,?3,?4,?5)",
                params![
                    event,
                    binding,
                    protocol::new_id(),
                    serde_json::to_string(&part)?,
                    anchor,
                ],
            )?;
            if let Some(album) = albums.peek() {
                if index == album.start {
                    let seq = tx.last_insert_rowid();
                    tx.execute(
                        "UPDATE main_channel_parts SET album=seq WHERE seq=?1",
                        [seq],
                    )?;
                    anchor = Some(seq);
                }
                if index + 1 == album.end {
                    albums.next();
                    anchor = None;
                }
            }
        }
        tx.execute(
            "UPDATE main_channel_events SET prepared=1 WHERE seq=?1",
            [event],
        )?;
        if empty {
            super::main_processing::delivery_progress(&tx, event)?;
        }
        tx.commit()?;
        Ok(true)
    }

    pub fn next_channel_part(
        &mut self,
        binding: &str,
        db: &Path,
        origin: Option<&str>,
        replayable: bool,
        replay_window: Option<i64>,
    ) -> Result<Option<(i64, Outgoing)>> {
        loop {
            let pending:Option<(i64,String,String,String,i64,Option<i64>)>=self.db.query_row(
                "SELECT seq,send_key,body,state,unixepoch()-coalesce(started,unixepoch()),album FROM main_channel_parts
                 WHERE binding=?1 AND state IN ('ready','sending') AND (album IS NULL OR album=seq)
                 ORDER BY seq LIMIT 1",[binding],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).optional()?;
            let Some((seq, key, encoded, state, age, album)) = pending else {
                if self.prepare_channel_event(binding, origin)? {
                    continue;
                }
                return Ok(None);
            };
            let mut saved: SavedPart = serde_json::from_str(&encoded)?;
            if state == "ready" && matches!(saved.content, Content::Text(_)) {
                // A retry after a known failed send may now be delivering an
                // older question for the first time. Persist its current state
                // and exact version before crossing the provider boundary.
                let id: Option<String>=self.db.query_row(
                    "SELECT e.message FROM main_channel_parts p JOIN main_channel_events e ON e.seq=p.event
                     JOIN chat_messages m ON m.id=e.message JOIN attentions a ON a.question_seq=m.seq
                     WHERE p.seq=?1 AND e.kind='message' AND p.seq=(SELECT min(seq) FROM main_channel_parts WHERE event=e.seq)",
                    [seq],|r|r.get(0)).optional()?;
                if let Some(id) = id
                    && let Some(m) = self.channel_message(&id)?
                    && let Some(current) = render_channel_message(&self.db, &m, origin, None)?
                        .into_iter()
                        .next()
                {
                    saved = current;
                    self.db.execute(
                        "UPDATE main_channel_parts SET body=?2 WHERE seq=?1",
                        params![seq, serde_json::to_string(&saved)?],
                    )?;
                }
            }
            if state == "sending"
                && !matches!(saved.content, Content::Edit { .. })
                && (!replayable || replay_window.is_some_and(|limit| age >= limit))
            {
                self.fail_channel_part(seq, true)?;
                continue;
            }
            let reply_to=match (&saved.content, saved.parent) {
                (Content::QuotedNotice(notice), _) => Some(notice.target.clone()),
                (_,Some(id))=>self.db.query_row("SELECT provider_id FROM main_channel_map WHERE binding=?1 AND message=?2 ORDER BY incoming DESC,rowid LIMIT 1",
                    params![binding,id],|r|r.get::<_,String>(0)).optional()?,
                (_,None)=>None
            };
            let part = match saved.content {
                Content::Text(text) | Content::QuotedNotice(QuotedNotice { text, .. }) => {
                    Part::Text {
                        text,
                        approval_version: saved.version,
                        telegram_entities: saved.telegram_entities,
                    }
                }
                Content::Edit { target, text } => Part::Edit {
                    target,
                    text,
                    approval_version: saved.version,
                    telegram_entities: saved.telegram_entities,
                },
                Content::File { .. } if album.is_some() => {
                    Part::Album(self.channel_album(seq, db)?)
                }
                Content::File { id, name } => Part::File {
                    path: db.with_extension("artifacts").join(id),
                    name,
                },
            };
            self.db.execute("UPDATE main_channel_parts SET state='sending',started=coalesce(started,unixepoch()) WHERE seq=?1 OR album=?1",[seq])?;
            return Ok(Some((
                seq,
                Outgoing {
                    key,
                    part,
                    reply_to,
                    silent: saved.silent,
                },
            )));
        }
    }

    fn channel_album(&self, seq: i64, db: &Path) -> Result<Vec<Photo>> {
        let mut rows = self
            .db
            .prepare_cached("SELECT body FROM main_channel_parts WHERE album=?1 ORDER BY seq")?;
        let originals = db.with_extension("artifacts");
        rows.query_map([seq], |row| row.get::<_, String>(0))?
            .map(|row| -> Result<Photo> {
                let saved: SavedPart = serde_json::from_str(&row?)?;
                let Content::File { id, name } = saved.content else {
                    anyhow::bail!("non-photo channel album member");
                };
                Ok(Photo {
                    name,
                    path: originals.join(id),
                })
            })
            .collect()
    }

    pub fn finish_channel_part(&mut self, seq: i64, receipts: &[String]) -> Result<bool> {
        self.complete_channel_delivery(seq, receipts, false)
    }

    fn complete_channel_delivery(
        &mut self,
        seq: i64,
        receipts: &[String],
        reconcile: bool,
    ) -> Result<bool> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let members = {
            let mut query = tx.prepare_cached(
                "SELECT seq,state,remote FROM main_channel_parts
                 WHERE (seq=?1 AND album IS NULL) OR album=?1 ORDER BY seq",
            )?;
            query
                .query_map([seq], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        if members.is_empty()
            || members.len() != receipts.len()
            || receipts
                .iter()
                .any(|id| id.trim().is_empty() || id.len() > 256)
            || (members.len() > 1
                && (receipts.iter().collect::<HashSet<_>>().len() != members.len()
                    || receipts.iter().any(|id| {
                        !id.parse::<i64>()
                            .is_ok_and(|n| n > 0 && n.to_string() == *id)
                    })))
        {
            return Ok(false);
        }
        if reconcile && members.iter().all(|(_, state, _)| state == "sent") {
            return Ok(members
                .iter()
                .zip(receipts)
                .all(|((_, _, previous), receipt)| previous.as_deref() == Some(receipt.as_str())));
        }
        let expected = if reconcile { "unknown" } else { "sending" };
        if members.iter().any(|(_, state, _)| state != expected) {
            return Ok(false);
        }
        for ((member, _, _), remote) in members.iter().zip(receipts) {
            if !Self::record_channel_receipt(&tx, *member, remote)? {
                return Ok(false);
            }
        }
        tx.commit()?;
        Ok(true)
    }

    fn record_channel_receipt(tx: &Connection, seq: i64, remote: &str) -> Result<bool> {
        // Reconciliation must not claim a message ID already mapped to a
        // different delivery. A conflict rolls back the entire album.
        let conflict: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM main_channel_parts p JOIN main_channel_map x
             ON x.binding=p.binding AND x.provider_id=?2 WHERE p.seq=?1
             AND json_type(p.body,'$.content.Edit') IS NULL)",
            params![seq, remote],
            |r| r.get(0),
        )?;
        if conflict {
            return Ok(false);
        }
        // A delayed operator receipt can make the original editable after a
        // state change already skipped this destination. Re-read that row.
        tx.execute("INSERT INTO main_channel_events(binding,message,kind)
            SELECT e.binding,e.message,'refresh' FROM main_channel_parts p JOIN main_channel_events e ON e.seq=p.event
            WHERE p.seq=?1 AND p.state='unknown' AND e.kind='message' AND json_type(p.body,'$.content.Text') IS NOT NULL
              AND p.seq=(SELECT min(seq) FROM main_channel_parts WHERE event=e.seq) AND EXISTS
              (SELECT 1 FROM main_channel_events updates WHERE updates.binding=e.binding AND updates.message=e.message
                  AND updates.seq>e.seq AND updates.prepared AND updates.kind!='message')",[seq])?;
        tx.execute("INSERT INTO main_channel_map(binding,provider_id,message,incoming,version,artifact_id)
            SELECT p.binding,?2,e.message,0,json_extract(p.body,'$.version'),json_extract(p.body,'$.content.File.id') FROM main_channel_parts p
            JOIN main_channel_events e ON e.seq=p.event WHERE p.seq=?1 AND e.message IS NOT NULL AND json_type(p.body,'$.content.Edit') IS NULL",
            params![seq,remote])?;
        tx.execute(
            "UPDATE main_channel_map AS m SET version=json_extract(p.body,'$.version')
            FROM main_channel_parts p WHERE p.seq=?1 AND m.binding=p.binding AND NOT m.incoming
            AND m.provider_id=json_extract(p.body,'$.content.Edit.target') AND m.provider_id=?2",
            params![seq, remote],
        )?;
        let event = tx.query_row(
            "UPDATE main_channel_parts SET state='sent',remote=?2,error=NULL,
             body=CASE WHEN json_type(body,'$.telegram_entities')='array' THEN '{\"native_quote\":true}' ELSE '{}' END
             WHERE seq=?1 RETURNING event",
            params![seq, remote],
            |row| row.get(0),
        )?;
        super::main_processing::delivery_progress(tx, event)?;
        Ok(true)
    }

    pub fn skip_channel_edit(&mut self, seq: i64) -> Result<()> {
        self.db.execute("UPDATE main_channel_parts SET state='skipped',error='original message no longer editable',body='{}' WHERE seq=?1",[seq])?;
        Ok(())
    }

    pub fn skip_rejected_channel_notice(&self, seq: i64, code: i64) -> Result<bool> {
        Ok(self.db.execute(
            "UPDATE main_channel_parts SET state='skipped',error=?2,body='{}'
             WHERE seq=?1 AND state='sending' AND json_type(body,'$.content.QuotedNotice')='object'",
            params![seq, format!("Telegram rejected quoted notice ({code})")],
        )? == 1)
    }

    pub fn fail_channel_part(&mut self, seq: i64, unknown: bool) -> Result<()> {
        let (state, error) = if unknown {
            ("unknown", "provider receipt unavailable")
        } else {
            ("ready", "provider send failed")
        };
        self.db.execute(
            "UPDATE main_channel_parts SET state=?2,error=?3,started=NULL WHERE seq=?1 OR album=?1",
            params![seq, state, error],
        )?;
        Ok(())
    }

    pub fn release_channel_album(&mut self, seq: i64) -> Result<()> {
        // Only a pre-send rejection can release these ordered originals
        // to the existing one-file path. Never use this for unknown sends.
        self.db.execute(
            "UPDATE main_channel_parts SET album=NULL,state='ready',started=NULL,error=NULL
             WHERE album=?1 AND state='sending'",
            [seq],
        )?;
        Ok(())
    }
    pub fn fallback_channel_file(
        &mut self,
        seq: i64,
        origin: Option<&str>,
        reason: &str,
    ) -> Result<()> {
        let encoded: String = self.db.query_row(
            "SELECT body FROM main_channel_parts WHERE seq=?1",
            [seq],
            |r| r.get(0),
        )?;
        let mut saved: SavedPart = serde_json::from_str(&encoded)?;
        let Content::File { id, name } = &saved.content else {
            anyhow::bail!("unsupported text part")
        };
        let mut text = format!("{name} · {reason}");
        if let Some(origin) = origin {
            text.push_str(&format!("\n{origin}/api/v1/artifacts/{id}"));
        }
        saved.content = Content::Text(text);
        ensure!(
            self.db.execute(
                "UPDATE main_channel_parts SET state='ready',body=?2 WHERE seq=?1",
                params![seq, serde_json::to_string(&saved)?]
            )? == 1,
            "unknown channel part"
        );
        Ok(())
    }
}

impl Store {
    pub fn main_channel_status(&self) -> Result<serde_json::Value> {
        use serde_json::json;
        let mut statement=self.db.prepare("SELECT b.platform,b.enabled,
          (SELECT count(*) FROM main_channel_events e WHERE e.binding=b.id AND NOT e.prepared),
          (SELECT count(*) FROM main_channel_parts p WHERE p.binding=b.id AND p.state IN ('ready','sending'))
          FROM main_channel_bindings b ORDER BY b.platform,b.rowid")?;
        let bindings = statement
            .query_map([], |r| {
                Ok(
                    json!({"platform":r.get::<_,String>(0)?,"enabled":r.get::<_,bool>(1)?,
          "queued_messages":r.get::<_,i64>(2)?,"pending_parts":r.get::<_,i64>(3)?}),
                )
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut statement=self.db.prepare("SELECT p.seq,b.platform,e.message,p.error,
           CASE WHEN p.album IS NOT NULL THEN (SELECT count(*) FROM main_channel_parts WHERE album=p.seq) END
           FROM main_channel_parts p
           JOIN main_channel_bindings b ON b.id=p.binding JOIN main_channel_events e ON e.seq=p.event
           WHERE p.state='unknown' AND (p.album IS NULL OR p.album=p.seq) ORDER BY p.seq")?;
        let unknown = statement
            .query_map([], |r| {
                let mut delivery = json!({"delivery_id":r.get::<_,i64>(0)?,"platform":r.get::<_,String>(1)?,
                    "message_id":r.get::<_,Option<String>>(2)?,"error":r.get::<_,Option<String>>(3)?});
                if let Some(count) = r.get::<_, Option<i64>>(4)? {
                    delivery["album_size"] = json!(count);
                }
                Ok(delivery)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({"channels":bindings,"unconfirmed":unknown}))
    }

    pub fn resolve_channel_delivery(
        &mut self,
        seq: i64,
        action: crate::main_channels::ResolveDelivery,
    ) -> Result<bool> {
        match action {
            crate::main_channels::ResolveDelivery::Retry => Ok(self.db.execute(
                "UPDATE main_channel_parts SET state='ready',started=NULL,error=NULL
                 WHERE state='unknown' AND ((seq=?1 AND album IS NULL) OR album=?1)",
                [seq],
            )? > 0),
            crate::main_channels::ResolveDelivery::Received { provider_id } => {
                self.complete_channel_delivery(seq, &[provider_id], true)
            }
            crate::main_channels::ResolveDelivery::ReceivedAlbum { provider_ids } => {
                if !(2..=ALBUM_LIMIT).contains(&provider_ids.len()) {
                    return Ok(false);
                }
                self.complete_channel_delivery(seq, &provider_ids, true)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::main_channels::ResolveDelivery;

    #[test]
    fn issue_links_in_main_chat_keep_user_text_and_fallback_links() -> Result<()> {
        let store = Store::test_fixture(Path::new(":memory:"))?;
        store.db.execute_batch("INSERT INTO chat_messages(seq,id,chat_id,text) VALUES
            (1,'user','main','Open #1'),(2,'router','main','Follow #1'),(3,'other','main','See #10');
            INSERT INTO router_inputs(chat_id,message_seq) VALUES('main',1);
            INSERT INTO issues(id,source_seq,title,objective) VALUES('issue',1,'Local','');
            UPDATE sqlite_sequence SET seq=9 WHERE name='issue_short_numbers';
            INSERT INTO issues(id,source_seq,title,objective) VALUES('ten',1,'Ten','');
            INSERT INTO router_chat_feedback(message_seq,issue_id) VALUES(2,'issue'),(3,'issue');")?;
        let origin = "https://tend.example";
        let render = |id, origin| -> Result<String> {
            let m = store.channel_message(id)?.unwrap();
            let parts = render_channel_message(&store.db, &m, origin, None)?;
            let Content::Text(body) = &parts[0].content else {
                panic!("expected text")
            };
            Ok(body.clone())
        };
        assert_eq!(
            render("router", Some(origin))?,
            "Follow [#1 Local](https://tend.example/issues/1)"
        );
        assert_eq!(render("router", None)?, "Follow #1");
        assert_eq!(
            render("other", Some(origin))?,
            "See [#10 Ten](https://tend.example/issues/10)\nhttps://tend.example/issues/1"
        );
        assert!(render("user", Some(origin))?.contains("Open #1\nhttps://tend.example/issues/1"));
        assert_eq!(store.channel_message("router")?.unwrap().text, "Follow #1");
        Ok(())
    }

    #[test]
    fn claimed_album_restarts_as_one_unconfirmed_delivery() -> Result<()> {
        let root = super::super::feishu_usage::tests::TempDir::new()?;
        let path = root.0.join("channels.sqlite");
        let mut store = Store::test_fixture(&path)?;
        let binding = "telegram:fixture";
        store.configure_main_channels(&[("telegram", binding.into())])?;
        let ids = (0..11)
            .map(|i| {
                crate::chat_uploads::stage(
                    &path,
                    &format!("album-photo-{i}"),
                    &format!("{i}.png"),
                    &[1],
                )
                .map(|a| a.id)
            })
            .collect::<Result<Vec<_>>>()?;
        store.accept_from_client(
            "main",
            &SendMessage {
                operation_id: "album".into(),
                text: "album".into(),
                reply_to: None,
                attachment_ids: ids,
            },
            Some("web"),
        )?;
        let (text, _) = store
            .next_channel_part(binding, &path, None, false, None)?
            .unwrap();
        assert!(store.finish_channel_part(text, &["100".into()])?);
        let (first, out) = store
            .next_channel_part(binding, &path, None, false, None)?
            .unwrap();
        assert!(matches!(out.part, Part::Album(photos) if photos.len() == 9));
        // The first request was started, but no complete receipt made it to disk.
        drop(store);
        let mut store = Store::open(&path)?;
        let (tail, out) = store
            .next_channel_part(binding, &path, None, false, None)?
            .unwrap();
        assert_ne!(first, tail);
        assert!(matches!(out.part, Part::Album(photos) if photos.len() == 2));
        assert!(store.finish_channel_part(tail, &["301".into(), "302".into()])?);
        let status = store.main_channel_status()?;
        let unconfirmed = status["unconfirmed"].as_array().unwrap();
        assert_eq!(unconfirmed.len(), 1);
        assert_eq!(unconfirmed[0]["delivery_id"], first);
        assert_eq!(unconfirmed[0]["album_size"], 9);
        assert!(!store.resolve_channel_delivery(first + 1, ResolveDelivery::Retry)?);
        assert!(
            store
                .next_channel_part(binding, &path, None, false, None)?
                .is_none()
        );
        let receipts = (201..210).map(|id| id.to_string()).collect();
        assert!(store.resolve_channel_delivery(
            first,
            ResolveDelivery::ReceivedAlbum {
                provider_ids: receipts,
            }
        )?);
        assert!(
            store
                .next_channel_part(binding, &path, None, false, None)?
                .is_none()
        );
        assert_eq!(
            store.main_channel_status()?["unconfirmed"],
            serde_json::json!([])
        );
        Ok(())
    }

    #[test]
    fn missing_external_receipt_does_not_duplicate_or_hold_later_messages() -> Result<()> {
        let root = super::super::feishu_usage::tests::TempDir::new()?;
        let path = root.0.join("channels.sqlite");
        let mut store = Store::test_fixture(&path)?;
        let binding = "telegram:fixture";
        store.configure_main_channels(&[("telegram", binding.into())])?;
        for key in ["first", "second"] {
            store.accept_from_client(
                "main",
                &SendMessage {
                    operation_id: key.into(),
                    text: key.into(),
                    reply_to: None,
                    attachment_ids: vec![],
                },
                Some("web"),
            )?;
        }
        let (first, _) = store
            .next_channel_part(binding, &path, None, false, None)?
            .unwrap();
        drop(store); // platform might have received the first send before the Server stopped
        let mut store = Store::open(&path)?;
        let (second, out) = store
            .next_channel_part(binding, &path, None, false, None)?
            .unwrap();
        assert_ne!(first, second);
        assert!(matches!(out.part,Part::Text{text,..} if text=="你 · 来自 Web\nsecond"));
        assert!(store.finish_channel_part(second, &["remote-second".into()])?);
        assert!(
            store
                .next_channel_part(binding, &path, None, false, None)?
                .is_none()
        );
        assert_eq!(
            store.main_channel_status()?["unconfirmed"][0]["delivery_id"],
            first
        );
        assert!(store.resolve_channel_delivery(
            first,
            ResolveDelivery::Received {
                provider_id: "remote-first".into()
            }
        )?);
        assert!(store.resolve_channel_delivery(
            first,
            ResolveDelivery::Received {
                provider_id: "remote-first".into()
            }
        )?);
        let (message, _) = mapped(&store.db, binding, "remote-first")?.unwrap();
        let text: String = store.db.query_row(
            "SELECT text FROM chat_messages WHERE id=?1",
            [message],
            |r| r.get(0),
        )?;
        assert_eq!(text, "first");
        assert_eq!(
            store.main_channel_status()?["unconfirmed"],
            serde_json::json!([])
        );
        Ok(())
    }

    #[test]
    fn feishu_deferred_children_wait_for_parents_past_their_own_history_floor() -> Result<()> {
        let root = super::super::feishu_usage::tests::TempDir::new()?;
        let mut store = Store::test_fixture(&root.0.join("channels.sqlite"))?;
        let binding = "feishu:cli_fixture:oc_fixture:ou_owner";
        store.configure_main_channels(&[("feishu", binding.into())])?;
        let (leaf, parent, root) = ("om_0_leaf", "om_1_parent", "om_2_root");
        let message = |id: &str, reply_to: Option<&str>, cursor: &str| Incoming {
            event_id: id.into(),
            message_id: id.into(),
            cursor: cursor.into(),
            kind: IncomingKind::Message {
                text: id.into(),
                reply_to: reply_to.map(str::to_owned),
                individual_reaction: true,
                feishu_forward: id == parent,
                files: Vec::new(),
            },
        };
        assert!(store.defer_feishu_reference(binding, &message(leaf, Some(parent), ""), &[])?);
        assert!(store.defer_feishu_reference(binding, &message(parent, Some(root), ""), &[])?);
        store.db.execute(
            "UPDATE main_channel_feishu_references SET
            first_seen_ms=CASE event WHEN ?1 THEN 100 ELSE 300 END,
            body=CASE event WHEN ?1 THEN json_remove(body,'$.Quote.feishu_forward') ELSE body END",
            [leaf],
        )?;
        store.db.execute(
            "UPDATE main_channel_bindings SET cursor='200' WHERE id=?1",
            [binding],
        )?;
        assert!(store.resolve_feishu_references(binding)?);
        assert!(!store.channel_event_seen(binding, leaf)?);
        assert!(!store.channel_event_seen(binding, parent)?);
        store.accept_channel_event(binding, &message(root, None, "400"), vec![])?;
        assert!(!store.resolve_feishu_references(binding)?);
        for (child, target) in [(leaf, parent), (parent, root)] {
            let id = mapped(&store.db, binding, child)?.unwrap().0;
            let referenced = store.db.query_row(
                "SELECT reply_to FROM chat_messages WHERE id=?1",
                [&id],
                |r| r.get::<_, String>(0),
            )?;
            assert_eq!(referenced, mapped(&store.db, binding, target)?.unwrap().0);
            assert_eq!(store.is_feishu_forward(&id)?, child == parent);
        }
        Ok(())
    }

    #[test]
    fn feishu_quote_waits_for_history_and_original_outbound_receipt_across_restart() -> Result<()> {
        let root = super::super::feishu_usage::tests::TempDir::new()?;
        let path = root.0.join("channels.sqlite");
        let mut store = Store::test_fixture(&path)?;
        let binding = "feishu:cli_fixture:oc_fixture:ou_owner";
        store.configure_main_channels(&[("feishu", binding.into())])?;
        store.accept_from_client(
            "main",
            &SendMessage {
                operation_id: "tend-parent".into(),
                text: "A sent message".into(),
                reply_to: None,
                attachment_ids: vec![],
            },
            Some("web"),
        )?;
        let (seq, _) = store
            .next_channel_part(binding, &path, None, true, Some(3500))?
            .unwrap();
        let live = |id: &str, target: &str| Incoming {
            event_id: id.into(),
            message_id: id.into(),
            cursor: String::new(),
            kind: IncomingKind::Message {
                text: "Original reply".into(),
                reply_to: Some(target.into()),
                individual_reaction: true,
                feishu_forward: false,
                files: vec![],
            },
        };
        let quote = live("om_reply", "om_delivered");
        assert!(store.defer_feishu_reference(binding, &quote, &[])?);
        let approval = Incoming {
            event_id: "om_approval".into(),
            message_id: "om_approval".into(),
            cursor: String::new(),
            kind: IncomingKind::Approve {
                provider_message_id: "om_delivered".into(),
                version: 1,
            },
        };
        assert!(store.defer_feishu_reference(binding, &approval, &[])?);
        let advance = Incoming {
            event_id: "history-cursor".into(),
            message_id: String::new(),
            kind: IncomingKind::Ignore,
            cursor: "3999999999999".into(),
        };
        store.accept_channel_event(binding, &advance, vec![])?;
        store.fail_channel_part(seq, true)?;
        drop(store);
        let mut store = Store::open(&path)?;
        assert!(store.resolve_feishu_references(binding)?);
        assert!(!store.channel_event_seen(binding, &quote.event_id)?);
        assert!(!store.channel_event_seen(binding, &approval.event_id)?);
        assert!(store.resolve_channel_delivery(
            seq,
            ResolveDelivery::Received {
                provider_id: "om_delivered".into()
            }
        )?);
        assert!(!store.resolve_feishu_references(binding)?);
        let (child, _) = mapped(&store.db, binding, "om_reply")?.unwrap();
        let (parent, _) = mapped(&store.db, binding, "om_delivered")?.unwrap();
        assert_eq!(
            store.db.query_row(
                "SELECT reply_to FROM chat_messages WHERE id=?1",
                [child],
                |r| r.get::<_, String>(0)
            )?,
            parent
        );
        assert!(store.channel_event_seen(binding, "om_approval")?);
        let foreign = live("om_foreign_reply", "om_foreign");
        assert!(store.defer_feishu_reference(binding, &foreign, &[])?);
        assert!(!store.resolve_feishu_references(binding)?);
        assert!(store.channel_event_seen(binding, "om_foreign_reply")?);
        assert!(mapped(&store.db, binding, "om_foreign_reply")?.is_none());
        Ok(())
    }

    #[test]
    fn live_receipts_do_not_move_history_and_deduplicate_a_later_scan() -> Result<()> {
        let root = super::super::feishu_usage::tests::TempDir::new()?;
        let mut store = Store::test_fixture(&root.0.join("channels.sqlite"))?;
        let binding = "feishu:cli_fixture:oc_fixture:ou_owner";
        store.configure_main_channels(&[("feishu", binding.into())])?;
        let cursor = store.channel_cursor(binding)?;
        let mut event = Incoming {
            event_id: "om_live".into(),
            message_id: "om_live".into(),
            cursor: String::new(),
            kind: IncomingKind::Message {
                text: "live input".into(),
                reply_to: None,
                files: vec![],
                individual_reaction: true,
                feishu_forward: false,
            },
        };
        assert!(!store.channel_event_seen(binding, "om_live")?);
        assert!(
            store
                .accept_live_channel_event(binding, &event, vec![])?
                .is_empty()
        );
        assert_eq!(store.channel_cursor(binding)?, cursor);
        assert!(store.channel_event_seen(binding, "om_live")?);
        let seen = mapped(&store.db, binding, "om_live")?.unwrap();

        event.cursor = "next-window".into();
        assert!(
            store
                .accept_channel_event(binding, &event, vec![])?
                .is_empty()
        );
        assert_eq!(
            store.channel_cursor(binding)?.as_deref(),
            Some("next-window")
        );
        assert_eq!(mapped(&store.db, binding, "om_live")?.unwrap(), seen);
        Ok(())
    }

    #[test]
    fn restart_preserves_cursor_and_reenable_starts_a_fresh_window() -> Result<()> {
        let root = super::super::feishu_usage::tests::TempDir::new()?;
        let mut store = Store::test_fixture(&root.0.join("channels.sqlite"))?;
        let active = [("feishu", "feishu:fixture".to_owned())];
        store.configure_main_channels(&active)?;
        let event = Incoming {
            event_id: "checkpoint".into(),
            message_id: String::new(),
            cursor: "old-progress".into(),
            kind: IncomingKind::Ignore,
        };
        store.accept_channel_event(&active[0].1, &event, vec![])?;
        store.configure_main_channels(&active)?;
        assert_eq!(
            store.channel_cursor(&active[0].1)?.as_deref(),
            Some("old-progress")
        );
        store.configure_main_channels(&[])?;
        store.configure_main_channels(&active)?;
        assert!(
            store
                .channel_cursor(&active[0].1)?
                .unwrap()
                .parse::<i64>()
                .is_ok()
        );
        Ok(())
    }
}
