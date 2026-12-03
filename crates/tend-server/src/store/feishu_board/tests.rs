use super::*;
use std::path::Path;

const OWNER: &str = "ou_test";
const CHAT: &str = "oc_test";
fn db() -> Result<Store> {
    let db = Store::test_fixture(Path::new(":memory:"))?;
    db.db
        .execute("UPDATE feishu_board_epoch SET cutover=100", [])?;
    db.db.execute(
        "INSERT INTO feishu_board_members(owner_identity,chat_id,member_count) VALUES(?1,?2,30)",
        params![OWNER, CHAT],
    )?;
    Ok(db)
}
fn message(id: &str, at: i64) -> FeishuEvidence {
    FeishuEvidence {
        id: id.to_string(),
        sender: "Test".to_string(),
        text: format!("message {id}"),
        created_at: at,
        updated_at: at,
        href: "https://example.invalid".into(),
        source: Default::default(),
    }
}
fn change(source: &FeishuEvidence, revision: i64) -> BoardItemChange {
    BoardItemChange {
        id: "app-capacity".into(),
        expected_revision: revision,
        title: "Increase capacity".into(),
        background: "Device pool".into(),
        progress: "Need bundle ID".into(),
        state: "mine".into(),
        todos: vec![BoardTodo {
            id: "bundle".into(),
            text: "Give package name".into(),
            assignee: "me".into(),
            owner_next_step: None,
            assignment_source: None,
            status: "open".into(),
        }],
        evidence_ids: vec![source.id.clone()],
    }
}

#[test]
fn board_wake_lifecycle_and_evidence_replay() -> Result<()> {
    let mut s = db()?;
    let observe = |s: &mut Store, m: &FeishuEvidence, mention, at| {
        s.board_observe(OWNER, CHAT, "test", m, mention, at)
    };
    let m0 = message("om_history", 80);
    let m1 = message("om_caps", 110);
    observe(&mut s, &m0, true, 130)?;
    assert!(s.board_claim(OWNER, 131)?.is_none());
    observe(&mut s, &m1, true, 130)?;
    observe(&mut s, &m1, true, 131)?;
    let run = s.board_claim(OWNER, 131)?.unwrap();
    assert_eq!(run.triggers, vec!["om_caps"]);
    assert_eq!(run.causes, vec!["mention"]);
    assert!(s.board_claim(OWNER, 132)?.is_none());
    s.board_session(&run, "thread1", Some("turn1"), "home")?;
    let m2 = message("om_more", 135);
    observe(&mut s, &m2, true, 136)?;
    assert!(s.board_claim(OWNER, 137)?.is_none());
    s.board_finish(&run, &[change(&m0, 0)], std::slice::from_ref(&m0))?;
    s.board_finish(&run, &[change(&m0, 0)], std::slice::from_ref(&m0))?;
    assert!(s.board_finish(&run, &[], &[]).is_err());
    let next = s.board_claim(OWNER, 139)?.unwrap();
    assert_eq!(next.task_id, run.task_id);
    assert_eq!(next.session.as_deref(), Some("thread1"));
    assert_ne!(next.id, run.id);
    assert!(
        s.board_finish(&next, &[change(&m2, 0)], std::slice::from_ref(&m2))
            .is_err()
    );
    s.board_read_receipt(
        &next,
        std::slice::from_ref(&m2.id),
        &["history page unavailable".into()],
    )?;
    s.board_fail(&next, "history page unavailable", 140)?;
    assert!(s.board_claim(OWNER, 439)?.is_none());
    let retry = s.board_claim(OWNER, 440)?.unwrap();
    assert_eq!(
        retry.previous_error.as_deref(),
        Some("history page unavailable")
    );
    assert_eq!(retry.triggers, next.triggers);
    assert_eq!(retry.from, next.from);
    s.board_finish(&retry, &[change(&m2, 1)], std::slice::from_ref(&m2))?;
    let item = s
        .board_item_history(OWNER, CHAT, "app-capacity", None, 10)?
        .unwrap();
    assert_eq!(item["history"].as_array().unwrap().len(), 2);
    assert_eq!(
        item["history"][1]["body"]["evidence"][0]["id"],
        "om_history"
    );
    assert!(
        s.board_item_history(OWNER, "oc_other", "app-capacity", None, 10)?
            .is_none()
    );
    assert!(
        s.board_item_history("ou_other", CHAT, "app-capacity", None, 10)?
            .is_none()
    );
    let detail = s.board_detail(false, OWNER, CHAT, None, 10)?.unwrap();
    assert_eq!(detail["mine_count"], 1);
    assert_eq!(detail["status"], "idle");
    assert_eq!(
        s.board_list(true, OWNER, None, 5)?["boards"][0]["chat_id"],
        CHAT
    );
    assert!(s.board_claim(OWNER, 450)?.is_none());
    Ok(())
}

