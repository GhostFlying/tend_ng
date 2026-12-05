use crate::store::Store;
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Transaction, params};

pub(in crate::store) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "ALTER TABLE issue_schedules ADD COLUMN group_notify INTEGER NOT NULL DEFAULT 0;
         ALTER TABLE schedule_occurrences ADD COLUMN group_notify INTEGER NOT NULL DEFAULT 0;
         CREATE VIEW scheduled_group_reports AS
         SELECT o.seq,r.id AS run_id,r.observation->>'$.phase' AS phase
         FROM issue_group_outbox o
         JOIN runner_operations op ON op.id=o.source
             AND op.operation->'action'->>'kind' IN ('report_issue','publish_investigation')
         JOIN task_runs r ON r.id=op.operation->>'run_id'
         JOIN schedule_occurrences s ON s.task_id=r.task_id AND s.group_notify
         JOIN issue_group_bindings b ON b.id=o.binding
         WHERE o.kind IN ('report','report_parts') AND b.creation_key IS NOT NULL AND b.review_url IS NULL;
         CREATE INDEX scheduled_group_report_operations ON runner_operations(operation->>'run_id')
         WHERE operation->'action'->>'kind' IN ('report_issue','publish_investigation');",
    )?;
    Ok(())
}

/// The stop receipt and fallback depend on the same transaction. A replay
/// never creates another delivery, and only an opted-in occurrence has one.
pub(in crate::store) fn enqueue(db: &Connection, run: &str) -> Result<()> {
    db.execute(
        "INSERT INTO issue_group_outbox(binding,kind,source)
         SELECT b.id,'scheduled_run',r.id FROM task_runs r
         JOIN schedule_occurrences s ON s.task_id=r.task_id AND s.group_notify
         JOIN issue_schedules d ON d.seq=s.schedule
         JOIN issue_group_bindings b ON b.issue_id=d.issue_id
         WHERE r.id=? AND b.state<>'stopped' AND b.creation_key IS NOT NULL AND b.review_url IS NULL
         ON CONFLICT(binding,kind,source) DO NOTHING",
        [run],
    )?;
    Ok(())
}

fn outcome_label(outcome: &str) -> &'static str {
    match outcome {
        "failed" => "本轮 Run 执行失败",
        "cancelled" => "本轮 Run 已取消",
        _ => "本轮 Run 已结束",
    }
}

impl Store {
    pub(super) fn scheduled_group_notice(
        &self,
        binding: &str,
        run: &str,
    ) -> Result<Option<String>> {
        let (schedule, outcome): (String, String) = self.db.query_row(
            "SELECT d.name,r.observation->>'$.phase.outcome' FROM task_runs r
             JOIN schedule_occurrences s ON s.task_id=r.task_id
             JOIN issue_schedules d ON d.seq=s.schedule WHERE r.id=?",
            [run],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        // Consult the exact destination's outbox, not just the existence of
        // a report or of a native final suppressed by the primary selector.
        // A staged, retrying or confirmed result already owns the delivery.
        let mut results = self.db.prepare_cached(
            "SELECT report.summary FROM issue_group_outbox o
             JOIN scheduled_group_reports route ON route.seq=o.seq
             JOIN issue_reports report ON report.id=o.source
             WHERE o.binding=?1 AND route.run_id=?2 AND NOT o.skipped
             UNION ALL
             SELECT m.text FROM issue_native_replies n
             JOIN issue_messages m ON m.id=coalesce(n.explicit_message_id,
                 CASE WHEN n.result_id IS NULL THEN n.message_id END)
             JOIN issue_group_outbox o ON o.binding=?1 AND o.kind IN ('message','message_post')
                  AND o.source=m.id AND NOT o.skipped
             WHERE n.run_id=?2 AND ?3='completed'",
        )?;
        for result in
            results.query_map(params![binding, run, outcome], |r| r.get::<_, String>(0))?
        {
            if !matches!(result?.trim(), "" | "<silent/>") {
                return Ok(None);
            }
        }
        Ok(Some(format!(
            "{} · {schedule}\nRun {run}",
            outcome_label(&outcome)
        )))
    }

    pub(crate) fn scheduled_report_status(&self, seq: i64) -> Result<Option<&'static str>> {
        let outcome = self
            .db
            .query_row(
                "SELECT phase->>'outcome' FROM scheduled_group_reports
             WHERE seq=? AND phase->>'outcome' IN ('failed','cancelled')",
                [seq],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        Ok(outcome.as_deref().map(outcome_label))
    }
}
