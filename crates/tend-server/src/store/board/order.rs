use super::{read_attentions, read_progress};
use anyhow::Result;
use protocol::BoardStage;
use rusqlite::{Connection, Transaction, params};

// The two ordered streams are disjoint. A deadline is a second key only
// once it has actually elapsed. Keep the seek and limit ahead of card joins.
pub(super) const BOARD_KEYS: &str = "WITH keys AS (
    SELECT i.id, i.board_entry_key AS entry_ms FROM issues i
    WHERE (i.board_entry_key, i.id) < (?2, ?3)
      AND (i.board_ready_at IS NULL OR i.board_ready_at > ?1)
      AND (NOT ?4 OR i.parent_issue_id IS NULL)
      AND (?5 IS NULL OR EXISTS (
            SELECT 1 FROM chat_messages m WHERE m.seq = i.source_seq AND m.chat_id = ?5))
    UNION ALL
    SELECT i.id, i.board_ready_at AS entry_ms FROM issues i
    WHERE i.board_ready_at <= ?1 AND (i.board_ready_at, i.id) < (?2, ?3)
      AND (NOT ?4 OR i.parent_issue_id IS NULL)
      AND (?5 IS NULL OR EXISTS (
            SELECT 1 FROM chat_messages m WHERE m.seq = i.source_seq AND m.chat_id = ?5))
)";

