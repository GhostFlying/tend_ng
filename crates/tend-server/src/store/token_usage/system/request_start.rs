//! Time-only reconciliation. An attempt start can date a single bound usage
//! record, but cannot distinguish multiple responses of a turn or its children.
use super::Store;
use anyhow::Result;
use protocol::{RequestMeter, RequestOccurrence, RequestStartSource};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

pub(in crate::store) fn migrate(db: &Connection) -> Result<()> {
    for (column, sql) in [
        (
            "turn_sent_ms",
            "ALTER TABLE token_feishu_attempt_launch ADD COLUMN turn_sent_ms INTEGER",
        ),
        (
            "turn_completed",
            "ALTER TABLE token_feishu_attempt_launch ADD COLUMN turn_completed INTEGER NOT NULL DEFAULT 0",
        ),
    ] {
        let exists = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('token_feishu_attempt_launch') WHERE name=?1)",
            [column],
            |r| r.get::<_, bool>(0),
        )?;
        if !exists {
            db.execute_batch(sql)?;
        }
    }
    db.execute_batch(
        "CREATE INDEX IF NOT EXISTS token_agent_attempts_turn
         ON token_agent_attempts(thread, turn) WHERE turn IS NOT NULL;
         CREATE TABLE IF NOT EXISTS token_feishu_rejected_native_keys (
             attempt TEXT NOT NULL REFERENCES token_agent_attempts(id),
             thread TEXT NOT NULL,
             turn TEXT NOT NULL,
             response TEXT NOT NULL,
             native_ms INTEGER,
             PRIMARY KEY (attempt, thread, turn, response)
         ) WITHOUT ROWID;",
    )?;
    Ok(())
}

impl Store {
    pub(crate) fn record_feishu_turn_sent(&self, attempt: &str, millis: i64) -> Result<()> {
        if millis > 0 {
            self.db.execute(
                "UPDATE token_feishu_attempt_launch SET turn_sent_ms=?2
                 WHERE attempt=?1 AND turn_sent_ms IS NULL",
                params![attempt, millis],
            )?;
        }
        Ok(())
    }

    pub(crate) fn complete_feishu_metering(&self, attempt: &str) -> Result<()> {
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE token_feishu_attempt_launch SET turn_completed=1
             WHERE attempt=?1 AND turn_completed=0",
            [attempt],
        )?;
        reconcile(&tx, attempt, true)?;
        tx.commit()?;
        Ok(())
    }
}

// Legacy Feishu used one isolated ephemeral App Server process per assessment
// and issued a single root turn/start. Its process identity stores ps lstart
// in the C locale and UTC, at second precision. That dedicated launch is not
// evidence for a particular response in an ordinary reused App Server.
fn legacy_launch(value: &str) -> Option<i64> {
    let millis = chrono::NaiveDateTime::parse_from_str(value, "%a %b %e %T %Y")
        .ok()?
        .and_utc()
        .timestamp_millis();
    (millis > 0).then_some(millis)
}

/// The native reader already fenced the key to this root (and to the native
/// child, if any). Persist identity/time without binding a new turn or adding
/// a usage row for counts we cannot trust.
pub(super) fn record_native_gap(
    db: &Connection,
    attempt: &str,
    root: (&str, &str),
    key: (&str, &str, &str),
    occurrence: Option<RequestOccurrence>,
) -> Result<()> {
    let (thread, turn, response) = key;
    let owns_root: bool = db
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM token_agent_turns
             WHERE attempt=?1 AND thread=?2 AND turn=?3 AND source='feishu')",
        )?
        .query_row(params![attempt, root.0, root.1], |row| row.get(0))?;
    if !owns_root {
        return Ok(());
    }
    let millis = occurrence
        .filter(|time| time.native && time.start_source.is_none() && time.millis > 0)
        .map(|time| time.millis);
    let earliest: Option<i64> = db
        .prepare_cached(
            "INSERT INTO token_feishu_rejected_native_keys(attempt, thread, turn, response, native_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(attempt, thread, turn, response) DO UPDATE
             SET native_ms=coalesce(min(native_ms, excluded.native_ms), native_ms, excluded.native_ms)
             RETURNING native_ms",
        )?
        .query_row(params![attempt, thread, turn, response, millis], |row| row.get(0))?;
    if let Some(millis) = earliest {
        let existing: Option<String> = db
            .prepare_cached(
                "SELECT q.meter FROM token_agent_requests q JOIN token_agent_turns t USING(thread,turn)
                 WHERE q.thread=?1 AND q.turn=?2 AND q.response=?3 AND t.attempt=?4",
            )?
            .query_row(params![thread, turn, response, attempt], |row| row.get(0))
            .optional()?;
        if let Some(existing) = existing {
            let meter: RequestMeter = serde_json::from_str(&existing)?;
            let next = RequestOccurrence::merge(
                meter.occurrence,
                Some(RequestOccurrence::response(millis, true)),
            );
            if next != meter.occurrence {
                write_occurrence(db, key, next)?;
            }
        }
    }
    reconcile(db, attempt, false)?;
    Ok(())
}

