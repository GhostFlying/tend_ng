//! Main Router delivery is a separate operation from generating/sending a handoff.
use super::super::{Store, discussion::Change, timing};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;

pub fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS feishu_board_router_failures (
            input INTEGER NOT NULL REFERENCES router_inputs(seq),
            generation INTEGER NOT NULL,
            after_attempt INTEGER NOT NULL,
            error TEXT NOT NULL,
            retried INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY(input,generation)
        ) WITHOUT ROWID;",
    )?;
    Ok(())
}

#[derive(Serialize)]
pub struct BoardInput {
    pub input_seq: i64,
    pub message_id: String,
    pub bridge_chat_id: Option<String>,
    pub mode: Option<String>,
    pub operation_id: String,
    pub revision: i64,
    pub snapshot: Value,
    pub last_attempt_id: Option<String>,
    pub state: String,
    pub error: Option<String>,
    pub generation: i64,
    pub attempts: i64,
    pub after_attempt: i64,
    pub replies: i64,
    pub issues: i64,
    pub retryable: bool,
}

// Match the original authenticated board action and frozen version, even if
// the live board advanced. A report may share m.seq with the direct input.
fn lookup(db: &Connection, message: &str, owner: Option<&str>) -> Result<Option<BoardInput>> {
    const QUERY: &str = "WITH source(bridge,revision,snapshot,mode) AS (
             SELECT NULL,revision,snapshot,mode FROM feishu_todo_deliveries
              WHERE message_id=?1 AND (?2 IS NULL OR owner=?2)
             UNION ALL
             SELECT b.chat_id,b.revision,s.evidence,NULL FROM discussion_handoffs h
             JOIN chat_messages m ON m.id=h.message_id AND m.operation_id=h.operation_id
             JOIN discussion_quick_handoffs q ON q.draft_id=h.draft_id AND q.operation_id=h.operation_id
             JOIN feishu_handoff_bridges b ON b.chat_id=h.chat_id AND h.operation_id='discussion-handoff-'||b.chat_id
             JOIN feishu_discussion_snapshots s ON s.chat_id=b.chat_id AND s.suggestion_id=b.suggestion_id AND s.revision=b.revision
             WHERE h.message_id=?1 AND (?2 IS NULL OR b.owner=?2)
               AND json_extract(h.intent,'$.route_with_source') IS 1 AND b.suggestion_id GLOB 'board:*'
         )
         SELECT i.seq,s.bridge,m.operation_id,s.revision,s.snapshot,coalesce(i.outcome,'pending'),i.error,
            coalesce((SELECT max(generation) FROM feishu_board_router_failures WHERE input=i.seq AND retried),0)+1,
            coalesce((SELECT max(number) FROM router_attempts WHERE seq=i.seq),0),
            coalesce((SELECT max(after_attempt) FROM feishu_board_router_failures WHERE input=i.seq AND retried),0),
            (SELECT count(*) FROM chat_messages WHERE reply_to=m.id AND operation_id IS NULL),
            (SELECT count(*) FROM issues WHERE source_seq=m.seq),
            (SELECT after_attempt FROM feishu_board_router_failures WHERE input=i.seq AND NOT retried),
            (SELECT id FROM router_attempts WHERE seq=i.seq ORDER BY number DESC LIMIT 1),s.mode
         FROM source s, chat_messages m JOIN router_inputs i ON i.message_seq=m.seq AND i.chat_id='main'
         WHERE m.id=?1 AND m.chat_id='main' AND i.report_id IS NULL AND i.attention_id IS NULL AND i.external_batch IS NULL";
    let row = db
        .query_row(QUERY, params![message, owner], |r| {
            let snapshot: String = r.get(4)?;
            let attempts: i64 = r.get(8)?;
            let after_attempt = r.get(9)?;
            let replies = r.get(10)?;
            let issues = r.get(11)?;
            let state: String = r.get(5)?;
            let retryable = state == "failed"
                && replies == 0
                && issues == 0
                && (attempts == after_attempt || r.get::<_, Option<i64>>(12)? == Some(attempts));
            Ok((
                BoardInput {
                    input_seq: r.get(0)?,
                    message_id: message.into(),
                    bridge_chat_id: r.get(1)?,
                    mode: r.get(14)?,
                    operation_id: r.get(2)?,
                    revision: r.get(3)?,
                    snapshot: Value::Null,
                    last_attempt_id: r.get(13)?,
                    state,
                    error: r.get(6)?,
                    generation: r.get(7)?,
                    attempts,
                    after_attempt,
                    replies,
                    issues,
                    retryable,
                },
                snapshot,
            ))
        })
        .optional()?;
    row.map(|(mut input, snapshot)| {
        input.snapshot = serde_json::from_str(&snapshot)?;
        Ok(input)
    })
    .transpose()
}

impl Store {
    pub fn board_router_input(
        &self,
        message: &str,
        owner: Option<&str>,
    ) -> Result<Option<BoardInput>> {
        lookup(&self.db, message, owner)
    }

    pub fn retry_board_router_input(
        &mut self,
        owner: &str,
        message: &str,
        seq: i64,
        generation: i64,
    ) -> Result<Change<BoardInput>> {
        let (tx, clock) = timing::begin(&mut self.db, "retry_board_router_input")?;
        let Some(input) = lookup(&tx, message, Some(owner))? else {
            return Ok(Change::Missing);
        };
        if input.input_seq != seq || generation > input.generation {
            return Ok(Change::Conflict);
        }
        if generation < input.generation {
            // This exact generation was already retried. This is a receipt read.
            return Ok(Change::Ok(input));
        }
        if !input.retryable {
            return Ok(Change::Conflict);
        }
        tx.execute(
            "INSERT INTO feishu_board_router_failures(input,generation,after_attempt,error,retried)
                    VALUES(?1,?2,?3,?4,1) ON CONFLICT(input,generation) DO UPDATE SET retried=1",
            params![
                seq,
                generation,
                input.attempts,
                input.error.as_deref().unwrap_or("Router failed")
            ],
        )?;
        ensure!(tx.execute("UPDATE router_inputs SET outcome=NULL,error=NULL WHERE seq=?1 AND outcome='failed'",[seq])? == 1);
        let receipt = lookup(&tx, message, Some(owner))?
            .context("original board input missing during retry")?;
        timing::commit(tx, clock)?;
        Ok(Change::Ok(receipt))
    }
}

// The caller verified either an explicit pre-execution rejection or full
// native history with no tool calls. Commit this proof with settlement.
pub(in crate::store) fn record_attempt_failure(
    db: &Connection,
    seq: i64,
    attempt: &str,
    error: &str,
) -> Result<()> {
    db.execute("INSERT INTO feishu_board_router_failures(input,generation,after_attempt,error)
                SELECT a.seq,coalesce((SELECT max(generation) FROM feishu_board_router_failures WHERE input=a.seq AND retried),0)+1,
                       a.number,?3 FROM router_attempts a WHERE a.seq=?1 AND a.id=?2
                 AND a.number=(SELECT max(number) FROM router_attempts WHERE seq=?1)",
               params![seq,attempt,error])?;
    Ok(())
}
