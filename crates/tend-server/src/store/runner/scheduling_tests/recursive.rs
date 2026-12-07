use super::*;
use crate::store::{attention, control::ResultState, coordination, issue_chat, reclaim};
use protocol::{IssueInput, IssueInputCause, WorkOperation};
use serde_json::Value;

fn assigned_contract(store: &Store, task: &str) -> Result<TaskAssignment> {
    let raw: String = store.db.query_row(
        "SELECT a.contract FROM runner_assignments a
        JOIN tasks t ON t.current_assignment=a.id WHERE t.id=?",
        [task],
        |r| r.get(0),
    )?;
    Ok(serde_json::from_str(&raw)?)
}

fn claim(store: &mut Store, task: &str) -> Result<TaskAssignment> {
    // The synthetic Runner stays connected throughout the scenario.
    store
        .db
        .execute("UPDATE runners SET last_seen=unixepoch()", [])?;
    assign_task(&store.db, task)?;
    let contract = assigned_contract(store, task)?;
    store.db.execute(
        "UPDATE runner_assignments SET state='accepted' WHERE id=?",
        [&contract.placement.assignment_id],
    )?;
    store
        .db
        .execute("UPDATE tasks SET status='running' WHERE id=?", [task])?;
    store.db.execute(
        "INSERT INTO task_runs(id,assignment_id,task_id,observation)
        VALUES (?1,?2,?1,json_object('event_id',?1,'assignment_id',?2,'task_id',?1,'run_id',?1,
               'turn_id','turn','thread_id',?1,'phase',json_object('state','started')))",
        params![task, contract.placement.assignment_id],
    )?;
    Ok(contract)
}

fn operate(
    store: &Store,
    profile: &RunnerProfile,
    source: &TaskAssignment,
    id: &str,
    action: Value,
) -> Result<()> {
    let operation = WorkOperation {
        operation_id: id.into(),
        assignment_id: source.placement.assignment_id.clone(),
        run_id: source.task_id.clone(),
        action: serde_json::from_value(action)?,
        admission: None,
    };
    assert!(coordination::apply(
        &store.db,
        profile,
        &operation,
        &Default::default()
    )?);
    Ok(())
}

fn delegation(target: &str, isolated: bool) -> Value {
    json!({"kind":"delegate","issue_id":target,"task_id":target,"category":"implementation",
           "isolated_workspace":isolated,"work":work()})
}

fn root() -> Result<(Store, RunnerProfile, TaskAssignment)> {
    root_in(fixture(Path::new(":memory:"))?)
}

fn root_in(mut store: Store) -> Result<(Store, RunnerProfile, TaskAssignment)> {
    let mut profile = runner("tree-runner", 8, 8);
    profile.recursive_issue_trees = true;
    announce(&mut store, profile.clone(), 2)?;
    let root = top_level(&mut store, "root", &work())?;
    let root = claim(&mut store, &root.task_id)?;
    Ok((store, profile, root))
}

#[test]
fn recursive_delegation_bounds_work_and_keeps_bound_review_in_leaf_workspace() -> Result<()> {
    let (mut store, runner, root) = root()?;
    let mut parent = root;
    let root_id = parent.issue_id.clone();
    for (depth, id, isolated) in [
        (1, "child", true),
        (2, "grandchild", false),
        (3, "leaf", true),
    ] {
        operate(
            &store,
            &runner,
            &parent,
            &format!("delegate-{id}"),
            delegation(id, isolated),
        )?;
        let child = claim(&mut store, id)?;
        assert_eq!(child.parent_issue_id.as_ref(), Some(&parent.issue_id));
        assert_eq!(child.root_issue_id.as_ref(), Some(&root_id));
        assert_eq!(child.depth, Some(depth));
        assert_eq!(
            child.workspace_key(),
            Some(if isolated { id } else { root_id.as_str() })
        );
        parent = child;
    }
    let blocked = operate(
        &store,
        &runner,
        &parent,
        "too-deep",
        delegation("extra", false),
    )
    .unwrap_err();
    assert_eq!(blocked.to_string(), protocol::DELEGATION_DEPTH_ERROR);
    assert!(
        !store
            .db
            .prepare("SELECT 1 FROM issues WHERE id='extra'")?
            .exists([])?
    );
    operate(
        &store,
        &runner,
        &parent,
        "original",
        json!({"kind":"submit_artifact","name":"leaf.txt","bytes":4}),
    )?;
    operate(
        &store,
        &runner,
        &parent,
        "review-request",
        json!({"kind":"request_review","issue_id":"review",
        "task_id":"review","candidate":"artifact:original","scope":"Confirm leaf result","work":work()}),
    )?;
    let review = claim(&mut store, "review")?;
    assert_eq!(review.parent_issue_id.as_deref(), Some("leaf"));
    assert_eq!(review.depth, Some(protocol::MAX_ISSUE_DEPTH + 1));
    assert_eq!(review.workspace_path(), parent.workspace_path());
    assert_eq!(review.review.unwrap().author_task_id, parent.task_id);
    Ok(())
}

