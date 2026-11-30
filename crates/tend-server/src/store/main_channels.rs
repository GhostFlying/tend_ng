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
                        if *version == 0 || *version == exact {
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

impl Store {
    fn render_channel_message(
        &self,
        message: &Message,
        kind: &str,
        detail: Option<&str>,
        origin: Option<&str>,
    ) -> Result<Vec<SavedPart>> {
        let user = kind == "message" && matches!(message.author, Author::User);
        let mut text = message.text.clone();
        let mut version = None;
        let mut parent = message.reply_to.clone();
        if kind == "message" {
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
            if let Some(origin) = origin {
                for number in &message.issue_numbers {
                    let link = format!("{origin}/issues/{number}");
                    if !text.contains(&link) {
                        text.push_str(&format!("\n{link}"));
                    }
                }
            }
        } else {
            parent = Some(message.id.clone());
            if kind == "failure" {
                text = detail.unwrap_or("Tend 未能处理这条消息。").to_owned();
            }
        }
        if let Some(status) = &message.attention {
            let fact = self
                .attention("main", &status.id)?
                .context("missing public attention")?;
            match kind {
                "answer" => {
                    text = if let Some(d) =
                        status.proposal.as_ref().and_then(|p| p.decision.as_ref())
                    {
                        format!("已批准方案 v{}", d.version)
                    } else {
                        format!("已回答\n{}", fact.answer.unwrap_or_default())
                    };
                }
                "withdrawn" => {
                    text = "问题已撤回".to_owned();
                    if let Some(reason) =
                        status.withdrawal.as_ref().and_then(|w| w.reason.as_deref())
                    {
                        text.push_str(&format!("\n{reason}"));
                    }
                }
                "message" | "revision" if status.proposal.is_some() => {
                    let p = status.proposal.as_ref().unwrap();
                    let visible = if kind == "revision" {
                        detail.context("missing revision")?.parse::<u32>()?
                    } else {
                        // If publishing the question was delayed, the first visible revision can already be >1.
                        self.db.query_row("SELECT coalesce(min(CAST(detail AS INTEGER))-1,?2) FROM main_channel_events
                            WHERE message=?1 AND kind='revision'",params![message.id,p.version],|r|r.get(0))?
                    };
                    let (title,question,action):(String,String,String)=self.db.query_row(
                        "SELECT title,question,action FROM proposal_versions WHERE attention_id=?1 AND version=?2",
                        params![status.id,visible],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
                    if kind == "revision" {
                        text.clear();
                    }
                    text.push_str(&format!(
                        "\n方案 v{visible} · {title}\n{question}\n{action}"
                    ));
                    if visible == p.version && p.can_approve {
                        version = Some(visible);
                    }
                }
                _ => (),
            }
        }
        let mut parts: Vec<_> = chunks(text.trim())
            .into_iter()
            .map(|body| SavedPart {
                content: Content::Text(body),
                parent: parent.clone(),
                silent: user,
                version: None,
            })
            .collect();
        if let Some(last) = parts.last_mut() {
            last.version = version;
        }
        if kind == "message" {
            for file in &message.artifacts {
                let content = if file.available {
                    Content::File {
                        id: file.id.clone(),
                        name: file.name.clone(),
                    }
                } else {
                    Content::Text(format!("{} · 原件暂不可用", file.name))
                };
                parts.push(SavedPart {
                    content,
                    parent: parent.clone(),
                    silent: user,
                    version: None,
                });
            }
        }
        Ok(parts)
    }

    fn prepare_channel_event(&mut self, binding: &str, origin: Option<&str>) -> Result<bool> {
        let event:Option<(i64,String,Option<String>,Option<i64>)>=self.db.query_row(
            "SELECT e.seq,e.kind,e.detail,m.seq FROM main_channel_events e LEFT JOIN chat_messages m ON m.id=e.message
             WHERE e.binding=?1 AND e.prepared=0 ORDER BY e.seq LIMIT 1",[binding],
             |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
        let Some((event, kind, detail, seq)) = event else {
            return Ok(false);
        };
        let parts = if let Some(seq) = seq {
            let message = self
                .message_window("main", seq + 1, 1)?
                .and_then(|p| p.messages.into_iter().next());
            match message {
                Some(m) => self.render_channel_message(&m, &kind, detail.as_deref(), origin)?,
                None => Vec::new(),
            }
        } else {
            vec![SavedPart {
                content: Content::Text(detail.context("missing channel notice")?),
                parent: None,
                silent: false,
                version: None,
            }]
        };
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
            if state == "sending"
                && (!replayable || replay_window.is_some_and(|limit| age >= limit))
            {
                self.fail_channel_part(seq, true)?;
                continue;
            }
            let saved: SavedPart = serde_json::from_str(&encoded)?;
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
        tx.execute("INSERT INTO main_channel_map(binding,provider_id,message,incoming,version)
            SELECT p.binding,?2,e.message,0,json_extract(p.body,'$.version') FROM main_channel_parts p
            JOIN main_channel_events e ON e.seq=p.event WHERE p.seq=?1 AND e.message IS NOT NULL",
            params![seq,remote])?;
        tx.execute(
            "UPDATE main_channel_parts SET state='sent',remote=?2,error=NULL,body='{}' WHERE seq=?1",
            params![seq, remote],
        )?;
        tx.commit()?;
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
