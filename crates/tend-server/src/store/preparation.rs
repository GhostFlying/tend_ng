use anyhow::Result;
use protocol::{PreparationReceipt, PreparationStatus, WorkspacePreparation};
use rusqlite::{Connection, OptionalExtension, Transaction, params};

pub(super) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE workspace_preparations (
            attempt TEXT PRIMARY KEY,
            assignment_id TEXT NOT NULL REFERENCES runner_assignments(id),
            run_id TEXT NOT NULL,
            snapshot TEXT NOT NULL
        );
        CREATE INDEX active_workspace_preparations ON workspace_preparations(assignment_id)
            WHERE snapshot->>'status'='preparing';",
    )?;
    Ok(())
}

pub(super) fn apply(
    db: &Connection,
    runner: &str,
    observations: &[WorkspacePreparation],
) -> Result<Vec<PreparationReceipt>> {
    let mut receipts = Vec::with_capacity(observations.len());
    for observation in observations {
        if !apply_one(db, runner, observation)? {
            continue;
        }
        receipts.push(PreparationReceipt {
            attempt: observation.attempt.clone(),
            revision: observation.revision,
        });
    }
    Ok(receipts)
}

fn apply_one(db: &Connection, runner: &str, observation: &WorkspacePreparation) -> Result<bool> {
    // Historical replays remain authorized by the accepted assignment even
    // after another Runner or Task takes over. Board visibility is separate.
    if !db
        .prepare_cached(
            "SELECT 1 FROM runner_assignments a
         WHERE id=?1 AND runner_id=?2 AND state='accepted'
           AND NOT EXISTS(SELECT 1 FROM task_runs r WHERE r.id=?3 AND r.assignment_id!=a.id)",
        )?
        .exists(params![
            observation.assignment_id,
            runner,
            observation.run_id
        ])?
    {
        return Ok(false);
    }
    let prior: Option<String> = db
        .prepare_cached("SELECT snapshot FROM workspace_preparations WHERE attempt=?1")?
        .query_row([&observation.attempt], |r| r.get(0))
        .optional()?;
    if let Some(value) = prior {
        let old: WorkspacePreparation = serde_json::from_str(&value)?;
        if old.assignment_id != observation.assignment_id
            || old.run_id != observation.run_id
            || old.started_ms != observation.started_ms
        {
            return Ok(false);
        }
        if observation.revision == old.revision {
            return Ok(old == *observation);
        }
        if observation.revision < old.revision {
            return Ok(true);
        }
        if old.status != PreparationStatus::Preparing {
            return Ok(false);
        }
    }
    db.prepare_cached(
        "INSERT INTO workspace_preparations(attempt,assignment_id,run_id,snapshot)
         VALUES (?1,?2,?3,?4) ON CONFLICT(attempt) DO UPDATE SET snapshot=excluded.snapshot",
    )?
    .execute(params![
        observation.attempt,
        observation.assignment_id,
        observation.run_id,
        serde_json::to_string(observation)?,
    ])?;
    Ok(true)
}
