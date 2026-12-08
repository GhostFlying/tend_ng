use super::*;
use crate::store::{Store, coordination};
use protocol::{IssueInput, IssueInputCause, SendMessage};
use std::path::Path;

fn reply_clock(db: &Connection) -> Result<i64> {
    Ok(db.query_row("SELECT unixepoch()+86400", [], |row| row.get(0))?)
}

fn lifecycle_burst(db: &Connection, issue: &str, count: i64, clock: i64) -> Result<()> {
    for offset in 1..=count {
        let id = format!("{issue}-event-{offset}");
        let at = clock + offset;
        if offset != count - 1 && (offset % 3 == 0 || offset == count) {
            db.execute(
                "INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at)
                 VALUES(?1,?2||'-task','runner','{\"placement\":{\"agent\":{\"id\":\"Rowan\"}}}','accepted',0)",
                params![id, issue],
            )?;
            db.execute(
                "INSERT INTO issue_messages(id,issue_id,kind,author,text,created_at,assignment_id)
                 VALUES(?1,?2,'takeover','Rowan','',?3,?1)",
                params![id, issue, at],
            )?;
        } else {
            let fact = if offset == count - 1 {
                json!({
                    "type": "external", "url": "https://github.com/example/tend/pull/52",
                    "state": "failure", "event": "ci", "check": "Web checks", "fact": &id
                })
            } else if offset % 3 == 1 {
                json!({"type": "handoff", "from_runner": "runner-old", "to_runner": "runner-next"})
            } else {
                json!({"type": "watch", "mode": "wait", "event": "ci", "state": "failure"})
            };
            db.execute(
                "INSERT INTO activity_intake VALUES ('activity',?1,?2,'fixture',?3,0,?4)",
                params![id, issue, at * 1000, serde_json::to_string(&fact)?],
            )?;
        }
    }
    Ok(())
}

fn timeline_fixture(count: i64) -> Result<Store> {
    let store = fixture()?;
    let db = &store.db;
    let clock = reply_clock(db)?;
    db.execute(
        "UPDATE issues SET title='核对 Runner 交接后的 CI 等待' WHERE id='root'",
        [],
    )?;
    db.execute(
        "UPDATE chat_messages SET text='核对交接后的等待与测试，保留最后一次交付结论。' WHERE id='chat-note'",
        [],
    )?;
    for index in 1..=6 {
        let text = [
            "如果 CI 还在跑，继续等原条件，不用再提一次。",
            "也请确认 Runner 换代没有创建第二个任务。",
            "请确认等待条件和最后一次执行结果。",
        ][(index as usize - 1) % 3];
        db.execute(
            "INSERT INTO issue_messages(id,issue_id,kind,author,text,created_at)
             VALUES(?1,'root','user','user',?2,?3)",
            params![format!("old-{index}"), text, clock - index],
        )?;
    }
    db.execute(
        "INSERT INTO issue_messages(id,issue_id,kind,author,text,created_at)
         VALUES('recent-reply','child','agent','Rowan',
           '已核对 **原等待条件**：交接后沿用原任务，不重复触发执行。\n\n最后一次验证通过，接下来等 PR #52 的 CI 更新。',?1)",
        [clock],
    )?;
    lifecycle_burst(db, "root", count, clock)?;
    Ok(store)
}

fn keys(page: &protocol::IssueMessagePage) -> Vec<i64> {
    page.delivery_entries
        .as_ref()
        .unwrap()
        .iter()
        .map(|row| row.activity_seq.unwrap_or(row.seq))
        .collect()
}

fn read_backwards(
    store: &Store,
    page: &protocol::IssueMessagePage,
    mut before: Option<i64>,
) -> Result<Vec<i64>> {
    let mut batches = Vec::new();
    while let Some(cursor) = before {
        let next = store
            .activity_page("root", cursor, page.activity_version, None)?
            .unwrap();
        assert!(next.activity_gap.is_none());
        let rows = keys(&next);
        assert!(!rows.is_empty());
        batches.push(rows);
        before = next.next_before;
    }
    Ok(batches.into_iter().rev().flatten().collect())
}

#[test]
fn first_screen_coalesces_a_recent_reply_and_up_to_150_intermediate_events() -> Result<()> {
    for count in [70, 200] {
        let store = timeline_fixture(count)?;
        let page = store.activity_dialogue_page("root")?.unwrap();
        assert!(page.activity_gap.is_none());
        assert_eq!(keys(&page).len(), count as usize + 4);
        assert!(
            page.messages
                .iter()
                .any(|m| m.id == "recent-reply" && m.issue_id == "child")
        );
        let mut actual = read_backwards(&store, &page, page.next_before)?;
        actual.extend(keys(&page));
        let normal = store.activity_page("root", i64::MAX, None, None)?.unwrap();
        assert_eq!(keys(&normal).len(), 50);
        assert!(!normal.messages.iter().any(|m| m.id == "recent-reply"));
        let mut expected = read_backwards(&store, &normal, normal.next_before)?;
        expected.extend(keys(&normal));
        assert_eq!(actual, expected);
    }
    Ok(())
}