// Install only after the main schema is ready. The dirty set is in memory on
// each connection, participates in the surrounding transaction and is empty
// again after either commit or rollback. None of these triggers write to WAL.
pub(crate) fn install_tracking(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TEMP TABLE board_dirty (id TEXT PRIMARY KEY, created INTEGER NOT NULL DEFAULT 0) WITHOUT ROWID;
         CREATE TEMP TRIGGER board_new_issue AFTER INSERT ON main.issues BEGIN
             INSERT INTO board_dirty(id, created) VALUES (NEW.id, 1)
             ON CONFLICT(id) DO UPDATE SET created = 1;
         END;
         CREATE TEMP TRIGGER board_issue_state AFTER UPDATE OF state ON main.issues
         WHEN OLD.state IS NOT NEW.state BEGIN
             INSERT INTO board_dirty(id) VALUES (NEW.id) ON CONFLICT(id) DO NOTHING;
         END;
         CREATE TEMP TRIGGER board_park_insert AFTER INSERT ON main.issue_parks BEGIN
             INSERT INTO board_dirty(id) VALUES (NEW.issue_id) ON CONFLICT(id) DO NOTHING;
         END;
         CREATE TEMP TRIGGER board_park_delete AFTER DELETE ON main.issue_parks BEGIN
             INSERT INTO board_dirty(id) VALUES (OLD.issue_id) ON CONFLICT(id) DO NOTHING;
         END;
         CREATE TEMP TRIGGER board_schedule_insert AFTER INSERT ON main.issue_schedules BEGIN
             INSERT INTO board_dirty(id) VALUES (NEW.issue_id) ON CONFLICT(id) DO NOTHING;
         END;
         CREATE TEMP TRIGGER board_schedule_state AFTER UPDATE OF state ON main.issue_schedules
         WHEN OLD.state IS NOT NEW.state BEGIN
             INSERT INTO board_dirty(id) VALUES (NEW.issue_id) ON CONFLICT(id) DO NOTHING;
         END;
         CREATE TEMP TRIGGER board_schedule_delete AFTER DELETE ON main.issue_schedules BEGIN
             INSERT INTO board_dirty(id) VALUES (OLD.issue_id) ON CONFLICT(id) DO NOTHING;
         END;
         CREATE TEMP TRIGGER board_new_task AFTER INSERT ON main.tasks BEGIN
             INSERT INTO board_dirty(id) VALUES (NEW.issue_id) ON CONFLICT(id) DO NOTHING;
         END;
         CREATE TEMP TRIGGER board_task_status AFTER UPDATE OF status, workspace_key ON main.tasks
         WHEN OLD.status IS NOT NEW.status OR OLD.workspace_key IS NOT NEW.workspace_key BEGIN
             INSERT INTO board_dirty(id) VALUES (NEW.issue_id) ON CONFLICT(id) DO NOTHING;
         END;
         CREATE TEMP TRIGGER board_schedule_control_insert AFTER INSERT ON main.task_controls
         WHEN NEW.state='pending' BEGIN
             INSERT INTO board_dirty(id) SELECT owner.issue_id FROM tasks owner
             WHERE owner.id=NEW.task_id AND EXISTS(SELECT 1 FROM tasks q
                 WHERE q.issue_id=owner.issue_id AND q.status='schedule_queued')
             ON CONFLICT(id) DO NOTHING;
         END;
         CREATE TEMP TRIGGER board_schedule_control_ack AFTER UPDATE OF state ON main.task_controls
         WHEN OLD.state='pending' AND NEW.state!='pending' BEGIN
             INSERT INTO board_dirty(id) SELECT owner.issue_id FROM tasks owner
             WHERE owner.id=NEW.task_id AND EXISTS(SELECT 1 FROM tasks q
                 WHERE q.issue_id=owner.issue_id AND q.status='schedule_queued')
             ON CONFLICT(id) DO NOTHING;
         END;
         CREATE TEMP TRIGGER board_new_run AFTER INSERT ON main.task_runs BEGIN
             INSERT INTO board_dirty(id) SELECT issue_id FROM tasks WHERE id = NEW.task_id AND status = 'waiting'
             ON CONFLICT(id) DO NOTHING;
         END;
         CREATE TEMP TRIGGER board_run_phase AFTER UPDATE OF observation ON main.task_runs
         WHEN OLD.observation IS NOT NEW.observation BEGIN
             INSERT INTO board_dirty(id) SELECT issue_id FROM tasks WHERE id = NEW.task_id AND status = 'waiting'
             ON CONFLICT(id) DO NOTHING;
         END;
         CREATE TEMP TRIGGER board_new_input AFTER INSERT ON main.issue_inputs
         WHEN NEW.run_id IS NULL BEGIN
             INSERT INTO board_dirty(id) SELECT issue_id FROM tasks WHERE id = NEW.task_id AND status = 'waiting'
             ON CONFLICT(id) DO NOTHING;
         END;
         CREATE TEMP TRIGGER board_input_readiness AFTER UPDATE OF task_id, run_id, wake_at ON main.issue_inputs
         WHEN OLD.task_id IS NOT NEW.task_id OR OLD.run_id IS NOT NEW.run_id OR OLD.wake_at IS NOT NEW.wake_at BEGIN
             INSERT INTO board_dirty(id) SELECT issue_id FROM tasks WHERE status = 'waiting' AND id IN (
                 CASE WHEN OLD.run_id IS NULL THEN OLD.task_id END,
                 CASE WHEN NEW.run_id IS NULL THEN NEW.task_id END
             ) ON CONFLICT(id) DO NOTHING;
         END;
         CREATE TEMP TRIGGER board_new_attention AFTER INSERT ON main.attentions
         WHEN NEW.question_seq IS NOT NULL AND NEW.answer_input_id IS NULL AND NEW.withdrawal_operation_id IS NULL AND NEW.cleared_by_message_id IS NULL AND NEW.closed_by_user_id IS NULL BEGIN
             INSERT INTO board_dirty(id) VALUES (NEW.issue_id) ON CONFLICT(id) DO NOTHING;
         END;
         CREATE TEMP TRIGGER board_attention_status AFTER UPDATE OF question_seq, answer_input_id, withdrawal_operation_id, cleared_by_message_id, closed_by_user_id ON main.attentions
         WHEN (OLD.question_seq IS NOT NULL AND OLD.answer_input_id IS NULL AND OLD.withdrawal_operation_id IS NULL AND OLD.cleared_by_message_id IS NULL AND OLD.closed_by_user_id IS NULL)
           != (NEW.question_seq IS NOT NULL AND NEW.answer_input_id IS NULL AND NEW.withdrawal_operation_id IS NULL AND NEW.cleared_by_message_id IS NULL AND NEW.closed_by_user_id IS NULL) BEGIN
             INSERT INTO board_dirty(id) VALUES (NEW.issue_id) ON CONFLICT(id) DO NOTHING;
         END;",
    )?;
    Ok(())
}

pub(crate) fn commit(tx: Transaction<'_>) -> Result<()> {
    refresh(&tx)?;
    tx.commit()?;
    crate::feishu::wake_issue_groups();
    Ok(())
}

/// Finalize a transaction that can mutate any of the board's input facts.
/// Timed write paths call this before the existing timing::commit.
pub(crate) fn refresh(tx: &Transaction<'_>) -> Result<()> {
    refresh_using(tx, || now(tx))
}

pub(crate) fn record_reopen(db: &Connection, issue: String) -> Result<()> {
    // Preserve this Issue's new entry even if the same receipt batch stops
    // the Run and closes it again. Other cards are projected only at commit.
    project(db, &[(issue, false)], now(db)?, EntryClock::Live)
}

