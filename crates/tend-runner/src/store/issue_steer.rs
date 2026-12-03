use super::Store;
use anyhow::{Result, ensure};
use codex_app::{Turn, TurnStatus};
use protocol::IssueSteerReceipt;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

pub(super) fn create_tables(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS local_issue_steers(
            input_id TEXT PRIMARY KEY REFERENCES local_issue_inputs(id),
            run_id TEXT NOT NULL REFERENCES local_runs(id), state TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS local_issue_steers_sending ON local_issue_steers(run_id)
            WHERE state='sending';",
    )?;
    db.pragma_update(None, "user_version", 11)?;
    Ok(())
}

impl Store {
    pub fn begin_issue_steer(
        &mut self,
        run: &str,
        assignment: &str,
    ) -> Result<Option<(String, String)>> {
        let next = self.0.query_row(
            "SELECT i.id,i.payload FROM local_issue_inputs i JOIN local_issue_steers s ON s.input_id=i.id
             WHERE s.run_id=?1 AND s.state='pending' AND i.id=(
                SELECT q.id FROM local_issue_inputs q WHERE q.assignment_id=?2 AND q.run_id IS NULL
                ORDER BY coalesce(q.order_seq, 0), q.rowid LIMIT 1)",
            params![run,assignment], |row| Ok((row.get::<_,String>(0)?,row.get(1)?)),
        ).optional()?;
        if let Some((id, _)) = &next {
            if self.0.execute(
                "UPDATE local_issue_steers SET state='sending' WHERE input_id=?1 AND state='pending'",
                [id],
            )? != 1 { return Ok(None); }
        }
        Ok(next)
    }

    pub fn sending_issue_steer(&self, run: &str) -> Result<Option<String>> {
        Ok(self
            .0
            .query_row(
                "SELECT input_id FROM local_issue_steers WHERE run_id=?1 AND state='sending'",
                [run],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn observe_issue_steer(&mut self, run: &str, input: &str) -> Result<()> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let observed = tx.execute("UPDATE local_issue_steers SET state='delivered' WHERE input_id=?1 AND run_id=?2 AND state='sending'",
            params![input,run])? == 1;
        if observed {
            let assignment = tx.query_row(
                "UPDATE local_issue_inputs SET run_id=?2 WHERE id=?1 AND run_id IS NULL RETURNING assignment_id",
                params![input,run], |row| row.get(0),
            )?;
            let ack = IssueSteerReceipt {
                received_ms: Some(tx.query_row(
                    "SELECT CAST(unixepoch('subsec')*1000 AS INTEGER)",
                    [],
                    |r| r.get(0),
                )?),
                event_id: protocol::new_id(),
                input_id: input.to_owned(),
                run_id: run.to_owned(),
                assignment_id: assignment,
            };
            tx.execute("INSERT INTO run_outbox(id,assignment_id,observation,record_kind) VALUES(?1,?2,?3,'issue_steered')",
                params![ack.event_id,ack.assignment_id,serde_json::to_string(&ack)?])?;
        }
        tx.commit()?;
        if observed {
            self.wake_sync();
        }
        Ok(())
    }

    pub fn queue_issue_steer(&self, run: &str, input: &str) -> Result<()> {
        self.0.execute("UPDATE local_issue_steers SET state='queued' WHERE input_id=?1 AND run_id=?2 AND state='sending'",
            params![input,run])?;
        Ok(())
    }

    pub fn reconcile_issue_steer(&mut self, run: &str, input: &str, history: &Turn) -> Result<()> {
        let mut users = history
            .items
            .iter()
            .filter(|item| item["type"] == "userMessage");
        if users.clone().any(|item| item["clientId"] == input) {
            return self.observe_issue_steer(run, input);
        }
        if history.status != TurnStatus::InProgress {
            ensure!(
                history.items_view.as_deref() == Some("full")
                    && users.clone().any(|item| item["clientId"] == run)
                    && users.all(|item| item["clientId"].is_string()),
                "original terminal turn lacks complete user-message identity"
            );
            self.queue_issue_steer(run, input)?;
        }
        Ok(())
    }
}
