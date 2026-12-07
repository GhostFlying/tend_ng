use super::{Store, issue_chat};
use anyhow::Result;
use protocol::{IssueInput, OwnerHistorySnapshot, OwnerMessageHistory, TaskAssignment};
use rusqlite::{Connection, OptionalExtension, params};

impl Store {
    pub(crate) fn owner_assignment_scope(
        &self,
        runner: &str,
        assignment: &str,
    ) -> Result<Option<(String, String)>> {
        scope(&self.db, runner, assignment)
    }

    pub(crate) fn owner_source_group(
        &self,
        runner: &str,
        assignment: &str,
        chat: Option<&str>,
    ) -> Result<Option<super::group_source::Group>> {
        let Some((issue, _)) = scope(&self.db, runner, assignment)? else {
            return Ok(None);
        };
        Ok(self
            .db
            .query_row(
                "SELECT b.id,b.chat_id,coalesce(g.app,b.source_app),
                    coalesce(g.owner,b.source_owner),coalesce(g.bot,b.source_bot)
                 FROM issue_group_bindings b LEFT JOIN issue_group_origins g ON g.binding=b.id
                 WHERE b.issue_id=?1 AND b.state='active' AND (?3 IS NULL OR b.chat_id=?3)
                   AND (g.binding IS NOT NULL OR b.source_app IS NOT NULL)
                 ORDER BY g.binding IS NOT NULL DESC, (
                    SELECT max(r.rowid) FROM task_runs r JOIN issue_inputs p ON p.run_id=r.id
                    JOIN issue_group_inbox f ON f.local_id=coalesce(p.payload->'message'->>'id',
                        (SELECT attention_source_message FROM issue_delivery_inputs WHERE input_id=p.id))
                    WHERE r.assignment_id=?2 AND f.binding=b.id
                 ) DESC, b.rowid LIMIT 1",
                params![issue,assignment,chat],
                |r| {
                    Ok(super::group_source::Group {
                        binding: r.get(0)?,
                        chat: r.get(1)?,
                        app: r.get(2)?,
                        owner: r.get(3)?,
                        bot: r.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    pub(crate) fn read_owner_history(
        &self,
        runner: &str,
        assignment: &str,
    ) -> Result<Option<OwnerHistorySnapshot>> {
        let tx = self.db.unchecked_transaction()?;
        let Some((issue, task)) = scope(&tx, runner, assignment)? else {
            return Ok(None);
        };
        let frontier_run_id = tx
            .query_row(
                "SELECT id FROM task_runs WHERE task_id=?1 AND assignment_id=?2
               AND observation->>'turn_id' IS NOT NULL ORDER BY rowid DESC LIMIT 1",
                params![task, assignment],
                |row| row.get(0),
            )
            .optional()?;
        let messages = issue_chat::owner_message_history(&tx, &issue)?;
        let external_handoff_inputs =
            super::feishu_groups::collaborative::pending_handoff_inputs(&tx, &task)?;
        tx.commit()?;
        Ok(Some(OwnerHistorySnapshot {
            external_handoff_inputs,
            frontier_run_id,
            messages,
        }))
    }

    pub(crate) fn read_owner_original(
        &self,
        runner: &str,
        assignment: &str,
        input_id: &str,
    ) -> Result<Option<OwnerMessageHistory>> {
        let tx = self.db.unchecked_transaction()?;
        let Some((issue, _)) = scope(&tx, runner, assignment)? else {
            return Ok(None);
        };
        let payload: Option<String> = tx
            .query_row(
                "SELECT p.payload FROM issue_inputs p JOIN tasks t ON t.id=p.task_id
             JOIN task_runs r ON r.id=p.run_id AND r.task_id=t.id
             WHERE p.id=?1 AND t.issue_id=?2 AND p.payload->>'child_issue_id'=?2
               AND p.payload->>'kind' IN ('issue_message','codebase_review_comment') AND r.observation->>'turn_id' IS NOT NULL",
                params![input_id, issue],
                |row| row.get(0),
            )
            .optional()?;
        let Some(payload) = payload else {
            return Ok(None);
        };
        let mut input: IssueInput = serde_json::from_str(&payload)?;
        issue_chat::project_owner_source(&tx, &mut input)?;
        Ok(OwnerMessageHistory::from_input(&input))
    }
}

fn scope(db: &Connection, runner: &str, assignment: &str) -> Result<Option<(String, String)>> {
    let Some((issue, task, contract)) = current_assignment(db, runner, assignment)? else {
        return Ok(None);
    };
    let contract: TaskAssignment = serde_json::from_str(&contract)?;
    Ok(contract.uses_owner_input().then_some((issue, task)))
}

impl Store {
    pub(crate) fn has_current_read_assignment(
        &self,
        runner: &str,
        assignment: &str,
    ) -> Result<bool> {
        Ok(current_assignment(&self.db, runner, assignment)?.is_some())
    }
}

fn current_assignment(
    db: &Connection,
    runner: &str,
    assignment: &str,
) -> Result<Option<(String, String, String)>> {
    Ok(db
        .query_row(
            "SELECT t.issue_id, t.id, a.contract FROM runner_assignments a
         JOIN tasks t ON t.id=a.task_id AND t.current_assignment=a.id
         JOIN issues i ON i.id=t.issue_id
         WHERE a.id=?1 AND a.runner_id=?2 AND a.state='accepted'
           AND t.status IN ('accepted','waiting','running') AND i.state!='cancelled'
           AND NOT EXISTS(SELECT 1 FROM issue_parks p WHERE p.issue_id=i.id)",
            params![assignment, runner],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?)
}
