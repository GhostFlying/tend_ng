use crate::router::{DispatchHandler, router_tools};
use crate::store::{Store, direct_issues::Admission};
use anyhow::Result;
use codex_app::{ToolCall, TurnHandler};
use rusqlite::params;
use serde_json::{Value, json};
use std::path::Path;

fn turn<'a>(store: &'a mut Store, chat: &str, message: &'a str) -> Result<DispatchHandler<'a>> {
    let db = store.fixture_db();
    let seq: i64 = db.query_row(
        "INSERT INTO chat_messages(id,chat_id,text) VALUES(?1,?2,?1) RETURNING seq",
        [message, chat],
        |r| r.get(0),
    )?;
    let input: i64 = db.query_row(
        "INSERT INTO router_inputs(message_seq,chat_id) VALUES(?,?) RETURNING seq",
        params![seq, chat],
        |r| r.get(0),
    )?;
    db.execute("INSERT INTO router_attempts(seq,number,id,thread_id,turn_id) VALUES(?,1,?,'thread','turn')",
        params![input,message])?;
    Ok(DispatchHandler {
        store,
        attempt_id: message,
        handoff_background: false,
        feishu_forward: false,
        startup_failure: false,
        board_source: None,
        feishu_reader: None,
        history: Default::default(),
        selected_todo: None,
        dispatcher_name: None,
        repo_descriptions: Path::new("."),
    })
}

fn call(tool: &str, arguments: Value) -> ToolCall {
    ToolCall {
        thread_id: "thread".into(),
        turn_id: "turn".into(),
        call_id: protocol::new_id(),
        tool: tool.into(),
        namespace: None,
        arguments,
    }
}

fn run(h: &mut DispatchHandler<'_>, tool: &str, args: Value) -> Result<Value> {
    let output = h.tool(call(tool, args))?;
    assert!(output.success, "{tool}: {}", output.body);
    Ok(output.body)
}

fn direct(store: &mut Store) -> Result<protocol::CreateIssueReceipt> {
    let input = serde_json::from_value(json!({"operation_id":"board-create","prompt":"Direct",
        "category":"implementation","record_only":true}))?;
    let Admission::Created(issue) = store.create_issue(input)? else {
        panic!("direct admission")
    };
    Ok(issue)
}

#[test]
fn dedicated_topic_creation_preserves_an_external_binding() -> Result<()> {
    let mut store = Store::test_fixture(Path::new(":memory:"))?;
    let issue = direct(&mut store)?.issue_id;
    store.configure_main_channels(&[("telegram", "fixture".into())])?;
    store.configure_telegram_forum(Some(("fixture", -100123)))?;
    store.fixture_db().execute(
        "INSERT INTO telegram_issue_topics(issue_id,channel,chat_id,thread,dedicated,stopped,create_state)
         VALUES(?,'fixture',-100456,17,0,1,'confirmed')",
        [&issue],
    )?;
    let tool = "tend_manage_telegram_topic";
    assert!(
        !router_tools("main")
            .iter()
            .any(|entry| entry["name"] == "tend_telegram_topic")
    );
    let mut h = turn(&mut store, "main", "Create a dedicated Telegram topic")?;
    let status = run(&mut h, tool, json!({"issue_id":issue,"action":"status"}))?;
    assert_eq!(status["state"], "stopped");
    assert_eq!(status["dedicated"], false);
    assert!(status.get("operation_id").is_none());
    let denied = h.tool(call(
        tool,
        json!({"issue_id":issue,"action":"create_dedicated"}),
    ))?;
    assert!(!denied.success);
    assert_eq!(denied.body["state"], status["state"]);
    assert_eq!(denied.body["chat_id"], status["chat_id"]);
    assert_eq!(
        denied.body["message_thread_id"],
        status["message_thread_id"]
    );
    assert_eq!(h.store.issue_telegram_topic(&issue)?, Some(status));
    assert_eq!(
        h.store.fixture_db().query_row(
            "SELECT count(*) FROM telegram_topic_operations",
            [],
            |row| row.get::<_, u32>(0),
        )?,
        0
    );

    let mut h = turn(&mut store, "main", "Resume Telegram sync for this Issue")?;
    let resumed = run(&mut h, tool, json!({"issue_id":issue,"action":"create"}))?;
    assert_eq!(resumed["state"], "active");
    assert_eq!(resumed["dedicated"], false);
    assert_eq!(resumed["message_thread_id"], 17);
    Ok(())
}

