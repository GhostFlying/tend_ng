use super::{Store, feishu_groups};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub(super) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "
        CREATE TABLE feishu_group_discussions(
            chat TEXT PRIMARY KEY, discussion TEXT NOT NULL UNIQUE REFERENCES discussions(chat_id),
            app TEXT NOT NULL, owner TEXT NOT NULL, bot TEXT NOT NULL,
            binding TEXT UNIQUE REFERENCES issue_group_bindings(id), handoff_ms INTEGER);
        CREATE TABLE feishu_discussion_mentions(
            chat TEXT NOT NULL REFERENCES feishu_group_discussions(chat), provider_id TEXT NOT NULL,
            message TEXT NOT NULL UNIQUE REFERENCES chat_messages(id), fact TEXT NOT NULL,
            PRIMARY KEY(chat,provider_id));
        CREATE TABLE feishu_discussion_history_keys(
            chat TEXT NOT NULL REFERENCES feishu_group_discussions(chat), container TEXT NOT NULL,
            token TEXT NOT NULL, PRIMARY KEY(chat,container,token));
        CREATE TABLE feishu_discussion_replies(
            seq INTEGER PRIMARY KEY, discussion TEXT NOT NULL REFERENCES discussions(chat_id),
            target TEXT NOT NULL, text TEXT NOT NULL, send_key TEXT UNIQUE NOT NULL,
            first_attempt INTEGER, receipt TEXT);
        CREATE INDEX feishu_discussion_pending ON feishu_discussion_replies(discussion,seq)
            WHERE receipt IS NULL;
    ",
    )?;
    Ok(())
}

pub(super) fn migrate_delivery(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch("
        ALTER TABLE feishu_discussion_replies ADD COLUMN retry_at INTEGER NOT NULL DEFAULT 0;
        CREATE TABLE feishu_discussion_notice_attempts(seq INTEGER PRIMARY KEY REFERENCES issue_group_outbox(seq) ON DELETE CASCADE, first_attempt INTEGER NOT NULL);
        CREATE TABLE feishu_discussion_decisions(
            message_seq INTEGER PRIMARY KEY REFERENCES chat_messages(seq), proposal TEXT NOT NULL,
            verifier_thread TEXT NOT NULL, verifier_turn TEXT NOT NULL, authorized INTEGER NOT NULL);
        CREATE TABLE feishu_discussion_originals(
            seq INTEGER PRIMARY KEY, chat TEXT NOT NULL REFERENCES feishu_group_discussions(chat),
            provider_id TEXT NOT NULL, container TEXT NOT NULL, body TEXT NOT NULL,
            digest BLOB NOT NULL, UNIQUE(chat,provider_id,digest));
        CREATE INDEX feishu_originals_page ON feishu_discussion_originals(chat,seq);
    ")?;
    Ok(())
}

pub(super) fn migrate_reads(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE feishu_discussion_reads(
        message_seq INTEGER NOT NULL REFERENCES chat_messages(seq), provider_id TEXT NOT NULL,
        original_seq INTEGER NOT NULL REFERENCES feishu_discussion_originals(seq),
        container TEXT NOT NULL, PRIMARY KEY(message_seq, provider_id))",
    )?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Mention {
    pub id: String,
    pub sender: String,
    pub text: String,
    pub created_ms: i64,
    pub parent: Option<String>,
    pub root: Option<String>,
    pub thread: Option<String>,
}

impl Mention {
    fn incoming(&self) -> feishu_groups::Incoming<'_> {
        feishu_groups::Incoming {
            id: &self.id,
            author_id: &self.sender,
            author_name: "",
            owner: true,
            sender_kind: "user",
            human: true,
            immediate: true,
            time: self.created_ms / 1000,
            created_ms: self.created_ms,
            text: &self.text,
            parent: self.parent.as_deref(),
            root: self.root.as_deref(),
            thread: self.thread.as_deref(),
        }
    }
}

pub(crate) struct Group {
    pub chat: String,
    pub app: String,
    pub owner: String,
    pub bot: String,
}

