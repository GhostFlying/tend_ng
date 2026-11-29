use super::{AssessmentResult, ContextJob, RETENTION, aux_first, current_material, read_evidence};
use crate::store::{Store, timing};
use anyhow::{Result, ensure};
use codex_app::ProcessIdentity;
use protocol::WorkspaceStamp;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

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

#[derive(Deserialize, Serialize)]
pub(crate) struct AssessmentHome {
    pub configured: PathBuf,
    pub stamp: WorkspaceStamp,
}

impl AssessmentHome {
    pub fn permits(&self, next: &Self) -> bool {
        self.stamp == next.stamp
            || (self.configured != next.configured && self.stamp.path != next.stamp.path)
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct AssessmentRecoveryProof {
    pub home: WorkspaceStamp,
    pub input_sha256: String,
}

pub(crate) struct AssessmentLaunch<'a> {
    pub owner: &'a str,
    pub job: &'a ContextJob,
    pub binding: &'a str,
    pub home: &'a AssessmentHome,
    pub last_attempt: Option<&'a str>,
    pub frontier: Option<&'a str>,
    pub pending_frontier: &'a str,
    pub input_sha256: &'a str,
    pub source_after_covered: bool,
}

pub(crate) enum AssessmentOutcome {
    Accepted(Box<AssessmentResult>),
    Invalid(&'static str),
    Retry,
}

pub(crate) struct AssessmentSession {
    pub thread: String,
    pub binding: String,
    pub home: AssessmentHome,
    pub last_attempt: String,
    pub frontier: Option<String>,
    pub pending: Option<PendingFrontier>,
    pub feedback: Option<String>,
}

pub(crate) struct PendingFrontier {
    pub input: String,
    pub input_sha256: String,
    pub turn: Option<String>,
    pub process: ProcessIdentity,
}

pub(in crate::store) fn register(
    db: &Connection,
    attempt: &str,
    thread: &str,
    launch: AssessmentLaunch<'_>,
) -> Result<()> {
    let AssessmentLaunch {
        owner,
        job,
        binding,
        home,
        last_attempt,
        frontier,
        pending_frontier,
        input_sha256,
        source_after_covered,
    } = launch;
    let saved_home = db
        .query_row(
            "SELECT home_stamp FROM feishu_assessment_sessions WHERE suggestion_id=?1",
            [&job.id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .map(|raw| serde_json::from_str::<AssessmentHome>(&raw))
        .transpose()?;
    ensure!(
        saved_home.as_ref().is_none_or(|saved| saved.permits(home)),
        "original Feishu assessment home cannot be verified"
    );
    // Reuse the upstream association read by the inbox. Its evidence
    // revision is distinct from the material revision used for scheduling.
    ensure!(
        crate::store::feishu_usage::register(
            db,
            attempt,
            owner,
            &job.id,
            job.evidence.revision,
            Some(crate::feishu::now())
        )?,
        "Feishu assessment association already exists"
    );
    let proof = AssessmentRecoveryProof {
        home: home.stamp.clone(),
        input_sha256: input_sha256.to_owned(),
    };
    db.execute(
        "UPDATE feishu_assessment_attempts SET material_revision=?2,chat_rule_version=?3,recovery_proof=?4 WHERE attempt=?1",
        params![attempt, job.material_revision, job.chat_rule_version, serde_json::to_string(&proof)?],
    )?;
    let changed = db.execute(
        "INSERT INTO feishu_assessment_sessions
           (suggestion_id,thread,binding,last_attempt,frontier,pending_frontier,
            covered_revision,covered_rule_version,home_stamp)
         SELECT ?1,?2,?3,?4,?5,?6,CASE WHEN ?9 THEN ?8 END, CASE WHEN ?9 THEN ?10 END,?11
         WHERE ?7 IS (SELECT last_attempt FROM feishu_assessment_sessions WHERE suggestion_id=?1)
         AND NOT EXISTS (
           SELECT 1 FROM feishu_assessment_sessions WHERE suggestion_id=?1
             AND feedback_revision=?8 AND blocked=1
         )
         ON CONFLICT(suggestion_id) DO UPDATE SET thread=excluded.thread,binding=excluded.binding,
           last_attempt=excluded.last_attempt,frontier=excluded.frontier,pending_frontier=excluded.pending_frontier,
           home_stamp=excluded.home_stamp,
           covered_revision=COALESCE(excluded.covered_revision,covered_revision),
           covered_rule_version=COALESCE(excluded.covered_rule_version,covered_rule_version)",
        params![job.id, thread, binding, attempt, frontier, pending_frontier, last_attempt,
                job.material_revision, source_after_covered, job.chat_rule_version,
                serde_json::to_string(home)?],
    )?;
    ensure!(changed == 1, "Feishu assessment session no longer current");
    Ok(())
}

pub(super) fn prior_after_covered(db: &Connection, job: &ContextJob) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM feishu_assessment_sessions
          WHERE suggestion_id=?1 AND covered_revision=?2 AND covered_rule_version=?3)",
        params![job.id, job.material_revision, job.chat_rule_version],
        |r| r.get(0),
    )?)
}

fn decode_json<T: serde::de::DeserializeOwned>(
    r: &rusqlite::Row<'_>,
    i: usize,
) -> rusqlite::Result<T> {
    serde_json::from_str(&r.get::<_, String>(i)?).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(i, rusqlite::types::Type::Text, Box::new(error))
    })
}

