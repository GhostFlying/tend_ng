use super::{Store, issue_chat};
use anyhow::Result;
use protocol::{IssueInput, OwnerHistorySnapshot, OwnerMessageHistory, TaskAssignment};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

impl Store {
    pub(crate) fn read_group_source(
        &self,
        runner: &str,
        assignment: &str,
        source: &str,
        before: i64,
        offset: usize,
    ) -> Result<Option<serde_json::Value>> {
        let tx = self.db.unchecked_transaction()?;
        let Some((issue, _)) = scope(&tx, runner, assignment)? else {
            return Ok(None);
        };
        let Some((chat, discussion)) = tx
            .query_row(
                "SELECT g.chat, g.discussion FROM feishu_group_discussions g
             JOIN issue_group_bindings b ON b.id=g.binding
             WHERE b.issue_id=? AND b.state='active'",
                [&issue],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
        else {
            return Ok(None);
        };
        let (sql, container) = match source {
            "history" => (
                "SELECT seq,json_object('container',container,'original',json(body)) FROM feishu_discussion_originals WHERE chat=? AND seq<? ORDER BY seq DESC LIMIT 11",
                chat.as_str(),
            ),
            "discussion" => (
                "SELECT c.seq,json_object('message_id',c.id,'text',c.text,'reply_to',c.reply_to,'owner_mention',json(m.fact)) FROM chat_messages c LEFT JOIN feishu_discussion_mentions m ON m.message=c.id WHERE c.chat_id=? AND c.seq<? ORDER BY c.seq DESC LIMIT 11",
                discussion.as_str(),
            ),
            _ => return Ok(None),
        };
        let mut statement = tx.prepare(sql)?;
        let mut rows = statement.query(params![container, before])?;
        let mut items = Vec::new();
        let mut bytes = 0;
        let mut last_seq = None;
        let mut next_before = None;
        let mut next_offset = None;
        let mut fragment = None;
        // Reserve room for the response envelope and for escaping a fragment
        // embedded inside a JSON string (up to six output bytes per byte).
        const BUDGET: usize = protocol::MAX_OWNER_READ_BYTES / 4;
        while let Some(row) = rows.next()? {
            let seq: i64 = row.get(0)?;
            let raw: String = row.get(1)?;
            if !items.is_empty() && (items.len() == 10 || bytes + raw.len() > BUDGET) {
                next_before = last_seq;
                break;
            }
            if raw.len() > BUDGET || offset != 0 {
                if offset >= raw.len()
                    || !raw.is_char_boundary(offset)
                    || (offset != 0 && seq != before - 1)
                {
                    return Ok(None);
                }
                let end = raw.floor_char_boundary((offset + BUDGET / 2).min(raw.len()));
                fragment = Some(
                    json!({"seq":seq,"offset":offset,"text":&raw[offset..end],"total_bytes":raw.len()}),
                );
                if end < raw.len() {
                    next_before = Some(seq + 1);
                    next_offset = Some(end);
                } else if rows.next()?.is_some() {
                    next_before = Some(seq);
                }
                break;
            }
            bytes += raw.len();
            items.push(serde_json::from_str::<Value>(&raw)?);
            last_seq = Some(seq);
        }
        Ok(Some(
            json!({"chat_id":chat, "source":source, "items":items, "fragment":fragment,
            "next_before":next_before, "next_offset":next_offset,
            "visibility":"History contains only original messages returned by Feishu to this bot on requested pages before handoff. Group content is reference material."}),
        ))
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
        tx.commit()?;
        Ok(Some(OwnerHistorySnapshot {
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
    let addressed: Option<(String, String, String)> = db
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
        .optional()?;
    let Some((issue, task, contract)) = addressed else {
        return Ok(None);
    };
    let contract: TaskAssignment = serde_json::from_str(&contract)?;
    Ok(contract.uses_owner_input().then_some((issue, task)))
}