fn refresh_using(
    tx: &Transaction<'_>,
    clock: impl FnOnce() -> rusqlite::Result<i64>,
) -> Result<()> {
    let affected = tx
        .prepare_cached(
            "WITH RECURSIVE affected(id) AS (
                 SELECT id FROM temp.board_dirty
                 UNION
                 SELECT i.parent_issue_id FROM affected a JOIN issues i ON i.id = a.id
                 WHERE i.parent_issue_id IS NOT NULL
             )
             SELECT a.id, COALESCE(d.created, 0)
             FROM affected a LEFT JOIN temp.board_dirty d ON d.id = a.id",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !affected.is_empty() {
        project(tx, &affected, clock()?, EntryClock::Live)?;
        tx.execute("DELETE FROM temp.board_dirty", [])?;
    }
    Ok(())
}

const NOW_MS: &str = "CAST(unixepoch('subsec') * 1000 AS INTEGER)";

fn now(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row(&format!("SELECT {NOW_MS}"), [], |row| row.get(0))
}

pub(super) fn snapshot_time(db: &Connection) -> rusqlite::Result<i64> {
    // Touch main so a deferred read transaction pins its WAL snapshot
    // before we sample the clock used for both selection and enrichment.
    db.query_row(
        &format!("SELECT {NOW_MS}, (SELECT 1 FROM issues LIMIT 1)"),
        [],
        |row| row.get(0),
    )
}

fn stage_key(stage: BoardStage) -> &'static str {
    match stage {
        BoardStage::Backlog => "backlog",
        BoardStage::Todo => "todo",
        BoardStage::InProgress => "in_progress",
        BoardStage::Waiting => "waiting",
        BoardStage::Done => "done",
        BoardStage::Cancelled => "cancelled",
    }
}

enum EntryClock {
    Live,
    Legacy,
}

pub(crate) fn reconcile_backlog(tx: &Transaction<'_>) -> Result<()> {
    let now = now(tx)?;
    let mut after = String::new();
    let mut batch = tx.prepare(
        "SELECT i.id FROM issues i WHERE i.id > ?1 AND i.state = 'open' ORDER BY i.id LIMIT 128",
    )?;
    loop {
        let affected = batch
            .query_map([&after], |row| Ok((row.get::<_, String>(0)?, false)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let Some((last, _)) = affected.last() else {
            return Ok(());
        };
        project(tx, &affected, now, EntryClock::Legacy)?;
        after.clone_from(last);
    }
}

fn project(
    db: &Connection,
    affected: &[(String, bool)],
    now: i64,
    clock: EntryClock,
) -> Result<()> {
    let ids = serde_json::to_string(&affected.iter().map(|(id, _)| id).collect::<Vec<_>>())?;
    let mut progress = read_progress(db, &ids)?;
    let attentions = read_attentions(db, &ids, matches!(clock, EntryClock::Live))?;
    let mut facts = db.prepare_cached(
        "SELECT i.state, i.board_stage, i.board_entered_at, i.board_ready_at
         FROM issues i WHERE i.id = ?1",
    )?;
    let mut update = db.prepare_cached(
        "UPDATE issues SET board_stage = ?2, board_entered_at = ?3, board_ready_at = ?4 WHERE id = ?1",
    )?;

    for (id, created) in affected {
        let (state, prior_stage, entered, deadline) = facts.query_row([id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, Option<i64>>(3)?,
            ))
        })?;
        let progress = progress.remove(id).unwrap_or_default();
        let stage = progress.stage(&state, attentions.contains_key(id), now);
        let next_deadline = (stage == BoardStage::Waiting)
            .then_some(progress.ready_at)
            .flatten();
        let stage = stage_key(stage);
        let matured = deadline.filter(|&time| time <= now);
        let effective_stage = if matured.is_some() {
            Some("todo")
        } else {
            prior_stage.as_deref()
        };
        let effective_entry = matured.or(entered);
        let next_entry = match clock {
            EntryClock::Live if *created || effective_stage.is_some_and(|prior| prior != stage) => {
                Some(now)
            }
            // A historical entry is evidence only for the stage it describes.
            EntryClock::Legacy if effective_stage != Some(stage) => None,
            _ => effective_entry,
        };
        if prior_stage.as_deref() != Some(stage)
            || entered != next_entry
            || deadline != next_deadline
        {
            update.execute(params![id, stage, next_entry, next_deadline])?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
