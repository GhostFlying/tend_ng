use super::*;
use crate::store::feishu_usage::tests::TempDir;

fn ms(date: &str) -> i64 {
    DateTime::parse_from_rfc3339(date)
        .unwrap()
        .timestamp_millis()
}
fn create(name: &str, rule: &str) -> ScheduleChange {
    ScheduleChange::Create {
        schedule_id: name.into(),
        objective: "Summarize CI in this Issue".into(),
        timezone: "Asia/Shanghai".into(),
        rule: rule.into(),
        notify: ScheduleNotify::Exceptions,
        group_notify: false,
    }
}
fn seed(store: &Store) -> Result<()> {
    store.register_full_fixture_runner("implementation")?;
    store.register_full_fixture_runner("investigation")?;
    store.db.execute_batch(r#"INSERT INTO chat_messages(id,chat_id,text) VALUES ('source','main','Weekday CI');
    INSERT INTO router_inputs(seq,chat_id,message_seq) VALUES (1,'main',1);
    INSERT INTO router_attempts(seq,number,id,thread_id,turn_id) VALUES (1,1,'attempt','thread','turn');
    INSERT INTO issues(id,source_seq,title,objective) VALUES('ci',1,'Weekday CI','Keep the issue open');
    INSERT INTO router_dispatches(operation_id,issue_id,attempt_id,call_id,request,recorded) VALUES
    ('record','ci','attempt','call','{"title":"Long-lived CI","objective":"Keep the issue open","category":"implementation"}',1);"#)?;
    Ok(())
}
fn count(db: &Connection, table: &str) -> i64 {
    db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

#[test]
fn only_verified_main_chat_can_switch_notifications_for_unfinished_occurrences() -> Result<()> {
    let mut s = Store::test_fixture(std::path::Path::new(":memory:"))?;
    seed(&s)?;
    let start = ms("2026-12-04T07:00:00Z");
    let mut digest = create("digest", "daily");
    if let ScheduleChange::Create {
        notify,
        group_notify,
        ..
    } = &mut digest
    {
        *notify = ScheduleNotify::Each;
        *group_notify = true;
    }
    manage(&s.db, "ci", "router", "source", "create", &digest, start)?;
    s.db.execute_batch(
        r#"INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
            VALUES('old','ci','implementation','completed','[]','[]'),
                  ('in-flight','ci','implementation','running','[]','[]'),
                  ('next','ci','implementation','schedule_queued','[]','[]');
           INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at)
            VALUES('lease','in-flight','fixture-full-implementation','{"placement":{"agent":{"id":"owner"}}}','accepted',0);
           INSERT INTO schedule_occurrences(schedule,planned_ms,manual,task_id,objective,state,notify,admitted,group_notify)
            VALUES(1,1,0,'old','Check','completed','each',1,1),
                  (1,2,0,'in-flight','Check','admitted','each',1,1),
                  (1,3,0,'next','Check','queued','each',0,1);"#,
    )?;
    let read = |store: &Store| -> Result<Vec<(String, bool)>> {
        Ok(store
            .db
            .prepare("SELECT notify,group_notify FROM schedule_occurrences ORDER BY seq")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    };
    let change = |notify| ScheduleChange::SetNotify {
        schedule_id: "digest".into(),
        notify,
    };
    let mut call = ToolCall {
        tool: protocol::SCHEDULE_TOOL.into(),
        namespace: None,
        thread_id: "thread".into(),
        turn_id: "wrong-turn".into(),
        call_id: "set".into(),
        arguments: json!({}),
    };
    let quiet = change(ScheduleNotify::Exceptions);
    assert!(s.router_schedule("attempt", &call, "ci", &quiet)?.is_none());
    owner(&s.db, "ci", "lease", "rejected", &quiet)?;
    assert_eq!(read(&s)?, vec![("each".into(), true); 3]);
    assert_eq!(
        s.db.query_row(
            "SELECT result->>'error' FROM schedule_operations WHERE id='rejected'",
            [],
            |r| r.get::<_, String>(0)
        )?,
        "Schedule notification mode changes require the deployer's direct main Chat request"
    );
    call.turn_id = "turn".into();
    assert_eq!(
        s.router_schedule("attempt", &call, "ci", &quiet)?.unwrap()["updated"],
        1
    );
    assert_eq!(s.schedules(Some("ci"))?[0]["notify"], "exceptions");
    assert_eq!(
        read(&s)?,
        ["each", "exceptions", "exceptions"].map(|mode| (mode.into(), true))
    );
    assert_eq!(
        s.router_schedule("attempt", &call, "ci", &change(ScheduleNotify::Each))?
            .unwrap()["updated"],
        1
    );
    assert_eq!(s.schedules(Some("ci"))?[0]["notify"], "each");
    assert_eq!(read(&s)?, vec![("each".into(), true); 3]);
    Ok(())
}

#[test]
fn catchup_restart_overlap_fifo_and_terminal() -> Result<()> {
    let dir = TempDir::new()?;
    let path = dir.0.join("schedules.db");
    let mut s = Store::test_fixture(&path)?;
    seed(&s)?;
    let friday = ms("2026-12-04T09:00:00+08:00");
    let day = 86_400_000;
    let receipt = manage(
        &s.db,
        "ci",
        "router",
        "source",
        "create",
        &create("digest", "weekdays"),
        friday - day * 3,
    )?;
    assert!(receipt["error"].is_null());
    assert_eq!(count(&s.db, "tasks"), 0);
    s.release_schedules_at(friday + 1)?;
    let row = &s.schedule_history("ci", "digest", i64::MAX)?["items"][0];
    let first = row["task_id"].as_str().unwrap().to_owned();
    assert_eq!(row["planned_ms"], friday);
    assert_eq!(row["result"], "awaiting_assignment");
    drop(s);
    let mut s = Store::initialize(&path)?;
    s.release_schedules_at(friday + 1)?;
    assert_eq!(count(&s.db, "schedule_occurrences"), 1);
    s.release_schedules_at(friday + 3 * day)?;
    let history = s.schedule_history("ci", "digest", i64::MAX)?;
    assert_eq!(history["items"][0]["result"], "overlap");
    assert_eq!(count(&s.db, "tasks"), 1);
    let now = friday + 3 * day;
    manage(
        &s.db,
        "ci",
        "router",
        "source",
        "one",
        &create("check", "2026-12-07T10:00:00+08:00"),
        now,
    )?;
    s.release_schedules_at(now + 3_600_000)?;
    let queued = s.schedule_history("ci", "check", i64::MAX)?["items"][0]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(queued, first);
    assert_eq!(count(&s.db, "task_runs"), 0);
    manage(
        &s.db,
        "ci",
        "router",
        "source",
        "pause",
        &ScheduleChange::PauseAll {},
        now,
    )?;
    assert_eq!(s.schedules(Some("ci"))?[0]["next_ms"], Value::Null);
    s.db.execute("UPDATE tasks SET status='completed' WHERE id=?", [&first])?;
    s.release_schedules_at(now + day)?;
    assert_eq!(
        s.db.query_row(
            "SELECT previous_task_id FROM tasks WHERE id=?",
            [&queued],
            |r| r.get::<_, String>(0)
        )?,
        first
    );
    manage(
        &s.db,
        "ci",
        "router",
        "source",
        "resume",
        &ScheduleChange::ResumeAll {},
        now + day,
    )?;
    assert_eq!(s.schedules(Some("ci"))?[0]["next_ms"], now + 2 * day);
    s.db.execute("UPDATE issues SET state='closed' WHERE id='ci'", [])?;
    s.db.execute("UPDATE issues SET state='open' WHERE id='ci'", [])?;
    s.release_schedules_at(now + 8 * day)?;
    assert_eq!(count(&s.db, "schedule_occurrences"), 3);
    assert_eq!(count(&s.db, "router_inputs"), 1);
    assert_eq!(
        s.db.query_row(
            "SELECT state FROM issue_schedules WHERE name='digest'",
            [],
            |r| r.get::<_, String>(0)
        )?,
        "paused"
    );
    Ok(())
}

#[test]
fn direct_turn_authorization_and_idempotence() -> Result<()> {
    let mut s = Store::test_fixture(std::path::Path::new(":memory:"))?;
    seed(&s)?;
    let mut call = ToolCall {
        thread_id: "thread".into(),
        turn_id: "wrong".into(),
        call_id: "operation".into(),
        namespace: None,
        tool: protocol::SCHEDULE_TOOL.into(),
        arguments: json!({}),
    };
    let change = create("daily", "daily");
    assert!(
        s.router_schedule("attempt", &call, "ci", &change)?
            .is_none()
    );
    call.turn_id = "turn".into();
    let result = s.router_schedule("attempt", &call, "ci", &change)?;
    assert!(result.as_ref().unwrap()["error"].is_null());
    call.call_id = "retry".into();
    assert_eq!(s.router_schedule("attempt", &call, "ci", &change)?, result);
    let run = ScheduleChange::RunNow {
        schedule_id: "daily".into(),
    };
    s.router_schedule("attempt", &call, "ci", &run)?;
    s.router_schedule("attempt", &call, "ci", &run)?;
    assert_eq!(count(&s.db, "schedule_occurrences"), 1);
    s.db.execute("UPDATE router_inputs SET outcome='completed'", [])?;
    assert!(s.router_schedule("attempt", &call, "ci", &run)?.is_none());
    Ok(())
}

#[test]
fn occurrence_keeps_the_latest_explicit_pin_before_it_has_an_accepted_offer() -> Result<()> {
    let mut s = Store::test_fixture(std::path::Path::new(":memory:"))?;
    seed(&s)?;
    s.db.execute_batch(r#"
        INSERT INTO runners(id,host_id,profile,last_seen) VALUES('peer','host',
          '{"runner_id":"peer","host_id":"host","repos":[],"agents":[{"id":"next","category":"implementation","revision":"one"}],"slot_limit":1,"running_slots":0,"available_for_assignment":1,"direct_issue_owners":true}',unixepoch());
        INSERT INTO handoff_roots VALUES ('ci','fixture-full-implementation');
        INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities,workspace_key) VALUES
          ('prior','ci','implementation','completed','[]','[]','ci');
        INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at) VALUES
          ('old','prior','fixture-full-implementation','{"placement":{"agent":{"id":"owner"}}}','accepted',0);
        INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities,workspace_key,
                          pinned_runner_id,pinned_agent_id,previous_task_id,requested_agent) VALUES
          ('switched','ci','implementation','cancelled','[]','[]','ci','peer','next','prior',
           '{"id":"next","reassignment":"prior"}');
    "#)?;
    let now = ms("2026-12-04T09:00:00+08:00");
    manage(
        &s.db,
        "ci",
        "router",
        "source",
        "create",
        &create("digest", "weekdays"),
        now - 1000,
    )?;
    s.release_schedules_at(now + 1)?;
    let assignment = s.db.query_row(
        "SELECT a.runner_id, a.contract->'$.placement.agent'->>'id' FROM runner_assignments a
           JOIN schedule_occurrences o ON o.task_id=a.task_id WHERE o.admitted=1",
        [],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
    )?;
    assert_eq!(assignment, ("peer".into(), "next".into()));
    Ok(())
}