fn input(store: &Store, id: &str, recipient: &str) -> Result<IssueInput> {
    let raw: String = store.db.query_row(
        "SELECT payload FROM issue_inputs WHERE id=? AND task_id=?",
        params![id, recipient],
        |r| r.get(0),
    )?;
    Ok(serde_json::from_str(&raw)?)
}

#[test]
fn attention_and_message_routes_preserve_the_origin_across_two_hops() -> Result<()> {
    let (mut store, profile, root) = root()?;
    operate(
        &store,
        &profile,
        &root,
        "delegate-child",
        delegation("child", false),
    )?;
    let child = claim(&mut store, "child")?;
    operate(
        &store,
        &profile,
        &child,
        "delegate-grand",
        delegation("grand", false),
    )?;
    let grand = claim(&mut store, "grand")?;
    store.db.execute(
        "INSERT INTO issue_messages(id,issue_id,kind,author,text) VALUES
        ('supplement',?,'user','user','Keep the original wording')",
        [&root.issue_id],
    )?;
    for (actor, target, original, forwarded) in [
        (&root, "child", "supplement", "first"),
        (&child, "grand", "first", "second"),
    ] {
        operate(
            &store,
            &profile,
            actor,
            forwarded,
            json!({"kind":"forward_issue_message","child_issue_id":target,"message_id":original}),
        )?;
    }
    let mut message = issue_chat::message(&store.db, "second")?;
    issue_chat::project_message_source(&store.db, &mut message)?;
    assert_eq!(message.issue_id, grand.issue_id);
    assert_eq!(message.forwarded_from.as_deref(), Some("first"));
    assert_eq!(
        message.owner_source.unwrap().message_id.as_deref(),
        Some("supplement")
    );
    let ask = json!({"kind":"ask_attention","request":{"question":"Continue?"}});
    for id in ["local", "up"] {
        operate(&store, &profile, &grand, id, ask.clone())?;
        let request = input(&store, id, "child")?;
        assert_eq!(request.child_issue_id, grand.issue_id);
        assert!(
            matches!(request.cause,IssueInputCause::AttentionRequested { attention_id,.. } if attention_id==id)
        );
    }
    operate(
        &store,
        &profile,
        &child,
        "local-answer",
        json!({"kind":"answer_child_attention","attention_id":"local","answer":"Proceed"}),
    )?;
    assert!(
        matches!(input(&store,"local-answer","grand")?.cause,IssueInputCause::AttentionAnswered { answer,user_message_id:None,.. } if answer=="Proceed")
    );
    let inherited =
        crate::store::handoff::owner_routing_refs(&store.db, "child", "replacement")?.unwrap();
    assert_eq!(inherited.attentions, ["up"]);
    assert_eq!(inherited.children, ["grand"]);
    assert_eq!(inherited.messages, ["first"]);
    let escalate = json!({"kind":"escalate_attention","attention_id":"up"});
    operate(&store, &profile, &root, "premature", escalate.clone())?;
    operate(&store, &profile, &child, "to-root", escalate.clone())?;
    let escalated = input(&store, "to-root", &root.task_id)?;
    assert_eq!(escalated.child_issue_id, child.issue_id);
    let routing: (u32, u32) = store.db.query_row(
        "SELECT count(DISTINCT entry_seq),count(DISTINCT source_issue)
         FROM issue_delivery_inputs WHERE input_id IN ('up','to-root') AND original_issue='grand'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert_eq!(routing, (1, 2));
    assert!(
        matches!(escalated.cause,IssueInputCause::AttentionRequested { attention_id,.. } if attention_id=="up")
    );
    assert!(
        !store
            .db
            .prepare("SELECT 1 FROM router_inputs WHERE attention_id IS NOT NULL")?
            .exists([])?
    );
    operate(&store, &profile, &root, "to-router", escalate)?;
    attention::insert_question(&store.db, "up", "main", "source", "Continue?")?;
    store.db.execute_batch("INSERT INTO chat_messages(id,chat_id,text) VALUES('owner-answer','main','Proceed as agreed');
        INSERT INTO router_inputs(chat_id,message_seq) SELECT chat_id,seq FROM chat_messages WHERE id='owner-answer';
        INSERT INTO router_attempts(seq,number,id,thread_id,turn_id) VALUES(last_insert_rowid(),1,'reply','thread','turn');")?;
    let call = ToolCall {
        thread_id: "thread".into(),
        turn_id: "turn".into(),
        call_id: "answer".into(),
        namespace: None,
        tool: "tend_answer_attention".into(),
        arguments: json!({}),
    };
    assert!(
        store
            .answer_attention("reply", &call, "up", "Proceed")?
            .is_some()
    );
    let id: String = store.db.query_row(
        "SELECT answer_input_id FROM attentions WHERE id='up' AND pending_parent_issue_id IS NULL",
        [],
        |r| r.get(0),
    )?;
    let mut answer = input(&store, &id, &grand.task_id)?;
    attention::project_owner_answer(&store.db, &mut answer)?;
    assert!(
        matches!(answer.cause,IssueInputCause::AttentionAnswered {user_source:Some(source),user_text:Some(text),..}
        if source.message_id.as_deref()==Some("owner-answer") && text=="Proceed as agreed")
    );
    operate(
        &store,
        &profile,
        &root,
        "cancel-tree",
        json!({"kind":"set_issue_state","state":"cancelled","reason":"Stop this tree"}),
    )?;
    let stops: u32 = store.db.query_row(
        "SELECT count(*) FROM task_controls WHERE task_id IN ('child','grand') AND state='pending'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(stops, 2);
    Ok(())
}

#[test]
fn handoff_shared_wait_and_reclaim_use_the_full_tree() -> Result<()> {
    let (mut store, predecessor, root) = root()?;
    let mut successor = runner("successor", 8, 8);
    successor.recursive_issue_trees = true;
    announce(&mut store, successor.clone(), 2)?;
    store.db.execute(
        "INSERT INTO handoff_roots VALUES (?,?)",
        params![root.issue_id, successor.runner_id],
    )?;
    child(
        &store,
        &root.issue_id,
        "parent",
        "implementation",
        &predecessor.runner_id,
    )?;
    child(
        &store,
        "parent",
        "shared",
        "implementation",
        &predecessor.runner_id,
    )?;
    child(
        &store,
        "parent",
        "isolated",
        "implementation",
        &predecessor.runner_id,
    )?;
    store.db.execute(
        "UPDATE tasks SET workspace_key='isolated' WHERE id='isolated'",
        [],
    )?;
    store.db.execute(
        "UPDATE tasks SET status='waiting' WHERE id=?",
        [&root.task_id],
    )?;
    store.db.execute("UPDATE task_runs SET observation=json_object('phase',json_object('waiting_for_external',1)) WHERE task_id=?",[&root.task_id])?;
    assign_task(&store.db, "shared")?;
    assert!(placement(&store, "shared")?.is_none());
    let isolated = claim(&mut store, "isolated")?;
    assert_eq!(isolated.workspace_key(), Some("isolated"));
    assert_eq!(isolated.placement.runner_id, successor.runner_id);
    finish(&store, &root.task_id)?;
    let shared = claim(&mut store, "shared")?;
    assert_eq!(shared.workspace_key(), Some(root.issue_id.as_str()));
    assert_eq!(shared.placement.runner_id, successor.runner_id);
    store.db.execute("UPDATE issues SET state='closed'", [])?;
    store.db.execute(
        "UPDATE tasks SET status='completed' WHERE id!='isolated'",
        [],
    )?;
    assert!(matches!(
        store.reclaim_workspace(&root.issue_id, "reclaim")?,
        ResultState::Conflict
    ));
    finish(&store, "isolated")?;
    assert!(matches!(
        store.reclaim_workspace(&root.issue_id, "reclaim")?,
        ResultState::Found(_)
    ));
    let jobs = reclaim::pending(&store.db, &successor.runner_id)?;
    assert_eq!(jobs[0].keys, [root.issue_id, "isolated".into()]);
    Ok(())
}

#[test]
fn task_local_handoff_keeps_the_workspace_until_the_wait_stops() -> Result<()> {
    let store = fixture(Path::new(":memory:"))?;
    // Keep both Runner heartbeats fresh independently of test wall time.
    store.set_test_now(1_000)?;
    let (mut store, predecessor, root) = root_in(store)?;
    let successor = runner("local-successor", 8, 8);
    announce(&mut store, successor.clone(), 2)?;
    store.db.execute(
        "UPDATE tasks SET status='awaiting_assignment',current_assignment=NULL,pinned_runner_id=?2,
            requested_agent=json_object('reassignment','origin'),
            handoff=json_object('phase','waiting_external','operations',json_array()) WHERE id=?1",
        params![root.task_id, successor.runner_id],
    )?;
    // The handoff itself carries the wait across the unclaimed interval.
    store.db.execute(
        "UPDATE task_runs SET observation=json_set(observation,'$.phase',
            json_object('state','stopped','outcome','completed')) WHERE task_id=?",
        [&root.task_id],
    )?;
    for (id, runner) in [
        ("shared-old", &predecessor.runner_id),
        ("shared-local", &successor.runner_id),
        ("isolated-old", &predecessor.runner_id),
    ] {
        child(&store, &root.issue_id, id, "implementation", runner)?;
    }
    store.db.execute(
        "UPDATE tasks SET workspace_key='isolated-old' WHERE id='isolated-old'",
        [],
    )?;
    for task in ["shared-old", "shared-local"] {
        assign_task(&store.db, task)?;
        assert!(placement(&store, task)?.is_none());
    }
    assign_task(&store.db, "isolated-old")?;
    assert_eq!(
        placement(&store, "isolated-old")?,
        Some(predecessor.runner_id.clone())
    );

    assign_task(&store.db, &root.task_id)?;
    assert_eq!(
        placement(&store, &root.task_id)?,
        Some(successor.runner_id.clone())
    );
    store.db.execute(
        "UPDATE runner_assignments SET state='accepted'
            WHERE id=(SELECT current_assignment FROM tasks WHERE id=?)",
        [&root.task_id],
    )?;
    store.db.execute(
        "UPDATE tasks SET status='waiting' WHERE id=?",
        [&root.task_id],
    )?;
    assign_task(&store.db, "shared-local")?;
    assert_eq!(
        placement(&store, "shared-local")?,
        Some(successor.runner_id.clone())
    );
    assign_task(&store.db, "shared-old")?;
    assert!(placement(&store, "shared-old")?.is_none());

    finish(&store, "shared-local")?;
    finish(&store, &root.task_id)?;
    assign_task(&store.db, "shared-old")?;
    assert_eq!(
        placement(&store, "shared-old")?,
        Some(predecessor.runner_id)
    );
    assert!(
        !store
            .db
            .prepare("SELECT 1 FROM handoff_roots")?
            .exists([])?
    );
    Ok(())
}

#[test]
fn child_report_waits_for_every_original_and_replays_once() -> Result<()> {
    let (mut store, profile, root) = root()?;
    operate(
        &store,
        &profile,
        &root,
        "delegate-child",
        delegation("child", false),
    )?;
    let child = claim(&mut store, "child")?;
    for id in ["alpha", "beta"] {
        operate(
            &store,
            &profile,
            &child,
            id,
            json!({"kind":"submit_artifact","name":id,"bytes":4}),
        )?;
    }
    let report =
        json!({"kind":"report_issue","summary":"Two originals","artifact_ids":["beta","alpha"]});
    operate(&store, &profile, &child, "report", report.clone())?;
    let file = |id: &str| protocol::Artifact {
        id: id.into(),
        name: id.into(),
        bytes: 4,
        available: true,
    };
    store.finish_artifact(file("alpha"))?;
    assert!(
        !store
            .db
            .prepare("SELECT 1 FROM issue_inputs WHERE id='report'")?
            .exists([])?
    );
    store.finish_artifact(file("beta"))?;
    store.finish_artifact(file("beta"))?;
    operate(&store, &profile, &child, "report", report)?;
    let received = input(&store, "report", &root.task_id)?;
    assert_eq!(received.child_task_id, child.task_id);
    assert_eq!(received.summary, "Two originals");
    let receipt = store
        .db
        .prepare(
            "SELECT 1 FROM issue_delivery_inputs i
        JOIN issue_delivery_entries e ON e.seq=i.entry_seq
        WHERE i.input_id='report' AND i.source_issue='child' AND i.target_issue=?
          AND e.kind='activity' AND e.source_key=json_array('report','report')",
        )?
        .exists([&root.issue_id])?;
    assert!(receipt);
    assert_eq!(
        received.cause,
        IssueInputCause::ChildReport {
            artifacts: vec![file("beta"), file("alpha")]
        }
    );
    assert!(
        !store
            .db
            .prepare("SELECT 1 FROM router_inputs WHERE report_id='report'")?
            .exists([])?
    );
    operate(
        &store,
        &profile,
        &root,
        "submit-root",
        json!({"kind":"submit_artifact","name":"root.md","bytes":4}),
    )?;
    store.finish_artifact(file("submit-root"))?;
    let mut successor = runner("replacement", 8, 8);
    successor.recursive_issue_trees = true;
    announce(&mut store, successor.clone(), 2)?;
    store.db.execute(
        "INSERT INTO handoff_roots VALUES (?,?)",
        params![root.issue_id, successor.runner_id],
    )?;
    store.db.execute(
        "UPDATE tasks SET status='awaiting_assignment', current_assignment=NULL,
        handoff=json_object('phase','waiting','operations',json_array()) WHERE id=?",
        [&root.task_id],
    )?;
    let task = &root.task_id;
    assign_task(&store.db, task)?;
    let resumed = assigned_contract(&store, task)?;
    assert_eq!(resumed.placement.runner_id, successor.runner_id);
    let refs = resumed.inherited_owner_refs.unwrap();
    assert_eq!(refs.children, ["child"]);
    let files: std::collections::BTreeSet<_> = refs.artifacts.iter().map(String::as_str).collect();
    assert_eq!(
        files,
        std::collections::BTreeSet::from(["alpha", "beta", "submit-root"])
    );
    let tx = store.db.transaction()?;
    let op = WorkOperation {
        operation_id: "out-of-subtree".into(),
        assignment_id: child.placement.assignment_id,
        run_id: child.task_id,
        action: serde_json::from_value(json!({"kind":"report_issue","summary":"Parent file",
            "artifact_ids":["submit-root"]}))?,
        admission: None,
    };
    let err = coordination::apply(&tx, &profile, &op, &Default::default()).unwrap_err();
    assert_eq!(
        err.to_string(),
        "Report file does not belong to the Issue tree"
    );
    tx.rollback()?;
    assert!(
        !store
            .db
            .prepare("SELECT 1 FROM issue_reports WHERE id='out-of-subtree'")?
            .exists([])?
    );
    Ok(())
}

fn run_stopped(store: &Store, task: &TaskAssignment, outcome: &str, waiting: bool) -> Result<()> {
    let receipt = serde_json::from_value(json!({
        "event_id": format!("stop-{}", task.task_id), "run_id":task.task_id, "task_id":task.task_id,
        "assignment_id":task.placement.assignment_id, "thread_id":task.task_id, "turn_id":"turn",
        "phase":{"state":"stopped","outcome":outcome,"waiting_for_children":waiting}
    }))?;
    assert!(crate::store::run::apply(
        &store.db,
        &task.placement.runner_id,
        &receipt
    )?);
    Ok(())
}

fn acknowledge_stop(store: &Store, task: &TaskAssignment) -> Result<()> {
    let id = store.db.query_row(
        "SELECT id FROM task_controls WHERE task_id=? AND state='pending'
        AND action->>'kind'='stop'",
        [&task.task_id],
        |r| r.get(0),
    )?;
    assert!(crate::store::control::acknowledge(
        &store.db,
        &task.placement.runner_id,
        &protocol::ControlAck {
            event_id: protocol::new_id(),
            id,
            assignment_id: task.placement.assignment_id.clone(),
            state: protocol::ControlState::Stopped
        }
    )?);
    Ok(())
}

#[test]
fn legacy_review_keeps_root_handoff_group_and_decision_route() -> Result<()> {
    let mut store = fixture(Path::new(":memory:"))?;
    let legacy = runner("legacy", 8, 8);
    announce(&mut store, legacy.clone(), 2)?;
    let dispatch = top_level(&mut store, "topic", &work())?;
    let root = claim(&mut store, &dispatch.task_id)?;
    operate(
        &store,
        &legacy,
        &root,
        "delegate",
        delegation("author", true),
    )?;
    let author = claim(&mut store, "author")?;
    operate(
        &store,
        &legacy,
        &author,
        "original",
        json!({"kind":"submit_artifact","name":"guide","bytes":4}),
    )?;
    operate(
        &store,
        &legacy,
        &author,
        "bind",
        json!({"kind":"request_review","issue_id":"review",
        "task_id":"review","candidate":"artifact:original","scope":"Check the guide","work":work()}),
    )?;
    let review = claim(&mut store, "review")?;
    assert_eq!(review.parent_issue_id.as_ref(), Some(&root.issue_id));
    assert_eq!(review.depth, Some(1));
    assert_eq!(review.workspace_path(), author.workspace_path());
    assert_eq!(
        review.review.as_ref().unwrap().author_task_id,
        author.task_id
    );
    operate(
        &store,
        &legacy,
        &review,
        "question",
        json!({"kind":"ask_attention","request":{"question":"Which rule?"}}),
    )?;
    assert!(matches!(
        input(&store, "question", &root.task_id)?.cause,
        IssueInputCause::AttentionRequested { .. }
    ));
    operate(
        &store,
        &legacy,
        &root,
        "escalate",
        json!({"kind":"escalate_attention","attention_id":"question"}),
    )?;
    assert!(
        store
            .db
            .prepare("SELECT 1 FROM router_inputs WHERE attention_id='question'")?
            .exists([])?
    );
    Ok(())
}

#[test]
fn standalone_task_stop_preserves_delegations_synced_before_and_after_stop() -> Result<()> {
    let (mut store, profile, parent) = root()?;
    let sync_delegate =
        |store: &Store, child| operate(store, &profile, &parent, child, delegation(child, true));
    sync_delegate(&store, "before-stop")?;
    assert!(matches!(
        store.new_control("stop-parent", &parent.task_id, &protocol::ControlAction::Stop)?,
        ResultState::Found(control) if control.state == "pending"
    ));
    sync_delegate(&store, "pending-stop")?;
    run_stopped(&store, &parent, "cancelled", false)?;
    acknowledge_stop(&store, &parent)?;
    sync_delegate(&store, "confirmed-stop")?;

    assert!(
        !store
            .db
            .prepare("SELECT 1 FROM issues WHERE state!='open'")?
            .exists([])?
    );
    for child in ["before-stop", "pending-stop", "confirmed-stop"] {
        let assignment = claim(&mut store, child)?;
        assert_eq!(assignment.parent_issue_id.as_ref(), Some(&parent.issue_id));
        run_stopped(&store, &assignment, "completed", false)?;
    }
    Ok(())
}

#[test]
fn cancellation_settles_late_delegation_and_stop_receipts_without_restarting_children() -> Result<()>
{
    let (mut store, profile, root) = root()?;
    operate(
        &store,
        &profile,
        &root,
        "delegate-mid",
        delegation("mid", true),
    )?;
    let mid = claim(&mut store, "mid")?;
    operate(
        &store,
        &profile,
        &mid,
        "delegate-leaf",
        delegation("leaf", true),
    )?;
    let leaf = claim(&mut store, "leaf")?;
    operate(
        &store,
        &profile,
        &root,
        "cancel",
        json!({"kind":"set_issue_state","state":"cancelled","reason":"Stop tree"}),
    )?;
    let late = delegation("buffered", true);
    operate(&store, &profile, &mid, "offline", late.clone())?;
    operate(&store, &profile, &mid, "offline", late)?;
    assert!(store.db.prepare("SELECT 1 FROM tasks t JOIN issues i ON i.id=t.issue_id
        WHERE t.id='buffered' AND t.status='cancelled' AND t.current_assignment IS NULL
        AND i.state='cancelled' AND NOT EXISTS(SELECT 1 FROM runner_assignments WHERE task_id=t.id)")?.exists([])?);
    for child in [&mid, &leaf] {
        run_stopped(&store, child, "cancelled", false)?;
        acknowledge_stop(&store, child)?;
    }
    assert!(matches!(
        input(&store, "stop-leaf", "mid")?.cause,
        IssueInputCause::TaskStopped {
            outcome: protocol::RunOutcome::Cancelled,
            ..
        }
    ));
    assert!(
        !store
            .db
            .prepare("SELECT 1 FROM tasks WHERE previous_task_id='mid'")?
            .exists([])?
    );

    // N-1 may report its stopped Owner as still waiting. A real Stop completes the local assignment.
    run_stopped(&store, &root, "completed", true)?;
    acknowledge_stop(&store, &root)?;
    assert!(matches!(
        store.reclaim_workspace(&root.issue_id, "reclaim")?,
        ResultState::Found(_)
    ));
    Ok(())
}

#[test]
fn reopening_moves_ordinary_inputs_but_keeps_answers_on_the_requesting_task() -> Result<()> {
    let (mut store, profile, root) = root()?;
    operate(
        &store,
        &profile,
        &root,
        "delegate-mid",
        delegation("mid", true),
    )?;
    let mid = claim(&mut store, "mid")?;
    operate(
        &store,
        &profile,
        &mid,
        "delegate-leaf",
        delegation("leaf", true),
    )?;
    let leaf = claim(&mut store, "leaf")?;
    operate(
        &store,
        &profile,
        &leaf,
        "question",
        json!({"kind":"ask_attention","request":{"question":"Apply the change?"}}),
    )?;
    operate(
        &store,
        &profile,
        &mid,
        "escalate",
        json!({"kind":"escalate_attention","attention_id":"question"}),
    )?;
    operate(
        &store,
        &profile,
        &root,
        "decision",
        json!({"kind":"answer_child_attention","attention_id":"question","answer":"Apply it"}),
    )?;
    let transition = |state: &str| protocol::IssueTransition {
        state: state.into(),
        operation_id: state.into(),
        reason: "Change of plan".into(),
    };
    store.transition_issue("leaf", &transition("cancelled"))?;
    run_stopped(&store, &leaf, "cancelled", false)?;
    acknowledge_stop(&store, &leaf)?;
    store.transition_issue("leaf", &transition("open"))?;
    assert!(
        store
            .post_issue_message(
                "leaf",
                &serde_json::from_value(json!({
        "operation_id":"follow-up","text":"Summarize the stopped work"}))?
            )?
            .is_some()
    );
    let successor = coordination::latest_task(&store.db, "leaf")?.unwrap();
    assert_ne!(successor, leaf.task_id);
    assert!(matches!(
        input(&store, "decision", &leaf.task_id)?.cause,
        IssueInputCause::AttentionAnswered { .. }
    ));
    assert!(
        store
            .db
            .prepare(
                "SELECT 1 FROM issue_inputs WHERE task_id=? AND payload->>'kind'='issue_message'"
            )?
            .exists([successor])?
    );
    Ok(())
}