/// A rejected observation may precede the first accepted usage for its key.
/// Only a clean native observation supersedes the unresolved native gap.
pub(super) fn native_gap_time(
    db: &Connection,
    attempt: &str,
    key: (&str, &str, &str),
    clean_native: bool,
) -> Result<Option<RequestOccurrence>> {
    let args = params![attempt, key.0, key.1, key.2];
    let query = if clean_native {
        "DELETE FROM token_feishu_rejected_native_keys
         WHERE attempt=?1 AND thread=?2 AND turn=?3 AND response=?4 RETURNING native_ms"
    } else {
        "SELECT native_ms FROM token_feishu_rejected_native_keys
         WHERE attempt=?1 AND thread=?2 AND turn=?3 AND response=?4"
    };
    Ok(db
        .prepare_cached(query)?
        .query_row(args, |row| row.get::<_, Option<i64>>(0))
        .optional()?
        .flatten()
        .map(|millis| RequestOccurrence::response(millis, true)))
}

fn write_occurrence(
    db: &Connection,
    key: (&str, &str, &str),
    time: Option<RequestOccurrence>,
) -> Result<()> {
    db.prepare_cached(
        "UPDATE token_agent_requests SET meter=json_set(meter, '$.occurrence', json(?4))
         WHERE thread=?1 AND turn=?2 AND response=?3",
    )?
    .execute(params![key.0, key.1, key.2, serde_json::to_string(&time)?])?;
    Ok(())
}

/// Only the explicit history job or the live completion may add a fallback.
/// Other writes recheck uniqueness and can revoke a fallback, including when a
/// late root/child response or a second attempt binding appears. Exact times
/// are never written or removed here. Returns whether a fallback is in use.
pub(super) fn reconcile(db: &Connection, attempt: &str, add: bool) -> Result<bool> {
    let Some((thread, turn, ambiguous, legacy, process_start, completed, sent_ms)) = db
        .prepare_cached(
            "SELECT a.thread, a.turn,
                    EXISTS(SELECT 1 FROM token_agent_attempts other
                           WHERE other.thread=a.thread AND other.turn=a.turn AND other.id<>a.id)
                       OR EXISTS(SELECT 1 FROM token_feishu_rejected_native_keys gap WHERE gap.attempt=a.id),
                    f.attempt IS NULL AND a.rollout IS NULL AND coalesce(a.process_pid > 0, 0),
                    a.process_start, coalesce(f.turn_completed, 0), f.turn_sent_ms
             FROM token_agent_attempts a JOIN token_agent_turns t
                  ON t.thread=a.thread AND t.turn=a.turn AND t.attempt=a.id
             LEFT JOIN token_feishu_attempt_launch f ON f.attempt=a.id
             WHERE a.id=?1 AND a.source='feishu' AND t.source=a.source",
        )?
        .query_row([attempt], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, bool>(2)?,
                row.get::<_, bool>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, bool>(5)?,
                row.get::<_, Option<i64>>(6)?,
            ))
        })
        .optional()?
    else {
        return Ok(false);
    };

    let mut query = db.prepare_cached(
        "SELECT q.thread, q.turn, q.response, q.meter, q.conflict IS NULL
         FROM token_agent_turns t INDEXED BY token_agent_turns_attempt
         CROSS JOIN token_agent_requests q ON q.thread=t.thread AND q.turn=t.turn
         WHERE t.attempt=?1 LIMIT 2",
    )?;
    let mut rows = query.query([attempt])?;
    let single = if !ambiguous && let Some(row) = rows.next()? {
        if row.get_ref(0)?.as_str()? == thread
            && row.get_ref(1)?.as_str()? == turn
            && row.get::<_, bool>(4)?
        {
            let meter: RequestMeter = serde_json::from_str(row.get_ref(3)?.as_str()?)?;
            let response = row.get::<_, String>(2)?;
            (meter.counts.valid() && rows.next()?.is_none()).then_some((response, meter))
        } else {
            None
        }
    } else {
        None
    };
    drop(rows);
    let Some((response, meter)) = single else {
        db.prepare_cached(
            "UPDATE token_agent_requests SET meter=json_remove(meter, '$.occurrence')
             WHERE thread=?1 AND turn=?2 AND json_type(meter, '$.occurrence.start_source')='text'",
        )?
        .execute(params![thread, turn])?;
        return Ok(false);
    };
    if !add
        || meter
            .occurrence
            .is_some_and(|time| time.start_source.is_none())
    {
        return Ok(meter
            .occurrence
            .is_some_and(|time| time.start_source.is_some()));
    }

    let evidence = if legacy {
        process_start
            .as_deref()
            .and_then(legacy_launch)
            .map(|millis| {
                RequestOccurrence::request_start(
                    millis,
                    RequestStartSource::FeishuEphemeralProcessStart,
                )
            })
    } else if completed {
        sent_ms.filter(|&millis| millis > 0).map(|millis| {
            RequestOccurrence::request_start(millis, RequestStartSource::FeishuTurnSent)
        })
    } else {
        None
    };
    let next = RequestOccurrence::merge(meter.occurrence, evidence);
    if next != meter.occurrence {
        write_occurrence(db, (&thread, &turn, &response), next)?;
    }
    Ok(next.is_some())
}
