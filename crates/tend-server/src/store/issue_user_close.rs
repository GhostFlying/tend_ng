use super::{Store, attention, board, issue_chat};
use anyhow::Result;
use protocol::{IssueCloseAvailability, IssueUserCloseReceipt};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

pub(super) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE issue_user_closures (
             id TEXT PRIMARY KEY,
             issue_id TEXT NOT NULL REFERENCES issues(id),
             review_attention_id TEXT NOT NULL UNIQUE REFERENCES attentions(id),
             transition_seq INTEGER NOT NULL UNIQUE REFERENCES issue_activity(seq),
             recorded_ms INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec')*1000 AS INTEGER))
         );
         ALTER TABLE attentions ADD COLUMN closed_by_user_id TEXT REFERENCES issue_user_closures(id);
         DROP INDEX board_open_attentions;
         CREATE INDEX board_open_attentions ON attentions(issue_id)
         WHERE question_seq IS NOT NULL AND answer_input_id IS NULL AND withdrawal_operation_id IS NULL
           AND cleared_by_message_id IS NULL AND closed_by_user_id IS NULL;
         CREATE TRIGGER main_channel_review_closed AFTER UPDATE OF closed_by_user_id ON attentions
         WHEN OLD.closed_by_user_id IS NULL AND NEW.closed_by_user_id IS NOT NULL BEGIN
             INSERT INTO main_channel_events(binding,message,kind)
             SELECT b.id,m.id,'withdrawn' FROM main_channel_bindings b
             JOIN chat_messages m ON m.seq=NEW.question_seq AND m.chat_id='main' WHERE b.enabled;
         END;
         CREATE TRIGGER activity_dialogue_review_closed AFTER UPDATE OF closed_by_user_id ON attentions
         WHEN OLD.closed_by_user_id IS NULL AND NEW.closed_by_user_id IS NOT NULL BEGIN
             INSERT INTO activity_prompt_refresh VALUES(NEW.issue_id,NEW.id);
         END;",
    )?;
    // Keep the v125 migration immutable. Extend the current dialogue projection:
    // a user closure is visible by default, and its question is no longer active.
    let view: String = tx.query_row(
        "SELECT sql FROM sqlite_schema WHERE name='activity_dialogue_source' AND type='view'",
        [],
        |row| row.get(0),
    )?;
    let view = view
        .replace(
            "WHEN 'report' THEN",
            "WHEN 'user_closed' THEN 1\n          WHEN 'report' THEN",
        )
        .replace(
            "a.cleared_by_message_id IS NULL",
            "a.cleared_by_message_id IS NULL AND a.closed_by_user_id IS NULL",
        );
    tx.execute_batch(&format!("DROP VIEW activity_dialogue_source; {view}"))?;
    Ok(())
}

pub(crate) enum CloseResult {
    Missing,
    Blocked(IssueCloseAvailability),
    Recorded(IssueUserCloseReceipt),
}

fn current_review(db: &Connection, issue: &str) -> Result<Option<String>> {
    // Only the explicit investigation review marks a question as review.
    // Another question can reference the very same report, even with the
    // same text, and still require its own separate answer.
    Ok(db.query_row(&format!(
        "SELECT a.id FROM attentions a
         JOIN issues i ON i.id=a.issue_id JOIN tasks t ON t.id=a.task_id
         JOIN attention_report_dependencies d ON d.attention_id=a.id
         JOIN issue_reports report ON report.id=d.report_id AND report.issue_id=i.id
         JOIN investigation_conclusions review ON review.message_id=report.id AND review.issue_id=i.id
                                              AND review.review_attention_id=a.id
         WHERE i.id=?1 AND t.status='waiting'
           AND t.id=(SELECT id FROM admitted_tasks WHERE issue_id=i.id ORDER BY rowid DESC LIMIT 1)
           AND ({}) AND ({})
           AND a.answer_input_id IS NULL AND a.withdrawal_operation_id IS NULL
           AND a.cleared_by_message_id IS NULL AND a.closed_by_user_id IS NULL
           AND EXISTS (SELECT 1 FROM issue_report_publications pub WHERE pub.report_id=report.id)
           AND NOT EXISTS (SELECT 1 FROM report_artifacts f JOIN artifacts orig ON orig.id=f.artifact_id
                           WHERE f.report_id=report.id AND NOT orig.available)
           AND NOT EXISTS (SELECT 1 FROM report_revisions x WHERE x.previous_report_id=report.id)
           AND NOT EXISTS (SELECT 1 FROM investigation_conclusions next WHERE next.corrects=report.id)
         ORDER BY report.rowid DESC,a.rowid DESC LIMIT 1",
        attention::LIVE_TARGET, attention::ORDINARY_ROUTED),
        [issue],
        |row| row.get(0),
    ).optional()?)
}

