use super::{PAGE_SIZE, Store};
use anyhow::Result;
use protocol::{IssueActivity, NotificationPage};
use rusqlite::{Connection, OptionalExtension, params};

pub fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE issue_activity (
             seq INTEGER PRIMARY KEY,
             chat_id TEXT NOT NULL,
             issue_id TEXT NOT NULL REFERENCES issues(id),
             task_id TEXT REFERENCES tasks(id),
             previous TEXT NOT NULL,
             current TEXT NOT NULL,
             changed_at INTEGER NOT NULL DEFAULT (unixepoch())
         );
         CREATE INDEX issue_activity_by_chat ON issue_activity(chat_id, seq);
         CREATE TRIGGER notify_issue_state AFTER UPDATE OF state ON issues
         WHEN NEW.state != OLD.state
         BEGIN
             INSERT INTO issue_activity (chat_id, issue_id, previous, current)
             SELECT m.chat_id, NEW.id, OLD.state, NEW.state
             FROM chat_messages m WHERE m.seq = NEW.source_seq;
         END;
         CREATE TRIGGER notify_task_status AFTER UPDATE OF status ON tasks
         WHEN NEW.status != OLD.status AND NEW.status IN ('running', 'waiting', 'completed', 'failed', 'cancelled')
         BEGIN
             INSERT INTO issue_activity (chat_id, issue_id, task_id, previous, current)
             SELECT m.chat_id, i.id, NEW.id, OLD.status, NEW.status
             FROM issues i JOIN chat_messages m ON m.seq = i.source_seq WHERE i.id = NEW.issue_id;
         END;",
    )?;
    Ok(())
}

pub fn migrate_run_reopens(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS issue_run_reopens (
             activity_seq INTEGER PRIMARY KEY REFERENCES issue_activity(seq),
             run_id TEXT NOT NULL UNIQUE REFERENCES task_runs(id)
         );",
    )?;
    Ok(())
}

pub(super) fn reopen_on_start(db: &Connection, task: &str, run: &str) -> Result<Option<String>> {
    // A narrow write against this Run's own Issue. The normal state trigger
    // produces the activity synchronously, adjacent to the Run start receipt.
    let issue = db
        .query_row(
            "UPDATE issues SET state = 'open'
         WHERE state = 'closed' AND id = (SELECT issue_id FROM tasks WHERE id = ?1)
         RETURNING id",
            [task],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    let Some(issue) = issue else { return Ok(None) };
    anyhow::ensure!(
        db.execute(
            "INSERT INTO issue_run_reopens(activity_seq, run_id)
             SELECT seq, ?2 FROM issue_activity
             WHERE seq = (SELECT max(seq) FROM issue_activity)
               AND issue_id = ?1
               AND task_id IS NULL AND previous = 'closed' AND current = 'open'",
            params![issue, run],
        )? == 1,
        "missing Issue reopen activity"
    );
    Ok(Some(issue))
}

impl Store {
    pub fn notifications(&self, chat: &str, before: i64) -> Result<NotificationPage> {
        let mut query = self.db.prepare(
            "SELECT a.seq, a.issue_id, i.title, a.task_id, a.previous, a.current, a.changed_at, n.number, reopened.run_id
             FROM issue_activity a JOIN issues i ON i.id = a.issue_id
             JOIN issue_short_numbers n ON n.issue_id = i.id
             LEFT JOIN issue_run_reopens reopened ON reopened.activity_seq = a.seq
             WHERE a.chat_id = ?1 AND a.seq < ?2 ORDER BY a.seq DESC LIMIT ?3",
        )?;
        let mut activities = query
            .query_map(params![chat, before, PAGE_SIZE + 1], |row| {
                Ok(IssueActivity {
                    seq: row.get(0)?,
                    issue_id: row.get(1)?,
                    issue_title: row.get(2)?,
                    task_id: row.get(3)?,
                    run_id: row.get(8)?,
                    previous: row.get(4)?,
                    current: row.get(5)?,
                    changed_at: row.get(6)?,
                    short_number: row.get(7)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let next_before = if activities.len() > PAGE_SIZE {
            activities.pop();
            activities.last().map(|activity| activity.seq)
        } else {
            None
        };
        Ok(NotificationPage {
            activities,
            next_before,
        })
    }
}
