use anyhow::Result;
use protocol::{IssueInput, IssueInputCause};
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::coordination;

pub(super) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE issue_run_closures (
            issue_id TEXT PRIMARY KEY REFERENCES issues(id),
            run_id TEXT NOT NULL UNIQUE REFERENCES task_runs(id),
            operation_id TEXT NOT NULL REFERENCES runner_operations(id),
            completed INTEGER NOT NULL DEFAULT 0
         );
         CREATE TRIGGER forget_issue_run_closure AFTER UPDATE OF state ON issues
         WHEN OLD.state<>NEW.state AND NEW.state<>'closed'
         BEGIN DELETE FROM issue_run_closures WHERE issue_id=NEW.id; END;
         CREATE TRIGGER park_issue_run_closure AFTER INSERT ON issue_parks
         BEGIN DELETE FROM issue_run_closures WHERE issue_id=NEW.issue_id AND NOT completed; END;
         ALTER TABLE issue_group_progress ADD COLUMN finish_started INTEGER NOT NULL DEFAULT 0;
         ALTER TABLE issue_group_bindings ADD COLUMN rename_attempt_title TEXT;
         ALTER TABLE telegram_issue_progress ADD COLUMN send_unconfirmed INTEGER NOT NULL DEFAULT 0;
         ALTER TABLE telegram_issue_topics ADD COLUMN rename_attempt_title TEXT;",
    )?;
    // No receipt used to mean either a fenced first send or a synthetic
    // fence for a separate final. The latter is written after native stop.
    // Only unresolved progress of currently started Runs can affect a future
    // ordered close. Historical fences and known receipts remain unchanged.
    // A paused room or changed Forum configuration can be restored later.
    // Neither changes the outcome of a send in the original confirmed room.
    tx.execute_batch(
        "UPDATE telegram_issue_progress AS p SET send_unconfirmed=1
         WHERE p.fenced AND p.finished AND p.provider_id IS NULL AND p.item IS NULL AND p.edit_after=0
           AND NOT EXISTS(SELECT 1 FROM issue_native_replies n WHERE n.run_id=p.run)
           AND EXISTS(SELECT 1 FROM telegram_issue_topics b
              JOIN issues i ON i.id=b.issue_id
              JOIN tasks t ON t.issue_id=i.id JOIN task_runs r ON r.task_id=t.id AND r.assignment_id=t.current_assignment
              WHERE b.issue_id=p.issue AND b.dedicated AND b.create_state='confirmed'
                AND i.state='open' AND t.status='running' AND r.id=p.run AND r.observation->>'$.phase.state'='started')",
    )?;
    Ok(())
}

pub(super) fn request(
    db: &Connection,
    issue: &str,
    task: &str,
    run: &str,
    operation: &str,
) -> Result<()> {
    if super::backlog::old_task(db, task)? {
        return Ok(());
    }
    // Keep the original operation as the receipt even when a newer Run has
    // already taken over, or this Run has already requested closure.
    let inserted = db.execute(
        "INSERT INTO issue_run_closures(issue_id,run_id,operation_id)
         SELECT i.id,r.id,?4 FROM issues i JOIN task_runs r ON r.id=?3 AND r.task_id=?2
         WHERE i.id=?1 AND i.state='open'
           AND NOT EXISTS(SELECT 1 FROM tasks t JOIN task_runs newer ON newer.task_id=t.id
                 WHERE t.issue_id=i.id AND newer.rowid>r.rowid
                   AND newer.observation->>'turn_id' IS NOT NULL)
         ON CONFLICT(issue_id) DO NOTHING",
        params![issue, task, run, operation],
    )?;
    if inserted == 0 {
        return Ok(());
    }
    // Withdraw the same waits at acceptance, not at completion. The Runner
    // has already stopped keeping these waits for this CloseIssue receipt.
    coordination::flush_pending(db, task)?;
    super::timer::withdraw(db, task)?;
    super::timer::discard_unread(db, task)?;
    db.execute(
        "UPDATE external_watches SET state='withdrawn' WHERE task_id=?1
         AND mode='wait' AND state='active' AND (condition->>'event'='cq' OR condition->>'run_attempt' IS NOT NULL)",
        [task],
    )?;
    settle(db, run)
}

pub(super) fn supersede_on_start(db: &Connection, task: &str, run: &str) -> Result<()> {
    db.execute(
        "DELETE FROM issue_run_closures WHERE NOT completed AND run_id<>?2
         AND issue_id=(SELECT issue_id FROM tasks WHERE id=?1)",
        params![task, run],
    )?;
    Ok(())
}

