use super::{Store, Topic, params};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Mutex;

// The outbound worker is single-lane. Keep an operator decision from racing a
// send and its receipt, without holding a database transaction during I/O.
pub(crate) static TOPIC_SEND: Mutex<()> = Mutex::new(());

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum DeliveryResolution {
    Progress {
        run_id: String,
        observation: Observation,
    },
    Part {
        delivery_id: i64,
        part: u32,
        observation: Observation,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Observation {
    Received { provider_id: i64 },
    NotReceived,
}

const UNKNOWN_PARTS: &str = "
    SELECT o.seq,p.part,o.kind,o.source,p.body,p.artifact,
           coalesce(m.run_id, op.operation->>'run_id') AS run
    FROM telegram_issue_outbox o JOIN telegram_issue_parts p ON p.seq=o.seq
    LEFT JOIN issue_messages m ON m.id=o.source
    LEFT JOIN runner_operations op ON op.id=o.source
    WHERE o.issue=?1 AND p.state='uncertain'
      AND NOT EXISTS(SELECT 1 FROM telegram_issue_silent_deliveries s WHERE s.seq=o.seq)";

pub(super) fn unconfirmed(db: &Connection, issue: &str) -> Result<Vec<Value>> {
    let mut progress = db.prepare_cached(
        "SELECT run,reply_to FROM telegram_issue_progress WHERE issue=? AND send_unconfirmed
         ORDER BY rowid DESC LIMIT 32",
    )?;
    let mut rows = progress
        .query_map([issue], |r| {
            Ok(json!({"kind":"progress","run_id":r.get::<_,String>(0)?,
                "reply_to":r.get::<_,Option<i64>>(1)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut parts = db.prepare_cached(&format!(
        "SELECT seq,part,kind,source,substr(body,1,200),artifact,run
         FROM ({UNKNOWN_PARTS}) ORDER BY seq DESC,part LIMIT 32"
    ))?;
    rows.extend(
        parts
            .query_map([issue], |r| {
                Ok(
                    json!({"kind":"part","delivery_id":r.get::<_,i64>(0)?,"part":r.get::<_,u32>(1)?,
                    "delivery_kind":r.get::<_,String>(2)?,"source":r.get::<_,String>(3)?,
                    "preview":r.get::<_,String>(4)?,"artifact_id":r.get::<_,Option<String>>(5)?,
                    "run_id":r.get::<_,Option<String>>(6)?}),
                )
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?,
    );
    Ok(rows)
}

impl Store {
    pub fn telegram_completion_unknown(&self, topic: &Topic, run: &str) -> Result<bool> {
        Ok(self
            .db
            .prepare_cached(&format!(
            "SELECT 1 FROM telegram_issue_progress WHERE issue=?1 AND run=?2 AND send_unconfirmed
             UNION ALL SELECT 1 FROM ({UNKNOWN_PARTS}) WHERE run=?2 LIMIT 1"
        ))?
            .exists(params![topic.issue, run])?)
    }

    pub fn resolve_telegram_topic_delivery(
        &mut self,
        issue: &str,
        operation: &str,
        resolution: &DeliveryResolution,
    ) -> Result<Value> {
        let action = serde_json::to_string(resolution)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let old = tx
            .query_row(
                "SELECT issue_id,action FROM telegram_topic_operations WHERE id=?",
                [operation],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        if let Some((old_issue, old_action)) = old {
            return if old_issue == issue && old_action == action {
                Ok(json!({"resolved":true}))
            } else {
                Ok(json!({"error":"operation ID already used for another command"}))
            };
        }
        let Ok(_send) = TOPIC_SEND.try_lock() else {
            return Ok(json!({"error":"Telegram delivery in flight; retry the same operation"}));
        };
        if !tx.prepare_cached(
            "SELECT 1 FROM telegram_issue_topics b JOIN telegram_forum f ON f.channel=b.channel AND f.chat_id=b.chat_id
             WHERE b.issue_id=? AND b.dedicated AND NOT b.stopped AND b.create_state='confirmed'",
        )?.exists([issue])? {
            return Ok(json!({"error":"active original dedicated Telegram Topic required"}));
        }
        let observation = match resolution {
            DeliveryResolution::Progress { observation, .. }
            | DeliveryResolution::Part { observation, .. } => observation,
        };
        let provider_id = match observation {
            Observation::Received { provider_id } => Some(*provider_id),
            Observation::NotReceived => None,
        };
        if let Some(id) = provider_id
            && (id <= 0 || tx.prepare_cached(
                "SELECT 1 FROM telegram_issue_progress WHERE issue=?1 AND provider_id=?2
                 UNION ALL SELECT 1 FROM telegram_issue_outbox o JOIN telegram_issue_parts p ON p.seq=o.seq
                    WHERE o.issue=?1 AND p.provider_id=?2
                 UNION ALL SELECT 1 FROM telegram_issue_topics WHERE issue_id=?1 AND nav_id=?2 LIMIT 1",
            )?.exists(params![issue,id])?)
        {
            return Ok(json!({"error":"invalid or already mapped Telegram message ID"}));
        }
        let changed = match resolution {
            DeliveryResolution::Progress { run_id, .. } => tx.execute(
                "UPDATE telegram_issue_progress
                 SET provider_id=?3,send_unconfirmed=0,finished=(?3 IS NULL)
                 WHERE issue=?1 AND run=?2 AND send_unconfirmed",
                params![issue,run_id,provider_id],
            )?,
            DeliveryResolution::Part { delivery_id, part, .. } => tx.execute(
                &format!(
                    "UPDATE telegram_issue_parts
                     SET provider_id=?4,state=CASE WHEN ?4 IS NULL THEN 'pending' ELSE 'sent' END,retry_at=0
                     WHERE (seq,part) IN (SELECT seq,part FROM ({UNKNOWN_PARTS}) WHERE seq=?2 AND part=?3)"
                ),
                params![issue,delivery_id,part,provider_id],
            )?,
        };
        if changed != 1 {
            return Ok(json!({"error":"no matching unconfirmed delivery in this Topic"}));
        }
        tx.execute(
            "INSERT INTO telegram_topic_operations VALUES(?,?,?)",
            params![operation, issue, action],
        )?;
        tx.commit()?;
        crate::main_channels::wake();
        Ok(json!({"resolved":true}))
    }
}