#[test]
fn read_and_stop_a_linked_feishu_review_room() -> Result<()> {
    let mut store = Store::test_fixture(Path::new(":memory:"))?;
    let issue = direct(&mut store)?.issue_id;
    let url = "https://code.byted.org/lynx/template-assembler/merge_requests/42";
    let link = protocol::LinkPull {
        operation_id: "link-mr".into(),
        url: url.into(),
    };
    store.link_pull(&issue, &link, &protocol::PullRef::parse(url).unwrap(), None)?;
    store.observe_review_groups(url, Ok(&["oc_first".into(), "oc_second".into()].into()))?;

    let mut h = turn(&mut store, "main", "Stop the first review room")?;
    let read = run(&mut h, "tend_read_issue", json!({"issue_id":issue}))?;
    let group = &read["feishu_group"];
    assert_eq!(*group, h.store.issue_group_view(&issue)?);
    assert_eq!(group["state"], "unbound");
    let first = &group["review_groups"][0];
    assert_eq!(first["mr_url"], url);
    assert_eq!(first["chat_id"], "oc_first");
    let stopped = run(
        &mut h,
        "tend_manage_feishu_group",
        json!({"issue_id":issue,"action":"stop","chat_id":first["chat_id"]}),
    )?;
    assert_eq!(stopped["binding_id"], first["binding_id"]);
    let groups = &h.store.issue_group_view(&issue)?["review_groups"];
    assert_eq!(groups[0]["state"], "stopped");
    assert_eq!(groups[1]["state"], "pending");
    Ok(())
}

#[test]
fn interrupted_legacy_admissions_replay_only_for_the_same_input() -> Result<()> {
    use crate::store::control::ResultState::Found;

    fn retry(h: &mut DispatchHandler<'_>, next: &'static str) -> Result<()> {
        h.store.fixture_db().execute(
            "INSERT INTO router_attempts(seq,number,id,thread_id,turn_id)
            SELECT seq,number+1,?2,thread_id,'turn' FROM router_attempts WHERE id=?1",
            [h.attempt_id, next],
        )?;
        h.attempt_id = next;
        Ok(())
    }

    let mut store = Store::test_fixture(Path::new(":memory:"))?;
    store.register_full_fixture_runner("implementation")?;
    let mut h = turn(&mut store, "main", "record")?;
    let issue = run(
        &mut h,
        "tend_record_issue",
        json!({"title":"Upgrade","objective":"Run","category":"implementation"}),
    )?;
    let id = issue["issue_id"].as_str().unwrap();
    let target = json!({"issue_id":id});
    let mut h = turn(&mut store, "main", "start")?;
    let Found(original) =
        h.store
            .start_issue(id, Some("main"), Some("start:call"), &Default::default())?
    else {
        panic!("legacy start")
    };
    assert!(matches!(
        h.store.return_to_backlog(id, None, "user-park")?,
        Found(_)
    ));
    retry(&mut h, "retry-start")?;
    assert!(
        !h.tool(call(
            "tend_start_issue",
            json!({"issue_id":id,"model":"another"})
        ))?
        .success
    );
    assert_eq!(run(&mut h, "tend_start_issue", target.clone())?, original);
    assert!(
        h.store
            .fixture_db()
            .prepare("SELECT 1 FROM issue_parks WHERE issue_id=?")?
            .exists([id])?
    );

    let mut h = turn(&mut store, "main", "resume")?;
    let resumed = run(&mut h, "tend_start_issue", target.clone())?;
    assert_ne!(resumed["task_id"], original["task_id"]);
    let mut h = turn(&mut store, "main", "park")?;
    let Found(park) = h.store.return_to_backlog(id, Some("main"), "park:call")? else {
        panic!("legacy park")
    };
    assert!(matches!(
        h.store
            .start_issue(id, None, Some("user-start"), &Default::default())?,
        Found(_)
    ));
    retry(&mut h, "retry-park")?;
    assert_eq!(run(&mut h, "tend_backlog_issue", target)?, park);
    assert!(
        !h.store
            .fixture_db()
            .prepare("SELECT 1 FROM issue_parks WHERE issue_id=?")?
            .exists([id])?
    );
    Ok(())
}

