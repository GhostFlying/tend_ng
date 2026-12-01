use super::{Accepted, Store, board, proposals};
use crate::main_channels::{Incoming, IncomingKind, Outgoing, Part, operation_key};
use anyhow::{Context, Result, ensure};
use protocol::{ApproveProposal, Author, Message, SendMessage};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, path::Path};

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
    pub fn configure_main_channels(&mut self, active: &[(&str, String)]) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let enabled_ids: Vec<_> = active.iter().map(|(_, id)| id).collect();
        tx.execute(
            "UPDATE main_channel_bindings SET enabled=0 WHERE enabled AND id NOT IN (SELECT value FROM json_each(?1))",
            [serde_json::to_string(&enabled_ids)?],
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

    pub fn accept_channel_event(
        &mut self,
        binding: &str,
        input: &Incoming,
        attachments: Vec<String>,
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
                IncomingKind::Ignore => String::new(),
                IncomingKind::Unsupported { reason } => reason.clone(),
                IncomingKind::LocalNotice { text } => text.clone(),
                IncomingKind::Message { text, reply_to, .. } => {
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
                            tx.execute("INSERT INTO main_channel_map(binding,provider_id,message,incoming) VALUES(?1,?2,?3,1)",
                                params![binding,input.message_id,receipt.message_id])?;
                            // The INSERT trigger fires before the ingress receipt exists.
                            tx.execute("DELETE FROM main_channel_events WHERE binding=?1 AND message=?2 AND kind='message'",
                                params![binding,receipt.message_id])?;
                            String::new()
                        } else {
                            "Tend 没有受理这条消息，请核对引用或附件。".to_owned()
                        }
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
                    tx.execute("INSERT INTO main_channel_events(binding,kind,detail) VALUES(?1,'notice',?2)",params![binding,feedback])?;
                }
            }
            feedback
        };
        tx.execute(
            "UPDATE main_channel_bindings SET cursor=?2 WHERE id=?1",
            params![binding, input.cursor],
        )?;
        tx.commit()?;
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
enum Content {
    Text(String),
    Edit { target: String, text: String },
    File { id: String, name: String },
}
#[derive(Serialize, Deserialize)]
struct SavedPart {
    content: Content,
    parent: Option<String>,
    silent: bool,
    version: Option<u32>,
}

