use super::{Store, coordination};
use anyhow::Result;
use protocol::{IssueInput, IssueInputCause, TimerWait};
use rusqlite::{Connection, TransactionBehavior, params};
use serde_json::{Value, json};

pub(super) fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS owner_timers (
            id TEXT PRIMARY KEY, task_id TEXT NOT NULL REFERENCES tasks(id),
            timer TEXT NOT NULL, deadline_ms INTEGER NOT NULL, fired_ms INTEGER,
            state TEXT NOT NULL DEFAULT 'active'
         );
         CREATE INDEX IF NOT EXISTS owner_timers_due ON owner_timers(deadline_ms) WHERE state='active';
         CREATE INDEX IF NOT EXISTS owner_timers_task ON owner_timers(task_id);",
    )?;
    Ok(())
}

pub(super) fn register(
    db: &Connection,
    id: &str,
    task: &str,
    timer: &TimerWait,
    deadline: i64,
) -> Result<()> {
    db.execute(
        "INSERT INTO owner_timers(id,task_id,timer,deadline_ms,state)
         SELECT ?1,t.id,?3,?4,CASE WHEN i.state='open' AND t.status NOT IN ('cancelled','completed','failed')
            AND NOT EXISTS(SELECT 1 FROM parked_tasks WHERE task_id=t.id)
            THEN 'active' ELSE 'withdrawn' END
         FROM tasks t JOIN issues i ON i.id=t.issue_id WHERE t.id=?2",
        params![id, task, serde_json::to_string(timer)?, deadline],
    )?;
    Ok(())
}

pub(super) fn withdraw(db: &Connection, task: &str) -> Result<()> {
    db.execute(
        "UPDATE owner_timers SET state='withdrawn' WHERE task_id=?1 AND state='active'",
        [task],
    )?;
    Ok(())
}

pub(super) fn discard_unread(db: &Connection, task: &str) -> Result<()> {
    db.execute(
        "UPDATE owner_timers SET state='withdrawn' WHERE task_id=?1 AND state='fired'
         AND EXISTS(SELECT 1 FROM issue_inputs WHERE id=owner_timers.id AND run_id IS NULL)",
        [task],
    )?;
    db.execute(
        "DELETE FROM issue_inputs WHERE task_id=?1 AND run_id IS NULL AND payload->>'kind'='timer_due'
         AND id IN (SELECT id FROM owner_timers WHERE task_id=?1 AND state='withdrawn')",
        [task],
    )?;
    Ok(())
}

const DUE: &str = "state='active' AND deadline_ms <= CAST(unixepoch('subsec') * 1000 AS INTEGER)";

impl Store {
    pub fn release_due_timers(&mut self) -> Result<()> {
        if !self.db.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM owner_timers WHERE {DUE})"),
            [],
            |row| row.get::<_, bool>(0),
        )? {
            return Ok(());
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let due = tx
            .prepare(&format!(
                "SELECT id,task_id,timer FROM owner_timers WHERE {DUE}
                               ORDER BY deadline_ms,rowid LIMIT 32"
            ))?
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (id, task, raw) in due {
            let (issue, live) = tx.query_row(
                "SELECT i.id, i.state='open' AND t.status NOT IN ('completed','failed','cancelled')
                 AND NOT EXISTS(SELECT 1 FROM parked_tasks WHERE task_id=t.id)
                 FROM tasks t JOIN issues i ON i.id=t.issue_id WHERE t.id=?1",
                [&task],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
            )?;
            if !live || super::control::stop_on_current(&tx, &task, "pending")? {
                withdraw(&tx, &task)?;
                continue;
            }
            let timer: TimerWait = serde_json::from_str(&raw)?;
            coordination::enqueue(
                &tx,
                &task,
                IssueInput {
                    input_id: id.clone(),
                    child_issue_id: issue,
                    child_task_id: task.clone(),
                    summary: format!("Scheduled check due: {}", timer.reason),
                    cause: IssueInputCause::TimerDue {
                        watch_id: id.clone(),
                        timer,
                    },
                },
            )?;
            tx.execute(
                "UPDATE owner_timers SET state='fired',fired_ms=CAST(unixepoch('subsec')*1000 AS INTEGER) WHERE id=?1",
                [&id],
            )?;
        }
        super::board::commit(tx)?;
        Ok(())
    }
}

pub(super) fn status(db: &Connection, issue: &str) -> Result<Vec<Value>> {
    db.prepare(
        "SELECT w.id, w.task_id, w.timer, w.state, w.fired_ms FROM tasks t JOIN owner_timers w
         ON w.task_id=t.id WHERE t.issue_id=?1 ORDER BY w.rowid DESC LIMIT 50",
    )?
    .query_map([issue], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, Option<i64>>(4)?,
        ))
    })?
    .map(|row| {
        let (id, task, raw, state, fired) = row?;
        let timer: TimerWait = serde_json::from_str(&raw)?;
        Ok(
            json!({"id":id,"task_id":task,"mode":"wait","state":state,"fired_at_ms":fired,
                "condition":{"event":"timer","due_at":timer.due_at,"reason":timer.reason}}),
        )
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn overdue_registration_is_atomic_and_never_follows_a_new_task() -> Result<()> {
        let mut store = Store::test_fixture(Path::new(":memory:"))?;
        store.db.execute_batch(
            "INSERT INTO chat_messages(id,chat_id,text) VALUES ('source','main','timer');
             INSERT INTO issues(id,source_seq,title,objective) VALUES ('issue',1,'Timer','');
             INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities) VALUES
             ('owner','issue','implementation','running','[]','[]');
             CREATE TEMP TRIGGER fail_fire BEFORE UPDATE OF fired_ms ON owner_timers
               BEGIN SELECT RAISE(ABORT,'simulated failure after enqueue'); END;",
        )?;
        let timer = TimerWait {
            due_at: "1970-01-01T08:00:00.0000001+08:00".into(),
            reason: "Read the isolated review state once.".into(),
        };
        assert_eq!(timer.deadline_ms(), Some(1));
        register(&store.db, "watch", "owner", &timer, 1)?;
        assert!(store.release_due_timers().is_err());
        assert_eq!(status(&store.db, "issue")?[0]["state"], "active");
        assert_eq!(
            store
                .db
                .query_row("SELECT count(*) FROM issue_inputs", [], |r| r
                    .get::<_, u32>(0))?,
            0
        );
        store.db.execute_batch("DROP TRIGGER fail_fire;")?;
        store.release_due_timers()?;
        store.release_due_timers()?;
        store.db.execute_batch(
            "INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
             VALUES ('later','issue','implementation','accepted','[]','[]');",
        )?;
        coordination::move_pending(&store.db, "owner", "later")?;
        let (task, raw): (String, String) = store.db.query_row(
            "SELECT task_id,payload FROM issue_inputs WHERE id='watch'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(task, "owner");
        assert!(matches!(serde_json::from_str::<IssueInput>(&raw)?.cause,
            IssueInputCause::TimerDue { timer: received, .. } if received == timer));
        assert_eq!(status(&store.db, "issue")?[0]["state"], "fired");
        Ok(())
    }
}