#[test]
fn manage_main_and_direct_issues_by_number_and_uuid() -> Result<()> {
    let mut store = Store::test_fixture(Path::new(":memory:"))?;
    store.configure_issue_groups(true)?;
    store.configure_main_channels(&[("telegram", "fixture".into())])?;
    store.configure_telegram_forum(Some(("fixture", -100123)))?;
    store.register_full_fixture_runner("implementation")?;
    let board = direct(&mut store)?;
    let mut h = turn(&mut store, "main", "Manage both Issues")?;
    let choices = run(
        &mut h,
        "tend_agent_candidates",
        json!({"category":"implementation"}),
    )?;
    let mut candidate = choices["candidates"][0].clone();
    assert_eq!(candidate["host_id"], "host");
    assert_eq!(candidate["runner_id"], "fixture-full-implementation");
    candidate.as_object_mut().unwrap().remove("host_id");
    assert!(
        serde_json::from_value::<protocol::AgentCandidate>(candidate)?
            .host_id
            .is_empty()
    );
    let recorded = run(
        &mut h,
        "tend_record_issue",
        json!({"title":"From Chat","objective":"Work","category":"implementation"}),
    )?;
    let cards = run(&mut h, "tend_list_issues", json!({}))?;
    assert_eq!(cards["issues"].as_array().unwrap().len(), 2);
    assert_eq!(
        run(&mut h, "tend_list_issues", json!({"before":"v1.0.end"}))?["issues"],
        json!([])
    );
    assert!(
        !h.tool(call("tend_list_issues", json!({"before":"invalid"})))?
            .success
    );
    for (id, number, origin) in [
        (
            board.issue_id.as_str(),
            board.short_number,
            format!("issue-origin-{}", board.issue_id),
        ),
        (
            recorded["issue_id"].as_str().unwrap(),
            recorded["short_number"].as_i64().unwrap(),
            "main".into(),
        ),
    ] {
        assert!(
            cards["issues"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["id"] == id)
        );
        // A native retry can replace the call ID and spell the same Issue differently.
        let invoke = |h: &mut DispatchHandler<'_>, tool: &str, mut args: Value| -> Result<Value> {
            args["issue_id"] = json!(format!("#{number}"));
            let first = run(h, tool, args.clone())?;
            args["issue_id"] = json!(id);
            assert_eq!(first, run(h, tool, args)?, "{tool} replay");
            Ok(first)
        };
        let start = invoke(&mut h, "tend_start_issue", json!({}))?;
        assert_eq!(start["chat_id"], origin);
        let relay = invoke(&mut h, "tend_relay_issue_message", json!({}))?;
        assert_eq!(relay["source_message_id"], "Manage both Issues");
        assert_eq!(relay["text"], "Manage both Issues");
        assert_eq!(relay["issue_id"], id);
        let rename = invoke(&mut h, "tend_rename_issue", json!({"title":" Corrected "}))?;
        assert!(protocol::valid_id(rename["operation_id"].as_str().unwrap()));
        assert_eq!(rename["new_title"], "Corrected");
        assert_eq!(
            rename,
            run(
                &mut h,
                "tend_rename_issue",
                json!({"issue_id":number.to_string(),"title":"Corrected"})
            )?
        );

        let group = "tend_manage_feishu_group";
        let topic = "tend_manage_telegram_topic";
        assert_eq!(
            invoke(&mut h, group, json!({"action":"create"}))?["state"],
            "pending"
        );
        assert_eq!(
            invoke(&mut h, group, json!({"action":"stop"}))?["state"],
            "stopped"
        );
        let room = format!("oc_{number}");
        let binding = invoke(&mut h, group, json!({"action":"bind","chat_id":room}))?;
        assert_eq!(binding["chat_id"], room);
        assert_eq!(
            invoke(&mut h, topic, json!({"action":"create"}))?["state"],
            "pending"
        );
        invoke(
            &mut h,
            protocol::SCHEDULE_TOOL,
            json!({"action":"create","schedule_id":"review",
            "objective":"Review work","timezone":"UTC","rule":"daily","notify":"exceptions"}),
        )?;
        let view = invoke(&mut h, "tend_read_issue", json!({}))?;
        assert_eq!(view["title"], "Corrected");
        assert_eq!(view["feishu_group"]["binding_id"], binding["binding_id"]);
        assert_eq!(view["telegram_topic"]["chat_id"], -100123);
        assert_eq!(view["schedules"][0]["id"], "review");
        assert_eq!(
            invoke(&mut h, group, json!({"action":"stop","chat_id":room}))?["state"],
            "stopped"
        );
        assert_eq!(
            invoke(&mut h, topic, json!({"action":"stop"}))?["state"],
            "stopped"
        );
        assert_eq!(
            invoke(&mut h, "tend_backlog_issue", json!({}))?["state"],
            "backlog"
        );
        assert_eq!(h.store.fixture_db().query_row(
            "SELECT count(*) FROM issue_admission_operations WHERE issue_id=? AND actor='router'",
            [id], |row| row.get::<_, u32>(0))?, 2);
        assert_eq!(
            invoke(&mut h, "tend_read_issue", json!({}))?["issue_state"],
            "open"
        );
        // Model the existing workspace ownership after its work has stopped.
        h.store.fixture_db().execute(
            "INSERT INTO handoff_roots VALUES(?,'fixture-full-implementation')",
            [id],
        )?;
        assert!(
            !h.tool(call("tend_reclaim_workspace", json!({"issue_id":id})))?
                .success
        );
        let transition = "tend_set_issue_state";
        invoke(
            &mut h,
            transition,
            json!({"state":"cancelled","reason":"Superseded"}),
        )?;
        assert_eq!(
            invoke(&mut h, "tend_read_issue", json!({}))?["issue_state"],
            "cancelled"
        );
        let reclaim = invoke(&mut h, "tend_reclaim_workspace", json!({}))?;
        assert_eq!(
            h.store
                .workspace_reclaim(reclaim["operation_id"].as_str().unwrap())?
                .unwrap()["state"],
            "pending"
        );
        invoke(
            &mut h,
            transition,
            json!({"state":"open","reason":"Resume"}),
        )?;
        assert_eq!(
            invoke(&mut h, "tend_read_issue", json!({}))?["issue_state"],
            "open"
        );
        // Replaying the earlier cancellation after reopening must not cancel again.
        invoke(
            &mut h,
            transition,
            json!({"state":"cancelled","reason":"Superseded"}),
        )?;
        assert_eq!(
            invoke(&mut h, "tend_read_issue", json!({}))?["issue_state"],
            "open"
        );
    }
    Ok(())
}

