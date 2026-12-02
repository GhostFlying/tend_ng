use anyhow::Result;
use protocol::WorkspaceStamp;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

pub(crate) fn migrate_assessment_sessions(db: &Connection) -> Result<()> {
    for (column, migration) in [
        (
            "material_revision",
            "ALTER TABLE feishu_assessment_attempts ADD COLUMN material_revision INTEGER",
        ),
        (
            "chat_rule_version",
            "ALTER TABLE feishu_assessment_attempts ADD COLUMN chat_rule_version INTEGER",
        ),
        (
            "recovery_proof",
            "ALTER TABLE feishu_assessment_attempts ADD COLUMN recovery_proof TEXT",
        ),
    ] {
        let exists = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('feishu_assessment_attempts') WHERE name=?1)",
            [column],
            |r| r.get::<_, bool>(0),
        )?;
        if !exists {
            db.execute_batch(migration)?;
        }
    }
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS feishu_assessment_sessions (
             suggestion_id TEXT PRIMARY KEY REFERENCES feishu_suggestions(id) ON DELETE CASCADE,
             thread TEXT NOT NULL UNIQUE, binding TEXT NOT NULL, home_stamp TEXT NOT NULL,
             last_attempt TEXT NOT NULL REFERENCES feishu_assessment_attempts(attempt),
             frontier TEXT, pending_frontier TEXT,
             covered_revision INTEGER, covered_rule_version INTEGER,
             feedback_revision INTEGER, feedback TEXT, blocked INTEGER NOT NULL DEFAULT 0
         ) WITHOUT ROWID;",
    )?;
    Ok(())
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct AssessmentRecoveryProof {
    pub home: WorkspaceStamp,
    pub input_sha256: String,
}
