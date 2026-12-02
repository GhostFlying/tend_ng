use super::{DiscussionReference, Store, insert_ref, quick_status, read_refs, record_handoff};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

pub(in crate::store) fn migrate_actions(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS discussion_action_sources(
             draft_id TEXT PRIMARY KEY REFERENCES discussion_drafts(id),
             prompt_seq INTEGER REFERENCES chat_messages(seq),
             requires_final INTEGER NOT NULL DEFAULT 0,
             source_draft_id TEXT REFERENCES discussion_drafts(id)
         );
         CREATE TABLE IF NOT EXISTS discussion_prompt_references(
             prompt_seq INTEGER PRIMARY KEY REFERENCES chat_messages(seq), refs TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS discussion_thread_tools(
             thread_id TEXT PRIMARY KEY, revision INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS discussion_scope_refresh(
             attempt_id TEXT PRIMARY KEY REFERENCES router_attempts(id),
             completed INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS discussion_edit_sends(
             operation_id TEXT PRIMARY KEY, draft_id TEXT NOT NULL UNIQUE REFERENCES discussion_drafts(id),
             quick_operation TEXT NOT NULL REFERENCES discussion_quick_handoffs(operation_id),
             intent TEXT NOT NULL, body TEXT
         );
         CREATE UNIQUE INDEX IF NOT EXISTS discussion_selected_edit ON discussion_edit_sends(quick_operation) WHERE body IS NOT NULL;"
    )?;
    Ok(())
}

pub(super) fn pin_source(
    db: &Connection,
    draft: &str,
    anchor: Option<i64>,
    original: Option<&str>,
) -> Result<()> {
    db.execute(
        "INSERT INTO discussion_action_sources(draft_id,prompt_seq,source_draft_id) VALUES(?1,?2,?3)",
        params![draft, anchor, original],
    )?;
    Ok(())
}

/// Only drafts created before source pinning need to reconstruct their original prefix.
pub(super) fn draft_prompt(
    db: &Connection,
    chat: &str,
    draft: &str,
) -> rusqlite::Result<Option<i64>> {
    db.query_row(
        &format!(
            "SELECT CASE WHEN s.draft_id IS NOT NULL THEN s.prompt_seq ELSE (
             SELECT MAX(m.seq) FROM chat_messages m WHERE m.chat_id=d.chat_id
             AND {real_prompt} AND m.seq<dm.seq) END
         FROM discussion_drafts d JOIN chat_messages dm ON dm.id=d.message_id
         LEFT JOIN discussion_action_sources s ON s.draft_id=d.id
         WHERE d.chat_id=?1 AND d.id=?2",
            real_prompt = super::REAL_PROMPT
        ),
        params![chat, draft],
        |r| r.get(0),
    )
}

pub(in crate::store) fn pin_prompt_references(
    db: &Connection,
    chat: &str,
    message: &str,
) -> Result<()> {
    let refs = serde_json::to_string(&read_refs(db, chat)?)?;
    db.execute(
        "INSERT INTO discussion_prompt_references(prompt_seq,refs)
        SELECT seq,?3 FROM chat_messages WHERE chat_id=?1 AND id=?2 ON CONFLICT DO NOTHING",
        params![chat, message, refs],
    )?;
    Ok(())
}

impl Store {
    pub fn turn_references(
        &self,
        chat: &str,
        message: &str,
        seq: i64,
    ) -> Result<Vec<DiscussionReference>> {
        if let Some(raw) = self
            .db
            .query_row(
                "SELECT refs FROM discussion_prompt_references WHERE prompt_seq=?1",
                [seq],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            return Ok(serde_json::from_str(&raw)?);
        }
        // Pending legacy inputs have no acceptance snapshot. Elect once before
        // the first turn with the new tools, including across process restarts.
        let tx = self.db.unchecked_transaction()?;
        pin_prompt_references(&tx, chat, message)?;
        let raw: String = tx.query_row(
            "SELECT refs FROM discussion_prompt_references WHERE prompt_seq=?1",
            [seq],
            |r| r.get(0),
        )?;
        tx.commit()?;
        Ok(serde_json::from_str(&raw)?)
    }

    pub fn remember_discussion_tools(&self, thread: &str, revision: i64) -> Result<()> {
        self.db.execute(
            "INSERT INTO discussion_thread_tools(thread_id,revision) VALUES(?1,?2)",
            params![thread, revision],
        )?;
        Ok(())
    }

    pub fn attach_turn_repo(
        &mut self,
        chat: &str,
        reference: &DiscussionReference,
        prompt_seq: i64,
        refresh: Option<&str>,
    ) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        insert_ref(&tx, chat, reference)?;
        tx.execute("UPDATE discussion_prompt_references SET refs=json_insert(refs,'$[#]',json(?2))
            WHERE prompt_seq=?1 AND NOT EXISTS(SELECT 1 FROM json_each(refs) WHERE value->>'id'=?3)",
            params![prompt_seq,serde_json::to_string(reference)?,reference.id])?;
        if let Some(attempt) = refresh {
            tx.execute(
                "INSERT OR IGNORE INTO discussion_scope_refresh(attempt_id) VALUES(?1)",
                [attempt],
            )?;
        }
        Ok(tx.commit()?)
    }

    pub fn finish_scope_refresh(&self, attempt: &str) -> Result<bool> {
        Ok(self.db.execute(
            "UPDATE discussion_scope_refresh SET completed=1 WHERE attempt_id=?1",
            [attempt],
        )? == 1)
    }

    pub fn refreshed_attempt(&self, seq: i64) -> Result<i64> {
        Ok(self.db.query_row(
            "SELECT COALESCE(MAX(a.number),0) FROM router_attempts a
            JOIN discussion_scope_refresh r ON r.attempt_id=a.id WHERE a.seq=?1 AND r.completed=1",
            [seq],
            |r| r.get(0),
        )?)
    }

    pub fn draft_anchor(&self, message: &str) -> Result<Option<i64>> {
        Ok(self
            .db
            .query_row(
                "SELECT COALESCE(s.prompt_seq,0) FROM discussion_drafts d
            JOIN discussion_action_sources s ON s.draft_id=d.id WHERE d.message_id=?1",
                [message],
                |r| r.get(0),
            )
            .optional()?)
    }
}

