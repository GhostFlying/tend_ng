use anyhow::Result;
use protocol::{IssueInputReceipt, IssueInputReceiptState, IssueInputReceipts};
use rusqlite::Connection;

pub(super) fn record(db: &Connection, input: &str, source: &str) -> Result<()> {
    // The scheduler has selected its real window. Stamp the resulting
    // receipt without changing the wake, intake order or flush membership.
    db.execute(
        "UPDATE issue_inputs AS accepted SET
            message_batch_id = coalesce((
                SELECT p.message_batch_id FROM issue_inputs p
                WHERE p.task_id = accepted.task_id AND p.run_id IS NULL AND p.review_intake_blocked=0
                  AND p.wake_at = accepted.wake_at AND p.message_batch_id IS NOT NULL
                ORDER BY p.rowid LIMIT 1
            ), accepted.id),
            message_due_at = accepted.wake_at,
            message_source_issue = ?2
         WHERE accepted.id = ?1",
        (input, source),
    )?;
    Ok(())
}

pub(super) fn outstanding(db: &Connection, issue: &str) -> Result<Option<IssueInputReceipts>> {
    let observed_at_ms = super::coordination::input_cutoff(db)?;
    // Scope the input's *source* to the displayed tree, then group by its
    // actual recipient. One child note can have a different delivery to each
    // ancestor, and the anchor can be older than the newest message page.
    let batches = db
        .prepare_cached(&receipt_query())?
        .query_map((issue, observed_at_ms), |row| {
            Ok(IssueInputReceipt {
                task_id: row.get(0)?,
                batch_id: row.get(1)?,
                after_message_id: row.get(2)?,
                message_count: row.get(3)?,
                recipient_name: row.get(4)?,
                due_at_ms: row.get(5)?,
                state: if row.get(6)? {
                    IssueInputReceiptState::Delayed
                } else {
                    IssueInputReceiptState::Queued
                },
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((!batches.is_empty()).then_some(IssueInputReceipts {
        observed_at_ms,
        batches,
    }))
}

fn receipt_query() -> String {
    format!(
        "{}, pending AS (
        SELECT p.task_id, p.message_batch_id, m.id AS message_id, p.message_due_at,
               count(*) OVER batch AS message_count,
               row_number() OVER (batch ORDER BY m.seq DESC) AS tail,
               min(CASE WHEN p.wake_at > ?2 THEN 1 ELSE 0 END) OVER batch AS delayed
        FROM tree
        CROSS JOIN issue_inputs p ON p.message_source_issue = tree.id
        JOIN issue_messages m ON m.id = p.payload->'message'->>'id'
            AND m.issue_id = tree.id
        WHERE p.run_id IS NULL AND p.review_intake_blocked=0 AND p.message_batch_id IS NOT NULL
          AND NOT EXISTS (
              SELECT 1 FROM issue_native_replies f
              WHERE f.message_id = m.id AND f.explicit_message_id IS NOT NULL
          )
        WINDOW batch AS (PARTITION BY p.task_id, p.message_batch_id)
     )
     SELECT p.task_id, p.message_batch_id, p.message_id, p.message_count,
            coalesce(a.contract->'placement'->'agent'->>'id', t.pinned_agent_id),
            p.message_due_at,
            p.delayed AND NOT EXISTS (SELECT 1 FROM issue_parks WHERE issue_id = t.issue_id)
        FROM pending p
        CROSS JOIN tasks t ON t.id = p.task_id
        CROSS JOIN issues recipient ON recipient.id = t.issue_id AND recipient.state != 'cancelled'
        LEFT JOIN runner_assignments a ON a.id = t.current_assignment
        WHERE p.tail = 1
        ORDER BY p.message_due_at, p.task_id, p.message_batch_id",
        super::issue_chat::TREE,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeline_receipts_search_the_pending_index_by_source_issue() -> Result<()> {
        let store = super::super::Store::test_fixture(std::path::Path::new(":memory:"))?;
        let mut query = store
            .db
            .prepare(&format!("EXPLAIN QUERY PLAN {}", receipt_query()))?;
        let plan = query
            .query_map(("issue", 0_i64), |r| r.get::<_, String>(3))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert!(
            plan.iter()
                .any(|step| step.contains("SEARCH p USING INDEX pending_message_receipts")),
            "{plan:#?}"
        );
        assert!(
            plan.iter()
                .any(|step| step.starts_with("SEARCH t USING INDEX")),
            "{plan:#?}"
        );
        Ok(())
    }
}
