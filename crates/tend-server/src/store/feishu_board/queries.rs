use super::*;
use crate::store::discussion::Change;

const SUMMARY: &str = "WITH item_counts AS (
    SELECT owner_identity,chat_id,count(DISTINCT item_id) open_count,sum(kind='mine') mine_count,sum(kind='waiting') waiting_count
    FROM feishu_personal_todos WHERE owner_identity=?1 GROUP BY owner_identity,chat_id
), summary AS (
    SELECT b.*,COALESCE(c.open_count,0) open_count,COALESCE(c.mine_count,0) mine_count,coalesce(c.waiting_count,0) waiting_count,
        (SELECT i.title FROM feishu_personal_todos t JOIN feishu_board_items i
            ON i.owner_identity=t.owner_identity AND i.chat_id=t.chat_id AND i.id=t.item_id
            WHERE t.owner_identity=b.owner_identity AND t.chat_id=b.chat_id ORDER BY t.kind,t.item_id LIMIT 1) headline,
        CASE WHEN g.mute_until_ms=-1 OR g.mute_until_ms>unixepoch('subsec')*1000 THEN g.mute_until_ms END mute_until_ms,
        coalesce(g.name_excluded,0) name_excluded, g.ignored_at_ms IS NOT NULL ignored
    FROM feishu_boards b LEFT JOIN item_counts c USING(owner_identity,chat_id)
    LEFT JOIN feishu_chat_rules g ON g.owner=b.owner_identity AND g.chat_id=b.chat_id WHERE b.owner_identity=?1
), ranked AS (SELECT *,CASE WHEN mine_count>0 THEN 0 WHEN open_count>0 THEN 1 ELSE 2 END AS priority FROM summary) ";

fn summary(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    Ok(
        json!({"chat_id":row.get::<_,String>("chat_id")?,"chat_name":row.get::<_,String>("chat_name")?,
        "task_id":row.get::<_,String>("task_id")?,"open_count":row.get::<_,i64>("open_count")?,
        "mine_count":row.get::<_,i64>("mine_count")?,"source_at":row.get::<_,i64>("source_at")?,
        "waiting_count":row.get::<_,i64>("waiting_count")?,"mute_until_ms":row.get::<_,Option<i64>>("mute_until_ms")?,
        "headline":row.get::<_,Option<String>>("headline")?,"last_assessed_at":row.get::<_,Option<i64>>("last_assessed_at")?,
        "name_excluded":row.get::<_,bool>("name_excluded")?, "ignored":row.get::<_,bool>("ignored")?,"error":row.get::<_,Option<String>>("last_error")?}),
    )
}

fn item_body(
    db: &Connection,
    owner: &str,
    chat: &str,
    text: String,
    ignored: bool,
) -> Result<Value> {
    let mut v: Value = serde_json::from_str(&text)?;
    v["ignored"] = json!(ignored);
    let id = v["id"].as_str().unwrap_or_default();
    let personal: String=db.query_row("SELECT json_group_object(todo_id,kind) FROM feishu_personal_todos WHERE owner_identity=?1 AND chat_id=?2 AND item_id=?3",params![owner,chat,id],|r|r.get(0))?;
    let removed: String=db.query_row("SELECT json_group_object(todo_id,removed_at_ms) FROM (
        SELECT r.todo_id,r.removed_at_ms,max(r.seq) FROM feishu_todo_removals r
        JOIN feishu_board_items i ON i.owner_identity=r.owner_identity AND i.chat_id=r.chat_id AND i.id=r.item_id
        JOIN json_each(i.todos) t ON t.value->>'id'=r.todo_id
        WHERE r.owner_identity=?1 AND r.chat_id=?2 AND r.item_id=?3 AND r.seq>coalesce(t.value->>'tracking_after',0)
        GROUP BY r.todo_id)",params![owner,chat,id],|r|r.get(0))?;
    let kinds: Value = serde_json::from_str(&personal)?;
    let removed: Value = serde_json::from_str(&removed)?;
    for todo in v["todos"].as_array_mut().into_iter().flatten() {
        let id = todo["id"].as_str().unwrap_or_default().to_owned();
        todo["tracking"] = kinds[&id].clone();
        if !removed[&id].is_null() {
            todo["removed_at_ms"] = removed[&id].clone();
        }
    }
    Ok(v)
}