fn chunks(text: &str) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut units = 0;
    for c in text.chars() {
        if units + c.len_utf16() > 3500 {
            chunks.push(std::mem::take(&mut current));
            units = 0;
        }
        current.push(c);
        units += c.len_utf16();
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

// Use the same public message and nested state as the Web main conversation.
// Lifecycle events only invalidate this projection; their payloads are private.
fn render_channel_message(message: &Message, origin: Option<&str>) -> Vec<SavedPart> {
    use protocol::AttentionState;
    let user = matches!(message.author, Author::User);
    let mut text = message.text.clone();
    let mut version = None;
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
            if let Some(reply) = &status.issue_reply {
                text.push_str(&format!("\n在 Issue 页答复\n{reply}"));
            }
        }
    }
    if user {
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
    if let Some(error) = &message.router_error {
        text = format!("{error}\n{text}");
    }
    if let Some(origin) = origin {
        for number in &message.issue_numbers {
            let link = format!("{origin}/issues/{number}");
            if !text.contains(&link) {
                text.push_str(&format!("\n{link}"));
            }
        }
    }
    let mut bodies = chunks(text.trim());
    // Keep mutable question controls on one quotable native message.
    if message.attention.is_some() && bodies.len() > 1 {
        bodies.truncate(1);
        bodies[0].push('…');
        if let Some(o) = origin {
            bodies[0].push_str(&format!("\n{o}/#message-{}", message.id));
        }
    }
    let part = |content, version| SavedPart {
        content,
        parent: message.reply_to.clone(),
        silent: user,
        version,
    };
    let mut parts: Vec<_> = bodies
        .into_iter()
        .map(|t| part(Content::Text(t), version))
        .collect();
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
    parts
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

    fn prepare_channel_event(&mut self, binding: &str, origin: Option<&str>) -> Result<bool> {
        let event: Option<(i64, String, Option<String>, Option<String>)> = self
            .db
            .query_row(
                "SELECT seq,kind,detail,message FROM main_channel_events
             WHERE binding=?1 AND prepared=0 ORDER BY seq LIMIT 1",
                [binding],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((event, kind, detail, id)) = event else {
            return Ok(false);
        };
        let mut parts = Vec::new();
        if kind == "notice" {
            parts.push(SavedPart {
                content: Content::Text(detail.context("missing channel notice")?),
                parent: None,
                silent: false,
                version: None,
            });
        } else if let Some(id) = id
            && let Some(m) = self.channel_message(&id)?
        {
            if kind == "message" {
                parts = render_channel_message(&m, origin);
            } else {
                // Only the sent bot-owned copy of the public row is editable.
                let target:Option<String>=self.db.query_row(
                    "SELECT p.remote FROM main_channel_events e JOIN main_channel_parts p ON p.event=e.seq
                     WHERE e.binding=?1 AND e.message=?2 AND e.kind='message' AND p.state='sent'
                       AND p.seq=(SELECT min(first.seq) FROM main_channel_parts first WHERE first.event=e.seq)
                     LIMIT 1",params![binding,id],|r|r.get(0)).optional()?;
                if let Some(target) = target
                    && let Some(mut anchor) = render_channel_message(&m, origin).into_iter().next()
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
        for part in parts {
            tx.execute(
                "INSERT INTO main_channel_parts (event,binding,send_key,body) VALUES(?1,?2,?3,?4)",
                params![
                    event,
                    binding,
                    protocol::new_id(),
                    serde_json::to_string(&part)?
                ],
            )?;
        }
        tx.execute(
            "UPDATE main_channel_events SET prepared=1 WHERE seq=?1",
            [event],
        )?;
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
            let pending:Option<(i64,String,String,String,i64)>=self.db.query_row(
                "SELECT seq,send_key,body,state,unixepoch()-coalesce(started,unixepoch()) FROM main_channel_parts WHERE binding=?1 AND state IN ('ready','sending')
                 ORDER BY seq LIMIT 1",[binding],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional()?;
            let Some((seq, key, encoded, state, age)) = pending else {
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
                    && let Some(current) = render_channel_message(&m, origin).into_iter().next()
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
            let reply_to=match saved.parent {
                Some(id)=>self.db.query_row("SELECT provider_id FROM main_channel_map WHERE binding=?1 AND message=?2 ORDER BY incoming DESC,rowid LIMIT 1",
                    params![binding,id],|r|r.get::<_,String>(0)).optional()?,
                None=>None
            };
            let part = match saved.content {
                Content::Text(text) => Part::Text {
                    text,
                    approval_version: saved.version,
                },
                Content::Edit { target, text } => Part::Edit {
                    target,
                    text,
                    approval_version: saved.version,
                },
                Content::File { id, name } => Part::File {
                    path: db.with_extension("artifacts").join(id),
                    name,
                },
            };
            self.db.execute("UPDATE main_channel_parts SET state='sending',started=coalesce(started,unixepoch()) WHERE seq=?1",[seq])?;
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

    pub fn finish_channel_part(&mut self, seq: i64, remote: &str) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // A delayed operator receipt can make the original editable after a
        // state change already skipped this destination. Re-read that row.
        tx.execute("INSERT INTO main_channel_events(binding,message,kind)
            SELECT e.binding,e.message,'refresh' FROM main_channel_parts p JOIN main_channel_events e ON e.seq=p.event
            WHERE p.seq=?1 AND p.state='unknown' AND e.kind='message' AND EXISTS
              (SELECT 1 FROM main_channel_events updates WHERE updates.binding=e.binding AND updates.message=e.message
                  AND updates.seq>e.seq AND updates.prepared AND updates.kind!='message')",[seq])?;
        tx.execute("INSERT INTO main_channel_map(binding,provider_id,message,incoming,version)
            SELECT p.binding,?2,e.message,0,json_extract(p.body,'$.version') FROM main_channel_parts p
            JOIN main_channel_events e ON e.seq=p.event WHERE p.seq=?1 AND e.message IS NOT NULL AND json_type(p.body,'$.content.Edit') IS NULL",
            params![seq,remote])?;
        tx.execute(
            "UPDATE main_channel_map AS m SET version=json_extract(p.body,'$.version')
            FROM main_channel_parts p WHERE p.seq=?1 AND m.binding=p.binding AND NOT m.incoming
            AND m.provider_id=json_extract(p.body,'$.content.Edit.target') AND m.provider_id=?2",
            params![seq, remote],
        )?;
        tx.execute(
            "UPDATE main_channel_parts SET state='sent',remote=?2,error=NULL,body='{}' WHERE seq=?1",
            params![seq, remote],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn skip_channel_edit(&mut self, seq: i64) -> Result<()> {
        self.db.execute("UPDATE main_channel_parts SET state='skipped',error='original message no longer editable',body='{}' WHERE seq=?1",[seq])?;
        Ok(())
    }

    pub fn fail_channel_part(&mut self, seq: i64, unknown: bool) -> Result<()> {
        let (state, error) = if unknown {
            ("unknown", "provider receipt unavailable")
        } else {
            ("ready", "provider send failed")
        };
        self.db.execute(
            "UPDATE main_channel_parts SET state=?2,error=?3,started=NULL WHERE seq=?1",
            params![seq, state, error],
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
        let mut statement=self.db.prepare("SELECT p.seq,b.platform,e.message,p.error FROM main_channel_parts p
           JOIN main_channel_bindings b ON b.id=p.binding JOIN main_channel_events e ON e.seq=p.event
           WHERE p.state='unknown' ORDER BY p.seq")?;
        let unknown = statement
            .query_map([], |r| {
                Ok(
                    json!({"delivery_id":r.get::<_,i64>(0)?,"platform":r.get::<_,String>(1)?,
            "message_id":r.get::<_,Option<String>>(2)?,"error":r.get::<_,Option<String>>(3)?}),
                )
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({"channels":bindings,"unconfirmed":unknown}))
    }

    pub fn resolve_channel_delivery(
        &mut self,
        seq: i64,
        action: crate::main_channels::ResolveDelivery,
    ) -> Result<bool> {
        let state: Option<(String, Option<String>)> = self
            .db
            .query_row(
                "SELECT state,remote FROM main_channel_parts WHERE seq=?1",
                [seq],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((state, remote)) = state else {
            return Ok(false);
        };
        match action {
            crate::main_channels::ResolveDelivery::Retry => Ok(self.db.execute(
                "UPDATE main_channel_parts SET state='ready',started=NULL,error=NULL
               WHERE seq=?1 AND state='unknown'",
                [seq],
            )? == 1),
            crate::main_channels::ResolveDelivery::Received { provider_id } => {
                if state == "sent" {
                    return Ok(remote.as_deref() == Some(provider_id.as_str()));
                }
                if state != "unknown" || provider_id.trim().is_empty() || provider_id.len() > 256 {
                    return Ok(false);
                }
                self.finish_channel_part(seq, &provider_id)?;
                Ok(true)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::main_channels::ResolveDelivery;

    #[test]
    fn missing_external_receipt_does_not_duplicate_or_hold_later_messages() -> Result<()> {
        let root = super::super::feishu_usage::tests::TempDir::new()?;
        let path = root.0.join("channels.sqlite");
        let mut store = Store::initialize(&path)?;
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
        store.finish_channel_part(second, "remote-second")?;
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
    fn restart_preserves_cursor_and_reenable_starts_a_fresh_window() -> Result<()> {
        let root = super::super::feishu_usage::tests::TempDir::new()?;
        let mut store = Store::initialize(&root.0.join("channels.sqlite"))?;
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
