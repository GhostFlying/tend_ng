//! Redacted #302 event shapes through Feishu ingestion, Runner receipts and paged reads.
use super::tests::{input, setup_at};
use super::*;
use crate::store::run;
use protocol::RunObservation;

// 2026-12-03 22:45:18 Asia/Shanghai
const QUESTION: i64 = 1_796_309_118;

fn observation(task: &str, name: &str, offset: i64) -> Result<RunObservation> {
    Ok(serde_json::from_value(json!({
        "event_id":format!("start-{name}"), "assignment_id":format!("assign{task}"),
        "task_id":format!("task{task}"), "run_id":name,"thread_id":format!("thread-{name}"),
        "turn_id":format!("turn-{name}"),"started_at":QUESTION+offset,"phase":{"state":"started"}
    }))?)
}

fn stop(store: &Store, start: &RunObservation, outcome: &str, offset: i64) -> Result<()> {
    let mut receipt = start.clone();
    receipt.event_id = format!("stop-{}", start.run_id);
    receipt.stopped_ms = Some((QUESTION + offset) * 1000);
    receipt.started_at = None;
    receipt.phase = serde_json::from_value(json!({"state":"stopped","outcome":outcome}))?;
    assert!(run::apply(&store.db, "runner", &receipt)?);
    assert!(run::apply(&store.db, "runner", &receipt)?);
    Ok(())
}