#[test]
fn ordinary_fixed_window_acceleration_and_ignore_fence() -> Result<()> {
    let mut s = db()?;
    let m = message("om_first", 120);
    s.board_observe(OWNER, CHAT, "name", &m, true, 130)?;
    let first = s.board_claim(OWNER, 130)?.unwrap();
    s.board_finish(&first, &[change(&m, 0)], std::slice::from_ref(&m))?;
    assert_eq!(s.board_watches(OWNER)?[0].observe_from, 120);
    s.board_observe(OWNER, CHAT, "name", &message("om_a", 132), false, 135)?;
    s.board_observe(OWNER, CHAT, "name", &message("om_b", 200), false, 400)?;
    assert!(s.board_claim(OWNER, 434)?.is_none());
    let delayed = s.board_claim(OWNER, 435)?.unwrap();
    assert_eq!(delayed.triggers, vec!["om_a", "om_b"]);
    s.board_finish(&delayed, &[], &[])?;
    s.board_observe(OWNER, CHAT, "name", &message("om_c", 441), false, 445)?;
    s.board_observe(OWNER, CHAT, "renamed", &message("om_d", 450), true, 455)?;
    let expedited = s.board_claim(OWNER, 455)?.unwrap();
    assert_eq!(expedited.triggers, vec!["om_c", "om_d"]);
    s.board_recover(OWNER, 458)?;
    assert!(!s.board_current(&expedited)?);
    let recovered = s.board_claim(OWNER, 460)?.unwrap();
    assert_eq!(recovered.triggers, expedited.triggers);
    s.set_feishu_chat_ignored(OWNER, CHAT, true)?;
    assert!(!s.board_current(&recovered)?);
    assert!(s.board_finish(&recovered, &[], &[]).is_err());
    assert!(s.board_watches(OWNER)?.is_empty());
    s.set_feishu_chat_ignored(OWNER, CHAT, false)?;
    assert!(s.board_claim(OWNER, 600)?.is_none());
    assert_eq!(
        s.board_detail(false, OWNER, CHAT, None, 5)?.unwrap()["chat_name"],
        "renamed"
    );
    Ok(())
}

