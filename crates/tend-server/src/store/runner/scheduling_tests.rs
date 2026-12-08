use super::*;
use codex_app::ToolCall;
use protocol::{AgentPin, AgentProfile, DispatchIssue, IssueDetail};
use serde_json::json;
use std::path::{Path, PathBuf};

fn fixture(path: &Path) -> Result<Store> {
    let store = Store::test_fixture(path)?;
    store.db.execute_batch(
        "INSERT INTO chat_messages (seq, id, chat_id, text) VALUES (1, 'source', 'main', 'Request');
         INSERT INTO router_inputs (seq, message_seq, chat_id) VALUES (1, 1, 'main');
         INSERT INTO router_attempts (seq, number, id, thread_id, turn_id)
           VALUES (1, 1, 'attempt', 'thread', 'turn');",
    )?;
    Ok(store)
}

fn runner(id: &str, limit: u32, available: u32) -> RunnerProfile {
    RunnerProfile {
        runner_id: id.into(),
        host_id: "host".into(),
        repos: vec!["repo".into()],
        agents: [
            ("owner", "issue-router", vec![]),
            ("worker", "implementation", vec!["image_gen".into()]),
            ("reviewer", "review", vec![]),
        ]
        .into_iter()
        .map(|(id, category, capabilities)| AgentProfile {
            native_model: None,
            id: id.into(),
            category: category.into(),
            revision: "1".into(),
            model: None,
            reasoning_effort: None,
            app_server: None,
            capabilities,
            description: None,
        })
        .collect(),
        slot_limit: limit,
        // The Runner can have used admission capacity without any running Run.
        running_slots: 0,
        available_for_assignment: available,
        inspect_url: None,
        workspace_root: None,
        standby: false,
        shared_reviews: true,
        handoff_slots: false,
        codebase_review_comments: false,
        direct_issue_owners: true,
        github_attempts: true,
        cq_watches: true,
        review_watches: false,
        timer_waits: true,
        dynamic_categories: false,
        task_model_requirements: false,
        task_workspace_continuation: false,
        recursive_issue_trees: false,
        terminal_usage: false,
        repo_guidance: false,
    }
}

fn announce(store: &mut Store, profile: RunnerProfile, protocol: u32) -> Result<()> {
    beat(store, profile, protocol, vec![])?;
    Ok(())
}

#[test]
fn direct_defaults_use_registered_repo_eligibility_even_when_offline_and_full() -> Result<()> {
    use crate::store::direct_issues::Admission;

    let mut store = fixture(Path::new(":memory:"))?;
    let mut investigation = runner("investigation-host", 1, 0);
    investigation.repos = vec!["other".into()];
    investigation
        .agents
        .retain(|a| a.category == "implementation");
    investigation.agents[0].category = "investigation".into();
    announce(&mut store, investigation, 2)?;
    announce(&mut store, runner("implementation-host", 1, 0), 2)?;
    store.db.execute("UPDATE runners SET last_seen=0", [])?;

    let create = |store: &mut Store, op: &str, repo: &str, category: Option<&str>| {
        store.create_issue(protocol::CreateIssue {
            operation_id: op.into(),
            prompt: "Discuss".into(),
            title: None,
            category: category.map(str::to_owned),
            repo_ids: vec![repo.into()],
            record_only: true,
            create_feishu_group: false,
            requirements: Default::default(),
            create_telegram_topic: false,
        })
    };
    for (op, repo, explicit, expected) in [
        ("eligible", "repo", None, "implementation"),
        ("investigate", "other", None, "investigation"),
        ("explicit", "repo", Some("investigation"), "investigation"),
    ] {
        let Admission::Created(receipt) = create(&mut store, op, repo, explicit)? else {
            panic!("expected an admission");
        };
        assert_eq!(receipt.category, expected);
    }
    store.db.execute("DELETE FROM runners", [])?;
    let Admission::Created(prior) = create(&mut store, "eligible", "repo", None)? else {
        panic!("expected original receipt");
    };
    assert_eq!(prior.category, "implementation");
    Ok(())
}

fn beat(
    store: &mut Store,
    profile: RunnerProfile,
    protocol: u32,
    receipts: Vec<protocol::ClaimReceipt>,
) -> Result<RunnerSyncReply> {
    assert!(profile.valid());
    Ok(store
        .sync_runner(
            RunnerSync {
                repo_guidance_cursors: Default::default(),
                repair_host_artifacts: false,
                protocol,
                profile,
                drained: false,
                drain_active_slots: None,
                reclaim_receipts: vec![],
                receipts,
                runs: vec![],
                records: vec![],
                token_usage: vec![],
                commentary: vec![],
                workspace_preparations: vec![],
                token_backfill: None,
            },
            None,
            None,
        )?
        .expect("fixture heartbeat"))
}

fn work() -> DispatchIssue {
    DispatchIssue {
        requirements: Default::default(),
        title: "Test issue".into(),
        objective: "Test objective".into(),
        repo_ids: vec![],
        required_capabilities: vec![],
        base_refs: Default::default(),
        agent: None,
    }
}

fn dispatch(
    store: &mut Store,
    call: &str,
    work: &DispatchIssue,
    record_only: bool,
) -> Result<IssueDetail> {
    dispatch_category(store, call, work, record_only, None)
}

fn dispatch_category(
    store: &mut Store,
    call: &str,
    work: &DispatchIssue,
    record_only: bool,
    category: Option<&str>,
) -> Result<IssueDetail> {
    let mut args = json!(work);
    if let Some(category) = category {
        args["category"] = json!(category);
    }
    let request = crate::store::DispatchRequest::parse(args.as_object().unwrap().clone())?;
    Ok(store
        .dispatch_issue(
            "attempt",
            &ToolCall {
                thread_id: "thread".into(),
                turn_id: "turn".into(),
                call_id: call.into(),
                tool: "tend_dispatch_issue".into(),
                namespace: None,
                arguments: args,
            },
            request,
            record_only,
            None,
        )?
        .expect("fixture router dispatch"))
}

fn top_level(store: &mut Store, call: &str, work: &DispatchIssue) -> Result<Box<IssueDispatch>> {
    let IssueDetail::Dispatched(issue) = dispatch(store, call, work, false)? else {
        panic!("expected a dispatched Issue");
    };
    Ok(issue)
}