impl Store {
    pub fn feishu_assessment_session(&self, job: &ContextJob) -> Result<Option<AssessmentSession>> {
        Ok(self.db.query_row(
            "SELECT s.thread,s.binding,s.last_attempt,s.frontier,s.pending_frontier,f.recovery_proof,a.turn,
                    a.process_pid,a.process_start,CASE WHEN s.feedback_revision=?2 THEN s.feedback END,s.home_stamp
             FROM feishu_assessment_sessions s JOIN token_agent_attempts a ON a.id=s.last_attempt
             JOIN feishu_assessment_attempts f ON f.attempt=s.last_attempt
             WHERE s.suggestion_id=?1",
            params![job.id, job.material_revision],
            |r| {
                let pending = r.get::<_, Option<String>>(4)?.map(|input| Ok::<_, rusqlite::Error>(PendingFrontier {
                    input,
                    input_sha256: decode_json::<AssessmentRecoveryProof>(r, 5)?.input_sha256,
                    turn: r.get(6)?,
                    process: ProcessIdentity { pid: r.get(7)?, started_at: r.get(8)? },
                })).transpose()?;
                Ok(AssessmentSession {
                    thread:r.get(0)?,binding:r.get(1)?,last_attempt:r.get(2)?,frontier:r.get(3)?,
                    pending,feedback:r.get(9)?,
                    home: decode_json(r, 10)?,
                })
            },
        ).optional()?)
    }

    pub fn record_feishu_assessment(
        &mut self,
        owner: &str,
        job: &ContextJob,
        terminal_attempt: Option<(&str, bool)>,
        outcome: AssessmentOutcome,
        now: i64,
    ) -> Result<()> {
        let (tx, clock) = timing::begin(&mut self.db, "feishu_assessment")?;
        if let Some((attempt, input_confirmed)) = terminal_attempt {
            // Terminal status alone does not prove the native turn received
            // the input. Keep an unconfirmed input for the next history lookup.
            let changed = tx.execute(
                "UPDATE feishu_assessment_sessions SET
                    frontier=CASE WHEN ?3 THEN pending_frontier ELSE frontier END,
                    pending_frontier=CASE WHEN ?3 THEN NULL ELSE pending_frontier END
                 WHERE suggestion_id=?1 AND last_attempt=?2 AND pending_frontier IS NOT NULL",
                params![job.id, attempt, input_confirmed],
            )?;
            if changed == 0 {
                return Ok(());
            }
        }
        let Some(mut saved) = read_evidence(&tx, owner, &job.id)? else {
            return Ok(());
        };
        if !current_material(&tx, owner, job)? || saved.anchor.created_at < now - RETENTION {
            timing::commit(tx, clock)?;
            return Ok(());
        }
        let (state, assessed_at) = match outcome {
            AssessmentOutcome::Accepted(result) => {
                let AssessmentResult {
                    assessment,
                    mut cited,
                    observation,
                    references,
                } = *result;
                cited.retain(|m| m.created_at >= now - RETENTION);
                if saved.assessment.as_ref() != Some(&assessment)
                    || saved.assessed_references.as_ref() != Some(&references)
                    || saved.cited != cited
                {
                    saved.revision += 1;
                }
                saved.assessment = Some(assessment);
                saved.assessed_observation = Some(observation);
                saved.assessed_references = Some(references);
                saved.cited = cited;
                tx.execute(
                    "UPDATE feishu_assessment_sessions SET feedback_revision=NULL,feedback=NULL,blocked=0 WHERE suggestion_id=?1",
                    [&job.id],
                )?;
                ("assessed", now)
            }
            AssessmentOutcome::Invalid(code) => {
                let blocked: bool = tx.query_row(
                    "UPDATE feishu_assessment_sessions
                     SET blocked=COALESCE(feedback_revision=?2,0),feedback_revision=?2,feedback=?3
                     WHERE suggestion_id=?1 RETURNING blocked",
                    params![job.id, job.material_revision, code],
                    |r| r.get(0),
                )?;
                if blocked {
                    ("failed", now)
                } else {
                    ("pending", 0)
                }
            }
            AssessmentOutcome::Retry => ("failed", now),
        };
        tx.execute(
            "UPDATE feishu_suggestions SET evidence=?2,assessment_state=?3,assessed_at=?4,aux_first_at=?5
             WHERE id=?1 AND assessment_state IN ('pending','failed')",
            params![job.id, serde_json::to_string(&saved)?, state, assessed_at, aux_first(&saved)],
        )?;
        timing::commit(tx, clock)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_explicit_home_changes_from_replaced_directories_or_aliases() {
        let home = |configured: &str, path: &str, inode| AssessmentHome {
            configured: configured.into(),
            stamp: WorkspaceStamp {
                path: path.into(),
                device: 1,
                inode,
            },
        };
        let original = home("/configured/old", "/native/old", 2);
        assert!(original.permits(&home("/configured/old", "/native/old", 2)));
        assert!(original.permits(&home("/configured/alias", "/native/old", 2)));
        assert!(original.permits(&home("/configured/new", "/native/new", 3)));
        assert!(!original.permits(&home("/configured/old", "/native/old", 3)));
        assert!(!original.permits(&home("/configured/alias", "/native/old", 3)));
        assert!(!original.permits(&home("/configured/old", "/native/new", 3)));
    }
}
