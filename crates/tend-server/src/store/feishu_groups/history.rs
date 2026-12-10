use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Transaction, named_params, params};

use super::{Store, report_copies};

pub(in crate::store) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "ALTER TABLE issue_group_bindings ADD COLUMN history_end INTEGER;
        ALTER TABLE issue_group_outbox ADD COLUMN single_content TEXT;
        ALTER TABLE issue_group_outbox ADD COLUMN legacy_preview INTEGER NOT NULL DEFAULT 0;
        UPDATE issue_group_outbox SET legacy_preview=1 WHERE provider_id IS NULL AND skipped=0;
        ALTER TABLE issue_group_report_parts ADD COLUMN attempted_at INTEGER;
        ALTER TABLE issue_group_report_parts ADD COLUMN attempt_app TEXT;
        ALTER TABLE issue_group_report_parts ADD COLUMN scan_page TEXT;
        ALTER TABLE issue_group_report_parts ADD COLUMN scan_thread TEXT;",
    )?;
    Ok(())
}

pub(super) fn stage(db: &Connection, issue: &str, binding: &str) -> Result<()> {
    db.execute(
        include_str!("history.sql"),
        named_params! {":issue":issue, ":binding":binding},
    )?;
    // Reuse the same explicit-post/report classification as live dispatch.
    let mut copies = db.prepare_cached("SELECT m.id,m.run_id FROM issue_group_outbox o
        JOIN issue_messages m ON m.id=o.source JOIN runner_operations op ON op.id=m.id
        WHERE o.binding=? AND o.kind='message_post' AND op.operation->'action'->>'kind'='post_issue_message'
          AND NOT coalesce(op.operation->'action'->>'independent',0)")?;
    for row in copies.query_map([binding], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })? {
        let (id, run) = row?;
        report_copies::stage_post(db, &id, &run)?;
    }
    db.execute(
        "UPDATE issue_group_bindings SET history_end=coalesce((
        SELECT max(seq) FROM issue_group_outbox WHERE binding=?1),0) WHERE id=?1",
        [binding],
    )?;
    Ok(())
}

const WITHDRAWN_QUESTION: &str = "SELECT o.seq FROM issue_group_outbox o
    JOIN attentions a ON a.id=o.source
    JOIN issue_group_bindings b ON b.id=o.binding
    WHERE o.kind='attention' AND o.proposal_version IS NULL AND b.creation_key IS NOT NULL
      AND b.review_url IS NULL AND NOT EXISTS(SELECT 1 FROM issue_group_origins g WHERE g.binding=b.id)
      AND (a.withdrawal_operation_id IS NOT NULL OR a.cleared_by_message_id IS NOT NULL OR a.closed_by_user_id IS NOT NULL)";

pub(crate) struct PartAttempt {
    pub started: i64,
    pub sender: String,
    pub page: Option<String>,
    pub thread: Option<String>,
}

impl Store {
    pub(crate) fn settle_withdrawn_group_questions(&self, binding: &str) -> Result<()> {
        // Keep known receipts and recover attempted marked parts by their
        // history markers. Legacy singles have no message-specific marker:
        // retire them without retransmitting or claiming a provider receipt,
        // and keep their frozen bytes when the result was unknown.
        let candidates = format!(
            "{WITHDRAWN_QUESTION}
            AND o.binding=?1 AND o.provider_id IS NULL AND NOT o.skipped
                AND NOT EXISTS(SELECT 1 FROM issue_group_report_parts p WHERE p.seq=o.seq
                  AND (p.attempted_at IS NOT NULL OR p.provider_id IS NOT NULL))"
        );
        if self.db.prepare_cached(&candidates)?.exists([binding])? {
            self.db.execute(
                &format!("UPDATE issue_group_outbox SET skipped=1 WHERE seq IN ({candidates})"),
                [binding],
            )?;
        }
        Ok(())
    }

