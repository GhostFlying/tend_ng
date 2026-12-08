use super::{Store, run::LocalRun};
use anyhow::Result;
use protocol::{
    PreparationPhase, PreparationReceipt, PreparationStatus, WORKSPACE_PREPARATION_BATCH,
    WorkspacePreparation,
};
use rusqlite::{Connection, OptionalExtension, params};

pub(super) fn create_tables(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS local_workspace_preparations (
            seq INTEGER PRIMARY KEY,
            attempt TEXT NOT NULL UNIQUE,
            run_id TEXT NOT NULL REFERENCES local_runs(id),
            task_id TEXT NOT NULL,
            snapshot TEXT NOT NULL,
            acknowledged INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS pending_workspace_preparations ON local_workspace_preparations(seq)
            WHERE acknowledged=0;
        CREATE INDEX IF NOT EXISTS workspace_preparations_task ON local_workspace_preparations(task_id,seq);
        CREATE UNIQUE INDEX IF NOT EXISTS workspace_preparations_active ON local_workspace_preparations(run_id)
            WHERE snapshot->>'status'='preparing';",
    )?;
    Ok(())
}

impl Store {
    pub fn pending_preparations(&self) -> Result<Vec<WorkspacePreparation>> {
        let mut stmt = self.0.prepare_cached(
            "SELECT snapshot FROM local_workspace_preparations
             WHERE acknowledged=0 ORDER BY seq LIMIT ?1",
        )?;
        stmt.query_map([WORKSPACE_PREPARATION_BATCH], |r| r.get::<_, String>(0))?
            .map(|r| Ok(serde_json::from_str(&r?)?))
            .collect()
    }

    pub fn preparation_bound(&self, task: &str) -> Result<i64> {
        Ok(self.0.query_row(
            "SELECT coalesce(max(seq),0) FROM local_workspace_preparations WHERE task_id=?1",
            [task],
            |r| r.get(0),
        )?)
    }

    pub fn reconcile_preparations(
        &self,
        task: &str,
        after: i64,
        through: i64,
    ) -> Result<Vec<(i64, WorkspacePreparation)>> {
        let mut stmt = self.0.prepare_cached(
            "SELECT seq,snapshot FROM local_workspace_preparations
             WHERE task_id=?1 AND seq>?2 AND seq<=?3 ORDER BY seq LIMIT ?4",
        )?;
        stmt.query_map(
            params![task, after, through, WORKSPACE_PREPARATION_BATCH],
            |r| Ok((r.get(0)?, r.get::<_, String>(1)?)),
        )?
        .map(|r| {
            let (seq, snapshot) = r?;
            Ok((seq, serde_json::from_str(&snapshot)?))
        })
        .collect()
    }
}

pub(super) fn confirm(db: &Connection, receipts: &[PreparationReceipt]) -> Result<()> {
    let mut stmt = db.prepare_cached(
        "UPDATE local_workspace_preparations SET acknowledged=1
         WHERE attempt=?1 AND snapshot->>'revision'=?2 AND acknowledged=0",
    )?;
    for receipt in receipts {
        stmt.execute(params![receipt.attempt, receipt.revision])?;
    }
    Ok(())
}

fn active(db: &Connection, run: &str) -> Result<Option<WorkspacePreparation>> {
    db.prepare_cached(
        "SELECT snapshot FROM local_workspace_preparations
         WHERE run_id=?1 AND snapshot->>'status'='preparing'",
    )?
    .query_row([run], |r| r.get::<_, String>(0))
    .optional()?
    .map(|s| Ok(serde_json::from_str(&s)?))
    .transpose()
}

fn save(db: &Connection, task: &str, snapshot: &WorkspacePreparation) -> Result<()> {
    db.prepare_cached(
        "INSERT INTO local_workspace_preparations(attempt,run_id,task_id,snapshot)
         VALUES(?1,?2,?3,?4) ON CONFLICT(attempt) DO UPDATE
         SET snapshot=excluded.snapshot,acknowledged=0",
    )?
    .execute(params![
        snapshot.attempt,
        snapshot.run_id,
        task,
        serde_json::to_string(snapshot)?
    ])?;
    Ok(())
}

fn now_ms(db: &Connection) -> Result<i64> {
    Ok(db.query_row(
        "SELECT CAST(unixepoch('subsec')*1000 AS INTEGER)",
        [],
        |r| r.get(0),
    )?)
}

/// A stop after Runner recovery may bypass the preparation function. Close
/// its last snapshot with the stop transaction, without guessing a duration.
pub(super) fn finish_active(
    db: &Connection,
    run: &LocalRun,
    status: PreparationStatus,
) -> Result<()> {
    if let Some(mut snapshot) = active(db, &run.id)? {
        snapshot.revision += 1;
        snapshot.status = status;
        save(db, &run.assignment.task_id, &snapshot)?;
    }
    Ok(())
}

