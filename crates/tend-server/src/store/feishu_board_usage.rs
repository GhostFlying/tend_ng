use super::{Store, feishu_usage};
use super::{feishu::AssessmentRecoveryProof, feishu_board::BoardRun};
use anyhow::{Result, ensure};
use rusqlite::{OptionalExtension, params};
use serde_json::Value;

impl Store {
    pub(crate) fn board_interrupted_process(
        &self,
        run: &BoardRun,
    ) -> Result<Option<codex_app::ProcessIdentity>> {
        let last = self
            .db
            .query_row(
                "SELECT r.state,a.process_pid,a.process_start FROM feishu_board_runs r
             JOIN token_agent_attempts a ON a.id=r.id AND a.source='feishu'
             WHERE r.owner_identity=?1 AND r.chat_id=?2 ORDER BY a.rowid DESC LIMIT 1",
                params![run.owner, run.chat_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        codex_app::ProcessIdentity {
                            pid: r.get(1)?,
                            started_at: r.get(2)?,
                        },
                    ))
                },
            )
            .optional()?;
        Ok(last.and_then(|(state, process)| {
            matches!(
                state.as_str(),
                "interrupted" | "superseded" | "untracked" | "muted" | "ignored"
            )
            .then_some(process)
        }))
    }

    pub(crate) fn record_board_meter_proof(
        &self,
        run: &BoardRun,
        proof: &AssessmentRecoveryProof,
    ) -> Result<()> {
        ensure!(self.db.execute(
            "UPDATE feishu_board_runs SET recovery_proof=?4 WHERE id=?1 AND owner_identity=?2 AND chat_id=?3 AND state='running'",
            params![run.id, run.owner, run.chat_id, serde_json::to_string(proof)?])? == 1, "board_run_stale");
        Ok(())
    }

    pub(crate) fn board_assessment_usage(&self, owner: &str, chat: &str) -> Result<Value> {
        let usage = feishu_usage::scoped_detail(&self.db, owner, chat,
            "SELECT id AS attempt, row_number() OVER (ORDER BY started_at,id) AS revision, started_at
             FROM feishu_board_runs WHERE owner_identity=?1 AND chat_id=?2")?;
        Ok(serde_json::to_value(usage)?)
    }
}
