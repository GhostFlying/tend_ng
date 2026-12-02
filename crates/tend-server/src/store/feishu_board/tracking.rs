use super::*;
use crate::store::discussion::Change;

impl Store {
    pub fn member_threshold(&self, owner: &str) -> Result<i64> {
        Ok(self.db.query_row("SELECT coalesce((SELECT member_threshold FROM feishu_tracking_settings WHERE owner_identity=?1),30)",[owner],|r|r.get(0))?)
    }

    pub fn set_member_threshold(&mut self, owner: &str, threshold: i64) -> Result<()> {
        let (tx, clock) = timing::begin(&mut self.db, "feishu_member_threshold")?;
        let old:i64=tx.query_row("SELECT coalesce((SELECT member_threshold FROM feishu_tracking_settings WHERE owner_identity=?1),30)",[owner],|r|r.get(0))?;
        tx.execute("INSERT INTO feishu_tracking_settings VALUES(?1,?2) ON CONFLICT(owner_identity) DO UPDATE SET member_threshold=?2",params![owner,threshold])?;
        let changed=tx.prepare_cached("SELECT chat_id FROM feishu_board_members WHERE owner_identity=?1 AND member_count>min(?2,?3) AND member_count<=max(?2,?3)")?.query_map(params![owner,old,threshold],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        for chat in changed {
            if threshold < old {
                retire_ordinary(&tx, owner, &chat)?;
            } else {
                restart_watch(&tx, owner, &chat)?;
            }
        }
        timing::commit(tx, clock)?;
        Ok(())
    }

    pub fn board_member_count(
        &mut self,
        owner: &str,
        chat: &str,
        count: Option<i64>,
    ) -> Result<bool> {
        let (tx, clock) = timing::begin(&mut self.db, "feishu_member_count")?;
        let known:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM feishu_board_members WHERE owner_identity=?1 AND chat_id=?2)",params![owner,chat],|r|r.get(0))?;
        let was_small = small_group(&tx, owner, chat)?;
        tx.execute("INSERT INTO feishu_board_members(owner_identity,chat_id,member_count) VALUES(?1,?2,?3) ON CONFLICT(owner_identity,chat_id) DO UPDATE SET member_count=?3 WHERE member_count IS NOT ?3",params![owner,chat,count])?;
        let small = small_group(&tx, owner, chat)?;
        if !small {
            retire_ordinary(&tx, owner, chat)?;
        } else if known && !was_small {
            restart_watch(&tx, owner, chat)?;
        }
        timing::commit(tx, clock)?;
        Ok(small)
    }

    pub fn next_due_group(&self, owner: &str, now: i64) -> Result<Option<(String, bool)>> {
        Ok(self.db.query_row("SELECT p.chat_id,p.cause<>'mention' FROM feishu_board_inputs p JOIN feishu_boards b USING(owner_identity,chat_id)
        LEFT JOIN feishu_board_rules g ON g.owner=b.owner_identity AND g.chat_id=b.chat_id
        WHERE p.owner_identity=?1 AND p.state='queued' AND p.due_at<=?2 AND p.source_at<?2 AND b.retry_at<=?2 AND NOT coalesce(g.blocked,0)
        AND NOT EXISTS(SELECT 1 FROM feishu_board_runs r WHERE r.owner_identity=p.owner_identity AND r.chat_id=p.chat_id AND r.state='running')
        ORDER BY coalesce(b.last_assessed_at,0),p.due_at,p.seq LIMIT 1",params![owner,now],|r|Ok((r.get(0)?,r.get(1)?))).optional()?)
    }

    pub fn board_remove_todo(
        &mut self,
        owner: &str,
        chat: &str,
        item: &str,
        todo: &str,
        revision: i64,
    ) -> Result<Change<()>> {
        let (tx, clock) = timing::begin(&mut self.db, "feishu_remove_todo")?;
        let saved: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM feishu_todo_removals
            WHERE owner_identity=?1 AND chat_id=?2 AND item_id=?3 AND todo_id=?4 AND revision=?5)",
            params![owner, chat, item, todo, revision],
            |r| r.get(0),
        )?;
        if saved {
            return Ok(Change::Ok(()));
        }
        let exists:Option<i64>=tx.query_row("SELECT revision FROM feishu_board_items WHERE owner_identity=?1 AND chat_id=?2 AND id=?3",params![owner,chat,item],|r|r.get(0)).optional()?;
        if exists.is_none() {
            return Ok(Change::Missing);
        }
        if exists != Some(revision) {
            return Ok(Change::Conflict);
        }
        let n=tx.execute("INSERT INTO feishu_todo_removals(owner_identity,chat_id,item_id,todo_id,revision,removed_at_ms,last_run)
            SELECT owner_identity,chat_id,item_id,todo_id,?5,CAST(unixepoch('subsec')*1000 AS INTEGER),
                (SELECT coalesce(max(rowid),0) FROM feishu_board_runs)
            FROM feishu_personal_todos WHERE owner_identity=?1 AND chat_id=?2 AND item_id=?3 AND todo_id=?4",
            params![owner,chat,item,todo,revision])?;
        if n == 0 {
            return Ok(Change::Conflict);
        }
        retire_untracked(&tx, owner, chat)?;
        timing::commit(tx, clock)?;
        Ok(Change::Ok(()))
    }
}