pub(crate) struct Preparation<'a> {
    store: &'a Store,
    run: &'a LocalRun,
    started_ms: Option<i64>,
    snapshot: Option<WorkspacePreparation>,
    repo: Option<String>,
}

impl<'a> Preparation<'a> {
    pub fn new(store: &'a Store, run: &'a LocalRun) -> Self {
        Self {
            store,
            run,
            started_ms: observed(now_ms(&store.0)),
            snapshot: observed(active(&store.0, &run.id)).flatten(),
            repo: None,
        }
    }

    pub fn stage(&mut self, repo: &str, phase: Option<PreparationPhase>) {
        self.repo = Some(repo.to_owned());
        // Verifying a reused worktree is not a fresh checkout. Record only
        // real Git wait points or a subsequently observed preparation error.
        let Some(phase) = phase else { return };
        if self.snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.repo_id.as_deref() == Some(repo) && snapshot.phase == Some(phase)
        }) {
            return;
        }
        self.update(PreparationStatus::Preparing, Some(phase));
    }

    pub fn finish(mut self, status: PreparationStatus) {
        if self.snapshot.is_none() && status != PreparationStatus::Failed {
            return;
        }
        let phase = self.snapshot.as_ref().and_then(|snapshot| {
            if status == PreparationStatus::Complete || snapshot.repo_id == self.repo {
                snapshot.phase
            } else {
                None
            }
        });
        if status == PreparationStatus::Complete || self.repo.is_none() {
            self.repo = self.snapshot.as_ref().and_then(|s| s.repo_id.clone());
        }
        self.update(status, phase);
    }

    fn update(&mut self, status: PreparationStatus, phase: Option<PreparationPhase>) {
        let mut snapshot = match &self.snapshot {
            Some(old) => old.clone(),
            None => {
                let Some(started_ms) = self.started_ms else {
                    return;
                };
                WorkspacePreparation {
                    attempt: protocol::new_id(),
                    revision: 0,
                    assignment_id: self.run.assignment.placement.assignment_id.clone(),
                    run_id: self.run.id.clone(),
                    started_ms,
                    status,
                    phase: None,
                    repo_id: None,
                    elapsed_ms: None,
                }
            }
        };
        snapshot.revision += 1;
        snapshot.status = status;
        snapshot.repo_id.clone_from(&self.repo);
        snapshot.phase = phase;
        if status != PreparationStatus::Preparing {
            snapshot.elapsed_ms = observed(now_ms(&self.store.0))
                .and_then(|now| now.checked_sub(snapshot.started_ms))
                .filter(|elapsed| *elapsed >= 0);
        }
        if observed(save(&self.store.0, &self.run.assignment.task_id, &snapshot)).is_some() {
            self.snapshot = Some(snapshot);
            self.store.wake_sync();
        }
    }
}

fn observed<T>(result: Result<T>) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            eprintln!("Record workspace preparation: {error:#}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_ack_does_not_hide_newer_snapshot_and_full_replay_keeps_confirmed() -> Result<()> {
        let store = Store(Connection::open_in_memory()?, None);
        store.0.execute_batch(
            "CREATE TABLE local_runs(id TEXT PRIMARY KEY);
             INSERT INTO local_runs VALUES('local-run');",
        )?;
        create_tables(&store.0)?;
        let mut snapshot = WorkspacePreparation {
            attempt: "attempt".into(),
            revision: 1,
            assignment_id: "assignment".into(),
            run_id: "local-run".into(),
            status: PreparationStatus::Preparing,
            started_ms: 1234,
            repo_id: Some("repo".into()),
            phase: Some(PreparationPhase::Fetch),
            elapsed_ms: None,
        };
        save(&store.0, "task", &snapshot)?;
        assert_eq!(active(&store.0, "local-run")?, Some(snapshot.clone()));
        let mut ack = PreparationReceipt {
            attempt: snapshot.attempt.clone(),
            revision: snapshot.revision,
        };
        snapshot.revision += 1;
        snapshot.phase = Some(PreparationPhase::Checkout);
        save(&store.0, "task", &snapshot)?;
        confirm(&store.0, std::slice::from_ref(&ack))?;
        assert_eq!(store.pending_preparations()?, vec![snapshot.clone()]);
        ack.revision = snapshot.revision;
        confirm(&store.0, &[ack])?;
        assert!(store.pending_preparations()?.is_empty());
        let end = store.preparation_bound("task")?;
        assert_eq!(
            store.reconcile_preparations("task", 0, end)?,
            vec![(end, snapshot)]
        );
        Ok(())
    }
}