#[test]
fn first_screen_gap_and_older_cursors_reassemble_the_same_snapshot() -> Result<()> {
    let store = timeline_fixture(223)?;
    let page = store.activity_dialogue_page("root")?.unwrap();
    let gap = page.activity_gap.as_ref().unwrap();
    let initial = keys(&page);
    assert_eq!(gap.older_count, 4);
    assert_eq!(initial.len(), 54);
    assert!(page.messages.iter().any(|m| m.id == "recent-reply"));
    let normal = store.activity_page("root", i64::MAX, None, None)?.unwrap();
    assert_eq!(gap.before, normal.next_before.unwrap());
    assert_eq!(initial[gap.older_count..], keys(&normal));

    let mut expected = read_backwards(&store, &normal, normal.next_before)?;
    expected.extend(keys(&normal));
    // A later insert belongs to the delta, not to either history cursor.
    lifecycle_burst(&store.db, "child", 1, reply_clock(&store.db)?)?;
    let delta = store
        .activity_page("root", i64::MAX, None, page.activity_version)?
        .unwrap();
    assert!(delta.activity_gap.is_none());
    assert_eq!(keys(&delta).len(), 2);
    assert_eq!(delta.messages[0].id, "child-event-1");

    let mut before = Some(gap.before);
    let mut missing = Vec::new();
    let mut sizes = Vec::new();
    let floor = page.delivery_entries.as_ref().unwrap()[gap.older_count - 1]
        .position_cursor
        .unwrap();
    let snapshot = page.activity_version.unwrap();
    let target = store
        .activity_anchor_cursor("root", "root-event-3", Some(snapshot))?
        .unwrap();
    store.db.execute(
        "INSERT INTO activity_positions(issue,entry,pinned,at_ms)
         SELECT l.issue_id,l.entry_seq,0,unixepoch()*1000+10000000
         FROM issue_delivery_messages l WHERE l.message_id='root-event-3'",
        [],
    )?;
    assert_ne!(
        store.activity_anchor_cursor("root", "root-event-3", None)?,
        Some(target)
    );
    assert_eq!(
        store.activity_anchor_cursor("root", "root-event-3", Some(snapshot))?,
        Some(target)
    );
    let targeted = store
        .activity_page("root", target, Some(snapshot), None)?
        .unwrap();
    assert_eq!(targeted.messages.last().unwrap().id, "root-event-3");
    while let Some(cursor) = before {
        let p = store
            .activity_gap_page("root", cursor, floor, snapshot)?
            .unwrap();
        let rows = keys(&p);
        assert!(rows.iter().all(|entry| !initial.contains(entry)));
        sizes.push(rows.len());
        missing.push(rows);
        before = p.next_before;
    }
    assert_eq!(sizes, [50, 50, 50, 23]);
    let mut actual = read_backwards(&store, &page, page.next_before)?;
    actual.extend(&initial[..gap.older_count]);
    actual.extend(missing.into_iter().rev().flatten());
    actual.extend(&initial[gap.older_count..]);
    assert_eq!(actual, expected);
    assert_eq!(
        actual
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        actual.len()
    );
    Ok(())
}

fn seed_proposal(db: &Connection, issue: &str) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    for sql in [
        "INSERT INTO issues(id,source_seq,title,objective)
         VALUES(?1,1,'核对提案更新时间线','验证等待审批卡片和原批准记录。')",
        "INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
         VALUES(?1||'-task',?1,'implementation','accepted','[]','[]')",
        "INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at)
         VALUES(?1||'-assign',?1||'-task','runner','{}','accepted',0)",
        "UPDATE tasks SET current_assignment=?1||'-assign' WHERE id=?1||'-task'",
        "INSERT INTO task_runs VALUES(?1||'-run',?1||'-assign',?1||'-task',
            json_object('phase',json_object('state','started'),'turn_id',?1||'-turn',
              'thread_id',?1||'-thread','event_id',?1||'-start','run_id',?1||'-run',
              'assignment_id',?1||'-assign','task_id',?1||'-task'))",
        "INSERT INTO runner_operations VALUES (?1||'-ask','runner','{}'),
            (?1||'-file-1','runner','{}'),(?1||'-file-2','runner','{}'),
            (?1||'-report-1','runner',json_object('run_id',?1||'-run')),
            (?1||'-report-2','runner',json_object('run_id',?1||'-run'))",
        "INSERT INTO artifacts(id,issue_id,task_id,runner_id,name,bytes,available)
         VALUES(?1||'-file-1',?1,?1||'-task','runner','first.md',12,1),
               (?1||'-file-2',?1,?1||'-task','runner','revised.md',12,1)",
        "INSERT INTO issue_reports VALUES (?1||'-report-1',?1,''),(?1||'-report-2',?1,'')",
        "INSERT INTO report_artifacts VALUES (?1||'-report-1',?1||'-file-1'),(?1||'-report-2',?1||'-file-2')",
        "INSERT INTO chat_messages(id,chat_id,text) VALUES (?1||'-question','main','请审阅第一版')",
        "INSERT INTO attentions(id,issue_id,task_id,source_seq,request,question_seq)
         SELECT ?1||'-ask',?1,?1||'-task',1,json_object('question','请审阅第一版'),seq
         FROM chat_messages WHERE id=?1||'-question'",
        "INSERT INTO router_inputs(chat_id,message_seq,attention_id,outcome) VALUES('main',1,?1||'-ask','completed')",
        "INSERT INTO proposal_versions(attention_id,version,operation_id,report_id,artifact_id,question,title,highlights,action)
         VALUES (?1||'-ask',1,?1||'-ask',?1||'-report-1',?1||'-file-1','请审阅第一版','第一版','[\"原方案\"]','批准方案')",
    ] {
        tx.execute(sql, [issue])?;
    }
    tx.commit()?;
    Ok(())
}