pub(super) fn edit_status(db: &Connection, chat: &str, operation: &str) -> Result<Value> {
    let receipt = quick_status(db, chat, operation)?;
    let message = receipt.request.as_ref().and_then(|r| r.message_id.as_ref());
    Ok(json!({"message_id":message, "handoff":receipt}))
}

pub(super) fn publish_edit_if_ready(db: &Connection, operation: &str) -> Result<bool> {
    let row: Option<(String,String,String,i64)> = db.query_row(
        "SELECT d.chat_id,d.id,e.body,i.seq FROM discussion_edit_sends e
         JOIN discussion_quick_handoffs q ON q.operation_id=e.quick_operation
         JOIN discussion_drafts d ON d.id=q.draft_id JOIN chat_messages m ON m.id=d.message_id
         JOIN router_inputs i ON i.message_seq=m.seq JOIN discussion_action_sources s ON s.draft_id=d.id
         WHERE e.quick_operation=?1 AND e.body IS NOT NULL AND i.outcome IS NULL
         AND NOT EXISTS(SELECT 1 FROM router_inputs prior WHERE prior.chat_id=d.chat_id
             AND prior.outcome IS NULL AND prior.message_seq<=s.prompt_seq)",
        [operation], |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
    let Some((chat, draft, body, seq)) = row else {
        return Ok(false);
    };
    db.execute(
        "UPDATE router_inputs SET outcome='completed' WHERE seq=?1",
        [seq],
    )?;
    record_handoff(
        db,
        &chat,
        operation,
        &draft,
        r#"{"mode":"edited","route_with_source":true}"#,
        body,
    )?;
    Ok(true)
}

impl Store {
    pub fn deliver_edited_handoff(&mut self, operation: &str) -> Result<bool> {
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let sent = publish_edit_if_ready(&tx, operation)?;
        tx.commit()?;
        Ok(sent)
    }
}

pub(super) fn with_source_links(
    db: &Connection,
    draft: &str,
    chat: &str,
    mut text: String,
) -> Result<String> {
    let anchor = db.query_row("SELECT m.id,m.text FROM discussion_action_sources s JOIN chat_messages m ON m.seq=s.prompt_seq
        WHERE s.draft_id=?1 AND m.chat_id=?2", params![draft,chat], |r|Ok((r.get::<_, String>(0)?,r.get::<_, String>(1)?))).optional()?;
    if let Some((id, original)) = anchor {
        let quote: String = original.chars().take(160).collect();
        let suffix = if quote.len() < original.len() {
            "…"
        } else {
            ""
        };
        text.push_str(&format!(
            "\n\n[用户原话](/discussions?chat={chat}#message-{id}) · {quote}{suffix}"
        ));
        let answer: Option<String> = db.query_row("SELECT id FROM chat_messages WHERE chat_id=?1 AND reply_to=?2 AND operation_id IS NULL ORDER BY seq DESC LIMIT 1",
            params![chat,id], |r|r.get(0)).optional()?;
        if let Some(answer) = answer {
            text.push_str(&format!(
                "\n[本轮结论](/discussions?chat={chat}#message-{answer})"
            ));
        }
    }
    Ok(text)
}