fn placement(store: &Store, task: &str) -> Result<Option<String>> {
    Ok(store.db.query_row(
        "SELECT a.runner_id FROM tasks t LEFT JOIN runner_assignments a ON a.id = t.current_assignment
         WHERE t.id = ?1",
        [task],
        |row| row.get(0),
    )?)
}

fn finish(store: &Store, task: &str) -> Result<()> {
    store.db.execute(
        "UPDATE runner_assignments SET state = 'accepted'
         WHERE id = (SELECT current_assignment FROM tasks WHERE id = ?1)",
        [task],
    )?;
    store.db.execute(
        "UPDATE tasks SET status = 'completed' WHERE id = ?1",
        [task],
    )?;
    Ok(())
}

#[test]
fn initial_root_uses_occupied_fraction_not_occupied_count() -> Result<()> {
    let mut store = fixture(Path::new(":memory:"))?;
    announce(&mut store, runner("a-small", 6, 3), 2)?;
    announce(&mut store, runner("z-large", 12, 9), 2)?;

    let IssueDetail::Recorded(record) = dispatch(&mut store, "record", &work(), true)? else {
        panic!("expected a recorded Issue");
    };
    let Some(IssueDetail::Dispatched(issue)) =
        store.start_recorded_issue(&record.issue_id, None)?
    else {
        panic!("expected to start a recorded Issue");
    };
    assert_eq!(
        placement(&store, &issue.task_id)?.as_deref(),
        Some("z-large")
    );
    Ok(())
}

#[test]
fn equal_load_rotates_across_reopen_and_ignores_pinned_assignments() -> Result<()> {
    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let dir = TempDir(std::env::temp_dir().join(format!("tend-rotation-{}", protocol::new_id())));
    std::fs::create_dir(&dir.0)?;
    let db = dir.0.join("fixture.db");
    const HEARTBEAT: i64 = 1_000;
    let mut store = fixture(&db)?;
    store.set_test_now(HEARTBEAT)?;
    announce(&mut store, runner("a", 6, 6), 2)?;
    announce(&mut store, runner("b", 6, 6), 2)?;
    drop(store);
    let mut store = Store::initialize(&db)?;
    store.set_test_now(HEARTBEAT + 1)?;
    for (call, expected) in [
        ("first", "a"),
        ("second", "b"),
        ("third", "a"),
        ("fourth", "b"),
    ] {
        let issue = top_level(&mut store, call, &work())?;
        assert_eq!(
            placement(&store, &issue.task_id)?.as_deref(),
            Some(expected)
        );
        finish(&store, &issue.task_id)?;
        if call == "first" {
            let mut pinned = work();
            pinned.agent = Some(AgentPin {
                id: "worker".into(),
                runner_id: Some("b".into()),
            });
            let pinned = top_level(&mut store, "pinned", &pinned)?;
            assert_eq!(placement(&store, &pinned.task_id)?.as_deref(), Some("b"));
            finish(&store, &pinned.task_id)?;
            drop(store);
            store = Store::initialize(&db)?;
            store.set_test_now(HEARTBEAT + 2)?;
            // Refresh both profiles through the upsert path, retaining equal load.
            announce(&mut store, runner("a", 6, 5), 2)?;
            announce(&mut store, runner("b", 6, 5), 2)?;
        }
    }
    Ok(())
}

#[test]
fn a_batch_observes_earlier_reservations_and_issued_work_still_counts() -> Result<()> {
    let mut store = fixture(Path::new(":memory:"))?;
    announce(&mut store, runner("a", 6, 0), 2)?;
    let first = top_level(&mut store, "first", &work())?;
    let second = top_level(&mut store, "second", &work())?;
    assert_eq!(first.status, "awaiting_assignment");
    assert_eq!(second.status, "awaiting_assignment");

    // Initially 2/6 < 5/12. After the first reservation, 3/6 > 5/12.
    announce(&mut store, runner("a", 6, 4), 2)?;
    announce(&mut store, runner("b", 12, 7), 2)?;
    store.schedule_assignments(&mut 0)?;
    assert_eq!(placement(&store, &first.task_id)?.as_deref(), Some("a"));
    assert_eq!(placement(&store, &second.task_id)?.as_deref(), Some("b"));

    announce(&mut store, runner("a", 6, 4), 2)?;
    let state: String = store.db.query_row(
        "SELECT state FROM runner_assignments WHERE task_id = ?1",
        [&first.task_id],
        |row| row.get(0),
    )?;
    assert_eq!(state, "issued");
    finish(&store, &second.task_id)?;
    let third = top_level(&mut store, "third", &work())?;
    assert_eq!(placement(&store, &third.task_id)?.as_deref(), Some("b"));
    Ok(())
}