fn approve_fixture(db: &Connection, attent: &str, version: u32) -> Result<()> {
    assert!(matches!(
        super::super::proposals::record_approval(
            db,
            "main",
            attent,
            &protocol::ApproveProposal {
                version,
                from_issue: false
            },
        )?,
        super::super::proposals::Approval::Recorded(_)
    ));
    Ok(())
}

#[test]
fn proposal_revision_republishes_the_anchored_prompt_and_settlement_excludes_it() -> Result<()> {
    let store = fixture()?;
    let db = &store.db;
    seed_proposal(db, "proposal")?;
    lifecycle_burst(db, "proposal", 223, reply_clock(db)?)?;
    let anchored = store.activity_dialogue_page("proposal")?.unwrap();
    assert!(anchored.activity_gap.is_some());
    let prompt = anchored
        .delivery_entries
        .as_ref()
        .unwrap()
        .iter()
        .find(|e| e.prompt.is_some())
        .unwrap();
    assert_eq!(prompt.prompt.as_ref().unwrap().proposal_version, Some(1));
    let id = prompt.activity_seq.unwrap_or(prompt.seq);
    db.execute_batch(
        "INSERT INTO runner_operations VALUES('proposal-revise','runner','{}');
         INSERT INTO proposal_versions(attention_id,version,operation_id,report_id,artifact_id,question,title,highlights,action)
         VALUES ('proposal-ask',2,'proposal-revise','proposal-report-2','proposal-file-2','请审阅更新后的版本','修订版','[\"新方案\"]','批准方案');",
    )?;
    let delta = store
        .activity_page("proposal", i64::MAX, None, anchored.activity_version)?
        .unwrap();
    let revised = delta
        .delivery_entries
        .as_ref()
        .unwrap()
        .iter()
        .find(|e| e.activity_seq.unwrap_or(e.seq) == id)
        .unwrap();
    assert_eq!(revised.sort_ms, prompt.sort_ms);
    assert_eq!(revised.prompt.as_ref().unwrap().proposal_version, Some(2));
    assert_eq!(
        revised.prompt.as_ref().unwrap().question,
        "请审阅更新后的版本"
    );
    assert!(
        store
            .activity_page("proposal", i64::MAX, None, None)?
            .unwrap()
            .delivery_entries
            .unwrap()
            .iter()
            .all(|e| e.activity_seq.unwrap_or(e.seq) != id)
    );
    approve_fixture(db, "proposal-ask", 2)?;
    let settled = store
        .activity_page("proposal", i64::MAX, None, delta.activity_version)?
        .unwrap();
    assert!(
        settled
            .delivery_entries
            .as_ref()
            .unwrap()
            .iter()
            .any(|e| e.activity_seq.unwrap_or(e.seq) == id && e.prompt.is_none())
    );
    assert!(!db.prepare(
        "SELECT 1 FROM activity_snapshot_blocks WHERE issue='proposal' AND entry=?1 AND dialogue",
    )?.exists([id])?);
    assert!(
        store
            .activity_dialogue_page("proposal")?
            .unwrap()
            .activity_gap
            .is_none()
    );
    Ok(())
}

