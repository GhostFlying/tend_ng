use super::*;
use crate::store::{Store, coordination};
use protocol::{IssueInput, IssueInputCause, SendMessage};
use std::path::Path;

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