#[test]
fn a_cursor_write_failure_rolls_back_the_reservation() -> Result<()> {
    let mut store = fixture(Path::new(":memory:"))?;
    announce(&mut store, runner("a", 6, 0), 2)?;
    let waiting = top_level(&mut store, "waiting", &work())?;
    announce(&mut store, runner("a", 6, 6), 2)?;
    store.db.execute_batch(
        "CREATE TRIGGER fail_auto_order BEFORE INSERT ON runner_auto_assignment_order
         BEGIN SELECT RAISE(ABORT, 'fixture cursor write failure'); END;",
    )?;

    let error = store.schedule_assignments(&mut 0).unwrap_err();
    assert!(error.to_string().contains("fixture cursor write failure"));
    let (status, reservations): (String, i64) = store.db.query_row(
        "SELECT status, (SELECT count(*) FROM runner_assignments WHERE task_id = t.id)
         FROM tasks t WHERE id = ?1",
        [&waiting.task_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!(status, "awaiting_assignment");
    assert_eq!(reservations, 0);
    assert_eq!(placement(&store, &waiting.task_id)?, None);

    store.db.execute_batch("DROP TRIGGER fail_auto_order;")?;
    store.schedule_assignments(&mut 0)?;
    assert_eq!(placement(&store, &waiting.task_id)?.as_deref(), Some("a"));
    Ok(())
}

#[test]
fn full_runners_wait_without_a_reservation_then_only_available_runner_wins() -> Result<()> {
    let mut store = fixture(Path::new(":memory:"))?;
    announce(&mut store, runner("a", 6, 1), 2)?;
    announce(&mut store, runner("b", 12, 0), 2)?;
    let first = top_level(&mut store, "fill-a", &work())?;
    assert_eq!(placement(&store, &first.task_id)?.as_deref(), Some("a"));
    let waiting = top_level(&mut store, "waiting", &work())?;
    assert_eq!(waiting.status, "awaiting_assignment");
    store.schedule_assignments(&mut 0)?;
    let count: i64 = store.db.query_row(
        "SELECT COUNT(*) FROM runner_assignments WHERE task_id = ?1",
        [&waiting.task_id],
        |row| row.get(0),
    )?;
    assert_eq!(count, 0);

    announce(&mut store, runner("b", 12, 1), 2)?;
    store.schedule_assignments(&mut 0)?;
    assert_eq!(placement(&store, &waiting.task_id)?.as_deref(), Some("b"));
    Ok(())
}

#[test]
fn low_load_does_not_bypass_matching_or_generation_eligibility() -> Result<()> {
    let mut store = fixture(Path::new(":memory:"))?;
    let mut no_repo = runner("a-no-repo", 6, 6);
    no_repo.repos.clear();
    announce(&mut store, no_repo, 2)?;
    let mut no_work_cap = runner("b-no-work-cap", 6, 6);
    no_work_cap.agents[0].capabilities = vec!["image_gen".into()];
    no_work_cap.agents[1].capabilities.clear();
    announce(&mut store, no_work_cap, 2)?;
    let mut no_named_agent = runner("c-no-named", 6, 6);
    no_named_agent.agents[1].id = "other-owner".into();
    announce(&mut store, no_named_agent, 2)?;
    announce(&mut store, runner("d-predecessor", 6, 6), 2)?;
    for id in ["e-standby", "z-successor"] {
        let mut standby = runner(id, 6, if id == "e-standby" { 6 } else { 1 });
        standby.standby = true;
        announce(&mut store, standby, 2)?;
    }
    store.db.execute(
        "INSERT INTO runner_replacements (predecessor, successor) VALUES ('d-predecessor', 'z-successor')",
        [],
    )?;

    let mut required = work();
    required.repo_ids = vec!["repo".into()];
    required.required_capabilities = vec!["image_gen".into()];
    required.agent = Some(AgentPin {
        id: "worker".into(),
        runner_id: None,
    });
    let issue = top_level(&mut store, "requirements", &required)?;
    // This legacy successor does not enforce a dynamic slot limit.
    assert_eq!(placement(&store, &issue.task_id)?, None);
    super::super::handoff::note_drained(&store.db, "d-predecessor")?;
    store.schedule_assignments(&mut 0)?;
    assert_eq!(
        placement(&store, &issue.task_id)?.as_deref(),
        Some("z-successor")
    );
    Ok(())
}

fn child(store: &Store, parent: &str, id: &str, category: &str, pin: &str) -> Result<()> {
    store.db.execute(
        "INSERT INTO issues (id, source_seq, title, objective, parent_issue_id)
         VALUES (?1, 1, ?1, 'Child objective', ?2)",
        params![id, parent],
    )?;
    store.db.execute(
        "INSERT INTO tasks (id, issue_id, category, status, repo_ids, required_capabilities, pinned_runner_id)
         VALUES (?1, ?1, ?2, 'awaiting_assignment', '[]', '[]', ?3)",
        params![id, category, pin],
    )?;
    store.db.execute(
        "INSERT INTO runner_operations (id, runner_id, operation) VALUES (?1, ?2, ?3)",
        params![id, pin, json!({"action": {"work": work()}}).to_string()],
    )?;
    store
        .db
        .execute("INSERT INTO child_dispatches VALUES (?1, ?1)", [id])?;
    Ok(())
}

#[test]
fn explicit_pin_children_and_followup_keep_their_runner() -> Result<()> {
    let mut store = fixture(Path::new(":memory:"))?;
    announce(&mut store, runner("a", 6, 6), 2)?;
    announce(&mut store, runner("z", 6, 3), 2)?;
    let mut pinned = work();
    pinned.agent = Some(AgentPin {
        id: "worker".into(),
        runner_id: Some("z".into()),
    });
    let root = top_level(&mut store, "root", &pinned)?;
    assert_eq!(placement(&store, &root.task_id)?.as_deref(), Some("z"));
    finish(&store, &root.task_id)?;
    store.db.execute(
        "INSERT INTO handoff_roots VALUES (?1, 'z')",
        [&root.issue_id],
    )?;
    child(&store, &root.issue_id, "child", "implementation", "z")?;
    let followup = crate::store::coordination::target_task(&store.db, &root.issue_id)?
        .expect("new task for the same Issue");
    assert_ne!(followup, root.task_id);
    store.schedule_assignments(&mut 0)?;
    assert_eq!(placement(&store, "child")?.as_deref(), Some("z"));
    assert_eq!(placement(&store, &followup)?.as_deref(), Some("z"));
    Ok(())
}

#[test]
fn bound_review_still_requires_shared_protocol_and_released_workspace() -> Result<()> {
    let mut store = fixture(Path::new(":memory:"))?;
    announce(&mut store, runner("z-author", 1, 1), 2)?;
    let root = top_level(&mut store, "author", &work())?;
    finish(&store, &root.task_id)?;
    store.db.execute(
        "INSERT INTO handoff_roots VALUES (?1, 'z-author')",
        [&root.issue_id],
    )?;
    announce(&mut store, runner("a-other", 6, 6), 2)?;
    child(&store, &root.issue_id, "review", "review", "z-author")?;
    crate::store::tend_review::bind(
        &store.db,
        "review",
        &root.issue_id,
        &root.task_id,
        "review",
        "review",
        "artifact:fixture",
        "workspace scope",
        &format!("workspaces/{}", root.issue_id),
    )?;

    let mut without_shared = runner("z-author", 1, 1);
    without_shared.shared_reviews = false;
    announce(&mut store, without_shared, 2)?;
    store.schedule_assignments(&mut 0)?;
    assert_eq!(placement(&store, "review")?, None);
    announce(&mut store, runner("z-author", 1, 1), 1)?;
    store.schedule_assignments(&mut 0)?;
    assert_eq!(placement(&store, "review")?, None);

    child(
        &store,
        &root.issue_id,
        "holder",
        "implementation",
        "a-other",
    )?;
    store.db.execute_batch(
        "INSERT INTO runner_assignments (id, task_id, runner_id, contract, state, expires_at)
           VALUES ('held', 'holder', 'a-other', '{}', 'accepted', 0);
         UPDATE tasks SET current_assignment = 'held', status = 'waiting' WHERE id = 'holder';
         INSERT INTO task_runs (id, assignment_id, task_id, observation)
           VALUES ('run', 'held', 'holder', '{\"phase\":{\"waiting_for_external\":true}}');",
    )?;
    announce(&mut store, runner("z-author", 1, 0), 2)?;
    store.schedule_assignments(&mut 0)?;
    assert_eq!(placement(&store, "review")?, None);
    store.db.execute(
        "UPDATE tasks SET status = 'completed' WHERE id = 'holder'",
        [],
    )?;
    store.schedule_assignments(&mut 0)?;
    // The shared review may queue on its author even though all its slots are full.
    assert_eq!(placement(&store, "review")?.as_deref(), Some("z-author"));
    Ok(())
}

#[test]
fn first_assignment_balances_against_the_successors_effective_limit() -> Result<()> {
    let mut store = fixture(Path::new(":memory:"))?;
    let mut old = runner("old", 4, 2);
    old.workspace_root = Some("/workspace".into());
    let mut next = runner("a-next", 4, 4);
    next.workspace_root = old.workspace_root.clone();
    next.standby = true;
    next.handoff_slots = true;
    announce(&mut store, old, 2)?;
    announce(&mut store, next, 2)?;
    assert!(store.replace_runner("old", "a-next", None)?.is_some());
    super::super::handoff::note_drain_slots(&store.db, "old", 2)?;

    let first = top_level(&mut store, "handoff-first", &work())?;
    assert_eq!(
        placement(&store, &first.task_id)?.as_deref(),
        Some("a-next")
    );
    // a-next has one outstanding assignment in a shared limit of two.
    // The alternative has one locally occupied slot out of four.
    announce(&mut store, runner("b-other", 4, 3), 2)?;
    let second = top_level(&mut store, "handoff-second", &work())?;
    assert_eq!(
        placement(&store, &second.task_id)?.as_deref(),
        Some("b-other")
    );
    Ok(())
}

#[test]
fn direct_root_keeps_recorded_intent_and_requires_a_compatible_named_profile() -> Result<()> {
    let mut store = fixture(Path::new(":memory:"))?;
    let mut legacy = runner("legacy", 2, 2);
    legacy.direct_issue_owners = false;
    announce(&mut store, legacy, 2)?;
    let mut selected = runner("selected", 2, 2);
    let worker = selected
        .agents
        .iter_mut()
        .find(|agent| agent.id == "worker")
        .unwrap();
    worker.model = Some("registered-model".into());
    worker.reasoning_effort = Some("registered-effort".into());
    announce(&mut store, selected, 2)?;
    let mut work = work();
    work.repo_ids = vec!["repo".into()];
    work.required_capabilities = vec!["image_gen".into()];
    let IssueDetail::Recorded(record) =
        dispatch_category(&mut store, "direct", &work, true, Some("implementation"))?
    else {
        panic!("expected recorded intent");
    };
    let Some(IssueDetail::Dispatched(started)) =
        store.start_recorded_issue(&record.issue_id, None)?
    else {
        panic!("expected a Task on the recorded Issue");
    };
    assert_eq!(started.issue_id, record.issue_id);
    assert_eq!(started.category, "implementation");
    assert!(started.parent_issue_id.is_none());
    let contract: String = store.db.query_row(
        "SELECT contract FROM runner_assignments WHERE task_id = ?1",
        [&started.task_id],
        |row| row.get(0),
    )?;
    let assignment: TaskAssignment = serde_json::from_str(&contract)?;
    assert_eq!(assignment.placement.runner_id, "selected");
    assert!(
        assignments_to_send(
            &store.db, "selected", true, 2, true, false, false, false, false
        )?
        .is_empty()
    );
    assert_eq!(
        assignments_to_send(
            &store.db, "selected", true, 2, true, true, false, false, false
        )?
        .as_slice(),
        std::slice::from_ref(&assignment),
    );
    assert_eq!(
        assignment.placement.agent.model.as_deref(),
        Some("registered-model")
    );
    assert_eq!(
        assignment.placement.agent.reasoning_effort.as_deref(),
        Some("registered-effort")
    );
    assert_eq!(
        assignment.workspace_key.as_deref(),
        Some(record.issue_id.as_str())
    );
    // v119 encoded both omitted and explicit issue-router requests without a category.
    store.db.execute_batch("INSERT INTO issues(id,source_seq,title,objective) VALUES('historical-root',1,'original','original');
        INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities) VALUES('historical-task','historical-root','issue-router','completed','[]','[]');")?;
    store.db.execute("INSERT INTO router_dispatches(operation_id,issue_id,task_id,attempt_id,call_id,request,recorded)
        VALUES('old','historical-root','historical-task','attempt','legacy',?1,0)", [serde_json::to_string(&work)?])?;
    for requested in [None, Some("issue-router")] {
        let IssueDetail::Dispatched(replay) =
            dispatch_category(&mut store, "legacy", &work, false, requested)?
        else {
            panic!("expected historical receipt")
        };
        assert_eq!(replay.category, "issue-router");
        assert_eq!(replay.task_id, "historical-task");
    }
    Ok(())
}

#[test]
fn category_disable_preserves_reserved_issued_and_same_host_handoff() -> Result<()> {
    const TIER: &str = "implementation-variant";
    let mut store = fixture(Path::new(":memory:"))?;
    let mut catalogue = protocol::default_agent_categories();
    let mut custom = catalogue
        .iter()
        .find(|entry| entry.id == "implementation")
        .unwrap()
        .clone();
    custom.id = TIER.to_owned();
    catalogue.push(custom);

    fn publish(store: &Store, catalogue: &[protocol::AgentCategory]) -> Result<()> {
        store.db.execute(
            "INSERT INTO agent_category_snapshot VALUES (1, ?1)
             ON CONFLICT(singleton) DO UPDATE SET catalogue = excluded.catalogue",
            [serde_json::to_string(catalogue)?],
        )?;
        Ok(())
    }

    publish(&store, &catalogue)?;
    let mut old = runner("old", 4, 4);
    old.agents[1].category = TIER.into();
    let mut requirements = work();
    requirements.requirements.reasoning_effort = Some("deep".into());
    assert!(
        beat(&mut store, old.clone(), 2, vec![])?
            .agent_categories
            .is_none()
    );
    assert!(dispatch_category(&mut store, "variant", &work(), false, Some(TIER)).is_err());
    let mut current = old;
    current.runner_id = "new".into();
    current.dynamic_categories = true;
    current.task_model_requirements = true;
    current.agents[1].model = Some("original".into());
    current.agents[1].native_model = Some(protocol::NativeModel {
        model: "original".into(),
        supported_efforts: vec!["deep".into()],
    });
    current.available_for_assignment = 0;
    announce(&mut store, current.clone(), 2)?;
    let IssueDetail::Dispatched(pending) =
        dispatch_category(&mut store, "variant", &requirements, false, Some(TIER))?
    else {
        panic!("expected a dispatched Issue");
    };
    assert_eq!(pending.status, "awaiting_assignment");
    assert!(pending.placement.is_none());

    current.available_for_assignment = 4;
    announce(&mut store, current.clone(), 2)?;
    store.schedule_assignments(&mut 0)?;
    let first: String = store.db.query_row(
        "SELECT id FROM runner_assignments WHERE task_id=?1 AND state='reserved'",
        [&pending.task_id],
        |r| r.get(0),
    )?;
    let original = current.agents[1].clone();
    catalogue.last_mut().unwrap().enabled = false;
    publish(&store, &catalogue)?;
    current.agents[1].revision = "updated".into();
    current.agents[1].model = Some("new-model".into());
    current.workspace_root = Some("/work".into());
    let issued = beat(&mut store, current.clone(), 2, vec![])?.assignments;
    assert_eq!(issued.len(), 1);
    assert_eq!(issued[0].placement.assignment_id, first);
    assert_eq!(issued[0].placement.agent, original);
    assert!(dispatch_category(&mut store, "denied", &work(), false, Some(TIER)).is_err());
    store.db.execute(
        "UPDATE runner_assignments SET expires_at=0 WHERE id=?1",
        [&first],
    )?;
    store.schedule_assignments(&mut 0)?;
    assert_eq!(
        beat(&mut store, current.clone(), 2, vec![])?.assignments,
        issued
    );
    for _ in 0..2 {
        let reply = beat(
            &mut store,
            current.clone(),
            2,
            vec![protocol::ClaimReceipt {
                assignment_id: first.clone(),
                decision: ClaimDecision::Accepted,
            }],
        )?;
        assert_eq!(reply.confirmed_receipts, [first.clone()]);
    }
    // The frozen Work claim for a runtime category still counts after
    // disablement, and replaying that claim does not add a second fact.
    let fact: (String, String, i64) = store.db.query_row(
        "SELECT source, category, count(*) FROM implementation_selections WHERE issue_id = ?1",
        [&pending.issue_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    assert_eq!(fact, ("router".to_owned(), TIER.to_owned(), 1));
    let mut successor = current.clone();
    successor.runner_id = "successor".into();
    successor.standby = true;
    successor.handoff_slots = true;
    announce(&mut store, successor.clone(), 2)?;
    assert!(store.replace_runner("new", "successor", None)?.is_some());
    let proof = protocol::HandoffProof {
        id: "handoff".into(),
        assignment_id: first,
        task_id: pending.task_id.clone(),
        successor: "successor".into(),
        context: protocol::HandoffContext {
            phase: protocol::HandoffPhase::Queued,
            operations: vec![],
            workspace_stamp: None,
            native_thread: None,
        },
    };
    assert_eq!(
        crate::store::handoff::apply(&store.db, "new", &proof)?,
        crate::store::handoff::ProofReceipt::Accepted
    );
    crate::store::handoff::note_drain_slots(&store.db, "new", 0)?;
    store.schedule_assignments(&mut 0)?;
    let next = beat(&mut store, successor, 2, vec![])?.assignments;
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].task_id, pending.task_id);
    assert_eq!(next[0].placement.agent, original);
    assert_eq!(next[0].work.requirements, requirements.requirements);
    assert_eq!(
        next[0]
            .placement
            .execution_agent()
            .reasoning_effort
            .as_deref(),
        Some("deep")
    );
    assert!(next[0].handoff.is_some());
    Ok(())
}

#[test]
fn queued_tasks_keep_the_agent_profile_at_admission() -> Result<()> {
    let mut store = fixture(Path::new(":memory:"))?;
    let mut profile = runner("one", 3, 0);
    profile.dynamic_categories = true;
    let original = profile.agents[1].clone();
    announce(&mut store, profile.clone(), 2)?;
    let IssueDetail::Dispatched(early) =
        dispatch_category(&mut store, "early", &work(), false, Some("implementation"))?
    else {
        panic!("missing old Task")
    };
    assert!(early.placement.is_none());
    profile.agents[1].model = Some("new-model".into());
    profile.agents[1].app_server = Some("new-cli".into());
    profile.agents[1].revision = "v2".into();
    profile.available_for_assignment = 3;
    announce(&mut store, profile.clone(), 2)?;
    store.schedule_assignments(&mut 0)?;
    let IssueDetail::Dispatched(late) =
        dispatch_category(&mut store, "late", &work(), false, Some("implementation"))?
    else {
        panic!("missing new Task")
    };
    let deliveries = beat(&mut store, profile.clone(), 2, vec![])?.assignments;
    assert_eq!(deliveries.len(), 2);
    assert_eq!(
        deliveries
            .iter()
            .find(|a| a.task_id == early.task_id)
            .unwrap()
            .placement
            .agent,
        original
    );
    assert_eq!(
        deliveries
            .iter()
            .find(|a| a.task_id == late.task_id)
            .unwrap()
            .placement
            .agent,
        profile.agents[1]
    );
    Ok(())
}

#[test]
fn pending_task_can_move_to_a_later_host_offering_the_same_version() -> Result<()> {
    let mut store = fixture(Path::new(":memory:"))?;
    let mut full = runner("original", 1, 0);
    full.host_id = "old-host".into();
    full.task_model_requirements = true;
    full.agents[1].model = Some("shared".into());
    full.agents[1].native_model = Some(protocol::NativeModel {
        model: "shared".into(),
        supported_efforts: vec!["high".into()],
    });
    full.dynamic_categories = true;
    announce(&mut store, full.clone(), 2)?;
    let IssueDetail::Dispatched(task) = dispatch_category(
        &mut store,
        "pending",
        &work(),
        false,
        Some("implementation"),
    )?
    else {
        panic!("expected dispatched work")
    };
    let mut newcomer = runner("another", 2, 2);
    newcomer.host_id = "new-host".into();
    newcomer.dynamic_categories = true;
    newcomer.agents[1].model = Some("different".into());
    announce(&mut store, newcomer.clone(), 2)?;
    store.schedule_assignments(&mut 0)?;
    assert!(placement(&store, &task.task_id)?.is_none());
    newcomer.agents[1] = full.agents[1].clone().execution_config();
    announce(&mut store, newcomer, 2)?;
    store.schedule_assignments(&mut 0)?;
    assert_eq!(
        placement(&store, &task.task_id)?.as_deref(),
        Some("another")
    );
    Ok(())
}

#[test]
fn legacy_runner_with_unusable_registrations_cannot_drop_guidance() -> Result<()> {
    let mut store = fixture(Path::new(":memory:"))?;
    let mut profile = runner("one", 5, 5);
    profile.repos.clear(); // A registered clone is temporarily absent.
    announce(&mut store, profile.clone(), 2)?;
    assert!(
        top_level(&mut store, "no-config", &work())?
            .placement
            .is_some()
    );
    store.db.execute(
        "INSERT INTO repo_guidance_snapshots(id,repositories) VALUES ('original',?1)",
        [r#"{"absent":"fixture"}"#],
    )?;
    let mut compatible = runner("offline-guided", 1, 0);
    compatible.repo_guidance = true;
    announce(&mut store, compatible, 2)?;
    let waiting = top_level(&mut store, "guided", &work())?;
    assert!(waiting.placement.is_none());
    // A fixed-repo child with no matching entry remains compatible.
    assert!(!super::super::repo_guidance::required(
        &store.db,
        &waiting.task_id,
        &["other".into()],
        false
    )?);
    profile.repos.push("absent".into());
    announce(&mut store, profile.clone(), 2)?;
    store.schedule_assignments(&mut 0)?;
    assert!(placement(&store, &waiting.task_id)?.is_none());
    store.db.execute(
        "INSERT INTO repo_guidance_snapshots(id,repositories) VALUES ('removed','{}')",
        [],
    )?;
    assert!(
        top_level(&mut store, "removed", &work())?
            .placement
            .is_some()
    );
    profile.repo_guidance = true;
    announce(&mut store, profile.clone(), 2)?;
    store.schedule_assignments(&mut 0)?;
    let assignments = beat(&mut store, profile, 2, vec![])?.assignments;
    let guided = assignments
        .iter()
        .find(|a| a.task_id == waiting.task_id)
        .unwrap();
    assert_eq!(guided.repo_guidance_version.as_deref(), Some("original"));
    Ok(())
}

#[test]
fn replacement_checks_pinned_guidance_before_draining() -> Result<()> {
    let mut store = fixture(Path::new(":memory:"))?;
    let mut old = runner("predecessor", 3, 3);
    old.workspace_root = Some("/shared-workspace".into());
    old.repo_guidance = true;
    let mut next = old.clone();
    next.runner_id = "successor".into();
    next.repo_guidance = false;
    next.standby = true;
    announce(&mut store, old.clone(), 2)?;
    announce(&mut store, next.clone(), 2)?;
    store.db.execute(
        "INSERT INTO repo_guidance_snapshots(id,repositories) VALUES ('original',?1)",
        [r#"{"repo":"fixture"}"#],
    )?;
    let task = top_level(&mut store, "waiting", &work())?.task_id;
    let assignment = beat(&mut store, old.clone(), 2, vec![])?
        .assignments
        .remove(0);
    beat(
        &mut store,
        old.clone(),
        2,
        vec![protocol::ClaimReceipt {
            assignment_id: assignment.placement.assignment_id,
            decision: ClaimDecision::Accepted,
        }],
    )?;
    store
        .db
        .execute("UPDATE tasks SET status='waiting' WHERE id=?", [&task])?;
    store.db.execute(
        "INSERT INTO repo_guidance_snapshots(id,repositories) VALUES ('removed','{}')",
        [],
    )?;
    assert!(
        store
            .replace_runner(&old.runner_id, &next.runner_id, None)?
            .is_none()
    );
    assert!(super::super::handoff::drain_target(&store.db, &old.runner_id)?.is_none());
    assert_eq!(placement(&store, &task)?.as_deref(), Some("predecessor"));
    next.repo_guidance = true;
    announce(&mut store, next.clone(), 2)?;
    assert!(
        store
            .replace_runner(&old.runner_id, &next.runner_id, None)?
            .is_some()
    );
    Ok(())
}

#[test]
fn legacy_replacement_can_move_a_tree_with_already_waiting_guidance() -> Result<()> {
    let mut store = fixture(Path::new(":memory:"))?;
    let mut old = runner("predecessor", 3, 3);
    old.workspace_root = Some("/shared-workspace".into());
    let mut next = old.clone();
    next.runner_id = "successor".into();
    next.standby = true;
    announce(&mut store, old.clone(), 2)?;
    announce(&mut store, next.clone(), 2)?;
    store.db.execute(
        "INSERT INTO repo_guidance_snapshots(id,repositories) VALUES ('original',?1)",
        [r#"{"repo":"fixture"}"#],
    )?;
    let mut compatible = runner("offline-guided", 1, 0);
    compatible.repo_guidance = true;
    announce(&mut store, compatible, 2)?;
    let waiting = top_level(&mut store, "waiting", &work())?;
    assert!(waiting.placement.is_none());
    store.db.execute(
        "UPDATE tasks SET pinned_runner_id=?2 WHERE id=?1",
        params![waiting.task_id, old.runner_id],
    )?;
    assert!(super::super::repo_guidance::needed_for_replacement(
        &store.db,
        &old.runner_id
    )?);
    assert!(
        store
            .replace_runner(&old.runner_id, &next.runner_id, None)?
            .is_some()
    );
    Ok(())
}

fn selection_code(error: &anyhow::Error) -> &str {
    error
        .downcast_ref::<protocol::SelectionError>()
        .expect("structured selection rejection")
        .code
}

#[test]
fn dispatch_rejects_before_writes_and_replays_after_disable() -> Result<()> {
    let mut store = fixture(Path::new(":memory:"))?;
    store.configure_issue_groups(true)?;
    let path = std::env::temp_dir().join(protocol::new_id());
    let publish = |store: &mut Store, enabled| -> Result<()> {
        std::fs::write(
            &path,
            json!({"capabilities":[
                {"id":"capture","description":"capture output"},
                {"id":"image_gen","description":"generate images","enabled":enabled}
            ]})
            .to_string(),
        )?;
        store.refresh_agent_categories(&path, false)
    };
    publish(&mut store, true)?;
    let mut profile = runner("provider", 2, 0);
    let mut other = profile.agents[1].clone();
    other.id = "capture-agent".into();
    other.capabilities = vec!["capture".into()];
    profile.agents.push(other);
    announce(&mut store, profile.clone(), 2)?;
    store.db.execute("UPDATE runners SET last_seen=0", [])?;
    let submit = |store: &mut Store, caps: &[&str], runner: &str| -> Result<_> {
        let args = json!({"category":"implementation","title":"original","objective":"deliver on hardware","repo_ids":["repo"],
            "required_capabilities":caps,"create_feishu_group":true,"agent":{"id":"worker","runner_id":runner}});
        let req = crate::store::DispatchRequest::parse(args.as_object().unwrap().clone())?;
        let call = ToolCall {
            thread_id: "thread".into(),
            turn_id: "turn".into(),
            call_id: "corrected".into(),
            tool: "tend_dispatch_issue".into(),
            namespace: None,
            arguments: args,
        };
        store.dispatch_issue("attempt", &call, req, false, None)
    };
    for (caps, pin, code) in [
        (vec!["fabricated-tag"], "provider", "unknown_capability"),
        (vec!["capture"], "provider", "no_matching_configuration"),
        (
            vec!["image_gen", "capture"],
            "provider",
            "no_matching_configuration",
        ),
        (
            vec!["image_gen"],
            "another-host",
            "no_matching_configuration",
        ),
    ] {
        assert_eq!(
            selection_code(&submit(&mut store, &caps, pin).unwrap_err()),
            code
        );
    }
    publish(&mut store, false)?;
    assert_eq!(
        selection_code(&submit(&mut store, &["image_gen"], "provider").unwrap_err()),
        "disabled_capability"
    );
    for table in [
        "issues",
        "tasks",
        "issue_group_bindings",
        "router_dispatches",
        "router_chat_feedback",
    ] {
        assert_eq!(
            store
                .db
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                    .get::<_, u32>(0))?,
            0
        );
    }
    publish(&mut store, true)?;
    let Some(IssueDetail::Dispatched(accepted)) = submit(&mut store, &["image_gen"], "provider")?
    else {
        panic!("expected new Task")
    };
    assert_eq!(accepted.status, "awaiting_assignment");
    publish(&mut store, false)?;
    let Some(IssueDetail::Dispatched(replay)) = submit(&mut store, &["image_gen"], "provider")?
    else {
        panic!("expected original Task")
    };
    assert_eq!(accepted.task_id, replay.task_id);
    assert_eq!(
        store
            .db
            .query_row("SELECT count(*) FROM tasks", [], |r| r.get::<_, u32>(0))?,
        1
    );
    profile.available_for_assignment = 1;
    announce(&mut store, profile.clone(), 2)?;
    store.schedule_assignments(&mut 0)?;
    let sent = beat(&mut store, profile.clone(), 2, vec![])?.assignments;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].task_id, accepted.task_id);
    beat(
        &mut store,
        profile,
        2,
        vec![protocol::ClaimReceipt {
            assignment_id: sent[0].placement.assignment_id.clone(),
            decision: ClaimDecision::Accepted,
        }],
    )?;
    std::fs::remove_file(path)?;
    Ok(())
}

#[test]
fn correct_old_unsent_dispatch_keeps_issue_task_and_original_receipt() -> Result<()> {
    let mut store = fixture(Path::new(":memory:"))?;
    let mut profile = runner("owner-host", 4, 0);
    announce(&mut store, profile.clone(), 2)?;
    let old = vec!["device-testing".to_owned()];
    let mut tasks = Vec::new();
    for number in 328..=331 {
        let mut scope = work();
        scope.title = format!("fixture {number}");
        scope.objective = "Perform the original physical-device verification".into();
        scope.repo_ids = vec!["repo".into()];
        scope.required_capabilities = old.clone();
        // Materialize the historical dispatch with the pre-validation insertion path.
        let IssueDetail::Recorded(record) =
            dispatch(&mut store, &number.to_string(), &scope, true)?
        else {
            unreachable!()
        };
        let task = protocol::new_id();
        let mut request =
            crate::store::DispatchRequest::parse(json!(scope).as_object().unwrap().clone())?;
        request.category = Some("implementation".into());
        super::super::work::start_first_task(&store.db, &record.issue_id, &request, &task)?;
        store.db.execute(
            "UPDATE router_dispatches SET recorded=0 WHERE issue_id=?",
            [&record.issue_id],
        )?;
        let call = ToolCall {
            thread_id: "thread".into(),
            turn_id: "turn".into(),
            call_id: format!("correct-{number}"),
            tool: "tend_correct_dispatch_capabilities".into(),
            namespace: None,
            arguments: json!({}),
        };
        let correct = |s: &mut Store, caps: &[String]| {
            s.correct_dispatch_capabilities("attempt", &call, &record.issue_id, &task, &old, caps)
        };
        assert_eq!(
            selection_code(&correct(&mut store, &["typo".into()]).unwrap_err()),
            "unknown_capability"
        );
        assert_eq!(
            store.db.query_row(
                "SELECT required_capabilities FROM tasks WHERE id=?",
                [&task],
                |r| r.get::<_, String>(0)
            )?,
            json!(old).to_string()
        );
        let fixed = correct(&mut store, &[])?;
        assert_eq!(fixed["task_id"], task);
        assert_eq!(correct(&mut store, &[])?, fixed);
        let IssueDetail::Dispatched(replay) =
            dispatch(&mut store, &number.to_string(), &scope, false)?
        else {
            unreachable!()
        };
        assert_eq!(replay.work.required_capabilities, old);
        assert_eq!(replay.operation_id, record.operation_id);
        tasks.push((record.issue_id, task));
    }
    profile.available_for_assignment = 4;
    announce(&mut store, profile.clone(), 2)?;
    store.schedule_assignments(&mut 0)?;
    let assignments = beat(&mut store, profile.clone(), 2, vec![])?.assignments;
    assert_eq!(assignments.len(), 4);
    for a in &assignments {
        assert!(tasks.contains(&(a.issue_id.clone(), a.task_id.clone())));
        assert!(a.work.required_capabilities.is_empty());
        assert_eq!(a.work.repo_ids, ["repo"]);
        assert_eq!(
            a.work.objective,
            "Perform the original physical-device verification"
        );
    }
    beat(
        &mut store,
        profile,
        2,
        assignments
            .into_iter()
            .map(|a| protocol::ClaimReceipt {
                assignment_id: a.placement.assignment_id,
                decision: ClaimDecision::Accepted,
            })
            .collect(),
    )?;
    assert_eq!(
        store.db.query_row(
            "SELECT count(*) FROM runner_assignments WHERE state='accepted'",
            [],
            |r| r.get::<_, u32>(0)
        )?,
        4
    );
    assert_eq!(
        store.db.query_row(
            "SELECT count(*) FROM dispatch_capability_corrections",
            [],
            |r| r.get::<_, u32>(0)
        )?,
        4
    );
    Ok(())
}

#[test]
fn correcting_and_issuing_a_reservation_serialize() -> Result<()> {
    let path = std::env::temp_dir().join(protocol::new_id());
    let mut store = fixture(&path)?;
    let profile = runner("one", 1, 1);
    announce(&mut store, profile.clone(), 2)?;
    let root = top_level(&mut store, "race", &work())?;
    let mut issuer = Store::open(&path)?;
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let start = barrier.clone();
    let sync = std::thread::spawn(move || {
        start.wait();
        beat(&mut issuer, profile, 2, vec![])
    });
    barrier.wait();
    let call = ToolCall {
        thread_id: "thread".into(),
        turn_id: "turn".into(),
        call_id: "race-fix".into(),
        tool: "tend_correct_dispatch_capabilities".into(),
        namespace: None,
        arguments: json!({}),
    };
    let fixed = store.correct_dispatch_capabilities(
        "attempt",
        &call,
        &root.issue_id,
        &root.task_id,
        &[],
        &["image_gen".into()],
    )?;
    let sent = sync.join().unwrap()?.assignments;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].task_id, root.task_id);
    if fixed.get("error").is_some() {
        assert_eq!(fixed["code"], "dispatch_not_correctable");
        assert!(sent[0].work.required_capabilities.is_empty());
    } else {
        assert_eq!(sent[0].work.required_capabilities, ["image_gen"]);
    }
    let conflict = ToolCall {
        call_id: "after-issue".into(),
        ..call
    };
    assert_eq!(
        store
            .correct_dispatch_capabilities(
                "attempt",
                &conflict,
                &root.issue_id,
                &root.task_id,
                &sent[0].work.required_capabilities,
                &[]
            )?
            .get("code"),
        Some(&json!("dispatch_not_correctable"))
    );
    assert_eq!(
        store.db.query_row(
            "SELECT count(*) FROM runner_assignments WHERE state!='revoked'",
            [],
            |r| r.get::<_, u32>(0)
        )?,
        1
    );
    drop(store);
    std::fs::remove_file(path)?;
    Ok(())
}

#[test]
fn model_requirements_survive_no_match_restart_busy_hosts_and_redelivery() -> Result<()> {
    let directory = std::env::temp_dir().join(protocol::new_id());
    std::fs::create_dir(&directory)?;
    let path = directory.join("server.sqlite");
    let mut store = fixture(&path)?;
    let mut profile = runner("host-runner", 3, 3);
    profile.dynamic_categories = true;
    profile.task_model_requirements = true;
    let mut requested = work();
    requested.requirements =
        serde_json::from_value(json!({"model":"shared","reasoning_effort":"deep"}))?;
    requested.agent = Some(AgentPin {
        id: "ark".into(),
        runner_id: None,
    });
    let mut native = profile.agents[1].clone();
    native.model = Some("shared".into());
    native.native_model = Some(protocol::NativeModel {
        model: "shared".into(),
        supported_efforts: vec!["deep".into()],
    });
    profile.agents = vec![native.clone()];
    announce(&mut store, profile.clone(), 2)?;
    let reject = |store: &mut Store| -> Result<()> {
        let error =
            dispatch_category(store, "new", &requested, false, Some("implementation")).unwrap_err();
        assert_eq!(selection_code(&error), "no_matching_configuration");
        assert!(error.to_string().contains("deep"));
        Ok(())
    };
    reject(&mut store)?;
    let mut ark = native.clone();
    ark.id = "ark".into();
    ark.app_server = Some("ark".into());
    ark.native_model.as_mut().unwrap().supported_efforts = vec!["low".into()];
    profile.agents.push(ark);
    announce(&mut store, profile.clone(), 2)?;
    reject(&mut store)?;
    profile.agents[1].native_model = native.native_model;
    profile.available_for_assignment = 0;
    announce(&mut store, profile.clone(), 2)?;
    let IssueDetail::Dispatched(pending) =
        dispatch_category(&mut store, "new", &requested, false, Some("implementation"))?
    else {
        panic!()
    };
    drop(store);
    let mut store = Store::initialize(&path)?;
    store.schedule_assignments(&mut 0)?;
    assert!(placement(&store, &pending.task_id)?.is_none());
    let Some(IssueDetail::Dispatched(queued)) = store.issue(&pending.issue_id)? else {
        panic!()
    };
    assert!(queued.assignment_reason.unwrap().contains("slot"));
    profile.available_for_assignment = 3;
    announce(&mut store, profile.clone(), 2)?;
    store.schedule_assignments(&mut 0)?;
    let issued = beat(&mut store, profile.clone(), 2, vec![])?.assignments;
    assert_eq!(issued.len(), 1);
    let contract = &issued[0];
    assert_eq!(contract.work.requirements, requested.requirements);
    assert_eq!(contract.placement.agent, profile.agents[1]);
    assert_eq!(
        contract
            .placement
            .execution_agent()
            .reasoning_effort
            .as_deref(),
        Some("deep")
    );
    drop(store);
    let mut store = Store::initialize(&path)?;
    profile.agents.clear();
    assert_eq!(beat(&mut store, profile, 2, vec![])?.assignments, issued);
    drop(store);
    std::fs::remove_dir_all(directory)?;
    Ok(())
}

mod recursive;