#[test]
fn first_screen_without_dialogue_uses_the_normal_page_and_sparse_lookup() -> Result<()> {
    let store = fixture()?;
    let clock = reply_clock(&store.db)?;
    lifecycle_burst(&store.db, "root", 210, clock)?;
    lifecycle_burst(&store.db, "other", 220, clock)?;
    store.db.execute(
        "INSERT INTO issue_messages(id,issue_id,kind,author,text,created_at)
        VALUES ('other-reply','other','agent','Other','Unrelated reply',?1)",
        [clock],
    )?;
    let page = store.activity_dialogue_page("root")?.unwrap();
    let normal = store.activity_page("root", i64::MAX, None, None)?.unwrap();
    assert_eq!(keys(&page), keys(&normal));
    assert_eq!(page.next_before, normal.next_before);
    assert!(page.activity_gap.is_none());
    let query = super::super::activity::dialogue_query();
    let details = store
        .db
        .prepare(&format!("EXPLAIN QUERY PLAN {query}"))?
        .query_map(
            params!["root", normal.next_before, 1, page.activity_version],
            |r| r.get::<_, String>(3),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert!(
        details.iter().any(|line| line
            .contains("SEARCH activity_snapshot_blocks USING INDEX activity_snapshot_dialogue")),
        "{details:#?}"
    );
    Ok(())
}

#[test]
fn first_screen_keeps_published_questions_then_uses_the_original_answer() -> Result<()> {
    let store = fixture()?;
    let db = &store.db;
    let clock = reply_clock(db)?;
    db.execute_batch(
        "INSERT INTO runner_operations VALUES('ask','runner','{}');
         INSERT INTO chat_messages(id,chat_id,text) VALUES('question','main','Which option?');
         INSERT INTO attentions(id,issue_id,task_id,source_seq,request,question_seq)
         SELECT 'ask','root','root-task',1,json_object('question','Which option?'),seq
         FROM chat_messages WHERE id='question';",
    )?;
    lifecycle_burst(db, "root", 90, clock)?;
    let pending = store.activity_dialogue_page("root")?.unwrap();
    assert!(
        pending
            .delivery_entries
            .as_ref()
            .unwrap()
            .iter()
            .any(|entry| entry
                .prompt
                .as_ref()
                .is_some_and(
                    |prompt| prompt.question_id == "question" && prompt.question == "Which option?"
                ))
    );
    super::super::attention::answer_task(
        db,
        "ask",
        "root",
        "root-task",
        "answer",
        "Please use option B.",
        None,
    )?;
    let answered = store.activity_dialogue_page("root")?.unwrap();
    let entries = answered.delivery_entries.unwrap();
    assert!(entries.iter().all(|entry| entry.prompt.is_none()));
    assert!(
        entries
            .iter()
            .any(|entry| entry
                .event
                .as_ref()
                .is_some_and(|e| e.kind == "attention_answered"
                    && e.fact["answer"] == "Please use option B."))
    );
    Ok(())
}

#[test]
fn first_screen_does_not_count_a_native_reply_already_represented_by_a_comment() -> Result<()> {
    let store = timeline_fixture(70)?;
    let db = &store.db;
    let anchor: i64 = db.query_row(
        "SELECT created_at FROM issue_messages WHERE id='recent-reply'",
        [],
        |row| row.get(0),
    )?;
    db.execute_batch(
        "INSERT INTO task_runs VALUES('native-run','orig','root-task','{\"phase\":{\"state\":\"started\"}}');",
    )?;
    db.execute(
        "INSERT INTO issue_messages(id,issue_id,kind,author,text,run_id,created_at)
         VALUES ('explicit','root','agent','Rowan','Original answer','native-run',?1),
                ('native','root','agent','Rowan','Native copy','native-run',?1+71)",
        [anchor],
    )?;
    db.execute_batch(
        "INSERT INTO issue_native_replies(run_id,message_id,user_message_ids)
           VALUES('native-run','native','[\"old-1\"]');
         UPDATE issue_native_replies SET explicit_message_id='explicit' WHERE run_id='native-run';",
    )?;
    let page = store.activity_dialogue_page("root")?.unwrap();
    assert!(page.messages.iter().all(|message| message.id != "native"));
    let original = page
        .messages
        .iter()
        .find(|message| message.id == "explicit")
        .unwrap();
    assert_eq!(
        original.native_reply.as_ref().unwrap().primary,
        protocol::IssueReplyPrimary::Message
    );
    Ok(())
}

#[test]
fn export_redacted_issue_timeline_preview() -> Result<()> {
    let Some(path) = std::env::var_os("TEND_TIMELINE_PREVIEW_DB") else {
        return Ok(());
    };
    let store = timeline_fixture(68)?;
    let db = &store.db;
    let clock = reply_clock(db)?;
    db.execute(
        "INSERT INTO task_runs(id,assignment_id,task_id,observation)
         VALUES('run-preview','orig','root-task',json_object('phase',json_object('state','started'),
                'event_id','start-preview','run_id','run-preview','assignment_id','orig','task_id','root-task',
                'started_ms',?1,'thread_id','thread-preview','turn_id','turn-preview'))",
        [(clock + 69) * 1000],
    )?;
    super::super::issue_chat::record_run(db, "run-preview")?;
    db.execute(
        "UPDATE issue_messages SET author='Rowan' WHERE id='run-preview'",
        [],
    )?;
    db.execute(
        "UPDATE issues SET title='跨多代 Runner 延续原等待' WHERE id='child'",
        [],
    )?;
    db.execute(
        "INSERT INTO issues(id,source_seq,title,objective)
         VALUES('gap',1,'核对大量事件后的历史缺口','核对读中间动态及读取更早的消息。')",
        [],
    )?;
    db.execute(
        "INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
         VALUES('gap-task','gap','implementation','accepted','[]','[]')",
        [],
    )?;
    for i in 0..=5 {
        db.execute(
            "INSERT INTO issue_messages(id,issue_id,kind,author,text,created_at)
             VALUES('gap-reply-'||?1,'gap','agent','Rowan','读历史时保留原始讨论。',?2)",
            params![i, clock - i],
        )?;
    }
    lifecycle_burst(db, "gap", 223, clock)?;
    seed_proposal(db, "proposal")?;
    lifecycle_burst(db, "proposal", 223, clock)?;
    seed_proposal(db, "blocked")?;
    approve_fixture(db, "blocked-ask", 1)?;
    db.execute(
        "UPDATE tasks SET status='failed' WHERE id='blocked-task'",
        [],
    )?;
    seed_event_hierarchy_preview(db, clock)?;
    db.execute("VACUUM INTO ?1", [path.to_str().unwrap()])?;
    Ok(())
}

// Append after the HTTP fixtures so their short numbers do not move.
fn seed_event_hierarchy_preview(db: &Connection, clock: i64) -> Result<()> {
    db.execute(
        "INSERT INTO issues(id,source_seq,title,objective)
         VALUES('hierarchy',1,'核对 Krypton 纹理释放顺序','结合代码定位纹理释放问题。')",
        [],
    )?;
    for (id, kind, author, text, offset) in [
        (
            "hierarchy-question",
            "user",
            "user",
            "不是，我的点其实是，你能结合 krypton 代码，看出到底是哪里的问题么",
            0,
        ),
        (
            "hierarchy-reply",
            "agent",
            "Willow",
            "结合 krypton 里的纹理生命周期看，问题出在上下文销毁顺序。",
            113,
        ),
    ] {
        db.execute(
            "INSERT INTO issue_messages(id,issue_id,kind,author,text,created_at)
             VALUES(?1,'hierarchy',?2,?3,?4,?5)",
            params![id, kind, author, text, clock + offset],
        )?;
    }
    for (id, offset, fact) in [
        (
            "hierarchy-enqueued",
            1_000,
            json!({"type":"message_enqueued","task":"hierarchy-task","input":"hierarchy-input"}),
        ),
        (
            "hierarchy-running",
            2_000,
            json!({"type":"task_phase","task":"hierarchy-task","previous":"waiting","state":"running"}),
        ),
        (
            "hierarchy-received",
            2_150,
            json!({"type":"received","agent":"Willow","input":"hierarchy-input"}),
        ),
        (
            "hierarchy-delivered",
            3_000,
            json!({"type":"group_delivery","chat":"example-group","message":"example-message"}),
        ),
        (
            "hierarchy-pull",
            114_000,
            json!({"type":"pull_link","url":"https://github.com/example/krypton/pull/81"}),
        ),
    ] {
        db.execute(
            "INSERT INTO activity_intake VALUES ('activity',?1,'hierarchy','fixture',?2,0,?3)",
            params![id, clock * 1000 + offset, serde_json::to_string(&fact)?],
        )?;
    }
    Ok(())
}

fn fixture() -> Result<Store> {
    let store = Store::test_fixture(Path::new(":memory:"))?;
    store.db.execute_batch(
        "INSERT INTO chat_messages(seq,id,chat_id,text) VALUES (1,'chat-note','main','Original');
         INSERT INTO issues(id,source_seq,title,objective,parent_issue_id) VALUES
           ('root',1,'Root','Goal',NULL),('child',1,'Child','Goal','root'),
           ('leaf',1,'Leaf','Goal','child'),('other',1,'Private sibling tree','Goal',NULL);
         INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities) VALUES
           ('root-task','root','implementation','accepted','[]','[]'),
           ('child-task','child','implementation','accepted','[]','[]'),
           ('leaf-task','leaf','implementation','accepted','[]','[]'),
           ('other-task','other','implementation','accepted','[]','[]');
         INSERT INTO runners(id,host_id,profile,last_seen) VALUES ('runner','host','{}',0);
         INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at)
           VALUES ('orig','root-task','runner','{\"placement\":{\"agent\":{\"id\":\"Pine\"}}}','accepted',0),
                  ('future','root-task','runner','{\"placement\":{\"agent\":{\"id\":\"Next\"}}}','accepted',0);
         UPDATE tasks SET current_assignment='orig' WHERE id='root-task';"
    )?;
    Ok(store)
}