pub(super) fn availability(
    db: &Connection,
    issue: &str,
    state: &str,
) -> Result<IssueCloseAvailability> {
    use IssueCloseAvailability::*;
    match state {
        "open" => {}
        "closed" => return Ok(Closed),
        "cancelled" => return Ok(Cancelled),
        _ => return Ok(NotReviewing),
    }
    let (running, queued, parked): (bool, bool, bool) = db.query_row(
        &format!(
            "{}, work AS MATERIALIZED (
                 SELECT t.id,t.status,t.current_assignment FROM tree JOIN tasks t ON t.issue_id=tree.id
             )
             SELECT EXISTS (SELECT 1 FROM work w WHERE w.status='running'
                         OR EXISTS(SELECT 1 FROM task_runs r WHERE r.task_id=w.id AND r.assignment_id=w.current_assignment
                                   AND r.observation->>'$.phase.state'='started')),
                    EXISTS (SELECT 1 FROM work w WHERE w.status IN
                                ('schedule_queued','awaiting_assignment','reserved','awaiting_receipt','accepted')
                         OR EXISTS(SELECT 1 FROM task_controls c WHERE c.task_id=w.id AND c.state='pending'
                                   AND c.action->>'kind'='stop')
                         OR EXISTS(SELECT 1 FROM issue_inputs p WHERE p.task_id=w.id AND p.run_id IS NULL AND NOT p.withheld)
                         OR (w.status='waiting' AND (
                             EXISTS(SELECT 1 FROM owner_timers timer WHERE timer.task_id=w.id AND timer.state='active')
                             OR EXISTS(SELECT 1 FROM external_watches watch WHERE watch.task_id=w.id AND watch.mode='wait' AND watch.state='active')))
                         OR (w.status='waiting' AND coalesce((SELECT r.observation->>'$.phase.queued_input'
                                   FROM task_runs r WHERE r.task_id=w.id AND r.assignment_id=w.current_assignment
                                   ORDER BY r.rowid DESC LIMIT 1),0))),
                    EXISTS (SELECT 1 FROM issue_parks WHERE issue_id=?1)",
            issue_chat::TREE),
        [issue],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if running {
        return Ok(Running);
    }
    if queued {
        return Ok(Queued);
    }
    if parked {
        return Ok(NotReviewing);
    }
    Ok(current_review(db, issue)?.map_or(NotReviewing, |attention_id| Available { attention_id }))
}

impl Store {
    pub(crate) fn user_close_issue(
        &mut self,
        issue: &str,
        attention_id: &str,
    ) -> Result<CloseResult> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let state: Option<String> = tx
            .query_row("SELECT state FROM issues WHERE id=?1", [issue], |r| {
                r.get(0)
            })
            .optional()?;
        let Some(state) = state else {
            return Ok(CloseResult::Missing);
        };
        // The immutable review identity is the idempotency key. Replay after
        // a later reopen is still inert and reports the current business state.
        if let Some(id) = tx
            .query_row(
                "SELECT id FROM issue_user_closures WHERE issue_id=?1 AND review_attention_id=?2",
                params![issue, attention_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            return Ok(CloseResult::Recorded(IssueUserCloseReceipt {
                id,
                issue_state: state,
            }));
        }
        let status = availability(&tx, issue, &state)?;
        match status {
            IssueCloseAvailability::Available {
                attention_id: current,
            } if current == attention_id => {}
            IssueCloseAvailability::Available { .. } => {
                return Ok(CloseResult::Blocked(IssueCloseAvailability::ReviewChanged));
            }
            blocked => return Ok(CloseResult::Blocked(blocked)),
        }

        let id = protocol::new_id();
        tx.execute(
            "UPDATE issues SET state='closed' WHERE id=?1 AND state='open'",
            [issue],
        )?;
        tx.execute(
            "INSERT INTO issue_user_closures(id,issue_id,review_attention_id,transition_seq)
             VALUES (?1,?2,?3,(SELECT max(seq) FROM issue_activity
                   WHERE issue_id=?2 AND task_id IS NULL AND previous='open' AND current='closed'))",
            params![id, issue, attention_id],
        )?;
        tx.execute(
            "UPDATE attentions SET closed_by_user_id=?1, pending_parent_issue_id=NULL
             WHERE id=?2 AND answer_input_id IS NULL AND withdrawal_operation_id IS NULL
               AND cleared_by_message_id IS NULL AND closed_by_user_id IS NULL",
            params![id, attention_id],
        )?;
        board::commit(tx)?;
        crate::main_channels::wake_outbound();
        Ok(CloseResult::Recorded(IssueUserCloseReceipt {
            id,
            issue_state: "closed".into(),
        }))
    }
}

// A stopped Runner can still cache the original wait. Reconcile it when
// serving a real input to that Task, without sending an idle wake or input.
pub(super) fn waits_for_delivery(
    db: &Connection,
    assignment: &str,
) -> Result<Vec<protocol::ClosedReviewWait>> {
    Ok(db
        .prepare_cached(
            "SELECT a.id,a.closed_by_user_id
         FROM runner_assignments r JOIN attentions a ON a.task_id=r.task_id
         WHERE r.id=?1 AND a.closed_by_user_id IS NOT NULL ORDER BY a.rowid",
        )?
        .query_map([assignment], |row| {
            Ok(protocol::ClosedReviewWait {
                attention_id: row.get(0)?,
                closure_id: row.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests;
