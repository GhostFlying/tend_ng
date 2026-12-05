use super::Store;
use anyhow::Result;
use rusqlite::{Connection, params};

pub(crate) fn stage_post(db: &Connection, message: &str, run: &str) -> Result<()> {
    db.execute(
        &format!("WITH consumed AS ({}) INSERT INTO issue_group_post_decisions(seq,run_id)
         SELECT post.seq,m.run_id FROM issue_messages m
         JOIN issues i ON i.id=m.issue_id AND i.parent_issue_id IS NULL
         JOIN issue_group_bindings b ON b.issue_id=i.id AND b.review_url IS NULL AND b.state!='stopped'
         JOIN issue_group_outbox post ON post.binding=b.id AND post.kind='message_post' AND post.source=m.id
         WHERE m.id=:message AND m.run_id=:run AND (m.reply_to IS NULL OR m.reply_to=(
             SELECT CASE WHEN count(*)=1 THEN min(input.payload->'message'->>'id') END
             FROM consumed ids JOIN issue_inputs input ON input.id=ids.id
             WHERE input.run_id=:run AND input.payload->>'kind'='issue_message'))",
             crate::store::coordination::CONSUMED_INPUTS),
        rusqlite::named_params! {":message":message,":run":run},
    )?;
    Ok(())
}

pub(super) fn classify(
    db: &Connection,
    seq: i64,
    run: &str,
    historical: bool,
) -> Result<Option<i64>> {
    // A new group cannot quote another room's provider IDs. When both targets
    // become NULL, use the original delivery routes to distinguish an explicit
    // reply from a duplicate of an unquoted report.
    let report = db.query_row(
        "SELECT CASE WHEN count(*)=1 THEN min(delivery.seq) END
         FROM issue_group_outbox post CROSS JOIN issue_messages m ON m.id=post.source
         CROSS JOIN runner_operations op ON op.operation->>'run_id'=?2 AND op.operation->'action'->>'kind'='report_issue'
         CROSS JOIN issue_reports r ON r.id=op.id AND r.issue_id=m.issue_id AND r.summary=m.text
         CROSS JOIN issue_group_outbox delivery ON delivery.binding=post.binding
             AND delivery.kind='report_parts' AND delivery.source=r.id
         WHERE post.seq=?1 AND post.reply_id IS delivery.reply_id
           AND m.reply_to IS op.operation->'action'->>'reply_to'
           AND (NOT ?3 OR NOT EXISTS (
               SELECT 1 FROM issue_group_bindings old
               LEFT JOIN issue_group_outbox p ON p.binding=old.id AND p.kind='message_post' AND p.source=m.id
               LEFT JOIN issue_group_outbox d ON d.binding=old.id AND d.kind='report_parts' AND d.source=r.id
               WHERE old.issue_id=m.issue_id AND old.review_url IS NULL AND old.id!=post.binding
                 AND (p.seq IS NOT NULL OR d.seq IS NOT NULL)
                 AND (p.seq IS NULL OR d.seq IS NULL OR p.reply_id IS NOT d.reply_id OR p.provider_id IS NOT NULL)))
           AND (NOT ?3 OR NOT EXISTS (SELECT 1 FROM issue_group_inbox f
               WHERE f.local_id=m.reply_to AND NOT EXISTS (
                   SELECT 1 FROM issue_group_outbox d WHERE d.binding=f.binding
                     AND d.kind='report_parts' AND d.source=r.id AND d.reply_id=f.provider_id)))",
        params![seq, run, historical],
        |row| row.get::<_, Option<i64>>(0),
    )?;
    if report.is_none() {
        db.execute("DELETE FROM issue_group_post_decisions WHERE seq=?", [seq])?;
    }
    Ok(report)
}

impl Store {
    pub(crate) fn group_report_copy(&self, seq: i64, report: i64) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "UPDATE issue_group_post_decisions SET report_seq=?2 WHERE seq=?1",
            params![seq, report],
        )?;
        tx.execute("UPDATE issue_group_outbox SET skipped=1 WHERE seq=?", [seq])?;
        tx.commit()?;
        Ok(())
    }
}
