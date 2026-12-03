use super::Store;
use anyhow::Result;
use codex_app::ToolCall;
use protocol::Receipt;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

// The caller owns the dispatch or relay transaction and its replay identity.
// A committed acceptance does not imply a Runner claimed the work.
pub(super) fn accept_work(
    db: &Connection,
    attempt: &str,
    source: &str,
    issue: &str,
    text: &str,
) -> Result<()> {
    if let Some((seq, reply)) = insert_reply(db, attempt, source, text)? {
        db.execute(
            "INSERT INTO router_chat_feedback(message_seq, issue_id) VALUES (?1, ?2)",
            params![seq, issue],
        )?;
        super::main_processing::acceptance(db, source, &reply)?;
    }
    Ok(())
}

fn insert_reply(
    db: &Connection,
    attempt: &str,
    source: &str,
    text: &str,
) -> Result<Option<(i64, String)>> {
    let reply = db
        .query_row(
            "INSERT INTO chat_messages(id, chat_id, text, reply_to)
             SELECT ?2, chat_id, ?3, id FROM chat_messages WHERE id=?1 AND chat_id='main'
             RETURNING seq, id",
            params![source, protocol::new_id(), text],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((_, id)) = &reply {
        db.execute("INSERT INTO router_message_authors(message,attempt) SELECT ?1,attempt FROM router_attempt_profiles WHERE attempt=?2", params![id, attempt])?;
    }
    Ok(reply)
}

impl Store {
    pub fn has_work_acceptance(&self, input: i64) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM router_inputs i JOIN chat_messages original ON original.seq=i.message_seq
                JOIN chat_messages reply ON reply.chat_id=original.chat_id AND reply.seq>original.seq
                 AND reply.reply_to=original.id
                JOIN router_chat_feedback f ON f.message_seq=reply.seq AND f.issue_id IS NOT NULL
                WHERE i.seq=?1 AND i.chat_id='main'
                  AND i.is_request
             )",
            [input],
            |row| row.get(0),
        )?)
    }

    pub fn publish_router_progress(
        &mut self,
        attempt: &str,
        call: &ToolCall,
        text: &str,
    ) -> Result<Option<Receipt>> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let input: Option<(i64, String)> = tx
            .query_row(
                "SELECT i.seq, m.id FROM router_attempts a JOIN router_inputs i ON i.seq=a.seq
                 JOIN chat_messages m ON m.seq=i.message_seq
                 WHERE a.id=?1 AND a.thread_id=?2 AND a.turn_id=?3 AND i.outcome IS NULL
                   AND i.chat_id='main' AND m.chat_id=i.chat_id
                   AND i.is_request
                   AND NOT EXISTS(SELECT 1 FROM legacy_chat_handoffs h WHERE h.message_id=m.id)",
                params![attempt, call.thread_id, call.turn_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((input, source)) = input else {
            return Ok(None);
        };
        if let Some(message_id) = tx
            .query_row(
                "SELECT m.id FROM router_chat_feedback f JOIN chat_messages m ON m.seq=f.message_seq
                 WHERE f.progress_input=?1",
                [input],
                |row| row.get(0),
            )
            .optional()?
        {
            return Ok(Some(Receipt { message_id }));
        }
        let Some((seq, message_id)) = insert_reply(&tx, attempt, &source, text)? else {
            return Ok(None);
        };
        tx.execute(
            "INSERT INTO router_chat_feedback(message_seq, progress_input) VALUES (?1, ?2)",
            params![seq, input],
        )?;
        tx.commit()?;
        crate::main_channels::wake();
        Ok(Some(Receipt { message_id }))
    }
}