impl Store {
    pub(crate) fn feishu_discussion_event(&mut self, group: &Group, m: &Mention) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let binding: Option<String> = tx
            .query_row(
                "SELECT binding FROM feishu_group_discussions
            WHERE chat=? AND app=? AND owner=? AND bot=?",
                params![group.chat, group.app, group.owner, group.bot],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        if let Some(binding) = binding {
            Store::ingest_group_in_tx(&tx, &binding, false, &group.chat, m.incoming())?;
            return Ok(tx.commit()?);
        }
        if tx
            .prepare_cached("SELECT 1 FROM issue_group_bindings WHERE chat_id=? LIMIT 1")?
            .exists([&group.chat])?
        {
            return Ok(());
        }
        let saved = tx
            .query_row(
                "SELECT discussion,app,owner,bot FROM feishu_group_discussions WHERE chat=?",
                [&group.chat],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?;
        let discussion = if let Some((discussion, app, owner, bot)) = saved {
            ensure!(
                (app, owner, bot) == (group.app.clone(), group.owner.clone(), group.bot.clone()),
                "group profile changed"
            );
            discussion
        } else {
            let id = protocol::new_id();
            tx.execute(
                "INSERT INTO discussions(chat_id,operation_id,creation,title,title_source)
                VALUES(?1,?1,'{}',?2,'manual')",
                params![id, format!("飞书群 · {}", group.chat)],
            )?;
            tx.execute("INSERT INTO feishu_group_discussions(chat,discussion,app,owner,bot) VALUES(?,?,?,?,?)",
                params![group.chat,id,group.app,group.owner,group.bot])?;
            id
        };
        if !tx
            .prepare_cached(
                "SELECT 1 FROM feishu_discussion_mentions WHERE chat=? AND provider_id=?",
            )?
            .exists(params![group.chat, m.id])?
        {
            if let Some(thread) = &m.thread {
                tx.execute(
                    "INSERT OR IGNORE INTO feishu_discussion_history_keys VALUES(?,'thread',?)",
                    params![group.chat, thread],
                )?;
            }
            let quote = tx
                .query_row(
                    "SELECT message FROM feishu_discussion_mentions WHERE chat=? AND provider_id=?",
                    params![group.chat, m.parent],
                    |r| r.get(0),
                )
                .optional()?;
            let receipt = super::insert_chat_input(
                &tx,
                &discussion,
                &protocol::SendMessage {
                    operation_id: protocol::new_id(),
                    text: m.text.clone(),
                    reply_to: quote,
                    attachment_ids: vec![],
                },
            )?;
            tx.execute(
                "INSERT INTO feishu_discussion_mentions VALUES(?,?,?,?)",
                params![
                    group.chat,
                    m.id,
                    receipt.message_id,
                    serde_json::to_string(m)?
                ],
            )?;
            super::discussion::accept_title(&tx, &discussion, &m.text)?;
        }
        Ok(tx.commit()?)
    }

    pub(crate) fn discussion_group(&self, discussion: &str) -> Result<Option<Group>> {
        Ok(self
            .db
            .query_row(
                "SELECT chat,app,owner,bot FROM feishu_group_discussions WHERE discussion=?",
                [discussion],
                |r| {
                    Ok(Group {
                        chat: r.get(0)?,
                        app: r.get(1)?,
                        owner: r.get(2)?,
                        bot: r.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    pub(crate) fn known_group_history_key(
        &self,
        chat: &str,
        container: &str,
        key: &str,
    ) -> Result<bool> {
        Ok(self.db.prepare_cached("SELECT 1 FROM feishu_discussion_history_keys WHERE chat=? AND container=? AND token=?")?.exists(params![chat,container,key])?)
    }
    pub(crate) fn save_group_history_page(
        &mut self,
        source: i64,
        chat: &str,
        container: &str,
        rows: &[Value],
        next: Option<&str>,
    ) -> Result<()> {
        let tx = self.db.transaction()?;
        for row in rows {
            if let Some(id) = row["message_id"].as_str() {
                let body = serde_json::to_string(row)?;
                let digest = Sha256::digest(body.as_bytes());
                tx.execute(
                    "INSERT OR IGNORE INTO feishu_discussion_originals(chat,provider_id,container,body,digest) VALUES(?,?,?,?,?)",
                    params![chat, id, container, body, &digest[..]],
                )?;
                tx.execute("INSERT INTO feishu_discussion_reads(message_seq,provider_id,original_seq,container)
                    SELECT ?1,provider_id,seq,?5 FROM feishu_discussion_originals
                    WHERE chat=?2 AND provider_id=?3 AND digest=?4
                    ON CONFLICT(message_seq,provider_id) DO UPDATE SET original_seq=excluded.original_seq,container=excluded.container",
                    params![source,chat,id,&digest[..],container])?;
            }
        }
        for thread in rows.iter().filter_map(|row| row["thread_id"].as_str()) {
            tx.execute(
                "INSERT OR IGNORE INTO feishu_discussion_history_keys VALUES(?,'thread',?)",
                params![chat, thread],
            )?;
        }
        if let Some(next) = next {
            tx.execute(
                "INSERT OR IGNORE INTO feishu_discussion_history_keys VALUES(?,?,?)",
                params![chat, container, next],
            )?;
        }
        Ok(tx.commit()?)
    }
    pub(crate) fn group_mention_at(&self, chat: &str, source: i64) -> Result<Mention> {
        let fact: String = self.db.query_row("SELECT m.fact FROM chat_messages c JOIN feishu_discussion_mentions m ON m.message=c.id WHERE c.chat_id=? AND c.seq=?", params![chat,source], |r|r.get(0))?;
        Ok(serde_json::from_str(&fact)?)
    }

    pub(crate) fn group_assignment_references(
        &self,
        source: i64,
        mention: &Mention,
        cited: &[String],
    ) -> Result<Vec<Value>> {
        let ids: std::collections::BTreeSet<_> = mention
            .parent
            .iter()
            .chain(&mention.root)
            .chain(cited)
            .collect();
        let mut select = self.db.prepare_cached(
            "SELECT o.chat,r.container,o.body FROM feishu_discussion_reads r
            JOIN feishu_discussion_originals o ON o.seq=r.original_seq
            JOIN feishu_discussion_mentions m ON m.chat=o.chat
            JOIN chat_messages c ON c.id=m.message AND c.seq=r.message_seq
            WHERE r.message_seq=? AND r.provider_id=?",
        )?;
        let mut references = Vec::new();
        for id in ids {
            let row = select
                .query_row(params![source, id], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })
                .optional()?;
            if let Some((chat, container, body)) = row {
                references.push(serde_json::json!({"chat_id":chat,"container":container,"original":serde_json::from_str::<Value>(&body)?}));
            } else {
                ensure!(
                    !cited.contains(id),
                    "Cited message was not read in this group for the current request"
                );
            }
        }
        Ok(references)
    }

    pub(crate) fn group_assignment_decision(&self, message: i64) -> Result<Option<(String, bool)>> {
        Ok(self
            .db
            .query_row(
                "SELECT proposal,authorized FROM feishu_discussion_decisions WHERE message_seq=?",
                [message],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    pub(crate) fn record_group_assignment_decision(
        &self,
        message: i64,
        proposal: &str,
        thread: &str,
        turn: &str,
        authorized: bool,
    ) -> Result<()> {
        self.db.execute(
            "INSERT OR IGNORE INTO feishu_discussion_decisions VALUES(?,?,?,?,?)",
            params![message, proposal, thread, turn, authorized],
        )?;
        Ok(())
    }

    pub(crate) fn group_profile_matches(
        &self,
        binding: &str,
        app: Option<&str>,
        owner: &str,
    ) -> Result<bool> {
        Ok(!self.db.prepare_cached("SELECT 1 FROM feishu_group_discussions WHERE binding=? AND (app IS NOT ? OR owner!=?)")?.exists(params![binding,app,owner])?)
    }
    pub(crate) fn group_delegation_context(&self, discussion: &str, source: i64) -> Result<String> {
        let (chat, fact): (String, String) = self.db.query_row(
            "SELECT m.chat,m.fact FROM feishu_discussion_mentions m
            JOIN chat_messages c ON c.id=m.message WHERE c.chat_id=? AND c.seq=?",
            params![discussion, source],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let history = self.recent_context(discussion, source)?.unwrap_or_default();
        Ok(format!(
            "{history}\nVerified Feishu owner mention from group {chat}: {fact}"
        ))
    }
    pub(crate) fn group_prompt(&self, message: &str) -> Result<Option<Value>> {
        let raw=self.db.query_row("SELECT fact FROM feishu_discussion_mentions m JOIN feishu_group_discussions g USING(chat)
            WHERE m.message=? AND NOT EXISTS(SELECT 1 FROM issue_group_bindings b WHERE b.chat_id=g.chat)",
            [message],|r|r.get::<_,String>(0)).optional()?;
        raw.map(|s| Ok(serde_json::from_str(&s)?)).transpose()
    }

    pub(crate) fn next_discussion_reply(
        &self,
        discussion: &str,
        allow_retry: bool,
    ) -> Result<Option<(String, String, String)>> {
        let tx = self.db.unchecked_transaction()?;
        let pending=tx.query_row("SELECT send_key,target,text FROM feishu_discussion_replies r
            JOIN feishu_group_discussions g USING(discussion) WHERE discussion=? AND receipt IS NULL AND (first_attempt IS NULL OR ?2) AND retry_at<=unixepoch() AND (first_attempt IS NULL OR first_attempt>unixepoch()-3500)
            AND NOT EXISTS(SELECT 1 FROM issue_group_bindings b WHERE b.chat_id=g.chat) ORDER BY seq LIMIT 1",
            params![discussion,allow_retry],|r|Ok((r.get::<_,String>(0)?,r.get(1)?,r.get(2)?))).optional()?;
        let Some((key, target, text)) = pending else {
            return Ok(None);
        };
        tx.execute("UPDATE feishu_discussion_replies SET first_attempt=coalesce(first_attempt,unixepoch()),retry_at=unixepoch()+5 WHERE send_key=?",[&key])?;
        tx.commit()?;
        Ok(Some((key, target, text)))
    }

    pub(crate) fn delivered_discussion_reply(&self, key: &str, id: &str) -> Result<()> {
        self.db.execute(
            "UPDATE feishu_discussion_replies SET receipt=? WHERE send_key=?",
            params![id, key],
        )?;
        Ok(())
    }

    pub(crate) fn settle_group_background(
        &mut self,
        input: &super::Input,
        chat: &str,
    ) -> Result<()> {
        if let Some(report) = &input.report_id
            && self.publish_investigation(input.seq, report)?
        {
            return Ok(());
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(id) = &input.attention_id
            && let Some(att) = super::attention::lookup(&tx, chat, id)?
            && att.question_message_id.is_none()
            && att.status.state == protocol::AttentionState::Pending
        {
            let question = att
                .status
                .proposal
                .as_ref()
                .map_or(&att.request.question, |p| &p.question);
            super::attention::insert_question(&tx, id, chat, &input.message_id, question)?;
        }
        if let Some(report) = &input.report_id {
            let message = protocol::new_id();
            tx.execute("INSERT INTO chat_messages(id,chat_id,text,reply_to) SELECT ?,?,summary,? FROM issue_reports WHERE id=?",
                params![message,chat,input.message_id,report])?;
            super::reports::attach(&tx, &message, input.seq)?;
        }
        tx.execute(
            "UPDATE router_inputs SET outcome='completed' WHERE seq=? AND outcome IS NULL",
            [input.seq],
        )?;
        Ok(tx.commit()?)
    }
}

pub(super) fn queue_reply(db: &Connection, seq: i64, text: &str) -> Result<()> {
    for part in crate::main_channels::markdown::chunks(text) {
        db.execute("INSERT INTO feishu_discussion_replies(discussion,target,text,send_key)
            SELECT g.discussion,m.provider_id,?,? FROM router_inputs i JOIN chat_messages c ON c.seq=i.message_seq
            JOIN feishu_discussion_mentions m ON m.message=c.id JOIN feishu_group_discussions g USING(chat)
            WHERE i.seq=? AND i.report_id IS NULL AND i.attention_id IS NULL AND i.external_batch IS NULL
            AND NOT EXISTS(SELECT 1 FROM issue_group_bindings b WHERE b.chat_id=g.chat)",
            params![part,protocol::new_id(),seq])?;
    }
    Ok(())
}

// Called inside the Issue admission transaction, before the first Task can be claimed.
pub(super) fn take_over(db: &Transaction, source: i64, issue: &str, operation: &str) -> Result<()> {
    let (chat,discussion,provider,ms):(String,String,String,i64)=db.query_row(
        "SELECT g.chat,g.discussion,m.provider_id,m.fact->>'created_ms' FROM chat_messages c
        JOIN feishu_discussion_mentions m ON m.message=c.id JOIN feishu_group_discussions g USING(chat)
        WHERE c.seq=? AND g.binding IS NULL AND NOT EXISTS(SELECT 1 FROM issue_group_bindings b WHERE b.chat_id=g.chat)",
        [source],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
    let binding = protocol::new_id();
    db.execute("INSERT INTO issue_group_bindings(id,issue_id,chat_id,state,cursor,since_time) VALUES(?1,?2,?3,'active',?4,?4)",
        params![binding,issue,chat,ms/1000])?;
    db.execute(
        "UPDATE feishu_group_discussions SET binding=?,handoff_ms=? WHERE chat=?",
        params![binding, ms, chat],
    )?;
    db.execute("INSERT INTO issue_group_outbox(binding,kind,source,reply_id) VALUES(?,'discussion_issue',?,?)",
        params![binding,operation,provider])?;
    // Preserve every previously accepted mention. The original admission and already
    // answered messages belong to Discussion; outstanding inputs become real Issue inputs.
    let pending=db.prepare("SELECT m.fact,i.seq FROM router_inputs i JOIN chat_messages c ON c.seq=i.message_seq
        JOIN feishu_discussion_mentions m ON m.message=c.id WHERE i.chat_id=? AND i.outcome IS NULL AND c.seq!=? ORDER BY i.seq")?
        .query_map(params![discussion,source],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    for (raw, seq) in pending {
        let m: Mention = serde_json::from_str(&raw)?;
        Store::ingest_group_in_tx(db, &binding, false, &chat, m.incoming())?;
        db.execute(
            "UPDATE router_inputs SET outcome='completed' WHERE seq=?",
            [seq],
        )?;
    }
    db.execute(
        "UPDATE router_inputs SET outcome='completed' WHERE message_seq=? AND outcome IS NULL",
        [source],
    )?;
    Ok(())
}