    pub(crate) fn withdrawn_group_question(&self, seq: i64) -> Result<bool> {
        Ok(self
            .db
            .prepare_cached(&format!("{WITHDRAWN_QUESTION} AND o.seq=?1"))?
            .exists([seq])?)
    }

    pub(crate) fn pending_group_history(&self, binding: &str) -> Result<Option<i64>> {
        Ok(self.db.query_row(
            "SELECT min(o.seq) FROM issue_group_bindings b
            JOIN issue_group_outbox o ON o.binding=b.id AND o.seq<=b.history_end
            WHERE b.id=? AND o.provider_id IS NULL AND o.skipped=0",
            [binding],
            |r| r.get(0),
        )?)
    }

    // Use the persisted original or its activity anchor. In particular a
    // multipart formal report does not necessarily have an Issue message.
    pub(crate) fn history_reference(&self, seq: i64) -> Result<(Option<String>, Option<String>)> {
        Ok(self.db.query_row("SELECT coalesce(m.id,'delivery-'||e.seq),
            CASE WHEN o.kind='attention_answer' OR m.author='user' THEN '部署者'
                 WHEN o.kind='report_parts' AND m.id IS NOT NULL THEN m.author
                 WHEN m.id IS NULL THEN a.contract->'placement'->'agent'->>'id' END
            FROM issue_group_outbox o LEFT JOIN issue_messages m ON m.id=o.source
              AND o.kind IN ('message_post','report_parts')
            LEFT JOIN runner_operations op ON op.id=o.source
            LEFT JOIN runner_assignments a ON a.id=op.operation->>'assignment_id'
            LEFT JOIN issue_delivery_entries e ON e.kind='activity' AND e.source_key=CASE o.kind
                WHEN 'report_parts' THEN json_array('report',o.source)
                WHEN 'attention' THEN json_array('decision_route',o.source)
                WHEN 'attention_answer' THEN json_array('answer',o.source)
                WHEN 'artifact' THEN json_array('artifact',o.source)
                WHEN 'proposal_revision' THEN json_array('proposal',
                    (SELECT attention_id FROM proposal_versions WHERE operation_id=o.source),o.proposal_version) END
            WHERE o.seq=?", [seq], |r|Ok((r.get(0)?,r.get(1)?)))?)
    }

    pub(crate) fn legacy_group_preview(&self, seq: i64) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT legacy_preview FROM issue_group_outbox WHERE seq=?",
            [seq],
            |r| r.get(0),
        )?)
    }

    pub(crate) fn group_part_attempt(
        &self,
        seq: i64,
        part: i64,
        app: &str,
    ) -> Result<Option<PartAttempt>> {
        Ok(self.db.query_row(
            &format!("UPDATE issue_group_report_parts SET attempted_at=coalesce(attempted_at,unixepoch()),
            attempt_app=coalesce(attempt_app,?3) WHERE seq=?1 AND part=?2 AND provider_id IS NULL
              AND (attempted_at IS NOT NULL OR NOT EXISTS({WITHDRAWN_QUESTION} AND o.seq=?1))
            RETURNING attempted_at,attempt_app,scan_page,scan_thread"),
            params![seq, part, app],
            |r| {
                Ok(PartAttempt {
                    started: r.get(0)?,
                    sender: r.get(1)?,
                    page: r.get(2)?,
                    thread: r.get(3)?,
                })
            },
        ).optional()?)
    }

    pub(crate) fn group_part_scan(
        &self,
        seq: i64,
        part: i64,
        thread: Option<&str>,
        page: Option<&str>,
    ) -> Result<()> {
        self.db.execute(
            "UPDATE issue_group_report_parts SET scan_page=?3,scan_thread=?4,
            attempted_at=CASE WHEN ?3 IS NOT NULL THEN attempted_at END,
            attempt_app=CASE WHEN ?3 IS NOT NULL THEN attempt_app END
            WHERE seq=?1 AND part=?2 AND provider_id IS NULL",
            params![seq, part, page, thread],
        )?;
        Ok(())
    }
}