fn restart_watch(db: &Connection, owner: &str, chat: &str) -> Result<()> {
    db.execute("UPDATE feishu_board_members SET ordinary_from_ms=CAST(unixepoch('subsec')*1000 AS INTEGER) WHERE owner_identity=?1 AND chat_id=?2",params![owner,chat])?;
    db.execute("UPDATE feishu_boards SET observe_from=unixepoch(),scanned_at=unixepoch() WHERE owner_identity=?1 AND chat_id=?2",params![owner,chat])?;
    Ok(())
}

// Stable IDs preserve an operator's decision across model updates. A new ID in
// the same group must not launder the removed assignment's old evidence either.
pub(super) fn assessed_todos(
    db: &Connection,
    run: &BoardRun,
    change: &BoardItemChange,
    previous: Option<&Value>,
    sources: &[&FeishuEvidence],
) -> Result<Vec<Value>> {
    let decisions=db.prepare_cached("SELECT seq,removed_at_ms,last_run,item_id,todo_id FROM feishu_todo_removals
        WHERE owner_identity=?1 AND chat_id=?2 AND (item_id=?3 OR seq=(SELECT max(seq) FROM feishu_todo_removals WHERE owner_identity=?1 AND chat_id=?2))
        ORDER BY seq DESC")?.query_map(params![run.owner,run.chat_id,change.id],|r|Ok((
            r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let generation: i64 = db.query_row(
        "SELECT rowid FROM feishu_board_runs WHERE id=?1",
        [&run.id],
        |r| r.get(0),
    )?;
    let previous: std::collections::HashMap<_, _> = previous
        .and_then(|v| v["todos"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|t| Some((t["id"].as_str()?, t)))
        .collect();
    let mut result = Vec::new();
    for todo in &change.todos {
        let mut value = serde_json::to_value(todo)?;
        let old = previous.get(todo.id.as_str());
        let assignment = todo
            .assignment_source
            .as_ref()
            .and_then(|id| sources.iter().find(|m| &m.id == id));
        ensure!(
            todo.assignment_source.is_none()
                || assignment.is_some()
                || old.is_some_and(
                    |t| t["assignment_source"].as_str() == todo.assignment_source.as_deref()
                ),
            "Assignment source must be cited"
        );
        let prior_decision = old.and_then(|t| t["tracking_after"].as_i64()).unwrap_or(0);
        if prior_decision > 0 {
            value["tracking_after"] = json!(prior_decision);
        }
        let specific = decisions
            .iter()
            .find(|d| d.3 == change.id && d.4 == todo.id && d.0 > prior_decision);
        if let Some((seq, removed_at, last_run, _, _)) = specific.or(decisions.first()) {
            let fresh = todo.status == "open"
                && (todo.assignee == "me" || todo.owner_next_step.is_some())
                && generation > *last_run
                && assignment.is_some_and(|m| {
                    m.source
                        .created_millis
                        .unwrap_or(m.created_at.saturating_mul(1000))
                        > *removed_at
                });
            if fresh {
                if specific.is_some() {
                    value["tracking_after"] = json!(seq);
                }
            } else {
                let existing: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM feishu_open_responsibilities WHERE
                    owner_identity=?1 AND chat_id=?2 AND item_id=?3 AND todo_id=?4)",
                    params![run.owner, run.chat_id, change.id, todo.id],
                    |r| r.get(0),
                )?;
                if !existing {
                    value["tracking_withheld"] = json!(true);
                }
            }
        }
        result.push(value);
    }
    Ok(result)
}