impl Store {
    pub fn board_list(
        &self,
        personal: bool,
        owner: &str,
        before: Option<(i64, i64, &str)>,
        limit: usize,
    ) -> Result<Value> {
        let (rank, at, id) = before.unwrap_or((-1, 0, ""));
        let sql=format!("{SUMMARY} SELECT * FROM ranked WHERE NOT ignored AND (NOT ?6 OR (NOT name_excluded AND (open_count>0 OR mute_until_ms IS NOT NULL))) AND (priority>?2 OR
            (priority=?2 AND (source_at<?3 OR (source_at=?3 AND chat_id>?4)))) ORDER BY priority,source_at DESC,chat_id LIMIT ?5");
        let mut boards = self
            .db
            .prepare_cached(&sql)?
            .query_map(
                params![owner, rank, at, id, limit as i64 + 1, personal],
                |row| Ok((row.get::<_, i64>("priority")?, summary(row)?)),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let more = boards.len() > limit;
        boards.truncate(limit);
        let cursor = boards.last().filter(|_| more).map(|(p, v)| {
            format!(
                "{}:{}:{}",
                p,
                v["source_at"].as_i64().unwrap_or_default(),
                v["chat_id"].as_str().unwrap_or_default()
            )
        });
        Ok(
            json!({"boards":boards.into_iter().map(|(_,v)|v).collect::<Vec<_>>(),"next_before":cursor}),
        )
    }

    pub fn board_items(
        &self,
        owner: &str,
        chat: &str,
        before: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Value>> {
        let serialized=self.db.prepare_cached("SELECT body,ignored FROM feishu_board_items WHERE owner_identity=?1 AND chat_id=?2 AND id>?3
            ORDER BY id LIMIT ?4")?.query_map(params![owner,chat,before.unwrap_or(""),limit as i64],|r|Ok((r.get(0)?,r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        serialized
            .into_iter()
            .map(|(s, i)| item_body(&self.db, owner, chat, s, i))
            .collect()
    }

    pub fn board_open_items(&self, owner: &str, chat: &str, limit: usize) -> Result<Vec<Value>> {
        let rows=self.db.prepare_cached("SELECT body FROM feishu_board_items WHERE owner_identity=?1 AND chat_id=?2 AND ignored=0
            AND EXISTS(SELECT 1 FROM feishu_personal_todos t WHERE t.owner_identity=?1 AND t.chat_id=?2 AND t.item_id=feishu_board_items.id) ORDER BY id LIMIT ?3")?.query_map(params![owner,chat,limit as i64],|r|r.get::<_,String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.into_iter()
            .map(|s| item_body(&self.db, owner, chat, s, false))
            .collect()
    }

    pub fn board_detail(
        &self,
        personal: bool,
        owner: &str,
        chat: &str,
        before: Option<&str>,
        limit: usize,
    ) -> Result<Option<Value>> {
        let snapshot = self.db.unchecked_transaction()?;
        let sql = format!("{SUMMARY} SELECT * FROM ranked WHERE chat_id=?2");
        let Some(mut board) = self
            .db
            .query_row(&sql, params![owner, chat], summary)
            .optional()?
        else {
            return Ok(None);
        };
        let (priority, id) = before.and_then(Self::board_item_cursor).unwrap_or((-1, ""));
        let rows=self.db.prepare_cached("WITH ordered AS (
            SELECT id,body,ignored,CASE WHEN ignored THEN 4 ELSE coalesce((SELECT min(CASE kind WHEN 'mine' THEN 0 ELSE 1 END) FROM feishu_personal_todos t WHERE t.owner_identity=?1 AND t.chat_id=?2 AND t.item_id=i.id), CASE state WHEN 'done' THEN 3 ELSE 2 END) END priority FROM feishu_board_items i
            WHERE owner_identity=?1 AND chat_id=?2)
            SELECT priority,body,ignored FROM ordered WHERE (NOT ?6 OR priority<2) AND (priority>?3 OR (priority=?3 AND id>?4))
            ORDER BY priority,id LIMIT ?5")?.query_map(params![owner,chat,priority,id,limit as i64+1,personal],|r|
                Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,bool>(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        let more = rows.len() > limit;
        let mut cursor = None;
        let mut items = Vec::new();
        for (priority, raw, ignored) in rows.into_iter().take(limit) {
            let item = item_body(&self.db, owner, chat, raw, ignored)?;
            if more {
                cursor = Some(format!(
                    "{priority}-{}",
                    item["id"].as_str().unwrap_or_default()
                ));
            }
            items.push(item);
        }
        board["next_before"] = json!(cursor);
        for item in &mut items {
            let id = item["id"]
                .as_str()
                .expect("item identity in stored board")
                .to_owned();
            feishu::board_action_links(&self.db, owner, chat, &id, item)?;
        }
        board["items"] = json!(items);
        board["assessment_usage"] = self.board_assessment_usage(owner, chat)?;
        let work:Option<String>=self.db.query_row("SELECT state FROM feishu_board_inputs WHERE owner_identity=?1 AND chat_id=?2
            AND state IN ('queued','running') ORDER BY CASE state WHEN 'running' THEN 0 ELSE 1 END LIMIT 1",
            params![owner,chat],|r|r.get(0)).optional()?;
        let mut gaps = Vec::new();
        let mut query=self.db.prepare_cached("SELECT value FROM json_each((SELECT read_gaps FROM feishu_board_runs
            WHERE owner_identity=?1 AND chat_id=?2 ORDER BY started_at DESC,rowid DESC LIMIT 1))
            UNION SELECT gap FROM feishu_board_scan_pages WHERE owner=?1 AND scope=?2 AND gap IS NOT NULL
            UNION SELECT gap FROM feishu_board_evidence_gaps WHERE owner=?1 AND chat_id=?2")?;
        for gap in query.query_map(params![owner, chat], |row| row.get::<_, String>(0))? {
            gaps.push(gap?);
        }
        board["gaps"] = json!(gaps);
        board["status"] = json!(if board["ignored"] == true {
            "ignored"
        } else if work.as_deref() == Some("running") {
            "running"
        } else if board["error"].is_string() {
            "failed"
        } else {
            work.as_deref().unwrap_or("idle")
        });
        snapshot.commit()?;
        Ok(Some(board))
    }

    pub fn board_item_cursor(raw: &str) -> Option<(i64, &str)> {
        let (priority, id) = raw.split_once('-')?;
        let priority = priority.parse::<i64>().ok()?;
        ((0..=4).contains(&priority) && protocol::valid_id(id)).then_some((priority, id))
    }

    pub fn board_item_history(
        &self,
        owner: &str,
        chat: &str,
        id: &str,
        before_revision: Option<i64>,
        limit: usize,
    ) -> Result<Option<Value>> {
        let snapshot = self.db.unchecked_transaction()?;
        let found: Option<(String, bool)> = self
            .db
            .query_row(
                "SELECT body,ignored FROM feishu_board_items
            WHERE owner_identity=?1 AND chat_id=?2 AND id=?3",
                params![owner, chat, id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((body, ignored)) = found else {
            return Ok(None);
        };
        let mut item = item_body(&self.db, owner, chat, body, ignored)?;
        let mut rows = self
            .db
            .prepare_cached(
                "SELECT revision,run_id,body,(SELECT json_group_array(todo_id) FROM feishu_todo_removals r
                WHERE r.owner_identity=v.owner_identity AND r.chat_id=v.chat_id AND r.item_id=v.item_id AND r.revision=v.revision)
                FROM feishu_board_versions v
            WHERE owner_identity=?1 AND chat_id=?2 AND item_id=?3 AND revision<?4 ORDER BY revision DESC LIMIT ?5",
            )?
            .query_map(params![owner, chat, id,before_revision.unwrap_or(i64::MAX),limit as i64+1], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_,String>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let more = rows.len() > limit;
        rows.truncate(limit);
        item["history_next_before"] = json!(rows.last().filter(|_| more).map(|r| r.0));
        item["history"]=json!(rows.into_iter().map(|(revision,run,body,removed)|Ok(json!({"removed_todos":serde_json::from_str::<Value>(&removed)?,"revision":revision,"run_id":run,"body":serde_json::from_str::<Value>(&body)?})))
            .collect::<Result<Vec<_>>>()?);
        feishu::board_action_links(&self.db, owner, chat, id, &mut item)?;
        snapshot.commit()?;
        Ok(Some(item))
    }

    pub fn board_ignore_item(
        &mut self,
        owner: &str,
        chat: &str,
        id: &str,
        revision: i64,
        ignored: bool,
    ) -> Result<Change<()>> {
        let (tx, clock) = timing::begin(&mut self.db, "feishu_board_ignore_item")?;
        let found:Option<i64>=tx.query_row("SELECT revision FROM feishu_board_items WHERE owner_identity=?1 AND chat_id=?2 AND id=?3",
            params![owner,chat,id],|r|r.get(0)).optional()?;
        let Some(current) = found else {
            return Ok(Change::Missing);
        };
        if current != revision {
            return Ok(Change::Conflict);
        }
        tx.execute("UPDATE feishu_board_items SET ignored=?4 WHERE owner_identity=?1 AND chat_id=?2 AND id=?3",
            params![owner,chat,id,ignored])?;
        retire_untracked(&tx, owner, chat)?;
        timing::commit(tx, clock)?;
        Ok(Change::Ok(()))
    }
}