#[test]
fn management_rejects_foreign_archived_and_indirect_inputs() -> Result<()> {
    let mut store = Store::test_fixture(Path::new(":memory:"))?;
    store.register_full_fixture_runner("implementation")?;
    let issue = direct(&mut store)?.issue_id;
    let commands = [
        ("tend_start_issue", json!({})),
        ("tend_backlog_issue", json!({})),
        ("tend_relay_issue_message", json!({})),
        (
            "tend_set_issue_state",
            json!({"state":"cancelled","reason":"Superseded"}),
        ),
        ("tend_rename_issue", json!({"title":"Different"})),
        ("tend_manage_feishu_group", json!({"action":"stop"})),
        ("tend_manage_telegram_topic", json!({"action":"stop"})),
        ("tend_reclaim_workspace", json!({})),
    ];
    let main = router_tools("main");
    let archived = router_tools("archived");
    for (tool, _) in &commands[3..] {
        assert!(main.iter().any(|t| t["name"] == *tool));
        assert!(!archived.iter().any(|t| t["name"] == *tool));
    }
    for mode in [
        "archived",
        "event",
        "handoff",
        "selected",
        "legacy",
        "todo",
        "completed",
        "wrong-turn",
    ] {
        let chat = if mode == "archived" { mode } else { "main" };
        let mut h = turn(&mut store, chat, mode)?;
        let db = h.store.fixture_db();
        match mode {
            "archived" => {
                let own = run(&mut h, "tend_record_issue", json!({"title":"Archived","objective":"Work","category":"implementation"}))?;
                let own_id = json!({"issue_id":own["issue_id"]});
                let board = run(&mut h, "tend_list_issues", json!({}))?;
                assert_eq!(board["issues"].as_array().unwrap().len(), 1);
                assert_eq!(board["issues"][0]["id"], own["issue_id"]);
                for tool in ["tend_read_issue", "tend_start_issue", "tend_relay_issue_message", "tend_backlog_issue"] {
                    run(&mut h, tool, own_id.clone())?;
                }
                assert!(!h.tool(call("tend_read_issue", json!({"issue_id":issue})))?.success);
            }
            "handoff" => h.handoff_background = true,
            "selected" => h.selected_todo = Some(&Value::Null),
            "event" => db.execute_batch("INSERT INTO external_route_batches(id,chat_id,due_at) VALUES('event','main',0);
                UPDATE router_inputs SET external_batch='event' WHERE seq=(SELECT seq FROM router_attempts WHERE id='event')")?,
            "legacy" => { db.execute("INSERT INTO legacy_chat_handoffs VALUES(?,1)", [mode])?; }
            "todo" => { db.execute("INSERT INTO feishu_todo_deliveries VALUES('owner','room','item',1,'todo','work',?,'{}')", [mode])?; }
            "completed" => { db.execute("UPDATE router_inputs SET outcome='completed' WHERE seq=(SELECT seq FROM router_attempts WHERE id=?)", [mode])?; }
            _ => (),
        }
        for (tool, args) in &commands {
            let mut args = args.clone();
            args["issue_id"] = json!(issue);
            let mut input = call(tool, args);
            if mode == "wrong-turn" {
                input.turn_id = "other".into();
            }
            assert!(!h.tool(input)?.success, "{mode} could call {tool}");
        }
    }
    assert!(
        store
            .fixture_db()
            .prepare("SELECT 1 FROM issues WHERE id=? AND title='Direct' AND state='open'")?
            .exists([issue])?
    );
    Ok(())
}