fn add_child_task(store: &Store, suffix: &str) -> Result<()> {
    store.db.execute(
        "INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
        VALUES('task'||?1,'child','implementation','accepted','[]','[]')",
        [suffix],
    )?;
    store.db.execute("INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at)
        SELECT 'assign'||?1,'task'||?1,runner_id,json_set(contract,'$.placement.assignment_id','assign'||?1,
        '$.placement.agent.id','Cedar','$.task_id','task'||?1,'$.issue_id','child'),state,expires_at FROM runner_assignments WHERE id='assign'",[suffix])?;
    store.db.execute(
        "UPDATE tasks SET current_assignment='assign'||?1 WHERE id='task'||?1",
        [suffix],
    )?;
    Ok(())
}

#[test]
fn redacted_activity_order_302() -> Result<()> {
    let (mut store, binding) = setup_at(Some(QUESTION - 1000))?;
    store.db.execute(
        "UPDATE issues SET title='核对执行记录的时间顺序' WHERE id='issue'",
        [],
    )?;
    store.db.execute(
        "UPDATE issues SET title='复核另一组样本' WHERE id='child'",
        [],
    )?;
    for i in 0..126 {
        store.db.execute("INSERT INTO issue_messages(id,issue_id,kind,author,text,created_at) VALUES(?1,'issue','agent','Pine','历史进展',?2)",
            params![format!("history-{i}"),QUESTION-500])?;
    }
    add_child_task(&store, "2")?;
    add_child_task(&store, "3")?;
    let main = observation("", "run-main", -20)?;
    let peer = observation("2", "run-peer", -10)?;
    for r in [&main, &peer] {
        assert!(run::apply(&store.db, "runner", r)?);
    }
    store.set_test_now(QUESTION + 4)?;
    store.ingest_group_message(
        &binding,
        "oc_test",
        Incoming {
            time: QUESTION,
            created_ms: QUESTION * 1000 + 235,
            immediate: true,
            ..input("om-question", true, "刚才的核对结果出来了吗？", None)
        },
    )?;
    let id: String = store.db.query_row(
        "SELECT local_id FROM issue_group_inbox WHERE provider_id='om-question'",
        [],
        |r| r.get(0),
    )?;
    coordination::prefer_issue_steer(&store.db, "task", &id)?;
    store.set_test_now(QUESTION + 60)?;
    let ack = protocol::IssueSteerReceipt {
        received_ms: Some((QUESTION + 51) * 1000),
        event_id: "receipt".into(),
        input_id: id.clone(),
        run_id: main.run_id.clone(),
        assignment_id: "assign".into(),
    };
    for _ in 0..2 {
        assert!(coordination::confirm_issue_steer(
            &store.db, "runner", &ack
        )?);
    }
    let latest = store.activity_page("issue", i64::MAX, None, None)?.unwrap();
    let snapshot = latest.activity_version.unwrap();
    let rows = latest.delivery_entries.unwrap();
    let run_ids = |rows: &[protocol::IssueDeliveryEntry]| {
        rows.iter()
            .filter_map(|r| r.run_clock.as_ref().map(|c| c.run.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(run_ids(&rows[rows.len() - 2..]), ["run-main", "run-peer"]);
    let question = rows
        .iter()
        .find(|r| r.message_id.as_deref() == Some(&id))
        .unwrap();
    assert_eq!(question.sort_ms, Some(QUESTION * 1000 + 235));
    for (kind, seconds) in [("message_enqueued", 4), ("steer_received", 51)] {
        let matched: Vec<_> = rows
            .iter()
            .filter(|r| r.event.as_ref().is_some_and(|e| e.fact["type"] == kind))
            .collect();
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].sort_ms, Some((QUESTION + seconds) * 1000));
        assert_eq!(
            matched[0].event.as_ref().unwrap().fact["original_anchor"],
            id
        );
    }
    // Optional immutable input for the browser exercise, before either Run stops.
    if let Some(path) = std::env::var_os("TEND_ACTIVITY_302_FIXTURE") {
        store
            .db
            .execute("VACUUM INTO ?1", [path.to_str().unwrap()])?;
    }
    // More than one delta page, all at the same backdated instant, delivered
    // after the initial read. End the main Run behind the newer messages.
    for i in 0..114 {
        store.db.execute("INSERT INTO issue_messages(id,issue_id,kind,author,text,created_at) VALUES(?1,'issue','agent','Pine','补到的消息',?2)",
            params![format!("late-{i}"),QUESTION-600])?;
    }
    stop(&store, &peer, "cancelled", 410)?;
    stop(&store, &main, "failed", 404)?;
    let mut version = snapshot;
    let mut seen = std::collections::BTreeMap::new();
    let mut history = rows;
    let mut cursor = latest.next_before;
    while let Some(before) = cursor {
        let mut page = store
            .activity_page("issue", before, Some(snapshot), None)?
            .unwrap();
        cursor = page.next_before;
        let mut prior = page.delivery_entries.take().unwrap();
        prior.append(&mut history);
        history = prior;
    }
    assert_eq!(
        history
            .iter()
            .filter(|r| r
                .message_id
                .as_ref()
                .is_some_and(|id| id.starts_with("history-")))
            .count(),
        126
    );
    for row in history {
        assert!(
            seen.insert(row.activity_seq.unwrap_or(row.seq), row)
                .is_none()
        );
    }
    let mut pages = 0;
    loop {
        let delta = store
            .activity_page("issue", i64::MAX, None, Some(version))?
            .unwrap();
        version = delta.activity_version.unwrap();
        for id in delta.removed_entries {
            seen.remove(&id);
        }
        for row in delta.delivery_entries.unwrap() {
            seen.insert(row.activity_seq.unwrap_or(row.seq), row);
        }
        pages += 1;
        if !delta.more_changes {
            break;
        }
    }
    assert!(pages >= 3);
    let mut cursor = i64::MAX;
    let mut ordered = Vec::new();
    loop {
        let page = store
            .activity_page("issue", cursor, Some(version), None)?
            .unwrap();
        let mut rows = page.delivery_entries.unwrap();
        rows.append(&mut ordered);
        ordered = rows;
        let Some(next) = page.next_before else { break };
        cursor = next;
    }
    let key = |row: &protocol::IssueDeliveryEntry| {
        (
            row.run_clock.as_ref().is_some_and(|r| r.outcome.is_none()),
            row.sort_ms,
            row.activity_seq.unwrap_or(row.seq),
        )
    };
    assert!(ordered.windows(2).all(|w| key(&w[0]) < key(&w[1])));
    assert_eq!(seen.len(), ordered.len());
    for row in &ordered {
        assert_eq!(key(&seen[&row.activity_seq.unwrap_or(row.seq)]), key(row));
    }
    assert_eq!(run_ids(&ordered), ["run-main", "run-peer"]);
    for (id, state, offset) in [("run-main", "failed", 404), ("run-peer", "cancelled", 410)] {
        let row = ordered
            .iter()
            .find(|r| r.message_id.as_deref() == Some(id))
            .unwrap();
        assert_eq!(
            row.run_clock.as_ref().unwrap().outcome.as_deref(),
            Some(state)
        );
        assert_eq!(row.sort_ms, Some((QUESTION + offset) * 1000));
    }
    Ok(())
}

#[test]
fn ordinary_native_receipt_preserves_precision_and_enqueue_order() -> Result<()> {
    for native_ms in [None, Some(QUESTION * 1000 + 875)] {
        let (mut store, _) = setup_at(Some(QUESTION))?;
        store.db.create_scalar_function(
            "unixepoch",
            1,
            rusqlite::functions::FunctionFlags::SQLITE_UTF8
                | rusqlite::functions::FunctionFlags::SQLITE_INNOCUOUS,
            |_| Ok(QUESTION as f64 + 0.5),
        )?;
        let request = serde_json::from_value(json!({"operation_id":"ordinary","text":"脱敏输入"}))?;
        let Some(crate::store::Accepted::Received(receipt)) =
            store.post_issue_message("issue", &request)?
        else {
            panic!("fixture input was not accepted")
        };
        let input = receipt.message_id;
        let mut start = observation("", "queue-run", 0)?;
        start.input_ids = vec![input.clone()];
        start.started_ms = native_ms;
        assert!(run::apply(&store.db, "runner", &start)?);
        let page = store
            .activity_page("issue", i64::MAX, None, None)?
            .unwrap()
            .delivery_entries
            .unwrap();
        let facts: Vec<_> = page
            .iter()
            .filter_map(|row| {
                let f = &row.event.as_ref()?.fact;
                (f["input"] == input).then(|| {
                    (
                        f["type"].as_str().unwrap(),
                        row.recorded_ms.unwrap(),
                        row.sort_ms.unwrap(),
                    )
                })
            })
            .collect();
        let enqueue = QUESTION * 1000 + 500;
        assert_eq!(
            facts,
            [
                ("message_enqueued", enqueue, enqueue),
                (
                    "received",
                    native_ms.unwrap_or(QUESTION * 1000),
                    native_ms.unwrap_or(enqueue)
                )
            ]
        );
    }
    Ok(())
}

#[test]
fn historical_page_cost_is_independent_of_late_positions() -> Result<()> {
    let (store, _) = setup_at(Some(QUESTION))?;
    let db = &store.db;
    let insert = |lo: i64, hi: i64| -> Result<()> {
        db.execute(
            "WITH RECURSIVE n(x) AS (VALUES(?1) UNION ALL SELECT x+1 FROM n WHERE x<?2)
            INSERT INTO issue_delivery_entries(kind,source_key) SELECT 'message','load-'||x FROM n",
            params![lo, hi],
        )?;
        db.execute("INSERT INTO activity_positions(issue,entry,pinned,at_ms)
            SELECT 'issue',seq,0,?1 FROM issue_delivery_entries WHERE seq BETWEEN
            (SELECT seq FROM issue_delivery_entries WHERE kind='message' AND source_key='load-'||?2)
            AND (SELECT seq FROM issue_delivery_entries WHERE kind='message' AND source_key='load-'||?3)",
            params![if lo==1 {100} else {99},lo,hi])?;
        Ok(())
    };
    insert(1, 150)?;
    let snapshot: i64 = db.query_row("SELECT max(version) FROM activity_positions", [], |r| {
        r.get(0)
    })?;
    let read = || -> Result<(Vec<i64>, i32)> {
        let mut stmt = db.prepare(&crate::store::activity::entry_query(false))?;
        let rows = stmt
            .query_map(params!["issue", -snapshot, 101, snapshot], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok((rows, stmt.get_status(rusqlite::StatementStatus::VmStep)))
    };
    let (rows, baseline) = read()?;
    assert_eq!(rows.len(), 101);
    for (lo, hi) in [(151, 1_150), (1_151, 10_150)] {
        insert(lo, hi)?;
        let (after, steps) = read()?;
        assert_eq!(after, rows);
        eprintln!(
            "{} later positions: {baseline} -> {steps} VM steps",
            hi - 150
        );
        assert_eq!(steps, baseline);
    }
    Ok(())
}
