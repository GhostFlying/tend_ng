use super::*;
use crate::store::{PAGE_SIZE, Store};
use protocol::{
    ExternalFact, ExternalKind, IssueBoardCursor, IssueTransition, LinkPull, PullFacts, PullRef,
    SendMessage,
};
use rusqlite::TransactionBehavior::Immediate;
use std::path::Path;

fn fixture() -> Result<Store> {
    let store = Store::test_fixture(Path::new(":memory:"))?;
    store.db.execute_batch(
        "INSERT INTO chat_messages (seq, id, chat_id, text) VALUES
          (1, 'source', 'main', 'Fixture'), (2, 'other', 'other', 'Fixture');
         INSERT INTO runners (id, host_id, profile, last_seen) VALUES ('runner', 'fixture', '{}', 0);",
    )?;
    Ok(store)
}

fn write(store: &mut Store, time: i64, sql: &str) -> Result<()> {
    let tx = store.db.transaction_with_behavior(Immediate)?;
    tx.execute_batch(sql)?;
    refresh_using(&tx, || Ok(time))?;
    tx.commit()?;
    Ok(())
}

fn saved(store: &Store, id: &str) -> Result<(String, Option<i64>, Option<i64>)> {
    Ok(store.db.query_row(
        "SELECT board_stage, board_entered_at, board_ready_at FROM issues WHERE id = ?1",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?)
}

fn front(store: &Store) -> Result<Vec<(String, BoardStage)>> {
    Ok(store
        .issue_board(None, None, true)?
        .issues
        .into_iter()
        .map(|card| (card.id, card.stage))
        .collect())
}

#[test]
fn child_run_reopens_only_its_own_issue_and_preserves_tree_aggregation() -> Result<()> {
    for (parent_state, expected) in [
        ("closed", BoardStage::Done),
        ("open", BoardStage::InProgress),
        ("cancelled", BoardStage::Cancelled),
    ] {
        let mut store = fixture()?;
        write(&mut store, 100, &format!(
            "INSERT INTO issues (id, source_seq, title, objective, state, parent_issue_id) VALUES
                  ('root', 1, 'Parent', '', '{parent_state}', NULL),
                  ('child', 1, 'Child', '', 'closed', 'root'),
                  ('cancelled', 1, 'Cancelled', '', 'cancelled', NULL);
             INSERT INTO tasks (id, issue_id, category, status, repo_ids, required_capabilities) VALUES
                  ('owner', 'root', 'implementation', 'completed', '[]', '[]'),
                  ('worker', 'child', 'implementation', 'accepted', '[]', '[]'),
                  ('cancelled-owner', 'cancelled', 'implementation', 'accepted', '[]', '[]');
             INSERT INTO runner_assignments (id, task_id, runner_id, contract, state, expires_at) VALUES
                  ('a', 'worker', 'runner', '{{\"placement\":{{\"agent\":{{\"id\":\"worker\"}}}}}}', 'accepted', 0),
                  ('c', 'cancelled-owner', 'runner', '{{\"placement\":{{\"agent\":{{\"id\":\"worker\"}}}}}}', 'accepted', 0);
             UPDATE tasks SET current_assignment = CASE id WHEN 'worker' THEN 'a' ELSE 'c' END
             WHERE id IN ('worker', 'cancelled-owner');"
        ))?;
        let mut run = protocol::RunObservation {
            resolved_effort: None,
            startup_retry: None,
            event_id: "start".into(),
            assignment_id: "a".into(),
            task_id: "worker".into(),
            run_id: "run".into(),
            thread_id: Some("thread".into()),
            turn_id: Some("turn".into()),
            input_ids: vec![],
            branches: vec![],
            started_at: None,
            started_ms: None,
            stopped_ms: None,
            final_reply: None,
            stopped_execution: None,
            phase: protocol::RunPhase::Started,
        };
        let tx = store.db.transaction_with_behavior(Immediate)?;
        assert!(crate::store::run::apply(&tx, "runner", &run)?);
        run.event_id = "cancelled-start".into();
        run.assignment_id = "c".into();
        run.task_id = "cancelled-owner".into();
        run.run_id = "cancelled-run".into();
        assert!(crate::store::run::apply(&tx, "runner", &run)?);
        commit(tx)?;

        let board = store.issue_board(None, None, false)?;
        let card = |id| board.issues.iter().find(|card| card.id == id).unwrap();
        let root = card("root");
        assert_eq!(
            (&*root.issue_state, root.stage, root.running),
            (parent_state, expected, 1)
        );
        let child = card("child");
        assert_eq!(
            (&*child.issue_state, child.stage),
            ("open", BoardStage::InProgress)
        );
        let cancelled = card("cancelled");
        assert_eq!(
            (&*cancelled.issue_state, cancelled.stage),
            ("cancelled", BoardStage::Cancelled)
        );
        let activities = store.notifications("main", i64::MAX)?.activities;
        let reopens = activities
            .iter()
            .filter(|a| a.current == "open")
            .collect::<Vec<_>>();
        assert_eq!(reopens.len(), 1);
        assert_eq!(
            (&*reopens[0].issue_id, reopens[0].run_id.as_deref()),
            ("child", Some("run"))
        );
        assert_eq!(
            saved(&store, "root")?.1 == Some(100),
            parent_state != "open"
        );
    }
    Ok(())
}

#[test]
fn reentry_moves_the_card_but_messages_attention_and_pr_ci_do_not() -> Result<()> {
    let mut store = fixture()?;
    write(
        &mut store,
        100,
        "
      INSERT INTO issues (id, source_seq, title, objective) VALUES ('z', 1, 'First Issue', '');
      INSERT INTO tasks (id, issue_id, category, status, repo_ids, required_capabilities)
        VALUES ('tz', 'z', 'fixture', 'accepted', '[]', '[]');",
    )?;
    write(
        &mut store,
        200,
        "
      INSERT INTO issues (id, source_seq, title, objective) VALUES ('a', 1, 'Second Issue', '');
      INSERT INTO tasks (id, issue_id, category, status, repo_ids, required_capabilities)
        VALUES ('ta', 'a', 'fixture', 'accepted', '[]', '[]');",
    )?;
    assert_eq!(
        front(&store)?,
        [
            ("a".into(), BoardStage::Todo),
            ("z".into(), BoardStage::Todo)
        ]
    );
    assert_eq!(saved(&store, "z")?, ("todo".into(), Some(100), None));

    assert!(
        store
            .post_issue_message(
                "z",
                &SendMessage {
                    attachment_ids: Vec::new(),
                    operation_id: "message".into(),
                    text: "Same stage".into(),
                    reply_to: None,
                }
            )?
            .is_some()
    );
    write(
        &mut store,
        300,
        "
      INSERT INTO runner_operations (id, runner_id, operation) VALUES ('attention', 'runner', '{}');
      INSERT INTO attentions (id, issue_id, task_id, source_seq, request)
        VALUES ('attention', 'z', 'tz', 1, '{}');
      UPDATE attentions SET question_seq = 2 WHERE id = 'attention';",
    )?;

    let pull = PullRef::parse("https://github.com/example/guide/pull/12").unwrap();
    store.link_pull(
        "z",
        &LinkPull {
            operation_id: "link".into(),
            url: pull.url(),
        },
        &pull,
        None,
    )?;
    let sha = "a".repeat(40);
    store.observe_pull(
        &pull,
        Ok((
            PullFacts {
                title: "Fixture".into(),
                state: "open".into(),
                draft: false,
                head_sha: sha.clone(),
                review: None,
                approved_by: Vec::new(),
                ci: Some("success".into()),
                head_branch: None,
                mergeable: None,
                merge_commit_sha: None,
                head_repository: None,
            },
            vec![ExternalFact {
                url: pull.url(),
                event: ExternalKind::Ci,
                state: "success".into(),
                head_sha: Some(sha),
                check: Some("test".into()),
                run_id: Some("1".into()),
                run_attempt: None,
                approved_by: Vec::new(),
                review_passed: None,
                cq_node: None,
            }],
        )),
    )?;
    let page = store.issue_board(None, None, true)?;
    assert_eq!(
        page.issues
            .iter()
            .map(|card| card.id.as_str())
            .collect::<Vec<_>>(),
        ["a", "z"]
    );
    assert!(page.issues[1].attention.is_some());
    assert_eq!(
        page.issues[1].pulls[0]
            .facts
            .as_ref()
            .unwrap()
            .ci
            .as_deref(),
        Some("success")
    );
    assert_eq!(saved(&store, "z")?, ("todo".into(), Some(100), None));

    write(
        &mut store,
        400,
        "UPDATE tasks SET status = 'running' WHERE id = 'tz';",
    )?;
    assert_eq!(saved(&store, "z")?, ("in_progress".into(), Some(400), None));
    write(
        &mut store,
        500,
        "UPDATE tasks SET status = 'accepted' WHERE id = 'tz';",
    )?;
    assert_eq!(saved(&store, "z")?, ("todo".into(), Some(500), None));
    assert_eq!(
        front(&store)?,
        [
            ("z".into(), BoardStage::Todo),
            ("a".into(), BoardStage::Todo)
        ]
    );
    Ok(())
}

#[test]
fn projection_follows_the_whole_tree_without_changing_stage_priority() -> Result<()> {
    let mut store = fixture()?;
    write(&mut store, 100, "
      INSERT INTO issues (id, source_seq, title, objective) VALUES ('root', 1, 'Root', '');
      INSERT INTO issues (id, source_seq, title, objective, parent_issue_id)
        VALUES ('child', 1, 'Child', '', 'root'), ('leaf', 1, 'Leaf', '', 'child');
      INSERT INTO tasks (id, issue_id, category, status, repo_ids, required_capabilities, workspace_key)
        VALUES ('worker', 'leaf', 'fixture', 'running', '[]', '[]', 'shared');")?;
    // A descendant's actual run outranks both ancestors' missing own tasks.
    assert_eq!(front(&store)?, [("root".into(), BoardStage::InProgress)]);
    assert_eq!(
        saved(&store, "child")?,
        ("in_progress".into(), Some(100), None)
    );
    write(&mut store, 200, "
      INSERT INTO tasks (id, issue_id, category, status, repo_ids, required_capabilities, workspace_key)
        VALUES ('owner', 'root', 'fixture', 'accepted', '[]', '[]', 'shared');
      UPDATE tasks SET status = 'waiting' WHERE id = 'worker';
      INSERT INTO runner_assignments (id, task_id, runner_id, contract, state, expires_at)
        VALUES ('a', 'worker', 'runner', '{}', 'accepted', 0);
      INSERT INTO task_runs (id, assignment_id, task_id, observation)
        VALUES ('run', 'a', 'worker', '{\"phase\":{\"waiting_for_external\":true}}');")?;
    assert_eq!(saved(&store, "root")?, ("waiting".into(), Some(200), None));
    assert_eq!(front(&store)?, [("root".into(), BoardStage::Waiting)]);
    write(&mut store, 300, "
      UPDATE tasks SET workspace_key = 'independent' WHERE id = 'owner';
      UPDATE task_runs SET observation = '{\"phase\":{\"waiting_for_external\":true}}' WHERE id = 'run';")?;
    assert_eq!(saved(&store, "root")?, ("todo".into(), Some(300), None));

    write(
        &mut store,
        400,
        "
      UPDATE tasks SET status = 'running' WHERE id = 'worker';
      UPDATE issues SET state = 'closed' WHERE id = 'root';",
    )?;
    assert_eq!(front(&store)?, [("root".into(), BoardStage::Done)]);
    assert_eq!(saved(&store, "root")?, ("done".into(), Some(400), None));

    let cancellation = IssueTransition {
        operation_id: "cancel".into(),
        state: "cancelled".into(),
        reason: "Fixture".into(),
    };
    store.transition_issue("root", &cancellation)?;
    let cancelled = saved(&store, "root")?;
    assert_eq!(cancelled.0, "cancelled");
    assert!(cancelled.1.unwrap() > 400);
    store.transition_issue("root", &cancellation)?;
    assert_eq!(saved(&store, "root")?, cancelled);
    assert_eq!(front(&store)?, [("root".into(), BoardStage::Cancelled)]);
    Ok(())
}

#[test]
fn child_window_uses_its_deadline_and_is_replaced_or_cancelled_atomically() -> Result<()> {
    let mut store = fixture()?;
    write(
        &mut store,
        100,
        "
      INSERT INTO issues (id, source_seq, title, objective)
        VALUES ('due', 1, 'Due', ''), ('suppressed', 1, 'Suppressed', ''),
               ('still-future', 1, 'Future', ''), ('compare', 1, 'Compare', '');
      INSERT INTO tasks (id, issue_id, category, status, repo_ids, required_capabilities)
        SELECT id, id, 'fixture', 'waiting', '[]', '[]' FROM issues;
      INSERT INTO issue_inputs(id, task_id, payload, wake_at) VALUES
        ('due-input', 'due', '{}', 400), ('suppressed-input', 'suppressed', '{}', 400),
        ('future-input', 'still-future', '{}', 9000000000000);",
    )?;
    assert_eq!(
        saved(&store, "due")?,
        ("waiting".into(), Some(100), Some(400))
    );

    // A rolled-back transaction leaves neither a changed deadline nor dirty entries.
    {
        let tx = store.db.transaction_with_behavior(Immediate)?;
        tx.execute(
            "UPDATE issue_inputs SET wake_at = 500 WHERE id = 'due-input'",
            [],
        )?;
        refresh_using(&tx, || Ok(200))?;
    }
    assert_eq!(
        saved(&store, "due")?,
        ("waiting".into(), Some(100), Some(400))
    );
    assert_eq!(
        store
            .db
            .query_row("SELECT count(*) FROM temp.board_dirty", [], |row| row
                .get::<_, u32>(0))?,
        0
    );

    write(
        &mut store,
        300,
        "
      UPDATE issue_inputs SET wake_at = 450 WHERE id = 'due-input';
      UPDATE tasks SET status = 'running' WHERE id = 'suppressed';
      UPDATE tasks SET status = 'accepted' WHERE id = 'compare';",
    )?;
    assert_eq!(
        saved(&store, "due")?,
        ("waiting".into(), Some(100), Some(450))
    );
    assert_eq!(
        saved(&store, "suppressed")?,
        ("in_progress".into(), Some(300), None)
    );
    // The fixture's 450 is already in the past to a real board read.
    assert_eq!(
        front(&store)?,
        [
            ("due".into(), BoardStage::Todo),
            ("suppressed".into(), BoardStage::InProgress),
            ("compare".into(), BoardStage::Todo),
            ("still-future".into(), BoardStage::Waiting),
        ]
    );
    assert_eq!(
        saved(&store, "due")?,
        ("waiting".into(), Some(100), Some(450)),
        "board read never writes"
    );
    write(
        &mut store,
        600,
        "UPDATE tasks SET status = 'accepted' WHERE id = 'due';",
    )?;
    assert_eq!(
        saved(&store, "due")?,
        ("todo".into(), Some(450), None),
        "keeps original deadline, not the later write time"
    );
    Ok(())
}

#[test]
fn idle_started_issue_waits_for_continuation_until_explicitly_parked() -> Result<()> {
    let mut store = fixture()?;
    write(
        &mut store,
        100,
        "
      INSERT INTO issues (id, source_seq, title, objective)
        VALUES ('idle', 1, 'Open after delivery', ''), ('neighbor', 1, 'Not started', '');
      INSERT INTO tasks (id, issue_id, category, status, repo_ids, required_capabilities)
        VALUES ('first', 'idle', 'fixture', 'running', '[]', '[]');
      INSERT INTO runner_operations (id, runner_id, operation) VALUES
        ('ask', 'runner', '{}'), ('withdraw', 'runner', '{}');
      INSERT INTO attentions (id, issue_id, task_id, source_seq, request, question_seq)
        VALUES ('ask', 'idle', 'first', 1, '{}', 2);",
    )?;
    assert_eq!(
        saved(&store, "idle")?,
        ("in_progress".into(), Some(100), None)
    );
    write(
        &mut store,
        200,
        "UPDATE tasks SET status = 'completed' WHERE id = 'first';",
    )?;
    assert_eq!(saved(&store, "idle")?, ("waiting".into(), Some(200), None));
    write(
        &mut store,
        300,
        "UPDATE attentions SET withdrawal_operation_id = 'withdraw' WHERE id = 'ask';",
    )?;
    assert_eq!(saved(&store, "idle")?, ("waiting".into(), Some(200), None));
    assert_eq!(
        front(&store)?,
        [
            ("idle".into(), BoardStage::Waiting),
            ("neighbor".into(), BoardStage::Backlog),
        ]
    );
    let card = store.issue_board(None, None, true)?.issues.remove(0);
    assert!(matches!(
        card.waiting_for,
        Some(protocol::BoardWait::Continuation)
    ));
    assert_eq!(
        store.issue_overview("idle")?.unwrap().stage,
        BoardStage::Waiting
    );

    write(
        &mut store,
        400,
        "
      INSERT INTO tasks (id, issue_id, category, status, repo_ids, required_capabilities, previous_task_id)
        VALUES ('next', 'idle', 'fixture', 'awaiting_assignment', '[]', '[]', 'first');",
    )?;
    assert_eq!(saved(&store, "idle")?, ("todo".into(), Some(400), None));
    for (time, status) in [
        (500, "reserved"),
        (600, "awaiting_receipt"),
        (700, "accepted"),
    ] {
        write(
            &mut store,
            time,
            &format!("UPDATE tasks SET status = '{status}' WHERE id = 'next';"),
        )?;
        assert_eq!(saved(&store, "idle")?, ("todo".into(), Some(400), None));
        assert_eq!(front(&store)?[0], ("idle".into(), BoardStage::Todo));
    }
    write(
        &mut store,
        800,
        "UPDATE tasks SET status = 'failed' WHERE id = 'next';",
    )?;
    assert_eq!(saved(&store, "idle")?, ("waiting".into(), Some(800), None));
    write(
        &mut store,
        900,
        "INSERT INTO issue_parks(issue_id) VALUES ('idle');",
    )?;
    assert_eq!(saved(&store, "idle")?, ("backlog".into(), Some(900), None));
    assert_eq!(front(&store)?[0], ("idle".into(), BoardStage::Backlog));
    Ok(())
}

#[test]
fn schedule_writes_reproject_the_child_and_ancestors_without_new_work() -> Result<()> {
    let mut store = fixture()?;
    write(
        &mut store,
        100,
        "INSERT INTO issues (id, source_seq, title, objective, parent_issue_id) VALUES
             ('root', 1, 'Schedule tree', '', NULL), ('child', 1, 'Schedule child', '', 'root');
         INSERT INTO tasks (id, issue_id, category, status, repo_ids, required_capabilities)
         VALUES ('work', 'child', 'implementation', 'completed', '[]', '[]');",
    )?;
    let stages = |store: &Store, stage: BoardStage, time: i64| -> Result<()> {
        let board = store.issue_board(None, None, false)?;
        let key = stage_key(stage);
        let counts = store.issue_board_view("view=counts")?.unwrap();
        assert_eq!(counts["counts"][key], 1);
        let column = store
            .issue_board_view(&format!("view=column&stage={key}"))?
            .unwrap();
        assert_eq!(column["issues"][0]["id"], "root");
        assert_eq!(column["issues"][0]["stage"], key);
        let search = store
            .issue_board_view(&format!("view=search&q=Schedule&stage={key}"))?
            .unwrap();
        assert_eq!(search["issues"].as_array().unwrap().len(), 2);
        for card in board.issues {
            assert_eq!(card.stage, stage);
            if card.id == "root" {
                // Own task status is not a proxy for admission across the tree.
                assert_eq!(card.task_state, "backlog");
            }
            assert_eq!(saved(store, &card.id)?, (key.into(), Some(time), None));
            assert_eq!(store.issue_overview(&card.id)?.unwrap().stage, stage);
        }
        Ok(())
    };
    stages(&store, BoardStage::Waiting, 100)?;
    write(
        &mut store,
        200,
        "INSERT INTO issue_schedules
            (issue_id,name,objective,timezone,rule,notify,creator,creator_ref,state,next_ms)
          VALUES ('child','sample','','UTC','hourly','none','router','source','active',1000);",
    )?;
    stages(&store, BoardStage::Backlog, 200)?;
    write(
        &mut store,
        250,
        "UPDATE issue_schedules SET state = 'paused', next_ms = NULL;",
    )?;
    stages(&store, BoardStage::Backlog, 200)?;
    write(
        &mut store,
        300,
        "UPDATE issue_schedules SET state = 'finished';",
    )?;
    stages(&store, BoardStage::Waiting, 300)?;
    write(
        &mut store,
        400,
        "UPDATE issue_schedules SET state = 'active', next_ms = 1000;",
    )?;
    stages(&store, BoardStage::Backlog, 400)?;
    write(&mut store, 500, "DELETE FROM issue_schedules;")?;
    stages(&store, BoardStage::Waiting, 500)?;
    Ok(())
}

#[test]
fn unadmitted_occurrence_does_not_start_an_issue_tree() -> Result<()> {
    let mut store = fixture()?;
    write(&mut store, 100,
        "INSERT INTO issues (id, source_seq, title, objective, parent_issue_id) VALUES
            ('root', 1, 'Root', '', NULL), ('child', 1, 'Child', '', 'root');
         INSERT INTO issue_schedules
            (issue_id,name,objective,timezone,rule,notify,creator,creator_ref,state)
          VALUES ('child','sample','','UTC','hourly','none','router','source','finished');
         INSERT INTO tasks (id, issue_id, category, status, repo_ids, required_capabilities)
          VALUES ('queued', 'child', 'implementation', 'schedule_queued', '[]', '[]');
         INSERT INTO schedule_occurrences(schedule, planned_ms, manual, task_id, objective, state, notify)
          VALUES (1, 10, 0, 'queued', '', 'queued', 'none');")?;
    for id in ["root", "child"] {
        assert_eq!(saved(&store, id)?, ("backlog".into(), Some(100), None));
        assert_eq!(
            store.issue_overview(id)?.unwrap().stage,
            BoardStage::Backlog
        );
    }
    write(
        &mut store,
        200,
        "UPDATE schedule_occurrences SET state = 'admitted', admitted = 1;
         UPDATE tasks SET status = 'awaiting_assignment' WHERE id = 'queued';",
    )?;
    for id in ["root", "child"] {
        assert_eq!(saved(&store, id)?, ("todo".into(), Some(200), None));
        assert_eq!(store.issue_overview(id)?.unwrap().stage, BoardStage::Todo);
    }
    Ok(())
}

#[test]
fn keyset_sorts_before_limiting_and_keeps_equal_and_unknown_entries_stable() -> Result<()> {
    let mut store = fixture()?;
    // Unknown entry times survive pagination and later writes.
    store.db.execute_batch(
        "
      INSERT INTO issues (id, source_seq, title, objective, board_stage)
        VALUES ('legacy-z', 1, 'Unknown Z', '', 'backlog'), ('legacy-a', 1, 'Unknown A', '', 'backlog');",
    )?;
    store.db.execute("DELETE FROM temp.board_dirty", [])?;
    assert_eq!(saved(&store, "legacy-z")?, ("backlog".into(), None, None));

    // Insert the two newest Issue rows FIRST and the tied rows in another order.
    write(
        &mut store,
        300,
        "
      INSERT INTO issues (id, source_seq, title, objective)
        VALUES ('newest', 1, 'Newest entry', ''), ('other-chat', 2, 'Other chat', ''),
               ('nested', 1, 'Nested', '');
      UPDATE issues SET parent_issue_id = 'legacy-z' WHERE id = 'nested';",
    )?;
    write(
        &mut store,
        200,
        "
      WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i < 51)
      INSERT INTO issues (id, source_seq, title, objective)
        SELECT printf('tie-%02d', i), 1, 'Tied entry', '' FROM n;",
    )?;
    assert_eq!(saved(&store, "legacy-z")?.1, None);
    let first = store.issue_board(Some("main"), None, true)?;
    let mut expected = vec!["newest".to_owned()];
    expected.extend((3..=51).rev().map(|i| format!("tie-{i:02}")));
    assert_eq!(first.issues.len(), PAGE_SIZE);
    assert_eq!(
        first
            .issues
            .into_iter()
            .map(|card| card.id)
            .collect::<Vec<_>>(),
        expected
    );
    let cursor = IssueBoardCursor::decode(&first.next_before.unwrap()).unwrap();
    assert_eq!(
        cursor,
        IssueBoardCursor {
            entry_ms: 200,
            issue_id: "tie-03".into()
        }
    );
    let next = store.issue_board(Some("main"), Some(&cursor), true)?;
    assert_eq!(
        next.issues
            .into_iter()
            .map(|card| card.id)
            .collect::<Vec<_>>(),
        ["tie-02", "tie-01", "legacy-z", "legacy-a"]
    );
    assert!(next.next_before.is_none());
    assert_eq!(
        store
            .issue_board(
                Some("main"),
                Some(&IssueBoardCursor {
                    entry_ms: 0,
                    issue_id: "legacy-z".into(),
                }),
                true
            )?
            .issues[0]
            .id,
        "legacy-a"
    );
    let all = store.issue_board(None, None, false)?;
    assert_eq!(
        all.issues[..3]
            .iter()
            .map(|card| card.id.as_str())
            .collect::<Vec<_>>(),
        ["other-chat", "newest", "nested"]
    );
    Ok(())
}

#[test]
fn board_keys_use_ordered_index_streams() -> Result<()> {
    let store = fixture()?;
    let plan: Vec<String> = store.db.prepare(&format!(
        "EXPLAIN QUERY PLAN {BOARD_KEYS} SELECT id, entry_ms FROM keys ORDER BY entry_ms DESC, id DESC LIMIT ?6"
    ))?.query_map(params![500, 400, "cursor-id", true, "main", 51], |row| row.get(3))?
        .collect::<rusqlite::Result<_>>()?;
    let plan = plan.join("\n");
    assert!(
        plan.contains("SEARCH i USING INDEX board_entry_order"),
        "{plan}"
    );
    assert!(
        plan.contains("SEARCH i USING INDEX board_deadline_order"),
        "{plan}"
    );
    assert!(!plan.contains("TEMP B-TREE"), "{plan}");
    Ok(())
}