fn external(db: &Connection, id: &str, origin: &str, target: &str, mode: &str) -> Result<()> {
    let value = json!({
        "input_id": id, "child_issue_id": origin, "child_task_id": target, "summary": "Pull state",
        "kind": "external_fact", "watch_id": id, "fact_id": "one-fact", "mode": mode,
        "fact": {"url":"https://github.com/example/work/pull/7","event":"pull","state":"merged"},
    });
    coordination::enqueue_released_external(db, target, serde_json::from_value(value)?)?;
    Ok(())
}

#[test]
fn scoped_facts_merge_without_inventing_receipts_and_late_receipt_preserves_position() -> Result<()>
{
    let mut store = fixture()?;
    let posted = store.post_issue_message(
        "leaf",
        &SendMessage {
            attachment_ids: Vec::new(),
            operation_id: "write".into(),
            text: "Verify before release".into(),
            reply_to: None,
        },
    )?;
    assert!(posted.is_some());
    external(&store.db, "root-sub", "leaf", "root-task", "optional")?;
    external(&store.db, "root-sub", "leaf", "root-task", "optional")?; // the original release replays
    external(&store.db, "child-wait", "child", "child-task", "wait")?;
    external(&store.db, "unrelated", "other", "other-task", "required")?;
    store.db.execute_batch(
        "INSERT INTO issue_messages(id,issue_id,kind,author,text) VALUES
            ('public-only','child','user','飞书 · someone','Not dispatched');",
    )?;
    let first = store.issue_delivery_page("root", i64::MAX)?.unwrap();
    let rows = first.delivery_entries.unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows[2].receipts.receipts.is_empty());
    assert_eq!(rows[0].receipts.receipts.len(), 1);
    let external = &rows[1];
    let seq = external.seq;
    let receipt_ids: Vec<_> = external
        .receipts
        .receipts
        .iter()
        .map(|r| r.id.as_str())
        .collect();
    assert_eq!(receipt_ids, ["root-sub", "child-wait"]);
    assert!(matches!(external.receipts.receipts[0].state, State::Queued));
    assert!(store.issue_delivery_evidence("leaf", seq, 0)?.is_some());
    let leaf = store.issue_delivery_evidence("leaf", seq, 0)?.unwrap();
    assert_eq!(
        leaf.receipts
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>(),
        ["root-sub"]
    );

    store.db.execute_batch(
        "INSERT INTO task_runs(id,assignment_id,task_id,observation) VALUES
            ('run','orig','root-task','{\"thread_id\":\"th\",\"turn_id\":\"turn\",\"input_ids\":[\"root-sub\"]}');
         UPDATE issue_inputs SET run_id='run' WHERE id='root-sub';
         UPDATE tasks SET current_assignment='future' WHERE id='root-task';",
    )?;
    super::super::issue_chat::record_run(&store.db, "run")?;
    let updated = store.issue_delivery_evidence("root", seq, 0)?.unwrap();
    let exact = &updated.receipts[0];
    assert!(matches!(exact.state, State::Received));
    assert_eq!(exact.agent_name.as_deref(), Some("Pine"));
    assert_eq!(exact.run_id.as_deref(), Some("run"));
    assert!(exact.received_ms.is_some());
    store.db.execute(
        "UPDATE task_runs SET observation=json_remove(observation,'$.turn_id') WHERE id='run'",
        [],
    )?;
    let unknown = store.issue_delivery_evidence("root", seq, 0)?.unwrap();
    assert!(matches!(unknown.receipts[0].state, State::Unconfirmed));
    assert!(unknown.receipts[0].received_ms.is_none());
    assert_eq!(
        store
            .issue_delivery_page("root", i64::MAX)?
            .unwrap()
            .delivery_entries
            .unwrap()[1]
            .seq,
        seq
    );
    Ok(())
}