#[test]
fn reschedule_and_notification_preferences_apply_to_future_occurrences() -> Result<()> {
    let mut s = Store::test_fixture(std::path::Path::new(":memory:"))?;
    seed(&s)?;
    s.db.execute(
        r#"UPDATE runners SET profile=json_set(profile,'$.task_model_requirements',json('true'),
           '$.agents[0].model','shared','$.agents[0].native_model',
           json('{"model":"shared","supported_efforts":["low"]}')) WHERE id='fixture-full-implementation'"#,
        [],
    )?;
    s.db.execute(
        "UPDATE router_dispatches SET request=json_set(request,'$.model','shared','$.reasoning_effort','low') WHERE issue_id='ci'",
        [],
    )?;
    let start = ms("2026-12-04T07:00:00Z");
    let mut each = create("each", "daily");
    if let ScheduleChange::Create { notify, .. } = &mut each {
        *notify = ScheduleNotify::Each;
    }
    manage(&s.db, "ci", "router", "source", "each", &each, start)?;
    manage(
        &s.db,
        "ci",
        "router",
        "source",
        "quiet",
        &create("quiet", "daily"),
        start,
    )?;
    for name in ["each", "quiet"] {
        let rule = ScheduleChange::Reschedule {
            schedule_id: name.into(),
            timezone: "UTC".into(),
            rule: "0 8 * * *".into(),
        };
        manage(
            &s.db,
            "ci",
            "router",
            "source",
            &format!("change-{name}"),
            &rule,
            start,
        )?;
    }
    let due = ms("2026-12-04T08:00:00Z");
    s.release_schedules_at(due)?;
    for name in ["each", "quiet"] {
        s.release_schedules_at(due)?;
        let row = &s.schedule_history("ci", name, i64::MAX)?["items"][0];
        assert_eq!(row["planned_ms"], due);
        assert_eq!(row["result"], "awaiting_assignment");
        let requirements: (Option<String>, Option<String>) = s.db.query_row(
            "SELECT requested_model, requested_effort FROM tasks WHERE id=?",
            [row["task_id"].as_str()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        // Both occurrences queued before first admission. Only the first starts the recorded work.
        let expected = if name == "each" {
            (Some("shared".to_owned()), Some("low".to_owned()))
        } else {
            (None, None)
        };
        assert_eq!(requirements, expected);
        s.db.execute(
            "UPDATE tasks SET status='completed' WHERE id=?",
            [row["task_id"].as_str()],
        )?;
    }
    let page = s.notifications("main", i64::MAX)?;
    let ids: Vec<_> = page
        .activities
        .iter()
        .filter(|a| a.current == "completed")
        .map(|a| a.task_id.as_deref())
        .collect();
    let expected = s.schedule_history("ci", "each", i64::MAX)?;
    assert_eq!(ids, [expected["items"][0]["task_id"].as_str()]);
    Ok(())
}

#[test]
fn first_admission_checks_live_catalogue_and_other_schedules_keep_advancing() -> Result<()> {
    let mut s = Store::test_fixture(std::path::Path::new(":memory:"))?;
    seed(&s)?;
    s.db.execute_batch(r#"
        INSERT INTO issues(id,source_seq,title,objective) VALUES('other',1,'Other','Open');
        INSERT INTO router_dispatches(operation_id,issue_id,attempt_id,call_id,request,recorded) VALUES
        ('other','other','attempt','other','{"title":"Other","objective":"Open","category":"investigation"}',1);
    "#)?;
    let start = ms("2026-12-04T08:59:59+08:00");
    for issue in ["ci", "other"] {
        manage(
            &s.db,
            issue,
            "router",
            "source",
            issue,
            &create("digest", "daily"),
            start,
        )?;
    }
    let mut catalogue = s.agent_categories()?;
    catalogue
        .iter_mut()
        .find(|c| c.id == "implementation")
        .unwrap()
        .enabled = false;
    s.db.execute(
        "INSERT OR REPLACE INTO agent_category_snapshot(singleton,catalogue) VALUES(1,?)",
        [serde_json::to_string(&catalogue)?],
    )?;
    s.release_schedules_at(start + 1000)?;
    let history = s.schedule_history("ci", "digest", i64::MAX)?;
    let failed = &history["items"][0];
    assert_eq!(failed["result"], "failed");
    assert!(failed["reason"].as_str().unwrap().contains("disabled"));
    assert_eq!(count(&s.db, "task_runs"), 0);
    assert_eq!(
        s.schedule_history("other", "digest", i64::MAX)?["items"][0]["result"],
        "awaiting_assignment"
    );
    assert!(s.db.query_row(
        "SELECT task_id IS NULL FROM router_dispatches WHERE issue_id='ci'",
        [],
        |r| r.get::<_, bool>(0)
    )?);
    s.db.execute("DELETE FROM agent_category_snapshot", [])?;
    s.db.execute("UPDATE router_dispatches SET request=json_set(request,'$.required_capabilities',json_array('legacy-label')) WHERE issue_id='ci'", [])?;
    s.release_schedules_at(start + 1000 + 86_400_000)?;
    let denied = s.schedule_history("ci", "digest", i64::MAX)?;
    assert_eq!(denied["items"][0]["result"], "failed");
    assert!(
        denied["items"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("legacy-label")
    );
    s.db.execute("UPDATE router_dispatches SET request=json_remove(request,'$.required_capabilities') WHERE issue_id='ci'", [])?;
    s.release_schedules_at(start + 1000 + 2 * 86_400_000)?;
    let history = s.schedule_history("ci", "digest", i64::MAX)?;
    assert_eq!(history["items"][0]["result"], "awaiting_assignment");
    assert_ne!(history["items"][0]["task_id"], failed["task_id"]);
    Ok(())
}

#[test]
fn schedule_cannot_start_a_candidate_bound_review() -> Result<()> {
    let s = Store::test_fixture(std::path::Path::new(":memory:"))?;
    seed(&s)?;
    s.db.execute_batch(r#"
        INSERT INTO issues(id,source_seq,title,objective,parent_issue_id)
            VALUES('review',1,'Review','Check the pinned candidate','ci');
        INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities) VALUES
            ('author','ci','implementation','running','[]','[]'),
            ('reviewer','review','review','completed','[]','[]');
        INSERT INTO runners(id,host_id,profile,last_seen) VALUES('runner','host','{}',0);
        INSERT INTO runner_operations(id,runner_id,operation) VALUES('op','runner','{}');
        INSERT INTO tend_reviews(request_id,author_issue_id,author_task_id,review_issue_id,review_task_id,candidate,scope)
            VALUES('op','ci','author','review','reviewer','candidate','scope');
    "#)?;
    let result = manage(
        &s.db,
        "review",
        "router",
        "source",
        "create",
        &create("round", "daily"),
        0,
    )?;
    assert!(
        result["error"]
            .as_str()
            .unwrap()
            .contains("bound Review Issue")
    );
    assert_eq!(count(&s.db, "issue_schedules"), 0);
    Ok(())
}

#[test]
fn ownership_moves_without_transferring_creator_or_prior_authority() -> Result<()> {
    let s = Store::test_fixture(std::path::Path::new(":memory:"))?;
    seed(&s)?;
    s.db.execute_batch(r#"INSERT INTO runners(id,host_id,profile,last_seen) VALUES('runner','host','{}',0);
      INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities) VALUES
        ('first','ci','implementation','completed','[]','[]'),('next','ci','implementation','accepted','[]','[]');
      INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at) VALUES
        ('old','first','runner','{"placement":{"agent":{"id":"old-owner"}}}','accepted',0),
        ('new','next','runner','{"placement":{"agent":{"id":"new-owner"}}}','issued',0);"#)?;
    owner(&s.db, "ci", "old", "create", &create("owned", "daily"))?;
    s.db.execute(
        "UPDATE runner_assignments SET state='accepted' WHERE id='new'",
        [],
    )?;
    owner(&s.db, "ci", "old", "late", &ScheduleChange::PauseAll {})?;
    assert!(
        s.db.query_row(
            "SELECT result->>'error' FROM schedule_operations WHERE id='late'",
            [],
            |r| r.get::<_, String>(0)
        )?
        .contains("current Issue Owner")
    );
    let definitions = s.schedules(Some("ci"))?;
    assert_eq!(definitions[0]["state"], "active");
    assert_eq!(definitions[0]["creator"], "old-owner");
    owner(&s.db, "ci", "new", "pause", &ScheduleChange::PauseAll {})?;
    assert_eq!(s.schedules(Some("ci"))?[0]["state"], "paused");
    Ok(())
}

#[test]
fn queued_task_becomes_ready_after_earlier_work_and_controls_settle() -> Result<()> {
    let mut s = Store::test_fixture(std::path::Path::new(":memory:"))?;
    seed(&s)?;
    s.db.execute_batch(
        "INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
        VALUES('owner','ci','implementation','waiting','[]','[]')",
    )?;
    manage(
        &s.db,
        "ci",
        "router",
        "source",
        "create",
        &create("once", "2026-12-04T09:00:00Z"),
        0,
    )?;
    let due = ms("2026-12-04T09:00:00Z");
    s.release_schedules_at(due)?;
    let stage =
        |s: &Store| -> Result<_> { Ok(s.issue_board(None, None, true)?.issues.remove(0).stage) };
    assert_eq!(stage(&s)?, protocol::BoardStage::Waiting);
    let tx = s.db.transaction()?;
    tx.execute_batch("INSERT INTO task_controls(id,task_id,action,state) VALUES('stop','owner','{\"kind\":\"stop\"}','pending');
        UPDATE tasks SET status='completed' WHERE id='owner'")?;
    board::commit(tx)?;
    s.release_schedules_at(due)?;
    assert_eq!(
        s.schedule_history("ci", "once", i64::MAX)?["items"][0]["result"],
        "queued"
    );
    assert_eq!(s.schedules(Some("ci"))?[0]["state"], "finished");
    assert_eq!(stage(&s)?, protocol::BoardStage::Backlog);
    let materialized = |s: &Store| {
        s.db.query_row("SELECT board_stage FROM issues WHERE id='ci'", [], |r| {
            r.get::<_, String>(0)
        })
    };
    assert_eq!(materialized(&s)?, "backlog");
    let tx = s.db.transaction()?;
    tx.execute(
        "UPDATE task_controls SET state='stopped' WHERE id='stop'",
        [],
    )?;
    board::commit(tx)?;
    assert_eq!(stage(&s)?, protocol::BoardStage::Todo);
    assert_eq!(materialized(&s)?, "todo");
    s.release_schedules_at(due)?;
    assert_eq!(
        s.schedule_history("ci", "once", i64::MAX)?["items"][0]["result"],
        "awaiting_assignment"
    );
    Ok(())
}

#[test]
fn feishu_preference_is_frozen_per_automatic_occurrence_and_independent_of_chat() -> Result<()> {
    let mut store = Store::test_fixture(std::path::Path::new(":memory:"))?;
    seed(&store)?;
    let start = ms("2026-12-04T08:59:59+08:00");
    let hour = 3_600_000;
    manage(
        &store.db,
        "ci",
        "router",
        "source",
        "create",
        &create("digest", "hourly"),
        start,
    )?;
    for (n, enabled) in [false, true, false].into_iter().enumerate() {
        let due = start + 1_000 + n as i64 * hour;
        if n != 0 {
            manage(
                &store.db,
                "ci",
                "router",
                "source",
                &format!("group-notify-{n}"),
                &ScheduleChange::SetGroupNotify {
                    schedule_id: "digest".into(),
                    group_notify: enabled,
                },
                due - 1,
            )?;
        }
        store.release_schedules_at(due)?;
        store.release_schedules_at(due)?;
        let history = store.schedule_history("ci", "digest", i64::MAX)?;
        let items = history["items"].as_array().unwrap();
        assert_eq!(items.len(), n + 1);
        assert_eq!(items[0]["manual"], false);
        assert_eq!(items[0]["planned_ms"], due);
        store.db.execute(
            "UPDATE tasks SET status='completed' WHERE id=?",
            [items[0]["task_id"].as_str().unwrap()],
        )?;
    }
    let mut stmt = store
        .db
        .prepare("SELECT group_notify,notify FROM schedule_occurrences ORDER BY seq")?;
    let snapshots = stmt
        .query_map([], |r| Ok((r.get::<_, bool>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        snapshots,
        [false, true, false].map(|enabled| (enabled, "exceptions".to_owned()))
    );
    assert!(
        !store
            .notifications("main", i64::MAX)?
            .activities
            .iter()
            .any(|a| a.current == "completed")
    );
    Ok(())
}