pub(super) fn settle(db: &Connection, run: &str) -> Result<()> {
    let pending = db
        .query_row(
            "SELECT c.issue_id,i.parent_issue_id,r.task_id,c.operation_id,
                    op.operation->'action'->>'summary',r.observation->>'$.phase.outcome'
             FROM issue_run_closures c JOIN issues i ON i.id=c.issue_id
             JOIN task_runs r ON r.id=c.run_id JOIN runner_operations op ON op.id=c.operation_id
             WHERE c.run_id=? AND NOT c.completed AND r.observation->>'$.phase.state'='stopped'",
            [run],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((issue, parent, task, operation, summary, outcome)) = pending else {
        return Ok(());
    };
    if outcome != "completed"
        || super::backlog::parked(db, &issue)?
        || super::backlog::old_task(db, &task)?
    {
        db.execute("DELETE FROM issue_run_closures WHERE run_id=?", [run])?;
        return Ok(());
    }
    // Stop already carries the optional final reply and follows the Run's
    // work operations in the Runner outbox. Only file originals can still
    // be pending. Use the same availability as the Issue's download route.
    if db.prepare_cached(
        "SELECT 1 FROM artifacts a JOIN runner_operations op ON op.id=a.id
         WHERE a.task_id=?1 AND NOT a.available AND op.operation->>'run_id'=?2
         UNION ALL
         SELECT 1 FROM issue_reports report JOIN runner_operations op ON op.id=report.id
         JOIN report_artifacts link ON link.report_id=report.id JOIN artifacts a ON a.id=link.artifact_id
         WHERE report.issue_id=?3 AND NOT a.available AND op.operation->>'run_id'=?2 LIMIT 1",
    )?.exists(params![task, run, issue])? {
        return Ok(());
    }
    let changed = db.execute(
        "UPDATE issues SET state='closed' WHERE id=?1 AND state='open'",
        [&issue],
    )?;
    if changed == 0 {
        db.execute("DELETE FROM issue_run_closures WHERE run_id=?", [run])?;
        return Ok(());
    }
    db.execute(
        "UPDATE issue_run_closures SET completed=1 WHERE run_id=?",
        [run],
    )?;
    if let Some(parent) = parent
        && !coordination::review_reports_directly(db, &task, &parent)?
        && let Some(parent_task) = coordination::latest_task(db, &parent)?
    {
        coordination::enqueue(
            db,
            &parent_task,
            IssueInput {
                input_id: operation,
                child_issue_id: issue,
                child_task_id: task,
                cause: IssueInputCause::IssueClosed,
                summary,
            },
        )?;
    }
    Ok(())
}

pub(super) fn artifact_available(db: &Connection, artifact: &str) -> Result<()> {
    let mut stmt = db.prepare_cached(
        "WITH affected(run_id) AS (
             SELECT op.operation->>'run_id' FROM runner_operations op WHERE op.id=?1
             UNION
             SELECT op.operation->>'run_id' FROM report_artifacts f
             JOIN runner_operations op ON op.id=f.report_id WHERE f.artifact_id=?1
         ) SELECT c.run_id FROM affected a JOIN issue_run_closures c USING(run_id) WHERE NOT c.completed",
    )?;
    let runs = stmt
        .query_map([artifact], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for run in runs {
        settle(db, &run)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Store, run};
    use protocol::{RunObservation, RunOutcome, RunPhase};
    use std::path::Path;

    fn fixture() -> Result<(Store, RunObservation)> {
        let store = Store::test_fixture(Path::new(":memory:"))?;
        store.db.execute_batch(
            r#"INSERT INTO chat_messages(id,chat_id,text) VALUES ('source','main','Fixture');
               INSERT INTO runners(id,host_id,profile,last_seen) VALUES ('runner','host','{}',0);
               INSERT INTO issues(id,source_seq,title,objective) VALUES ('parent',1,'Parent','');
               INSERT INTO issues(id,source_seq,title,objective,parent_issue_id)
                    VALUES ('issue',1,'Fixture','','parent');
               INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
                    VALUES ('task','issue','implementation','accepted','[]','[]');
               INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at)
                    VALUES ('assign','task','runner','{"placement":{"agent":{"id":"Fixture"}}}','accepted',0);
               UPDATE tasks SET current_assignment='assign' WHERE id='task';"#,
        )?;
        let started = serde_json::from_value(serde_json::json!({
            "event_id":"start","assignment_id":"assign","task_id":"task","run_id":"run",
            "thread_id":"thread","turn_id":"turn","phase":{"state":"started"}
        }))?;
        assert!(run::apply(&store.db, "runner", &started)?);
        Ok((store, started))
    }

    fn close(db: &Connection) -> Result<()> {
        db.execute(
            "INSERT INTO runner_operations(id,runner_id,operation)
             VALUES('close','runner','{\"action\":{\"kind\":\"close_issue\",\"summary\":\"Fixture result\"}}')",
            [],
        )?;
        request(db, "issue", "task", "run", "close")
    }

    fn stop(db: &Connection, mut run: RunObservation, outcome: RunOutcome) -> Result<()> {
        run.phase = RunPhase::Stopped {
            outcome,
            error: None,
            waiting_for_children: false,
            waiting_for_attention: false,
            queued_input: false,
            waiting_for_external: false,
        };
        run.event_id = "stop".into();
        assert!(run::apply(db, "runner", &run)?);
        assert!(run::apply(db, "runner", &run)?);
        Ok(())
    }

    fn state(db: &Connection) -> Result<String> {
        Ok(
            db.query_row("SELECT state FROM issues WHERE id='issue'", [], |r| {
                r.get(0)
            })?,
        )
    }

    #[test]
    fn close_on_already_idle_issue_is_immediate() -> Result<()> {
        let (store, run) = fixture()?;
        let db = &store.db;
        stop(db, run, RunOutcome::Completed)?;
        assert_eq!(state(db)?, "open");
        close(db)?;
        assert_eq!(state(db)?, "closed");
        assert_eq!(
            store.group_milestone("issue")?.completion_run.as_deref(),
            Some("run")
        );
        Ok(())
    }

    #[test]
    fn failure_and_cancellation_do_not_complete_a_pending_close() -> Result<()> {
        for (outcome, cancelled) in [
            (RunOutcome::Failed, false),
            (RunOutcome::Cancelled, false),
            (RunOutcome::Completed, true),
        ] {
            let (store, run) = fixture()?;
            let db = &store.db;
            close(db)?;
            assert_eq!(state(db)?, "open");
            if cancelled {
                db.execute("UPDATE issues SET state='cancelled' WHERE id='issue'", [])?;
            }
            stop(db, run, outcome)?;
            assert_eq!(state(db)?, if cancelled { "cancelled" } else { "open" });
            assert!(!db.prepare("SELECT 1 FROM issue_run_closures")?.exists([])?);
        }
        Ok(())
    }
}