#[test]
fn preserves_multi_level_sources_forward_aliases_windows_and_legacy_ambiguity() -> Result<()> {
    let store = fixture()?;
    store.db.execute_batch(
        "INSERT INTO issue_messages(id,issue_id,kind,author,text,source_message_id,forwarded_from) VALUES
           ('original','root','relay','Router','Original','chat-note',NULL),
           ('forward','child','relay','Pine','Original','chat-note','original'),
           ('forward-again','leaf','relay','Elm','Original','chat-note','forward');
         INSERT INTO issue_messages(id,issue_id,kind,author,text) VALUES
           ('child-note','leaf','agent','Elm','Window example');",
    )?;
    for (id, task, message) in [
        ("from-root", "root-task", "original"),
        ("from-child", "child-task", "forward"),
        ("from-leaf", "leaf-task", "forward-again"),
        ("window-note", "root-task", "child-note"),
    ] {
        let message = super::super::issue_chat::message(&store.db, message)?;
        coordination::enqueue(
            &store.db,
            task,
            IssueInput {
                input_id: id.into(),
                child_issue_id: message.issue_id.clone(),
                child_task_id: "leaf-task".into(),
                summary: message.text.clone(),
                cause: IssueInputCause::IssueMessage { message },
            },
        )?;
    }
    coordination::enqueue(
        &store.db,
        "root-task",
        IssueInput {
            input_id: "closed".into(),
            child_issue_id: "leaf".into(),
            child_task_id: "leaf-task".into(),
            cause: IssueInputCause::IssueClosed,
            summary: "Settled".into(),
        },
    )?;
    let root = store.issue_delivery_page("root", i64::MAX)?.unwrap();
    let root = root.delivery_entries.unwrap();
    assert_eq!(root[0].message_id.as_deref(), Some("original"));
    assert_eq!(root[0].aliases, ["forward", "forward-again"]);
    assert_eq!(root[0].receipts.receipts.len(), 3);
    assert!(!root[0].receipts.receipts[1].source_verified);
    assert!(root[0].receipts.receipts[1].source_run.is_none());
    let child = store
        .issue_delivery_page("child", i64::MAX)?
        .unwrap()
        .delivery_entries
        .unwrap();
    assert_eq!(child[0].message_id.as_deref(), Some("forward"));
    assert_eq!(child[0].aliases, ["forward-again"]);
    assert_eq!(child[0].receipts.receipts.len(), 2);
    assert!(matches!(root[1].receipts.receipts[0].state, State::Delayed));
    coordination::flush_pending(&store.db, "root-task")?;
    let batch = store
        .issue_delivery_batch("leaf", "window-note", 0, false)?
        .unwrap();
    assert_eq!(
        batch
            .receipts
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>(),
        ["window-note", "closed"]
    );
    assert!(
        batch
            .receipts
            .iter()
            .all(|r| matches!(r.state, State::Queued))
    );
    assert!(
        store
            .issue_delivery_batch("other", "window-note", 0, false)?
            .is_none()
    );
    Ok(())
}

