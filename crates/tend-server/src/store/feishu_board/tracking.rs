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
        let saved:Option<i64>=tx.query_row("SELECT revision FROM feishu_todo_removals WHERE owner_identity=?1 AND chat_id=?2 AND item_id=?3 AND todo_id=?4",params![owner,chat,item,todo],|r|r.get(0)).optional()?;
        if saved == Some(revision) {
            return Ok(Change::Ok(()));
        }
        let exists:Option<i64>=tx.query_row("SELECT revision FROM feishu_board_items WHERE owner_identity=?1 AND chat_id=?2 AND id=?3",params![owner,chat,item],|r|r.get(0)).optional()?;
        if exists.is_none() {
            return Ok(Change::Missing);
        }
        if exists != Some(revision) {
            return Ok(Change::Conflict);
        }
        let n=tx.execute("INSERT INTO feishu_todo_removals SELECT owner_identity,chat_id,item_id,todo_id,?5,CAST(unixepoch('subsec')*1000 AS INTEGER) FROM feishu_personal_todos WHERE owner_identity=?1 AND chat_id=?2 AND item_id=?3 AND todo_id=?4",params![owner,chat,item,todo,revision])?;
        if n == 0 {
            return Ok(Change::Conflict);
        }
        // Older versions only have item-wide citations. Prefer the todo's
        // own assignment citation when one was recorded.
        tx.execute("INSERT OR IGNORE INTO feishu_removed_sources
            SELECT v.owner_identity,v.chat_id,e.value FROM feishu_board_versions v
            JOIN json_each(v.body,'$.todos') t JOIN json_each(v.body,'$.evidence_ids') e
            WHERE v.owner_identity=?1 AND v.chat_id=?2 AND v.item_id=?3 AND v.revision<=?5
            AND t.value->>'id'=?4 AND (t.value->>'assignment_source' IS NULL OR t.value->>'assignment_source'=e.value)",
            params![owner,chat,item,todo,revision])?;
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
    let cited = serde_json::to_string(&change.evidence_ids)?;
    let repeated = db
        .prepare_cached(
            "SELECT message_id FROM feishu_removed_sources
        WHERE owner_identity=?1 AND chat_id=?2 AND message_id IN (SELECT value FROM json_each(?3))",
        )?
        .query_map(params![run.owner, run.chat_id, cited], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    let previous: std::collections::HashMap<_, _> = previous
        .and_then(|v| v["todos"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|todo| Some((todo["id"].as_str()?, todo)))
        .collect();
    let mut result = Vec::new();
    for todo in &change.todos {
        let mut value = serde_json::to_value(todo)?;
        let old = previous.get(todo.id.as_str());
        let was_withheld = old.is_some_and(|v| v["tracking_withheld"] == true);
        let fresh = if let Some(id) = &todo.assignment_source {
            let cited_now = sources.iter().any(|e| &e.id == id);
            ensure!(
                cited_now || old.is_some_and(|v| v["assignment_source"].as_str() == Some(id)),
                "Assignment source must be cited"
            );
            cited_now && !repeated.contains(id)
        } else {
            false
        };
        if was_withheld && !fresh {
            value["tracking_withheld"] = json!(true);
        } else if !fresh
            && !repeated.is_empty()
            && todo.status == "open"
            && (todo.assignee == "me" || todo.owner_next_step.is_some())
        {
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
        result.push(value);
    }
    Ok(result)
}