#[test]
fn cutover_preserves_rules_and_destination_owned_and_metering_tables() -> Result<()> {
    let dir = crate::store::feishu_usage::tests::TempDir::new()?;
    let path = dir.0.join("upgrade.db");
    let mut s = Store::initialize(&path)?;
    s.db.execute_batch(
        "PRAGMA user_version=86;
         DROP TABLE issue_input_steers;
         DROP TABLE cq_fact_keys;
         DROP TABLE cq_polls;
         DROP TABLE feishu_board_epoch;",
    )?;
    s.set_feishu_chat_ignored(OWNER, "oc_muted", true)?;
    s.db.execute(
        "INSERT INTO feishu_scan VALUES(?1,10,10,'idle',NULL)",
        [OWNER],
    )?;
    // A completed scan leaves a maintenance cursor referencing its checkpoint.
    s.db.execute(
        "INSERT INTO maintenance_scan_progress(owner,advanced_at,completed_through,completed_at)
         VALUES(?1,10,10,10)",
        [OWNER],
    )?;
    s.db.execute_batch(
        "INSERT INTO maintenance_cases(id,kind,subject,status,first_seen,last_seen,changed_at,revision,fault)
         VALUES('old-case','feishu_scan_stalled','source','recovered',1,8,10,2,'{}');
         INSERT INTO chat_messages(id,chat_id,text) VALUES('old-note','main','已恢复');
         INSERT INTO maintenance_notes VALUES('old-case',2,'main','old-note');",
    )?;
    s.db.execute(
        "INSERT INTO feishu_suggestions(id,owner,chat_id,first_at,last_at,updated_at,evidence)
        VALUES('legacy',?1,?2,10,10,10,'{}')",
        params![OWNER, CHAT],
    )?;
    s.db.execute("INSERT INTO discussions(chat_id,operation_id,creation,title,title_source) VALUES('kept','author','{}','Kept','manual')",[])?;
    s.db.execute(
        "INSERT INTO feishu_discussion_snapshots VALUES('kept','legacy',1,'{}')",
        [],
    )?;
    s.db.execute_batch("INSERT INTO token_agent_attempts(id,source,thread,turn) VALUES('legacy-run','feishu','thread','turn');
        INSERT INTO feishu_assessment_attempts(attempt,owner,suggestion_id,revision,started_at)
        VALUES('legacy-run','ou_test','legacy',1,10);")?;
    drop(s);
    let mut s = Store::initialize(&path)?;
    let cutoff = s.board_cutover()?;
    s.board_observe(
        OWNER,
        CHAT,
        "new",
        &message("om_new", cutoff),
        true,
        cutoff + 5,
    )?;
    drop(s);
    let mut s = Store::initialize(&path)?;
    assert_eq!(
        s.db.query_row(
            "SELECT COUNT(*) FROM feishu_assessment_attempts f JOIN token_agent_attempts a
        ON a.id=f.attempt WHERE a.id='legacy-run' AND a.turn='turn'",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        1
    );
    assert_eq!(cutoff, s.board_cutover()?);
    assert_eq!(s.feishu_checkpoint(OWNER)?, None);
    assert_eq!(
        s.db.query_row("SELECT COUNT(*) FROM maintenance_scan_progress", [], |r| {
            r.get::<_, i64>(0)
        })?,
        0
    );
    assert_eq!(
        s.db.query_row(
            "SELECT m.text FROM maintenance_cases c JOIN maintenance_notes n ON n.case_id=c.id
         JOIN chat_messages m ON m.id=n.message_id WHERE c.id='old-case' AND c.status='recovered'",
            [],
            |r| r.get::<_, String>(0)
        )?,
        "已恢复"
    );
    assert_eq!(
        s.db.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| r
            .get::<_, i64>(
            0
        ))?,
        0
    );
    assert!(s.feishu_chat_rule(OWNER, "oc_muted")?.blocked);
    assert_eq!(
        s.db.query_row("SELECT count(*) FROM feishu_suggestions", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    assert_eq!(
        s.db.query_row(
            "SELECT count(*) FROM feishu_discussion_snapshots",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        1
    );
    assert!(s.board_claim(OWNER, cutoff + 5)?.is_some());
    Ok(())
}

#[test]
fn busy_group_drains_fixed_window_in_bounded_runs_and_pages_by_owner_priority() -> Result<()> {
    let mut s = db()?;
    let src = message("om_first", 111);
    s.board_observe(OWNER, CHAT, "initial", &src, true, 120)?;
    let first = s.board_claim(OWNER, 120)?.unwrap();
    let mut closed = change(&src, 0);
    closed.state = "done".into();
    closed.todos[0].status = "done".into();
    let mut active = change(&src, 0);
    active.id = "z_active".into();
    s.board_finish(&first, &[closed, active], std::slice::from_ref(&src))?;
    let page = s.board_detail(false, OWNER, CHAT, None, 1)?.unwrap();
    assert_eq!(page["items"][0]["id"], "z_active");
    let next = s
        .board_detail(false, OWNER, CHAT, page["next_before"].as_str(), 1)?
        .unwrap();
    assert_eq!(next["items"][0]["id"], "app-capacity");
    assert!(next["next_before"].is_null());

    for i in 0..70 {
        let ordinary = message(&format!("om_{i}"), 140 + i);
        s.board_observe(OWNER, CHAT, "group", &ordinary, false, 150 + i)?;
    }
    s.board_scanned(OWNER, CHAT, 300)?;
    assert!(s.board_claim(OWNER, 449)?.is_none());
    let a = s.board_claim(OWNER, 450)?.unwrap();
    assert_eq!(a.triggers.len(), 64);
    s.board_finish(&a, &[], &[])?;
    let b = s.board_claim(OWNER, 450)?.unwrap();
    assert_eq!(b.triggers.len(), 6);
    assert!(b.from < 204);
    s.board_set_checkpoint(&b, Some("provider-cursor"))?;
    s.board_fail(&b, "read budget", 450)?;
    s.board_observe(OWNER, CHAT, "group", &message("om_later", 500), true, 550)?;
    let retry = s.board_claim(OWNER, 750)?.unwrap();
    assert_eq!(
        retry.previous_checkpoint.as_deref(),
        Some("provider-cursor")
    );
    assert_eq!(retry.triggers, b.triggers);
    s.board_finish(&retry, &[], &[])?;
    assert_eq!(
        s.board_claim(OWNER, 750)?.unwrap().triggers,
        vec!["om_later"]
    );
    Ok(())
}

#[test]
fn individual_tracking_survives_reassessment_and_releases_the_last_wake() -> Result<()> {
    let mut s = db()?;
    let ask = message("om_ask", 120);
    s.board_observe(OWNER, CHAT, "test", &ask, true, 130)?;
    let first = s.board_claim(OWNER, 131)?.unwrap();
    let mut item = change(&ask, 0);
    let wait = |id: &str| BoardTodo {
        id: id.into(),
        text: "Peer supplies the build".into(),
        assignee: "other".into(),
        owner_next_step: Some("Verify the build".into()),
        assignment_source: None,
        status: "open".into(),
    };
    item.todos.push(wait("build"));
    let mut peer = change(&ask, 0);
    peer.id = "separate".into();
    peer.state = "waiting".into();
    peer.todos[0].assignee = "other".into();
    s.board_finish(&first, &[item, peer], std::slice::from_ref(&ask))?;
    let ready = message("om_ready", 200);
    s.board_observe(OWNER, CHAT, "test", &ready, false, 201)?;
    let run = s.board_claim(OWNER, 501)?.unwrap();
    assert!(matches!(
        s.board_remove_todo(OWNER, CHAT, "app-capacity", "bundle", 1)?,
        super::super::discussion::Change::Ok(())
    ));
    assert!(!s.board_current(&run)?);
    assert!(s.board_finish(&run, &[], &[]).is_err());
    let run = s.board_claim(OWNER, 502)?.unwrap();
    let detail = s.board_detail(true, OWNER, CHAT, None, 10)?.unwrap();
    assert_eq!(detail["mine_count"], 0);
    assert_eq!(detail["waiting_count"], 1);
    assert_eq!(detail["items"][0]["todos"][0]["status"], "open");
    assert!(detail["items"][0]["todos"][0]["removed_at_ms"].is_number());

    let mut updated = change(&ready, 1);
    let mut review = wait("build");
    review.assignee = "me".into();
    review.owner_next_step = None;
    review.text = "Verify the delivered build".into();
    updated.todos.push(review);
    updated.todos.push(wait("recycled-old-assignment"));
    updated.evidence_ids.push(ask.id.clone());
    updated.todos[2].assignment_source = Some(ready.id.clone());
    let mut delegated = change(&ready, 1);
    delegated.id = "separate".into();
    delegated.todos[0].assignment_source = Some(ready.id.clone());
    s.board_finish(&run, &[updated, delegated], &[ready, ask.clone()])?;
    assert_eq!(
        s.board_detail(true, OWNER, CHAT, None, 10)?.unwrap()["mine_count"],
        2
    );
    s.board_ignore_item(OWNER, CHAT, "separate", 2, true)?;
    let detail = s.board_detail(true, OWNER, CHAT, None, 10)?.unwrap();
    assert_eq!(detail["mine_count"], 1);
    assert_eq!(detail["waiting_count"], 0);
    assert_eq!(detail["items"][0]["todos"][1]["tracking"], "mine");
    assert_eq!(detail["items"][0]["todos"][2]["tracking"], Value::Null);

    s.board_observe(OWNER, CHAT, "test", &message("om_running", 510), false, 511)?;
    let stale = s.board_claim(OWNER, 811)?.unwrap();
    s.board_observe(OWNER, CHAT, "test", &message("om_queued", 813), false, 814)?;
    s.board_remove_todo(OWNER, CHAT, "app-capacity", "build", 2)?;
    assert!(!s.board_current(&stale)?);
    assert!(s.board_finish(&stale, &[change(&ask, 2)], &[ask]).is_err());
    assert!(
        s.board_list(true, OWNER, None, 10)?["boards"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        s.board_list(false, OWNER, None, 10)?["boards"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    s.board_observe(OWNER, CHAT, "test", &message("om_silent", 900), false, 901)?;
    assert!(s.board_claim(OWNER, 1210)?.is_none());
    let now = crate::feishu::now() + 2;
    let fresh = message("om_new", now);
    s.board_observe(OWNER, CHAT, "test", &fresh, true, now)?;
    let new = s.board_claim(OWNER, now + 1)?.unwrap();
    let mut again = change(&fresh, 2);
    again.todos[0].assignment_source = Some(fresh.id.clone());
    again.todos.push(wait("build"));
    again.todos.push(wait("recycled-old-assignment"));
    s.board_finish(&new, &[again], &[fresh])?;
    let detail = s.board_detail(true, OWNER, CHAT, None, 10)?.unwrap();
    assert_eq!(detail["mine_count"], 1);
    assert_eq!(detail["waiting_count"], 0);
    assert!(detail["items"][0]["todos"][0]["removed_at_ms"].is_null());
    assert!(matches!(
        s.board_remove_todo(OWNER, CHAT, "app-capacity", "bundle", 3)?,
        super::super::discussion::Change::Ok(())
    ));
    let history = s
        .board_item_history(OWNER, CHAT, "app-capacity", None, 10)?
        .unwrap();
    assert_eq!(history["history"][0]["removed_todos"], json!(["bundle"]));
    assert_eq!(history["history"][2]["removed_todos"], json!(["bundle"]));
    assert!(s.board_watches(OWNER)?.is_empty());
    Ok(())
}

#[test]
fn legacy_other_only_and_timed_mute_are_independent_of_archiving() -> Result<()> {
    let mut s = db()?;
    let ts = 1_000;
    s.set_test_now(ts)?;
    let ask = message("om_legacy", ts - 4);
    s.board_observe(OWNER, CHAT, "test", &ask, true, ts - 3)?;
    let first = s.board_claim(OWNER, ts - 2)?.unwrap();
    let mut legacy = change(&ask, 0);
    legacy.state = "waiting".into();
    legacy.todos[0].assignee = "other".into();
    s.board_finish(&first, &[legacy], std::slice::from_ref(&ask))?;
    assert!(s.board_watches(OWNER)?.is_empty());
    assert_eq!(
        s.board_detail(true, OWNER, CHAT, None, 4)?.unwrap()["items"],
        json!([])
    );
    assert_eq!(
        s.board_detail(false, OWNER, CHAT, None, 4)?.unwrap()["items"][0]["state"],
        "waiting"
    );
    s.board_mute(OWNER, CHAT, Some((ts + 3600) * 1000))?;
    assert_eq!(
        s.board_list(true, OWNER, None, 4)?["boards"][0]["chat_id"],
        CHAT
    );
    assert!(s.feishu_ignored_chats(OWNER)?.is_empty());
    s.board_observe(OWNER, CHAT, "test", &message("om_during", ts), true, ts + 1)?;
    assert!(s.board_claim(OWNER, ts + 3)?.is_none());
    s.set_test_now(ts + 2)?;
    s.board_mute(OWNER, CHAT, None)?;
    s.board_observe(OWNER, CHAT, "test", &message("om_during", ts), true, ts + 4)?;
    assert!(s.board_claim(OWNER, ts + 4)?.is_none());
    let mention = message("om_after", ts + 2);
    s.board_observe(OWNER, CHAT, "test", &mention, true, ts + 4)?;
    let active = s.board_claim(OWNER, ts + 5)?.unwrap();
    s.board_mute(OWNER, CHAT, Some((ts + 3600) * 1000))?;
    assert!(!s.board_current(&active)?);
    assert!(s.board_finish(&active, &[], &[]).is_err());
    let expiry = ts + 3600;
    s.set_test_now(expiry - 1)?;
    assert!(s.feishu_chat_rule(OWNER, CHAT)?.blocked);
    s.set_test_now(expiry)?;
    assert!(!s.feishu_chat_rule(OWNER, CHAT)?.blocked);
    s.board_observe(
        OWNER,
        CHAT,
        "test",
        &message("om_missed", expiry - 1),
        true,
        expiry,
    )?;
    assert!(s.board_claim(OWNER, expiry)?.is_none());
    s.board_observe(
        OWNER,
        CHAT,
        "test",
        &message("om_after_expiry", expiry),
        true,
        expiry,
    )?;
    assert_eq!(
        s.board_claim(OWNER, expiry + 1)?.unwrap().triggers,
        vec!["om_after_expiry"]
    );
    s.board_mute(OWNER, CHAT, Some((expiry + 3600) * 1000))?;
    s.set_feishu_chat_ignored(OWNER, CHAT, true)?;
    assert_eq!(s.board_list(false, OWNER, None, 4)?["boards"], json!([]));
    s.set_feishu_chat_ignored(OWNER, CHAT, false)?;
    assert!(s.board_list(true, OWNER, None, 4)?["boards"][0]["mute_until_ms"].is_number());
    Ok(())
}

#[test]
fn name_exclusions_fence_discovery_queue_and_results() -> Result<()> {
    for rename in [false, true] {
        let mut s = db()?;
        let add = |s: &mut Store, rule: Value| -> Result<i64> {
            s.add_name_rule(OWNER, serde_json::from_value(rule)?)?
                .unwrap();
            Ok(s.list_name_rules(OWNER)?.last().unwrap()["id"]
                .as_i64()
                .unwrap())
        };
        assert!(s.list_name_rules(OWNER)?.is_empty());
        assert!(
            s.add_name_rule(
                OWNER,
                serde_json::from_value(json!({"kind":"regex","pattern":"["}))?
            )?
            .is_err()
        );
        assert!(s.list_name_rules(OWNER)?.is_empty());
        let literal = add(&mut s, json!({"pattern":"[lab]."}))?;
        let first = message("om_first", 120);
        let excluded_name = "示例 [lab]. 24";
        s.board_observe(OWNER, "oc_new", excluded_name, &first, true, 130)?;
        assert!(s.board_detail(false, OWNER, "oc_new", None, 5)?.is_none());
        // These characters would match an unescaped regular expression.
        s.board_observe(OWNER, CHAT, "lab24", &first, true, 130)?;
        let run = s.board_claim(OWNER, 131)?.unwrap();
        s.board_finish(&run, &[change(&first, 0)], std::slice::from_ref(&first))?;
        let history = s.board_item_history(OWNER, CHAT, "app-capacity", None, 5)?;
        s.board_observe(OWNER, CHAT, "", &message("om_running", 140), false, 141)?;
        let stale = s.board_claim(OWNER, 442)?.unwrap();
        s.board_observe(OWNER, CHAT, "", &message("om_queued", 443), true, 444)?;
        let regex = if rename {
            s.board_group_info(OWNER, CHAT, excluded_name, Some(30))?;
            add(&mut s, json!({"kind":"regex","pattern":"24$"}))?
        } else {
            let id = add(&mut s, json!({"kind":"regex","pattern":"24$"}))?;
            s.board_group_info(OWNER, CHAT, excluded_name, Some(30))?;
            id
        };
        s.remove_name_rule(OWNER, regex)?;
        assert!(s.feishu_chat_rule(OWNER, CHAT)?.blocked);
        assert_eq!(s.board_list(true, OWNER, None, 10)?["boards"], json!([]));
        assert_eq!(
            s.board_list(false, OWNER, None, 10)?["boards"][0]["name_excluded"],
            true
        );
        assert!(!s.board_current(&stale)?);
        s.board_fail(&stale, "late failure", 450)?;
        assert!(s.board_claim(OWNER, 500)?.is_none());
        assert_eq!(
            s.db.query_row(
                "SELECT count(*) FROM feishu_board_inputs WHERE state='name_excluded'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            2
        );
        if rename {
            s.board_group_info(OWNER, CHAT, "lab24", Some(30))?;
        } else {
            s.remove_name_rule(OWNER, literal)?;
        }
        assert!(!s.feishu_chat_rule(OWNER, CHAT)?.blocked);
        assert!(
            s.board_finish(&stale, &[change(&first, 1)], std::slice::from_ref(&first))
                .is_err()
        );
        assert_eq!(
            s.board_item_history(OWNER, CHAT, "app-capacity", None, 5)?,
            history
        );
        s.board_observe(OWNER, CHAT, "", &message("om_overlap", 499), true, 501)?;
        assert!(s.board_claim(OWNER, 502)?.is_none());
        let now = crate::feishu::now() + 2;
        s.board_observe(OWNER, CHAT, "", &message("om_future", now), false, now)?;
        assert_eq!(
            s.board_claim(OWNER, now + 301)?.unwrap().triggers,
            ["om_future"]
        );
    }
    Ok(())
}

#[test]
fn delayed_names_honor_rule_release_and_newer_samples() -> Result<()> {
    let mut s = db()?;
    s.add_name_rule(
        OWNER,
        serde_json::from_value(json!({"pattern":"[Sample]"}))?,
    )?
    .unwrap();
    let id = s.list_name_rules(OWNER)?[0]["id"].as_i64().unwrap();
    let epoch = s.name_sample()?;
    let old = message("om_delayed", 150);
    s.board_observe_message(OWNER, CHAT, "", &old, true, 170, epoch)?;
    assert_eq!(
        s.due_unresolved_mentions(OWNER, 400)?,
        [(CHAT.to_owned(), old.id.clone())]
    );
    s.remove_name_rule(OWNER, id)?;
    for chat in [CHAT, "oc_unseen"] {
        // A source discovered on a later page is bounded even if no group row existed at deletion.
        s.board_group_info(OWNER, chat, "[Sample] lab", Some(4))?;
        s.board_observe_message(OWNER, chat, "former title", &old, true, 171, epoch)?;
        assert!(s.board_detail(false, OWNER, chat, None, 10)?.is_none());
        assert_eq!(
            s.feishu_chat_rule(OWNER, chat)?.resumed_at_ms.is_some(),
            true
        );
    }
    assert!(s.due_unresolved_mentions(OWNER, 600)?.is_empty());
    s.board_observe_message(OWNER, "oc_unaffected", "other", &old, true, 171, epoch)?;
    assert_eq!(s.board_claim(OWNER, 172)?.unwrap().chat_id, "oc_unaffected");
    let future = crate::feishu::now() + 2;
    s.board_observe_message(
        OWNER,
        CHAT,
        "",
        &message("om_after", future),
        true,
        future,
        epoch,
    )?;
    assert_eq!(
        s.board_claim(OWNER, future + 1)?.unwrap().triggers,
        ["om_after"]
    );
    Ok(())
}

#[test]
fn repeated_failure_retries_inputs_individually_and_keeps_success_receipts() -> Result<()> {
    let mut store = db()?;
    for (n, id) in ["om_bad", "om_good", "om_bad", "om_good"]
        .into_iter()
        .enumerate()
    {
        store.board_observe(
            OWNER,
            CHAT,
            "group",
            &message(id, 110 + n as i64),
            true,
            120,
        )?;
    }
    let batch = store.board_claim(OWNER, 121)?.unwrap();
    let fail = |store: &mut Store, run: &BoardRun, now| -> Result<()> {
        store.board_session(run, "thread", Some(&run.id), "home")?;
        store.board_fail(run, "board_answer_schema", now)
    };
    fail(&mut store, &batch, 122)?;
    let later = message("om_later", 130);
    store.board_observe(OWNER, CHAT, "group", &later, true, 135)?;
    let retry = store.board_claim(OWNER, 422)?.unwrap();
    assert_eq!(batch.triggers, retry.triggers);
    fail(&mut store, &retry, 422)?;
    let bad = store.board_claim(OWNER, 422)?.unwrap();
    assert_eq!(bad.triggers, ["om_bad"]);
    fail(&mut store, &bad, 422)?;
    let good = store.board_claim(OWNER, 423)?.unwrap();
    assert_eq!(good.triggers, ["om_good"]);
    let versions: i64 = store.db.query_row(
        "SELECT count(DISTINCT version_key) FROM feishu_board_inputs WHERE run_id=?1 AND state='running'",
        [&good.id], |r| r.get(0),
    )?;
    assert_eq!(versions, 2);
    store.board_finish(&good, &[], &[])?;
    let next = store.board_claim(OWNER, 423)?.unwrap();
    assert_eq!(next.triggers, ["om_later"]);
    assert!(next.previous_error.is_none());
    store.board_finish(&next, &[change(&later, 0)], std::slice::from_ref(&later))?;
    let page = store.board_detail(false, OWNER, CHAT, None, 10)?.unwrap();
    assert_eq!(page["error"], "board_answer_schema");
    store.board_recover(OWNER, 700)?;
    assert!(store.board_claim(OWNER, 721)?.is_none());
    let last = store.board_claim(OWNER, 722)?.unwrap();
    assert_eq!(last.task_id, batch.task_id);
    let versions: i64 = store.db.query_row(
        "SELECT count(DISTINCT version_key) FROM feishu_board_inputs WHERE run_id=?1 AND state='running'",
        [&last.id], |r| r.get(0),
    )?;
    assert_eq!(versions, 2);
    assert_eq!(last.triggers, ["om_bad"]);
    assert_eq!(last.previous_error.as_deref(), Some("board_answer_schema"));
    store.board_finish(&last, &[], &[])?;
    store.board_finish(&next, &[change(&later, 0)], &[later])?;
    assert!(store.board_claim(OWNER, 1400)?.is_none());
    assert_eq!(
        store.board_detail(false, OWNER, CHAT, None, 10)?.unwrap()["error"],
        Value::Null
    );
    Ok(())
}