#[test]
fn bounded_keyset_and_receipt_pages_do_not_scan_unrelated_history() -> Result<()> {
    let store = fixture()?;
    // Newest entries overlap between several scopes. LIMIT belongs after
    // deduplication, or the first page can silently omit valid history.
    for n in 0..61 {
        store.db.execute(
            "INSERT INTO issue_messages(id,issue_id,kind,author,text) VALUES(?1,'leaf','agent','Elm','History')",
            [format!("message-{n}")],
        )?;
        external(
            &store.db,
            &format!("leaf-{n}"),
            "leaf",
            "root-task",
            "required",
        )?;
    }
    let mut cursor = i64::MAX;
    let mut entries = Vec::new();
    loop {
        let (page, next) = page(&store.db, "root", cursor, 12)?;
        entries.extend(page.into_iter().rev().map(|e| e.seq));
        let Some(next) = next else { break };
        cursor = next;
    }
    assert_eq!(entries.len(), 62);
    assert!(entries.windows(2).all(|pair| pair[0] > pair[1]));
    let seq = *entries.last().unwrap() + 1;
    let first = store.issue_delivery_evidence("leaf", seq, 0)?.unwrap();
    assert_eq!(first.receipts.len(), 30);
    let second = store
        .issue_delivery_evidence("leaf", seq, first.next_after.unwrap())?
        .unwrap();
    assert_eq!(second.receipts.len(), 30);
    let third = store
        .issue_delivery_evidence("leaf", seq, second.next_after.unwrap())?
        .unwrap();
    assert_eq!(third.receipts[0].id, "leaf-60");
    assert_eq!(third.next_after, None);

    let plans: Vec<String> = store
        .db
        .prepare(&format!("EXPLAIN QUERY PLAN {}", entry_query()))?
        .query_map(params!["root", i64::MAX, 12], |r| r.get(3))?
        .collect::<rusqlite::Result<_>>()?;
    assert!(
        plans
            .iter()
            .any(|p| p.contains("SEARCH s USING PRIMARY KEY") && p.contains("entry_seq<?")),
        "{plans:#?}"
    );
    assert!(
        !plans
            .iter()
            .any(|p| p.contains("SCAN s") || p.contains("SCAN e")),
        "{plans:#?}"
    );
    Ok(())
}

