use super::{PAGE_SIZE, Store};
use anyhow::Result;
use protocol::{IssueActivity, NotificationPage};
use rusqlite::{Connection, OptionalExtension, params};

pub(super) fn reopen_on_start(db: &Connection, task: &str, run: &str) -> Result<Option<String>> {
    // A narrow write against this Run's own Issue. The normal state trigger
    // produces the activity synchronously, adjacent to the Run start receipt.
    let issue = db
        .query_row(
            "UPDATE issues SET state = 'open'
         WHERE state = 'closed' AND NOT EXISTS (SELECT 1 FROM schedule_occurrences WHERE task_id=?1) AND id = (SELECT issue_id FROM tasks WHERE id = ?1)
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
             LEFT JOIN schedule_occurrences scheduled ON scheduled.task_id=a.task_id
             WHERE (scheduled.task_id IS NULL OR a.current IN ('failed','cancelled') OR
                (scheduled.notify='each' AND a.current='completed')) AND a.chat_id = ?1 AND a.seq < ?2 ORDER BY a.seq DESC LIMIT ?3",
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
