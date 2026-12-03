use crate::store::{
    Store,
    discussion::{self, Change},
    timing,
};
use anyhow::{Context, Result};
use protocol::{
    DiscussionQuickHandoff, DiscussionQuickRequest, DiscussionReference, DiscussionSource,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

fn bridge_operation(chat: &str) -> String {
    format!("discussion-handoff-{chat}")
}

/// Target-owned rows share the original Feishu snapshot store. Old suggestion IDs
/// are UUIDs; board item references also include the verified account and group.
fn board_key(owner: &str, group: &str, item: &str) -> String {
    format!("board:{owner}:{group}:{item}")
}

fn current_item(
    db: &Connection,
    owner: &str,
    group: &str,
    item: &str,
    revision: i64,
) -> Result<Change<Value>> {
    let row = db
        .query_row(
            "SELECT i.revision, i.body, b.chat_name FROM feishu_board_items i
           JOIN feishu_boards b USING (owner_identity,chat_id)
          WHERE i.owner_identity=?1 AND i.chat_id=?2 AND i.id=?3",
            params![owner, group, item],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    match row {
        Some((version, body, name)) if version == revision => Ok(Change::Ok(json!({
            "owner_identity":owner,"chat_id":group,"chat_name":name,
            "item":serde_json::from_str::<Value>(&body)?,
        }))),
        Some(_) => Ok(Change::Conflict),
        None => Ok(Change::Missing),
    }
}

fn item_href(group: &str, item: &str, revision: i64) -> String {
    format!("/feishu-suggestions?chat={group}&item={item}&revision={revision}")
}

fn insert_chat(
    db: &Connection,
    group: &str,
    item: &str,
    revision: i64,
    snapshot: &Value,
) -> Result<String> {
    let chat = protocol::new_id();
    let title = snapshot["item"]["title"]
        .as_str()
        .context("Board item title is missing")?;
    let title: String = format!("飞书 · {title}").chars().take(120).collect();
    db.execute(
        "INSERT INTO discussions(chat_id,operation_id,creation,title,origin,title_source)
         VALUES(?1,?2,'{}',?3,?4,'manual')",
        params![
            chat,
            format!("feishu-discussion-{chat}"),
            title,
            json!({"label":"飞书建议","href":item_href(group,item,revision)}).to_string()
        ],
    )?;
    Ok(chat)
}

fn attach(
    db: &Connection,
    chat: &str,
    key: &str,
    group: &str,
    item: &str,
    revision: i64,
    snapshot: &Value,
) -> Result<()> {
    let reference = DiscussionReference {
        id: format!("feishu:{key}"),
        source: DiscussionSource::FeishuBoardItem {
            chat_id: group.into(),
            item_id: item.into(),
            revision,
        },
        label: format!(
            "{} · v{revision}",
            snapshot["item"]["title"]
                .as_str()
                .context("Board item title is missing")?
        ),
        href: Some(item_href(group, item, revision)),
    };
    db.execute(
        "INSERT OR IGNORE INTO feishu_discussion_snapshots VALUES(?1,?2,?3,?4)",
        params![chat, key, revision, snapshot.to_string()],
    )?;
    db.execute(
        "INSERT INTO discussion_references(chat_id,id,reference) VALUES(?1,?2,?3)
         ON CONFLICT(chat_id,id) DO UPDATE SET reference=excluded.reference",
        params![chat, reference.id, serde_json::to_string(&reference)?],
    )?;
    Ok(())
}

pub(in crate::store) fn board_action_links(
    db: &Connection,
    owner: &str,
    group: &str,
    item: &str,
    body: &mut Value,
) -> Result<()> {
    let key = board_key(owner, group, item);
    let mut links = db.prepare_cached(
        "SELECT l.chat_id,l.revision,d.title,d.archived,
           EXISTS(SELECT 1 FROM discussion_references r WHERE r.chat_id=l.chat_id AND r.id=('feishu:'||l.suggestion_id))
           FROM feishu_discussion_links l JOIN discussions d ON d.chat_id=l.chat_id
          WHERE l.owner=?1 AND l.suggestion_id=?2 ORDER BY d.updated_at DESC,l.chat_id",
    )?;
    body["discussions"] = json!(links.query_map(params![owner,key], |r| Ok(json!({
        "chat_id":r.get::<_,String>(0)?,"revision":r.get::<_,i64>(1)?,"title":r.get::<_,String>(2)?,
        "archived":r.get::<_,bool>(3)?,"attached":r.get::<_,bool>(4)?
    })))?.collect::<rusqlite::Result<Vec<_>>>()?);
    let mut bridges = db.prepare_cached(
        "SELECT revision,chat_id FROM feishu_handoff_bridges WHERE owner=?1 AND suggestion_id=?2 ORDER BY revision DESC",
    )?;
    let mut handoffs = Vec::new();
    for row in bridges.query_map(params![owner, key], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
    })? {
        let (revision, chat) = row?;
        handoffs.push(json!({"revision":revision,"handoff":discussion::quick_status(db, &chat, &bridge_operation(&chat))?}));
    }
    body["handoffs"] = json!(handoffs);
    let mut deliveries = db.prepare_cached(
        "SELECT d.revision,d.todo_id,d.mode,d.message_id,i.outcome,
                json_extract(d.snapshot,'$.todo.text'),w.id,n.number,
                (SELECT r.id FROM chat_messages r WHERE r.reply_to=m.id AND r.operation_id IS NULL
                  AND NOT EXISTS(SELECT 1 FROM router_chat_feedback f WHERE f.message_seq=r.seq) ORDER BY r.seq DESC LIMIT 1)
           FROM feishu_todo_deliveries d JOIN chat_messages m ON m.id=d.message_id
           JOIN router_inputs i ON i.message_seq=m.seq AND i.report_id IS NULL AND i.attention_id IS NULL AND i.external_batch IS NULL
           LEFT JOIN issues w ON w.source_seq=m.seq AND w.parent_issue_id IS NULL
           LEFT JOIN issue_short_numbers n ON n.issue_id=w.id
           WHERE d.owner=?1 AND d.chat_id=?2 AND d.item_id=?3 ORDER BY m.seq DESC")?;
    body["todo_deliveries"] = json!(deliveries.query_map(params![owner,group,item], |r| Ok(json!({
        "revision":r.get::<_,i64>(0)?, "todo_id":r.get::<_,String>(1)?, "mode":r.get::<_,String>(2)?,
        "message_id":r.get::<_,String>(3)?, "outcome":r.get::<_,Option<String>>(4)?,
        "text":r.get::<_,String>(5)?, "issue_id":r.get::<_,Option<String>>(6)?, "short_number":r.get::<_,Option<i64>>(7)?, "reply_id":r.get::<_,Option<String>>(8)?
    })))?.collect::<rusqlite::Result<Vec<_>>>()?);
    Ok(())
}

fn selected_todo(
    db: &Connection,
    owner: &str,
    group: &str,
    item: &str,
    revision: i64,
    todo: &str,
) -> Result<Change<Value>> {
    let source = match current_item(db, owner, group, item, revision)? {
        Change::Ok(source) => source,
        Change::Missing => return Ok(Change::Missing),
        _ => return Ok(Change::Conflict),
    };
    let body = &source["item"];
    let Some(selected) = body["todos"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|t| t["id"] == todo)
    else {
        return Ok(Change::Missing);
    };
    if selected["status"] != "open" {
        return Ok(Change::Conflict);
    }
    Ok(Change::Ok(json!({
        "owner_identity":owner,"chat_id":group,"chat_name":source["chat_name"],"item_id":item,"revision":revision,
        "todo":{"id":todo,"text":selected["text"],"assignee":selected["assignee"],"assignment_source":selected["assignment_source"],"owner_next_step":selected["owner_next_step"]},
        "reference":{"title":body["title"], "background":body["background"], "progress":body["progress"], "evidence":body["evidence"]},
        "href":item_href(group,item,revision)
    })))
}

impl Store {
    pub fn is_board_todo_message(&self, message: &str) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM feishu_todo_deliveries WHERE message_id=?1)",
            [message],
            |r| r.get(0),
        )?)
    }

    pub fn board_todo_preview(
        &self,
        owner: &str,
        group: &str,
        item: &str,
        revision: i64,
        todo: &str,
    ) -> Result<Change<Value>> {
        selected_todo(&self.db, owner, group, item, revision, todo)
    }

    pub fn deliver_board_todo(
        &mut self,
        owner: &str,
        group: &str,
        item: &str,
        revision: i64,
        todo: &str,
        mode: &str,
    ) -> Result<Change<protocol::Receipt>> {
        let (tx, clock) = timing::begin(&mut self.db, "feishu_todo_delivery")?;
        if let Some(message_id) = tx.query_row(
            "SELECT message_id FROM feishu_todo_deliveries WHERE owner=?1 AND chat_id=?2 AND item_id=?3 AND revision=?4 AND todo_id=?5 AND mode=?6",
            params![owner,group,item,revision,todo,mode], |r|r.get(0)).optional()? {
            return Ok(Change::Ok(protocol::Receipt { message_id }));
        }
        let snapshot = match selected_todo(&tx, owner, group, item, revision, todo)? {
            Change::Ok(snapshot) => snapshot,
            Change::Missing => return Ok(Change::Missing),
            _ => return Ok(Change::Conflict),
        };
        let label = match mode {
            "work" => "请现在处理这条待办",
            "sync" => "仅同步这条待办",
            _ => return Ok(Change::Conflict),
        };
        let text = format!(
            "{label}（第 {revision} 版）\n\n{}\n\n[查看飞书看板事项]({})",
            snapshot["todo"]["text"]
                .as_str()
                .context("todo text missing")?,
            item_href(group, item, revision)
        );
        let receipt = crate::store::insert_chat_input(
            &tx,
            "main",
            &protocol::SendMessage {
                operation_id: protocol::new_id(),
                text,
                reply_to: None,
                attachment_ids: Vec::new(),
            },
        )?;
        tx.execute(
            "INSERT INTO feishu_todo_deliveries VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                owner,
                group,
                item,
                revision,
                todo,
                mode,
                receipt.message_id,
                snapshot.to_string()
            ],
        )?;
        timing::commit(tx, clock)?;
        Ok(Change::Ok(receipt))
    }

    pub fn board_discuss(
        &mut self,
        owner: &str,
        group: &str,
        item: &str,
        revision: i64,
        chat: Option<&str>,
    ) -> Result<Change<String>> {
        let id = board_key(owner, group, item);
        let (tx, clock) = timing::begin(&mut self.db, "feishu_discuss")?;
        let existing = match chat {
            Some(chat) => Some(chat.to_owned()),
            None => tx.query_row(
                "SELECT chat_id FROM feishu_discussion_links WHERE owner=?1 AND suggestion_id=?2 AND is_default=1",
                [owner,id.as_str()], |r| r.get(0),
            ).optional()?,
        };
        // An exact retry can read the existing association after the selection changed.
        if let Some(existing) = &existing {
            let recorded: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM feishu_discussion_links l JOIN feishu_discussion_snapshots s
                   ON s.chat_id=l.chat_id AND s.suggestion_id=l.suggestion_id
                   WHERE l.owner=?1 AND l.suggestion_id=?2 AND l.chat_id=?3 AND s.revision=?4)",
                params![owner, id, existing, revision],
                |r| r.get(0),
            )?;
            if recorded {
                return Ok(Change::Ok(existing.clone()));
            }
        }
        let evidence = match current_item(&tx, owner, group, item, revision)? {
            Change::Ok(e) => e,
            Change::Missing => return Ok(Change::Missing),
            _ => return Ok(Change::Conflict),
        };
        let target = if let Some(chat) = existing {
            let visible: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM discussions d WHERE d.chat_id=?1
                   AND NOT EXISTS(SELECT 1 FROM feishu_handoff_bridges b WHERE b.chat_id=d.chat_id))",
                [&chat], |r| r.get(0),
            )?;
            if !visible {
                return Ok(Change::Missing);
            }
            chat
        } else {
            insert_chat(&tx, group, item, revision, &evidence)?
        };
        attach(&tx, &target, &id, group, item, revision, &evidence)?;
        tx.execute(
            "INSERT INTO feishu_discussion_links VALUES(?1,?2,?3,?4,?5)
             ON CONFLICT(owner,suggestion_id,chat_id) DO UPDATE SET revision=excluded.revision",
            params![owner, id, target, revision, chat.is_none()],
        )?;
        timing::commit(tx, clock)?;
        Ok(Change::Ok(target))
    }

    pub fn board_handoff(
        &mut self,
        owner: &str,
        group: &str,
        item: &str,
        revision: i64,
        retry_generation: Option<i64>,
    ) -> Result<Change<DiscussionQuickHandoff>> {
        let id = board_key(owner, group, item);
        let (tx, clock) = timing::begin(&mut self.db, "feishu_handoff")?;
        let chat = tx.query_row(
            "SELECT chat_id FROM feishu_handoff_bridges WHERE owner=?1 AND suggestion_id=?2 AND revision=?3",
            params![owner,id,revision], |r| r.get::<_,String>(0),
        ).optional()?;
        let chat = if let Some(chat) = chat {
            chat
        } else {
            if retry_generation.is_some() {
                return Ok(Change::Conflict);
            }
            let evidence = match current_item(&tx, owner, group, item, revision)? {
                Change::Ok(e) => e,
                Change::Missing => return Ok(Change::Missing),
                _ => return Ok(Change::Conflict),
            };
            let chat = insert_chat(&tx, group, item, revision, &evidence)?;
            attach(&tx, &chat, &id, group, item, revision, &evidence)?;
            tx.execute(
                "INSERT INTO feishu_handoff_bridges VALUES(?1,?2,?3,?4)",
                params![owner, id, revision, chat],
            )?;
            chat
        };
        let receipt = discussion::request_quick_in_tx(
            &tx,
            &chat,
            &DiscussionQuickRequest {
                operation_id: bridge_operation(&chat),
                retry_generation,
            },
        )?;
        if matches!(receipt, Change::Ok(_)) {
            timing::commit(tx, clock)?;
        }
        Ok(receipt)
    }

    pub fn board_handoff_receipt(
        &self,
        owner: &str,
        group: &str,
        item: &str,
        revision: i64,
    ) -> Result<Option<DiscussionQuickHandoff>> {
        let id = board_key(owner, group, item);
        self.db.query_row(
            "SELECT chat_id FROM feishu_handoff_bridges WHERE owner=?1 AND suggestion_id=?2 AND revision=?3",
            params![owner,id,revision], |r| r.get::<_,String>(0),
        ).optional()?.map(|chat| discussion::quick_status(&self.db,&chat,&bridge_operation(&chat))).transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn board_actions_freeze_only_the_selected_revision_and_retry_the_original_delivery()
    -> Result<()> {
        let dir = crate::store::feishu_usage::tests::TempDir::new()?;
        let mut store = Store::test_fixture(&dir.0.join("board-actions.db"))?;
        let owner = "ou_fixture";
        let group = "oc_team";
        let item = "device-limit";
        let key = board_key(owner, group, item);
        store.db.execute(
            "INSERT INTO feishu_boards(owner_identity,chat_id,chat_name,task_id,observe_from,scanned_at,processed_at,source_at)
             VALUES(?1,?2,'测试群','fixture-task',1,1,1,1)",
            params![owner,group],
        )?;
        let body = json!({"id":item,"revision":1,"title":"扩容","todos":[{"id":"pkg","text":"回包名"}],
            "evidence":[{"id":"om_old","text":"请发包名","href":"https://example.test/original"}]});
        store.db.execute(
            "INSERT INTO feishu_board_items VALUES(?1,?2,?3,1,?4,0)",
            params![owner, group, item, body.to_string()],
        )?;
        store.db.execute(
            "INSERT INTO feishu_board_items VALUES(?1,?2,'unrelated',1,'{}',0)",
            params![owner, group],
        )?;
        assert!(matches!(
            store.board_discuss(owner, "oc_other", item, 1, None)?,
            Change::Missing
        ));
        assert!(matches!(
            store.board_handoff("ou_other", group, item, 1, None)?,
            Change::Missing
        ));
        assert!(matches!(
            store.board_discuss(owner, group, item, 2, None)?,
            Change::Conflict
        ));
        assert!(
            store
                .board_handoff_receipt(owner, group, item, 1)?
                .is_none()
        );
        let Change::Ok(discussion) = store.board_discuss(owner, group, item, 1, None)? else {
            anyhow::bail!("Missing discussion")
        };
        let Change::Ok(first) = store.board_handoff(owner, group, item, 1, None)? else {
            anyhow::bail!("Missing receipt")
        };
        let bridge: String = store.db.query_row(
            "SELECT chat_id FROM feishu_handoff_bridges WHERE suggestion_id=?1",
            [&key],
            |r| r.get(0),
        )?;
        assert_ne!(discussion, bridge);
        let seen = store.feishu_discussion_snapshot(&bridge, &key, 1)?.unwrap();
        assert_eq!(seen["item"], body);
        assert_eq!(seen["chat_id"], group);
        assert_eq!(
            seen,
            store
                .feishu_discussion_snapshot(&discussion, &key, 1)?
                .unwrap()
        );
        let input = store.next_input(&bridge)?.unwrap();
        let frozen = store.quick_input(&input.message_id)?.unwrap();
        assert_eq!(frozen.references.len(), 1);
        assert!(
            frozen.references[0]
                .href
                .as_ref()
                .unwrap()
                .ends_with("&revision=1")
        );
        let update = json!({"id":item,"revision":2,"title":"包名已回复","todos":[],"evidence":[]});
        store.db.execute("UPDATE feishu_board_items SET revision=2,body=?4 WHERE owner_identity=?1 AND chat_id=?2 AND id=?3",params![owner,group,item,update.to_string()])?;
        assert!(
            matches!(store.board_discuss(owner,group,item,1,None)?, Change::Ok(id) if id==discussion)
        );
        assert!(
            matches!(store.board_discuss(owner,group,item,2,None)?, Change::Ok(id) if id==discussion)
        );
        assert!(
            matches!(store.board_handoff(owner,group,item,1,None)?, Change::Ok(receipt) if receipt.operation_id==first.operation_id)
        );
        assert_eq!(
            store
                .feishu_discussion_snapshot(&discussion, &key, 1)?
                .unwrap(),
            seen
        );
        assert_eq!(
            store
                .feishu_discussion_snapshot(&discussion, &key, 2)?
                .unwrap()["item"],
            update
        );
        // An explicitly retried failed summary uses the same frozen source and emits one main message.
        store.finish(input.seq, &[], Some("summary stopped"))?;
        let Change::Ok(retry) = store.board_handoff(owner, group, item, 1, Some(1))? else {
            anyhow::bail!("Missing retry")
        };
        assert_eq!(retry.request.unwrap().generation, 2);
        let input = store.next_input(&bridge)?.unwrap();
        let frozen = store.quick_input(&input.message_id)?.unwrap();
        store.finish_quick_handoff(input.seq, &frozen, "已选中的版本")?;
        store.finish_quick_handoff(input.seq, &frozen, "已选中的版本")?;
        let mut links = json!({});
        board_action_links(&store.db, owner, group, item, &mut links)?;
        assert_eq!(links["discussions"][0]["chat_id"], discussion);
        assert_eq!(links["discussions"][0]["revision"], 2);
        assert_eq!(links["handoffs"][0]["revision"], 1);
        assert_eq!(links["handoffs"][0]["handoff"]["request"]["status"], "sent");
        assert_eq!(
            store.db.query_row(
                "SELECT count(*) FROM chat_messages WHERE chat_id='main' AND operation_id=?1",
                [first.operation_id],
                |r| r.get::<_, i64>(0)
            )?,
            1
        );
        assert_eq!(
            store.feishu_discussion_snapshot(&bridge, &key, 1)?.unwrap(),
            seen
        );
        Ok(())
    }
    #[test]
    fn cutover_retains_target_owned_legacy_evidence_and_handoff() -> Result<()> {
        let dir = crate::store::feishu_usage::tests::TempDir::new()?;
        let path = dir.0.join("cutover.sqlite");
        let store = Store::initialize(&path)?;
        let original = json!({"anchor":{"text":"原证据","href":"https://example.test/source"}});
        let reference = DiscussionReference {
            id: "feishu:old-card".into(),
            source: DiscussionSource::FeishuSuggestion {
                suggestion_id: "old-card".into(),
                revision: 4,
            },
            label: "飞书原文".into(),
            href: Some("https://example.test/source".into()),
        };
        store.db.execute_batch("DELETE FROM feishu_board_epoch;
            INSERT INTO discussions(chat_id,operation_id,creation,title) VALUES('old-bridge','fixture','{}','历史转交');
            INSERT INTO feishu_handoff_bridges VALUES('owner','old-card',4,'old-bridge');")?;
        store.db.execute(
            "INSERT INTO discussion_references VALUES('old-bridge',?1,?2)",
            params![reference.id, serde_json::to_string(&reference)?],
        )?;
        store.db.execute(
            "INSERT INTO feishu_discussion_snapshots VALUES('old-bridge','old-card',4,?1)",
            [original.to_string()],
        )?;
        store
            .db
            .pragma_update(None, "user_version", crate::store::FEISHU_BOARD_SCHEMA - 1)?;
        drop(store);
        let store = Store::initialize(&path)?;
        assert!(
            matches!(store.discussion_refs("old-bridge")?.as_slice(), [r] if r.source==reference.source)
        );
        assert_eq!(
            store.feishu_discussion_snapshot("old-bridge", "old-card", 4)?,
            Some(original)
        );
        assert_eq!(
            store.db.query_row(
                "SELECT count(*) FROM feishu_handoff_bridges WHERE chat_id='old-bridge'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            1
        );
        Ok(())
    }
}
