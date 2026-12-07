use super::*;
use crate::store::Change;

impl Store {
    pub fn member_threshold(&self, owner: &str) -> Result<i64> {
        Ok(self.db.query_row("SELECT coalesce((SELECT member_threshold FROM feishu_tracking_settings WHERE owner_identity=?1),30)",[owner],|r|r.get(0))?)
    }

    pub fn set_member_threshold(&mut self, owner: &str, threshold: i64) -> Result<()> {
        let (tx, clock) = timing::begin(&mut self.db, "feishu_member_threshold")?;
        let old:i64=tx.query_row("SELECT coalesce((SELECT member_threshold FROM feishu_tracking_settings WHERE owner_identity=?1),30)",[owner],|r|r.get(0))?;
        tx.execute("INSERT INTO feishu_tracking_settings VALUES(?1,?2) ON CONFLICT(owner_identity) DO UPDATE SET member_threshold=?2",params![owner,threshold])?;
        let changed=tx.prepare_cached("SELECT m.chat_id FROM feishu_board_members m
            WHERE m.owner_identity=?1 AND m.member_count>min(?2,?3) AND m.member_count<=max(?2,?3)
            AND NOT EXISTS(SELECT 1 FROM feishu_boards b WHERE b.owner_identity=m.owner_identity AND b.chat_id=m.chat_id AND b.is_peer_dm)")?.query_map(params![owner,old,threshold],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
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

    pub fn board_group_info(
        &mut self,
        owner: &str,
        chat: &str,
        name: &str,
        count: Option<i64>,
    ) -> Result<bool> {
        let (tx, clock) = timing::begin(&mut self.db, "feishu_member_count")?;
        if is_peer_dm(&tx, owner, chat)? {
            timing::commit(tx, clock)?;
            return Ok(false);
        }
        if !name.is_empty() {
            // A later overlap page may carry an older title even after a restart.
            // Only a message newer than this authoritative sample can supply the next name.
            tx.execute(
                "INSERT INTO feishu_name_samples(owner,chat_id,sample,hint_ms)
                SELECT ?1,?2,coalesce(max(sample),0)+1,CAST(unixepoch('subsec')*1000 AS INTEGER)+1
                FROM feishu_name_samples WHERE true
                ON CONFLICT(owner,chat_id) DO UPDATE SET sample=excluded.sample,hint_ms=max(hint_ms,excluded.hint_ms)",
                params![owner, chat],
            )?;
            feishu::name_rules::observe_name(&tx, owner, chat, name)?;
        }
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

    pub fn next_due_group(&self, owner: &str, now: i64) -> Result<Option<(String, bool, bool)>> {
        Ok(self.db.query_row("SELECT p.chat_id,p.cause<>'mention',b.is_peer_dm FROM feishu_board_inputs p JOIN feishu_boards b USING(owner_identity,chat_id)
        LEFT JOIN feishu_board_rules g ON g.owner=b.owner_identity AND g.chat_id=b.chat_id
        WHERE p.owner_identity=?1 AND p.state='queued' AND p.due_at<=?2 AND p.source_at<?2 AND b.retry_at<=?2 AND NOT coalesce(g.blocked,0)
        AND NOT EXISTS(SELECT 1 FROM feishu_board_runs r WHERE r.owner_identity=p.owner_identity AND r.chat_id=p.chat_id AND r.state='running')
        ORDER BY coalesce(b.last_assessed_at,0),p.due_at,p.seq LIMIT 1",params![owner,now],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?)
    }

    pub fn board_recent_removals(&self, owner: &str, chat: &str) -> Result<Vec<Value>> {
        Ok(self
            .db
            .prepare_cached(
                "SELECT item_id,todo_id,revision,removed_at_ms FROM feishu_todo_removals
            WHERE owner_identity=?1 AND chat_id=?2 ORDER BY seq DESC LIMIT 20",
            )?
            .query_map(params![owner, chat], |r| {
                Ok(
                    json!({"item_id":r.get::<_,String>(0)?,"todo_id":r.get::<_,String>(1)?,
            "revision":r.get::<_,i64>(2)?,"removed_at_ms":r.get::<_,i64>(3)?}),
                )
            })?
            .collect::<rusqlite::Result<_>>()?)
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
        let decision = tx.last_insert_rowid();
        tx.execute(
            "INSERT OR IGNORE INTO feishu_removal_sources
            SELECT ?1,?2,e.value,?5 FROM feishu_board_versions v JOIN json_each(v.body,'$.todos') t
            JOIN json_each(v.body,'$.evidence_ids') e
            WHERE v.owner_identity=?1 AND v.chat_id=?2 AND v.item_id=?3 AND t.value->>'id'=?4
              AND (t.value->>'assignment_source' IS NULL OR t.value->>'assignment_source'=e.value)",
            params![owner, chat, item, todo, decision],
        )?;
        retire_untracked(&tx, owner, chat)?;
        // The old run cannot have seen this decision. Retain its still
        // eligible inputs for a fresh assessment, including work on siblings.
        // retire_untracked already retired ordinary inputs if this was the last todo.
        tx.execute("UPDATE feishu_board_inputs SET state='queued',run_id=NULL WHERE owner_identity=?1 AND chat_id=?2 AND state='running'",params![owner,chat])?;
        tx.execute("UPDATE feishu_board_runs SET state='superseded',finished_at=unixepoch() WHERE owner_identity=?1 AND chat_id=?2 AND state='running'",params![owner,chat])?;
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
    let decisions = db
        .prepare_cached(
            "SELECT seq,removed_at_ms,last_run,todo_id FROM feishu_todo_removals
        WHERE owner_identity=?1 AND chat_id=?2 AND item_id=?3 ORDER BY seq DESC",
        )?
        .query_map(params![run.owner, run.chat_id, change.id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?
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
            .find(|d| d.3 == todo.id && d.0 > prior_decision);
        // A previously known, independently identified sibling may acquire
        // personal responsibility using evidence from before another removal.
        // Only a new identity or one previously withheld needs alias checks.
        let prior_block = old.and_then(|t| t["tracking_block"].as_i64());
        let guard = if let Some(d) = specific {
            Some((d.0, d.1, d.2))
        } else if old.is_none() || prior_block.is_some() {
            let anchors = if let Some(id) = &todo.assignment_source {
                json!([id])
            } else {
                json!(change.evidence_ids)
            };
            db.query_row("SELECT seq,removed_at_ms,last_run FROM feishu_todo_removals WHERE owner_identity=?1 AND chat_id=?2
                AND (seq=?3 OR item_id=?4 OR seq IN (SELECT decision FROM feishu_removal_sources
                    WHERE owner_identity=?1 AND chat_id=?2 AND message_id IN (SELECT value FROM json_each(?5))))
                ORDER BY seq DESC LIMIT 1",params![run.owner,run.chat_id,prior_block,change.id,anchors.to_string()],
                |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?
        } else {
            None
        };
        if let Some((seq, removed_at, last_run)) = guard {
            let fresh = generation > last_run
                && assignment.is_some_and(|m| {
                    m.source
                        .created_millis
                        .unwrap_or(m.created_at.saturating_mul(1000))
                        > removed_at
                });
            if fresh
                && todo.status == "open"
                && (todo.assignee == "me" || todo.owner_next_step.is_some())
            {
                if specific.is_some() {
                    value["tracking_after"] = json!(seq);
                }
            } else if specific.is_none() {
                value["tracking_block"] = json!(seq);
                value["tracking_withheld"] = json!(true);
            }
        }
        result.push(value);
    }
    Ok(result)
}