#[test]
fn review_dispatch_and_steer_use_their_own_receipts_not_an_ordinary_queue_guess() -> Result<()> {
    let mut store = fixture()?;
    store.db.execute_batch(
        "INSERT INTO task_runs(id,assignment_id,task_id,observation) VALUES
           ('steer-run','orig','root-task',
            '{\"thread_id\":\"thread\",\"turn_id\":\"turn\",\"phase\":{\"state\":\"stopped\"}}');
         INSERT INTO task_controls VALUES
           ('steer-original','root-task','orig','steer-run','{\"kind\":\"steer\",\"text\":\"Review this.\"}','undelivered');
         INSERT INTO runner_operations VALUES ('op-review','runner','{\"run_id\":\"steer-run\"}');
         INSERT INTO child_dispatches VALUES ('child-task','op-review');
         INSERT INTO issue_messages(id,issue_id,kind,author,text)
           VALUES ('op-review','child','dispatch','Pine','Review installed fixtures');
         INSERT INTO tend_reviews(request_id,author_issue_id,author_task_id,review_issue_id,review_task_id,candidate,scope)
           VALUES ('op-review','root','root-task','child','child-task','abcd','scope');",
    )?;
    let initial = store.issue_delivery_page("root", i64::MAX)?.unwrap();
    let initial = initial.delivery_entries.unwrap();
    assert_eq!(initial.len(), 2);
    assert!(matches!(
        initial[0].receipts.receipts[0].state,
        State::Undelivered
    ));
    assert!(matches!(
        initial[1].receipts.receipts[0].state,
        State::Queued
    ));
    assert_eq!(
        initial[1].receipts.receipts[0].mode.as_deref(),
        Some("review_assignment")
    );
    assert_eq!(
        initial[1].receipts.receipts[0].source_run.as_deref(),
        Some("steer-run")
    );
    assert!(matches!(
        store.queue_steer("steer-original")?,
        crate::store::control::ResultState::Found(_)
    ));
    let after = store
        .issue_delivery_page("root", i64::MAX)?
        .unwrap()
        .delivery_entries
        .unwrap();
    assert_eq!(after.len(), 2);
    assert_eq!(after[0].seq, initial[0].seq);
    assert!(after[0].message_id.is_some());
    assert!(after[0].event.is_none());
    assert!(matches!(
        after[0].receipts.receipts[0].state,
        State::Requeued
    ));
    assert!(matches!(after[0].receipts.receipts[1].state, State::Queued));
    Ok(())
}

#[test]
fn exact_window_id_survives_real_recipient_split() -> Result<()> {
    let store = fixture()?;
    external(&store.db, "wait", "root", "root-task", "wait")?;
    external(&store.db, "routed", "child", "child-task", "required")?;
    for input in ["wait", "routed"] {
        record_external_window(&store.db, input, "github:root-task:original-cohort", 500)?;
    }
    let page = store
        .issue_delivery_batch("root", "wait", 0, false)?
        .unwrap();
    assert_eq!(
        page.receipts
            .iter()
            .map(|r| r.task_id.as_str())
            .collect::<Vec<_>>(),
        ["root-task", "child-task"]
    );
    let child = store
        .issue_delivery_batch("child", "routed", 0, false)?
        .unwrap();
    assert_eq!(child.receipts.len(), 1);
    Ok(())
}

#[test]
fn batch_reads_seek_by_each_scoped_issue_before_limiting() -> Result<()> {
    let store = fixture()?;
    let db = &store.db;
    // All rows are in one recipient window. Only one source belongs to the
    // selected leaf. A limit after a global cohort scan does not bound work.
    let add = |lo, hi| -> Result<()> {
        db.execute(
            "WITH RECURSIVE n(i) AS (VALUES(?1) UNION ALL SELECT i+1 FROM n WHERE i<?2)
             INSERT INTO issue_inputs(id,task_id,payload,wake_at)
             SELECT 'batch-'||i,'root-task',json_object('kind','issue_closed','input_id','batch-'||i,
                'child_issue_id', CASE i WHEN 1 THEN 'leaf' ELSE 'other' END,
                'child_task_id','leaf-task','summary','Fixture'),1100 FROM n",
            params![lo,hi],
        )?;
        Ok(())
    };
    let read = || -> Result<i32> {
        let mut statement = db.prepare(&cohort_query())?;
        let keys = serde_json::to_string(&[json_array_for_test()])?;
        let rows = statement
            .query_map(params!["leaf", keys, 0, 0, 31], |r| r.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(rows, ["batch-1"]);
        Ok(statement.get_status(rusqlite::StatementStatus::VmStep))
    };
    add(1, 100)?;
    db.execute_batch("ANALYZE")?;
    let before = read()?;
    add(101, 10000)?;
    let after = read()?;
    assert_eq!(before, after);
    eprintln!("Scoped cohort query VM steps: {before} then {after}");
    assert_eq!(
        store
            .issue_delivery_batch("leaf", "batch-1", 0, false)?
            .unwrap()
            .receipts
            .len(),
        1
    );
    assert!(
        store
            .issue_delivery_batch("leaf", "batch-9999", 0, false)?
            .is_none()
    );
    Ok(())
}

fn json_array_for_test() -> String {
    json!(["wake", "root-task", 1100]).to_string()
}
