use super::*;
use std::path::Path;

fn setup() -> Result<(Store, Binding)> {
    setup_at(None)
}

pub(super) fn setup_at(now: Option<i64>) -> Result<(Store, Binding)> {
    let mut store = unbound(now)?;
    let first = store.change_group("issue", "req", "create", None)?;
    let id = first["binding_id"].as_str().unwrap();
    assert_eq!(first["state"], "pending");
    assert_eq!(
        store.change_group("issue", "req2", "create", None)?["binding_id"],
        id
    );
    store.activate_group(id, "oc_test")?;
    let binding = store.active_groups()?.pop().unwrap();
    Ok((store, binding))
}

fn unbound(now: Option<i64>) -> Result<Store> {
    let store = Store::test_fixture(Path::new(":memory:"))?;
    if let Some(now) = now {
        store.set_test_now(now)?;
        store.db.execute(
            "UPDATE sqlite_sequence SET seq=301 WHERE name='issue_short_numbers'",
            [],
        )?;
    }
    store.configure_issue_groups(true)?;
    store.db.execute_batch(r#"
        INSERT INTO chat_messages(seq,id,chat_id,text) VALUES(1,'origin','main','Fixture'),(2,'question','main','Proceed?');
        INSERT INTO issues(id,source_seq,title,objective) VALUES('issue',1,'Group fixture','Scope');
        INSERT INTO issues(id,source_seq,title,objective,parent_issue_id) VALUES('child',1,'Child','','issue');
        INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
             VALUES('task','issue','implementation','accepted','[]','[]');
        INSERT INTO runners(id,host_id,profile,last_seen) VALUES('runner','host','{}',0);
        INSERT INTO runner_assignments(id, task_id, runner_id, contract, state, expires_at)
            VALUES('assign','task','runner','{"placement":{"assignment_id":"assign","runner_id":"runner","host_id":"host",
            "agent":{"id":"Pine","category":"implementation","revision":"1"}},"task_id":"task",
            "issue_id":"issue","source_message_id":"origin","chat_id":"main","work":{"title":"Fixture","objective":"Test"}}','accepted',0);
        UPDATE tasks SET current_assignment='assign' WHERE id='task';
        INSERT INTO runner_operations(id,runner_id,operation) VALUES('ask','runner','{}');
    "#)?;
    Ok(store)
}

pub(super) fn input<'a>(
    id: &'a str,
    owner: bool,
    text: &'a str,
    parent: Option<&'a str>,
) -> Incoming<'a> {
    Incoming {
        id,
        author_id: if owner { "ou_owner" } else { "ou_member" },
        author_name: "Member",
        owner,
        sender_kind: "user",
        root: None,
        human: true,
        immediate: false,
        time: 42,
        created_ms: 42000,
        text,
        parent,
        thread: None,
    }
}
fn text(out: &Outgoing) -> &str {
    match &out.body {
        OutgoingBody::Text(Some(text)) | OutgoingBody::Message { text, .. } => text,
        _ => panic!("expected ordinary group text"),
    }
}
fn count(db: &Connection, sql: &str) -> Result<i64> {
    Ok(db.query_row(sql, [], |r| r.get(0))?)
}

#[test]
fn issue_links_in_feishu_depend_on_binding_and_message_kind() -> Result<()> {
    let (mut store, dedicated) = setup()?;
    let bound = store.change_group("child", "bind", "bind", Some("oc_public"))?;
    store.activate_group(bound["binding_id"].as_str().unwrap(), "oc_public")?;
    let public = store
        .active_groups()?
        .into_iter()
        .find(|b| b.issue == "child")
        .unwrap();
    let origin = "https://tend.example";
    for (binding, expected) in [
        (
            &dedicated,
            "See [#1 Group fixture](https://tend.example/issues/1)",
        ),
        (&public, "See #1"),
    ] {
        for (kind, author) in [
            ("agent", "Owner"),
            ("user", "Display name"),
            ("relay", "Router"),
        ] {
            let id = format!("{}-{kind}", binding.id);
            store.db.execute(
                "INSERT INTO issue_messages(id,issue_id,kind,author,text) VALUES(?,?,?,?,'See #1')",
                params![id, binding.issue, kind, author],
            )?;
            if !binding.dedicated() {
                // External rooms receive only specifically routed deliveries.
                store.db.execute("INSERT INTO issue_group_outbox(binding,kind,source) VALUES(?,'message_post',?)",
                    params![binding.id,id])?;
            }
            let out = store.group_outgoing(binding, origin)?.unwrap();
            assert_eq!(
                text(&out),
                if kind == "agent" { expected } else { "See #1" }
            );
            store.group_outcome(out.seq, Some(&id))?;
        }
        let report = format!("{}-report", binding.id);
        store.db.execute(
            "INSERT INTO runner_operations(id,runner_id,operation) VALUES(?,'runner','{}')",
            [&report],
        )?;
        store.db.execute(
            "INSERT INTO issue_reports(id,issue_id,summary) VALUES(?,?,'See #1')",
            params![report, binding.issue],
        )?;
        assert_eq!(store.group_report(&report, binding, origin)?.0, expected);
        assert_eq!(
            store.db.query_row(
                "SELECT summary FROM issue_reports WHERE id=?",
                [&report],
                |r| r.get::<_, String>(0)
            )?,
            "See #1"
        );
    }
    Ok(())
}

#[test]
fn private_in_memory_stores_do_not_share_room_fences() -> Result<()> {
    let first = Store::test_fixture(Path::new(":memory:"))?;
    let second = Store::test_fixture(Path::new(":memory:"))?;
    let room = first.group_room_fence("oc_test");
    let _title = room.lock().unwrap();
    assert!(binding_room_busy(&first.db, "oc_test"));
    assert!(!binding_room_busy(&second.db, "oc_test"));
    Ok(())
}

#[test]
fn progress_replacement_respects_main_quotes_and_native_threads() -> Result<()> {
    use crate::store::feishu_realtime::GroupPostLocation::*;
    let (mut store, binding) = setup()?;
    for (id, root, thread) in [
        ("om_main", None, None),
        ("om_main_quote", Some("om_main"), None),
        ("om_unrelated", None, None),
        ("om_topic", Some("om_main"), Some("omt_first")),
        ("om_topic_reply", Some("om_main"), Some("omt_first")),
        ("om_other_topic", Some("om_main"), Some("omt_second")),
    ] {
        store.ingest_group_message(
            &binding,
            "oc_test",
            Incoming {
                root,
                thread,
                ..input(id, true, "Question", root)
            },
        )?;
    }
    let db = &store.db;
    db.execute_batch(
        "INSERT INTO task_runs(id,assignment_id,task_id,observation) VALUES('run','assign','task','{}');
         INSERT INTO issue_messages(id,issue_id,kind,author,text) VALUES('final','issue','agent','Owner','Answer');
         INSERT INTO issue_native_replies(run_id,message_id,user_message_ids) VALUES('run','final','[]');",
    )?;
    db.execute(
        "INSERT INTO issue_group_progress(binding,run_id,provider_id) VALUES(?,'run','om_progress')",
        [&binding.id],
    )?;
    let seq: i64 = db.query_row(
        "INSERT INTO issue_group_outbox(binding,kind,source) VALUES(?,'message_post','final')
         ON CONFLICT(binding,kind,source) DO UPDATE SET provider_id=NULL RETURNING seq",
        [&binding.id],
        |r| r.get(0),
    )?;
    let topic = || Thread("omt_first".into());
    for (progress, actual, final_reply, target, replace) in [
        (None, Chat, None, Chat, true),
        (None, Chat, Some("om_main"), Chat, false),
        (Some("om_main"), Chat, None, Chat, true),
        (Some("om_main"), Chat, Some("om_main"), Chat, true),
        (Some("om_main"), Chat, Some("om_main_quote"), Chat, false),
        (Some("om_main"), Chat, Some("om_unrelated"), Chat, false),
        (Some("om_main"), Chat, Some("om_topic"), topic(), false),
        (Some("om_topic"), Chat, Some("om_topic"), topic(), false), // late topic promotion
        (Some("om_topic"), topic(), None, Chat, false),
        (Some("om_topic"), topic(), Some("om_main"), Chat, false),
        (Some("om_topic"), topic(), Some("om_topic"), topic(), true),
        (
            Some("om_topic"),
            topic(),
            Some("om_topic_reply"),
            topic(),
            true,
        ),
        (
            Some("om_topic"),
            topic(),
            Some("om_other_topic"),
            Thread("omt_second".into()),
            false,
        ),
    ] {
        db.execute(
            "UPDATE issue_group_progress SET reply_to=?,provider_thread=? WHERE binding=?",
            params![
                progress,
                match &actual {
                    Chat => "",
                    Thread(id) => id,
                },
                binding.id
            ],
        )?;
        let stored = store.group_final_progress(seq)?.unwrap();
        assert_eq!(stored.location.as_ref(), Some(&actual));
        assert_eq!(
            stored.same_destination(stored.location.as_ref().unwrap(), &target, final_reply),
            replace,
            "progress {progress:?}, final {final_reply:?}"
        );
    }
    Ok(())
}

#[test]
fn only_a_consumed_followup_after_the_reservation_moves_feishu_final_delivery() -> Result<()> {
    use crate::store::feishu_realtime::GroupPostLocation::Chat;
    for (before_progress, immediate, consumed, sent_ms, lost_receipt, superseded) in [
        (false, true, true, Some(42000), false, true), // same ms, use inbox order
        (true, true, true, Some(42000), false, false), // already above the card
        (false, true, true, Some(42001), false, false), // delayed intake of an older post
        (false, true, true, Some(42001), true, false), // earlier post, recover at stop
        (false, true, true, Some(41999), true, true),  // later post, recover at stop
        (false, true, true, None, false, true),        // no provider time, use the reservation
        (false, true, false, Some(41999), false, false), // offered but not consumed
        (false, false, false, Some(41999), false, false), // queued for a later Run
    ] {
        let (mut store, binding) = setup()?;
        let receive = |store: &mut Store, id, immediate, created_ms| -> Result<String> {
            store.ingest_group_message(
                &binding,
                "oc_test",
                Incoming {
                    immediate,
                    created_ms,
                    ..input(id, true, "Question", None)
                },
            )?;
            Ok(store.db.query_row(
                "SELECT local_id FROM issue_group_inbox WHERE provider_id=?",
                [id],
                |r| r.get(0),
            )?)
        };
        let first = receive(&mut store, "om_first", true, 41900)?;
        let mut run: protocol::RunObservation = serde_json::from_value(json!({
            "event_id":"start","assignment_id":"assign","task_id":"task","run_id":"run",
            "thread_id":"thread","turn_id":"turn","input_ids":[first],"phase":{"state":"started"}
        }))?;
        assert!(crate::store::run::apply(&store.db, "runner", &run)?);
        let followup = |store: &mut Store| -> Result<()> {
            let input_id = receive(store, "om_second", immediate, 42000)?;
            if consumed {
                assert!(coordination::confirm_issue_steer(
                    &store.db,
                    "runner",
                    &protocol::IssueSteerReceipt {
                        event_id: "followup-ack".into(),
                        assignment_id: "assign".into(),
                        input_id,
                        run_id: "run".into(),
                        received_ms: Some(42000),
                    }
                )?);
            }
            Ok(())
        };
        if before_progress {
            followup(&mut store)?;
        }
        store.db.execute_batch(
            "INSERT INTO issue_run_commentary VALUES('issue','run','turn','item',1,'Working',42000);",
        )?;
        let mut progress = store.next_group_progress(&binding.id)?.unwrap();
        progress.attempt = Some(Chat);
        store.reserve_group_progress(&binding.id, &progress)?;
        store
            .db
            .execute("UPDATE issue_group_progress SET first_attempt=42", [])?;
        if !lost_receipt {
            store.group_progress_rendered(
                &binding.id,
                &progress,
                "om_progress",
                Some(&Chat),
                sent_ms,
            )?;
        }
        if !before_progress {
            followup(&mut store)?;
        }
        assert_eq!(
            store
                .db
                .query_row("SELECT count(*) FROM issue_input_steers", [], |r| r
                    .get::<_, i64>(0))?,
            i64::from(immediate),
        );
        run.event_id = "final".into();
        run.final_reply = Some("Final answer".into());
        run.phase = serde_json::from_value(json!({"state":"stopped","outcome":"completed"}))?;
        assert!(crate::store::run::apply(&store.db, "runner", &run)?);
        let seq = store.db.query_row(
            "SELECT seq FROM issue_group_outbox WHERE binding=? AND source='final'",
            [&binding.id],
            |r| r.get(0),
        )?;
        assert!(store.feishu_completion_pending(&binding.id, "run")?);
        assert!(store.group_settled_progress(&binding.id)?.is_empty());
        if lost_receipt {
            let unresolved = store.group_final_progress(seq)?.unwrap();
            assert!(unresolved.provider.is_none());
            assert!(
                unresolved.superseded,
                "both posts were ingested after reservation"
            );
            let (pending, _) = store
                .pending_group_progress(&binding.id, &unresolved.run)?
                .unwrap();
            store.group_progress_rendered(
                &binding.id,
                &pending,
                "om_progress",
                Some(&Chat),
                sent_ms,
            )?;
        }
        let target = store.group_final_progress(seq)?.unwrap();
        assert_eq!(target.provider.as_deref(), Some("om_progress"));
        assert_eq!(target.superseded, superseded);
        if superseded {
            store.group_outcome(seq, Some("om_bottom"))?;
            assert!(store.feishu_completion_pending(&binding.id, "run")?);
            let settled = store.group_settled_progress(&binding.id)?;
            assert_eq!(settled.len(), 1);
            assert_eq!(settled[0].provider, "om_progress");
            assert_eq!(settled[0].title, "Pine");
            assert_eq!(settled[0].status, "↳ 已合并后续追问，见下方回复");
            store.group_progress_finished(&binding.id, "run")?;
        } else {
            assert!(target.same_destination(&Chat, &Chat, None));
            store.group_progress_final_sent(seq, &binding.id, "run", "om_progress")?;
            assert!(store.group_settled_progress(&binding.id)?.is_empty());
        }
        assert!(!store.feishu_completion_pending(&binding.id, "run")?);
    }
    Ok(())
}

#[test]
fn feishu_only_collapses_for_a_report_confirmed_below_the_consumed_attention_reply() -> Result<()> {
    use crate::store::feishu_realtime::{GroupPostLocation::Chat, Progress};
    let (mut store, binding) = setup()?;
    store.db.execute_batch(r#"
        INSERT INTO task_runs(id,assignment_id,task_id,observation) VALUES('run','assign','task','{}');
        INSERT INTO attentions(id,issue_id,task_id,source_seq,request) VALUES('ask','issue','task',1,'{"question":"Proceed?"}');
        UPDATE attentions SET question_seq=2 WHERE id='ask';
        INSERT INTO router_inputs(chat_id,message_seq,attention_id) VALUES('main',2,'ask');
    "#)?;
    let question = store
        .group_outgoing(&binding, "https://tend.example")?
        .unwrap();
    store.group_outcome(question.seq, Some("om_ask"))?;
    let progress = Progress {
        run: "run".into(),
        provider: None,
        reply: None,
        attempt: Some(Chat),
        seq: 1,
        item: "progress".into(),
        text: "Working".into(),
        wait_ms: 0,
    };
    store.reserve_group_progress(&binding.id, &progress)?;
    store.group_progress_rendered(
        &binding.id,
        &progress,
        "om_progress",
        Some(&Chat),
        Some(41000),
    )?;
    let report = |store: &Store, source| -> Result<i64> {
        store.db.execute(
            "INSERT INTO runner_operations(id,runner_id,operation) VALUES(?,'runner','{\"run_id\":\"run\"}')",
            [source],
        )?;
        let seq = store.db.query_row(
            "INSERT INTO issue_group_outbox(binding,kind,source) VALUES(?,'report_parts',?) RETURNING seq",
            params![binding.id, source], |r| r.get(0),
        )?;
        store.prepare_group_report(seq, &["Part one".into(), "Part two".into()])?;
        Ok(seq)
    };
    let stale = report(&store, "prior-report")?;
    store.group_report_receipt(stale, 1, "om_early_part_one", Some(41100))?;
    store.group_report_receipt(stale, 2, "om_early_part_two", Some(41200))?;
    store.ingest_group_message(
        &binding,
        "oc_test",
        input("om_decision", true, "Proceed", Some("om_ask")),
    )?;
    assert!(store.db.prepare(
        "SELECT 1 FROM issue_attention_replies r JOIN issue_group_inbox f ON f.local_id=r.feishu_local_id
         WHERE r.attention_id='ask' AND f.provider_id='om_decision'",
    )?.exists([])?);
    store.db.execute_batch(r#"
        UPDATE issue_inputs SET run_id='run' WHERE id=(SELECT answer_input_id FROM attentions WHERE id='ask');
        UPDATE task_runs SET observation=json_object('phase',json('{"state":"stopped","outcome":"completed"}'),
            'input_ids',json_array((SELECT answer_input_id FROM attentions WHERE id='ask'))) WHERE id='run';
    "#)?;
    let settled = store.group_settled_progress(&binding.id)?;
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0].status, "已更新报告");
    assert_eq!(settled[0].title, "");

    let seq = report(&store, "later-report")?;
    store.group_report_receipt(seq, 1, "om_part_one", Some(42100))?;
    assert!(store.group_settled_progress(&binding.id)?.is_empty());
    store.group_report_receipt(seq, 2, "om_part_two", Some(42200))?;
    let settled = store.group_settled_progress(&binding.id)?;
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0].status, "↳ 已合并后续追问，见下方回复");
    assert_eq!(settled[0].title, "Pine");
    Ok(())
}

#[test]
fn ordinary_progress_fences_assigned_review_steers_only_during_live_runs() -> Result<()> {
    let (store, _) = setup()?;
    let db = &store.db;
    db.execute_batch(
        r#"
        INSERT INTO task_runs(id,assignment_id,task_id,observation) VALUES
            ('run','assign','task','{"phase":{"state":"started"}}'),('other','assign','task','{}');
        INSERT INTO issue_inputs(id,task_id,payload,run_id) VALUES
            ('deferred','task','{}',NULL),('ordinary','task','{}','run');
        INSERT INTO issue_review_routes(source,native_input) VALUES('deferred','deferred');
    "#,
    )?;
    let visible = || {
        db.query_row(
            &format!(
                "SELECT {} FROM task_runs r WHERE r.id='run'",
                review::ordinary_progress("r.id")
            ),
            [],
            |r| r.get::<_, bool>(0),
        )
    };
    assert!(visible()?); // No consumed inputs on initial runs.
    db.execute(
        r#"UPDATE task_runs SET observation=json_set(observation,'$.input_ids',json('["ordinary"]')) WHERE id='run'"#,
        [],
    )?;
    assert!(visible()?); // A queued but unassigned review input does not restrict the Run.
    db.execute(
        "INSERT INTO issue_input_steers(input_id,run_id) VALUES('deferred','run')",
        [],
    )?;
    assert!(!visible()?); // Commentary can arrive before the assigned steer receipt.
    db.execute(
        "UPDATE issue_inputs SET run_id='other' WHERE id='deferred'",
        [],
    )?;
    assert!(visible()?); // The input now belongs to a different Run.
    db.execute(
        "UPDATE issue_inputs SET run_id=NULL WHERE id='deferred'",
        [],
    )?;
    db.execute("UPDATE task_runs SET observation=json_set(observation,'$.phase.state','stopped') WHERE id='run'", [])?;
    assert!(visible()?); // An unconsumed steer does not suppress the ordinary final.
    db.execute_batch(
        "UPDATE issue_input_steers SET receipt_id='ack';
        UPDATE issue_inputs SET run_id='run' WHERE id='deferred';",
    )?;
    assert!(!visible()?); // A confirmed steer still scopes the stopped Run.
    db.execute_batch(
        r#"
        DELETE FROM issue_input_steers;
        UPDATE task_runs SET observation='{"input_ids":["deferred"]}' WHERE id='run';
        INSERT INTO issue_input_steers(input_id,run_id,receipt_id) VALUES('ordinary','run','ack');
    "#,
    )?;
    assert!(!visible()?); // An ordinary steer cannot un-scope a review Run.
    Ok(())
}

fn verified_mention(store: &mut Store, chat: &str, id: &str, text: &str) -> Result<()> {
    use crate::store::group_source::{Group, Mention};
    store.accept_group_mention(
        &Group {
            binding: String::new(),
            chat: chat.into(),
            app: "cli_fixture".into(),
            owner: "ou_owner".into(),
            bot: "ou_bot".into(),
        },
        &Mention {
            id: id.into(),
            text: text.into(),
            created_ms: 42000,
            parent: None,
            root: None,
            thread: None,
        },
    )
}

#[test]
fn callback_and_poll_share_provider_message_identity_on_existing_work_group() -> Result<()> {
    let (mut store, binding) = setup()?;
    for (id, poll_first) in [("om_callback_first", false), ("om_poll_first", true)] {
        let poll = |store: &mut Store| {
            store.ingest_group_message(&binding, "oc_test", input(id, true, "Same request", None))
        };
        if poll_first {
            poll(&mut store)?;
        }
        verified_mention(&mut store, "oc_test", id, "Same request")?;
        poll(&mut store)?;
        verified_mention(&mut store, "oc_test", id, "Same request")?;
    }
    assert_eq!(
        count(&store.db, "SELECT count(*) FROM issue_group_bindings")?,
        1
    );
    assert_eq!(
        count(
            &store.db,
            "SELECT count(*) FROM issue_group_inbox f JOIN issue_messages m ON m.id=f.local_id WHERE m.issue_id='issue'"
        )?,
        2
    );
    Ok(())
}

#[test]
fn callback_leaves_a_manual_binding_pending_after_provider_rejection() -> Result<()> {
    let (mut store, _) = setup()?;
    let binding = store.change_group("child", "bind-public", "bind", Some("oc_public"))?;
    let id = binding["binding_id"].as_str().unwrap();
    store.group_error(id, Some("group_setup_failed"))?;
    verified_mention(
        &mut store,
        "oc_public",
        "om_public",
        "Cannot activate a manual bind",
    )?;
    let status = store.group_status("child")?.unwrap();
    assert_eq!(status["binding_id"], id);
    assert_eq!(status["state"], "pending");
    assert_eq!(status["last_error"], "group_setup_failed");
    assert_eq!(count(&store.db, "SELECT count(*) FROM issues")?, 2);
    assert_eq!(
        count(&store.db, "SELECT count(*) FROM issue_group_inbox")?,
        0
    );
    Ok(())
}

#[test]
fn stopped_external_group_ignores_mentions_until_explicit_resume_in_place() -> Result<()> {
    let (mut store, binding) = setup()?;
    store.db.execute(
        "INSERT INTO issue_group_origins(binding,app,owner,bot,first_ms)
         VALUES(?,'cli_fixture','ou_owner','ou_bot',42000)",
        [&binding.id],
    )?;
    for (stop, resume, action, chat, message) in [
        ("stop1", "resume1", "bind", Some("oc_test"), "om_new1"),
        ("stop2", "resume2", "create", None, "om_new2"),
    ] {
        assert_eq!(
            store.change_group("issue", stop, "stop", None)?["state"],
            "stopped"
        );
        verified_mention(
            &mut store,
            "oc_test",
            "om_while_stopped",
            "Leave it stopped",
        )?;
        assert_eq!(store.group_status("issue")?.unwrap()["state"], "stopped");
        assert_eq!(
            count(&store.db, "SELECT count(*) FROM issue_group_bindings")?,
            1
        );
        assert_eq!(
            count(
                &store.db,
                "SELECT count(*) FROM issue_group_inbox WHERE provider_id='om_while_stopped'"
            )?,
            0
        );
        let resumed = store.change_group("issue", resume, action, chat)?;
        assert_eq!(resumed["state"], "pending");
        assert_eq!(resumed["binding_id"], binding.id);
        verified_mention(&mut store, "oc_test", message, "After explicit resume")?;
        let [active]: [Binding; 1] = store.active_groups()?.try_into().ok().unwrap();
        assert_eq!(active.external_since_ms, Some(42000));
        assert!(active.active);
    }
    assert_eq!(
        count(&store.db, "SELECT count(*) FROM issue_group_inbox")?,
        2
    );
    Ok(())
}

#[test]
fn create_does_not_release_delayed_owner_work() -> Result<()> {
    let (mut store, binding) = setup()?;
    store
        .db
        .execute("UPDATE tasks SET status='completed'", [])?;
    store.ingest_group_message(
        &binding,
        "oc_test",
        input("om_delayed", false, "For the next batch", None),
    )?;
    let deadline = "SELECT wake_at FROM issue_inputs WHERE task_id='task' AND run_id IS NULL";
    let before = count(&store.db, deadline)?;
    assert!(before > 0);
    assert_eq!(
        store.create_group_from_web("issue", "web-create")?["binding_id"],
        binding.id
    );
    assert_eq!(count(&store.db, deadline)?, before);
    assert_eq!(count(&store.db, "SELECT count(*) FROM tasks")?, 1);
    assert_eq!(count(&store.db, "SELECT count(*) FROM issue_inputs")?, 1);
    assert_eq!(
        count(&store.db, "SELECT count(*) FROM issue_input_flushes")?,
        0
    );
    Ok(())
}

#[test]
fn stale_web_create_cannot_restart_a_stopped_pending_group() -> Result<()> {
    let (mut store, _) = setup()?;
    let pending = store.create_group_from_web("child", "first")?;
    assert_eq!(pending["state"], "pending");
    let stopped = store.change_group("child", "stop-child", "stop", None)?;
    assert_eq!(stopped["state"], "stopped");
    assert!(stopped["group_url"].is_null());
    for operation in ["first", "stale", "stale"] {
        assert_eq!(store.create_group_from_web("child", operation)?, stopped);
    }
    let resumed = store.change_group("child", "explicit-resume", "create", None)?;
    assert_eq!(resumed["state"], "pending");
    assert_ne!(resumed["binding_id"], pending["binding_id"]);
    assert_eq!(store.create_group_from_web("child", "stale")?, stopped);
    assert_eq!(store.create_group_from_web("child", "new-view")?, resumed);
    Ok(())
}

fn apply_group_operation(store: &Store, id: &str, action: Value) -> Result<()> {
    let runner = serde_json::from_value(json!({"runner_id":"runner","host_id":"host","repos":[],
        "agents":[],"slot_limit":1,"running_slots":1,"available_for_assignment":0}))?;
    let op = serde_json::from_value(json!({"operation_id":id,"assignment_id":"assign",
        "run_id":"run","action":action}))?;
    for _ in 0..2 {
        assert!(coordination::apply(
            &store.db,
            &runner,
            &op,
            &Default::default()
        )?);
    }
    Ok(())
}

#[test]
fn work_group_posts_wait_for_their_run_not_for_a_timer_or_a_report_receipt() -> Result<()> {
    let (mut store, first) = setup()?;
    let origin = "https://tend.example";
    store.ingest_group_message(&first, "oc_test", input("older", true, "Other?", None))?;
    store.ingest_group_message(&first, "oc_test", input("current", true, "Result?", None))?;
    let question = |id| -> Result<String> {
        Ok(store.db.query_row(
            "SELECT local_id FROM issue_group_inbox WHERE provider_id=?",
            [id],
            |row| row.get(0),
        )?)
    };
    let current = question("current")?;
    let older = question("older")?;
    store.db.execute(
        "INSERT INTO task_runs(id,assignment_id,task_id,observation) VALUES('run','assign','task',?)",
        [json!({"input_ids":[current],"turn_id":"turn","phase":{"state":"started"}}).to_string()],
    )?;
    store.db.execute(
        "UPDATE issue_inputs SET run_id='run' WHERE id=?",
        [&current],
    )?;
    let post = |reply: &str| json!({"kind":"post_issue_message","reply_to":reply,"text":"Result"});
    apply_group_operation(
        &store,
        "copy",
        json!({"kind":"post_issue_message","text":"Result"}),
    )?;
    apply_group_operation(&store, "other-question", post(&older))?;
    let other = store.group_outgoing(&first, origin)?.unwrap();
    assert_eq!(other.reply_id, None);
    assert!(
        matches!(other.body, OutgoingBody::Message {link, ..} if link.ends_with("other-question"))
    );
    store.group_outcome(other.seq, Some("om_other_question"))?;
    assert!(store.group_outgoing(&first, origin)?.is_none());
    apply_group_operation(
        &store,
        "report",
        json!({"kind":"report_issue","summary":"Result","artifact_ids":[]}),
    )?;
    let report = store.group_outgoing(&first, origin)?.unwrap();
    assert!(matches!(report.body, OutgoingBody::Report(_)));

    store.db.execute(
        "UPDATE task_runs SET observation=json_set(observation,'$.phase',json(?)) WHERE id='run'",
        [r#"{"state":"stopped","outcome":"failed"}"#],
    )?;
    let copy = store.group_outgoing(&first, origin)?.unwrap();
    assert!(matches!(copy.body, OutgoingBody::ReportCopy(seq) if seq == report.seq));
    store.group_report_copy(copy.seq, report.seq)?;
    assert_eq!(
        store.group_outgoing(&first, origin)?.unwrap().key,
        report.key
    );
    store.prepare_group_report(report.seq, &["Result".into()])?;
    store.group_report_receipt(report.seq, 1, "om_report", None)?;
    apply_group_operation(&store, "late-copy", post(&current))?;
    let late = store.group_outgoing(&first, origin)?.unwrap();
    assert!(matches!(late.body, OutgoingBody::Message { .. }));
    assert_eq!(late.reply_id, None);
    store.group_outcome(late.seq, Some("om_quote"))?;
    assert!(store.group_outgoing(&first, origin)?.is_none());
    assert_eq!(
        store.db.query_row(
            "SELECT reply_to FROM issue_messages WHERE id='late-copy'",
            [],
            |r| r.get::<_, String>(0)
        )?,
        current
    );
    Ok(())
}

#[test]
fn identical_report_does_not_stand_in_for_a_multi_question_native_answer() -> Result<()> {
    let (mut store, binding) = setup()?;
    let mut inputs = Vec::<String>::new();
    for (id, question) in [("om_one", "First?"), ("om_two", "Second?")] {
        store.ingest_group_message(&binding, "oc_test", input(id, true, question, None))?;
        inputs.push(store.db.query_row(
            "SELECT local_id FROM issue_group_inbox WHERE provider_id=?",
            [id],
            |row| row.get(0),
        )?);
    }
    let mut run: protocol::RunObservation = serde_json::from_value(json!({
        "event_id":"start","assignment_id":"assign","task_id":"task","run_id":"run",
        "thread_id":"thread","turn_id":"turn","input_ids":inputs,"phase":{"state":"started"}
    }))?;
    assert!(crate::store::run::apply(&store.db, "runner", &run)?);
    apply_group_operation(
        &store,
        "report",
        json!({"kind":"report_issue","summary":"Both answers","artifact_ids":[]}),
    )?;
    let report = store.group_outgoing(&binding, "origin")?.unwrap();
    assert!(matches!(report.body, OutgoingBody::Report(_)));
    store.prepare_group_report(report.seq, &["Both answers".into()])?;
    store.group_report_receipt(report.seq, 1, "om_report", None)?;
    run.event_id = "stop".into();
    run.final_reply = Some("Both answers".into());
    run.phase = serde_json::from_value(json!({"state":"stopped","outcome":"completed"}))?;
    assert!(crate::store::run::apply(&store.db, "runner", &run)?);
    let native = store.group_outgoing(&binding, "origin")?.unwrap();
    assert!(matches!(native.body, OutgoingBody::Message {text,link,..}
        if text == "Both answers" && link.ends_with("#message-stop")));
    Ok(())
}

#[test]
fn formal_report_parts_keep_the_original_binding_and_quote() -> Result<()> {
    let (mut store, binding) = setup()?;
    let add_report = |store: &Store, id, issue| -> Result<()> {
        store.db.execute(
            "INSERT INTO runner_operations(id,runner_id,operation) VALUES(?,'runner','{}')",
            [id],
        )?;
        store.db.execute(
            "INSERT INTO issue_reports(id,issue_id,summary) VALUES(?,?,'Original')",
            params![id, issue],
        )?;
        Ok(())
    };
    let origin = "https://tend.example";
    add_report(&store, "child-only", "child")?;
    assert!(store.group_outgoing(&binding, origin)?.is_none());
    add_report(&store, "new-report", "issue")?;
    let report = store.group_outgoing(&binding, origin)?.unwrap();
    assert!(matches!(report.body, OutgoingBody::Report(id) if id == "new-report"));
    store.prepare_group_report(report.seq, &["part one".into(), "part two".into()])?;
    store.group_report_receipt(report.seq, 1, "om_first", None)?;
    assert_eq!(
        store.next_group_report_part(report.seq)?,
        Some((2, "part two".into()))
    );
    assert_eq!(
        store.group_outgoing(&binding, origin)?.unwrap().seq,
        report.seq
    );
    store.ingest_group_message(&binding, "oc_test", input("om_first", false, "echo", None))?;
    assert_eq!(
        count(&store.db, "SELECT count(*) FROM issue_group_inbox")?,
        0
    );
    store.ingest_group_message(
        &binding,
        "oc_test",
        input("om_early_quote", false, "feedback", Some("om_second")),
    )?;
    let owner_input = |store: &Store| -> Result<IssueInput> {
        let [delivery]: [protocol::IssueDelivery; 1] = coordination::pending_inputs_at(
            &store.db,
            "runner",
            Some("task"),
            2,
            false,
            false,
            i64::MAX,
        )?
        .try_into()
        .ok()
        .unwrap();
        Ok(delivery.input)
    };
    let before = owner_input(&store)?;
    assert!(
        before
            .summary
            .ends_with("In reply to Feishu message om_second.")
    );
    store.group_report_receipt(report.seq, 2, "om_second", None)?;
    let mut after = owner_input(&store)?;
    let IssueInputCause::IssueMessage { message } = &mut after.cause else {
        panic!("expected the original feedback");
    };
    assert_eq!(
        message.feishu_report_quote.take(),
        Some(FeishuReportQuote {
            report_id: "new-report".into(),
            part: 2,
            provider_message_id: "om_second".into(),
        })
    );
    assert_eq!(after, before);
    assert!(store.group_outgoing(&binding, origin)?.is_none());
    for receipt in ["om_first", "om_second"] {
        let (kind, source, version, attention, _) =
            quoted_delivery(&store.db, "issue", "oc_test", Some(receipt))?.unwrap();
        assert_eq!((kind.as_str(), source.as_str()), ("report", "new-report"));
        assert!(version.is_none() && attention.is_none());
        assert!(quoted_delivery(&store.db, "issue", "oc_other", Some(receipt))?.is_none());
    }
    store.change_group("issue", "stop", "stop", None)?;
    add_report(&store, "after-stop", "issue")?;
    assert_eq!(
        count(&store.db, "SELECT count(*) FROM issue_group_outbox")?,
        1
    );
    Ok(())
}

#[test]
fn timeline_receipts_keep_the_child_deadline_when_group_input_flushes_it() -> Result<()> {
    use protocol::IssueInputReceiptState::{Delayed, Queued};

    let (mut store, binding) = setup()?;
    let start = coordination::input_cutoff(&store.db)?;
    let post_child_note = |id: &str, now: i64| -> Result<()> {
        store.db.execute(
            "INSERT INTO issue_messages(id,issue_id,kind,author,text,created_at)
             VALUES(?1,'child','agent','Cedar',?1,1)",
            [id],
        )?;
        coordination::enqueue_with_window(
            &store.db,
            "task",
            IssueInput {
                input_id: protocol::new_id(),
                child_issue_id: "child".into(),
                child_task_id: "fixture-child-task".into(),
                summary: id.into(),
                cause: IssueInputCause::IssueMessage {
                    message: issue_chat::message(&store.db, id)?,
                },
            },
            now,
            true,
        )
    };
    post_child_note("first", start)?;
    let first = store.issue_messages("issue", i64::MAX)?.unwrap();
    let [batch] = first.receipts.unwrap().batches.try_into().ok().unwrap();
    assert_eq!(batch.task_id, "task");
    assert_eq!(batch.recipient_name.as_deref(), Some("Pine"));
    assert_eq!(batch.message_count, 1);
    assert_eq!(batch.after_message_id, first.messages[0].id);
    assert!(matches!(batch.state, Delayed));
    assert_eq!(batch.due_at_ms, start + 300_000);

    post_child_note("later", start + 60_000)?;
    let second = store.issue_messages("issue", i64::MAX)?.unwrap();
    let [next] = second.receipts.unwrap().batches.try_into().ok().unwrap();
    assert_eq!(next.batch_id, batch.batch_id);
    assert_eq!(next.due_at_ms, batch.due_at_ms);
    assert_eq!(next.message_count, 2);
    assert_eq!(next.after_message_id, "later");

    // Reopening a v72 ledger can recover a still-present deadline, but an
    // independent PR/CI input with the same timestamp is not a timeline note.
    store.db.execute(
        "INSERT INTO issue_inputs(id,task_id,payload,wake_at)
         VALUES('pr','task','{\"kind\":\"external_fact\",\"child_issue_id\":\"child\",
                             \"message\":{\"id\":\"later\"}}',?1)",
        [batch.due_at_ms],
    )?;
    let migrated = store.issue_messages("issue", i64::MAX)?.unwrap();
    let [migrated] = migrated.receipts.unwrap().batches.try_into().ok().unwrap();
    assert_eq!(migrated.due_at_ms, batch.due_at_ms);
    assert_eq!(migrated.message_count, 2);
    assert_eq!(migrated.after_message_id, "later");
    assert!(matches!(migrated.state, Delayed));

    store.ingest_group_message(
        &binding,
        "oc_test",
        Incoming {
            immediate: true,
            ..input("om_2", false, "@_user_1 Please review", None)
        },
    )?;
    let flushed = store.issue_messages("issue", i64::MAX)?.unwrap();
    assert_eq!(flushed.messages.len(), 3);
    assert_eq!(
        flushed.messages.last().unwrap().text,
        "@_user_1 Please review"
    );
    let [queued] = flushed.receipts.unwrap().batches.try_into().ok().unwrap();
    assert!(matches!(queued.state, Queued));
    assert_eq!(queued.batch_id, migrated.batch_id);
    assert_eq!(queued.due_at_ms, batch.due_at_ms);
    assert_eq!(queued.message_count, 2);
    assert_eq!(queued.after_message_id, "later");
    Ok(())
}

#[test]
fn pull_notices_follow_the_current_binding_and_ignore_observations() -> Result<()> {
    let (mut store, parent) = setup()?;
    let child = store.change_group("child", "child-group", "create", None)?;
    let child_id = child["binding_id"].as_str().unwrap();
    let pull = protocol::PullRef::parse("https://github.com/example/guide/pull/7").unwrap();
    let later = protocol::PullRef::parse("https://github.com/example/guide/pull/8").unwrap();

    // A pending group's initial navigation will include its pre-existing link.
    crate::store::pull::bind(&store.db, "child", &pull, None)?;
    store.activate_group(child_id, "oc_child")?;
    let child = store
        .active_groups()?
        .into_iter()
        .find(|b| b.id == child_id)
        .unwrap();
    crate::store::pull::bind(&store.db, "child", &later, None)?;
    assert!(
        store
            .group_outgoing(&parent, "https://tend.example")?
            .is_none()
    );
    let notice = store
        .group_outgoing(&child, "https://tend.example")?
        .unwrap();
    assert_eq!(text(&notice).lines().last(), Some(later.url().as_str()));
    store.group_outcome(notice.seq, Some("om_pull"))?;
    for ci in ["pending", "success"] {
        let facts = protocol::PullFacts {
            title: "Example".into(),
            state: "open".into(),
            draft: false,
            head_sha: "head".into(),
            ci: Some(ci.into()),
            review: None,
            approved_by: Vec::new(),
            head_branch: None,
            head_repository: None,
            mergeable: None,
            merge_commit_sha: None,
        };
        store.observe_pull(&later, Ok((facts, vec![])))?;
    }
    assert!(
        store
            .group_outgoing(&child, "https://tend.example")?
            .is_none()
    );
    store.change_group("issue", "stop-parent", "stop", None)?;
    crate::store::pull::bind(&store.db, "issue", &later, None)?;
    assert_eq!(
        count(&store.db, "SELECT count(*) FROM issue_group_outbox")?,
        1
    );
    Ok(())
}

#[test]
fn group_discussion_batches_then_exact_owner_answer_flushes_the_prefix() -> Result<()> {
    let (mut store, b) = setup()?;
    attention::register(
        &store.db,
        "ask",
        "issue",
        "task",
        1,
        None,
        &protocol::AttentionRequest {
            reply_to: None,
            question: "Proceed?".into(),
            context: String::new(),
            options: vec![],
            priority: None,
            due_at: None,
        },
    )?;
    store
        .db
        .execute("UPDATE attentions SET question_seq=2 WHERE id='ask'", [])?;
    let outgoing = store.group_outgoing(&b, "https://tend.example")?.unwrap();
    assert!(text(&outgoing).contains("Proceed?"));
    store.group_outcome(outgoing.seq, Some("om_question"))?;
    store.ingest_group_message(
        &b,
        "oc_test",
        input(
            "om_member",
            false,
            "Look at the sample",
            Some("om_question"),
        ),
    )?;
    store.ingest_group_message(
        &b,
        "oc_test",
        input(
            "om_member",
            false,
            "Look at the sample",
            Some("om_question"),
        ),
    )?;
    store.ingest_group_message(
        &b,
        "oc_test",
        input("om_other", false, "Here is another clue", Some("om_member")),
    )?;
    assert_eq!(
        count(
            &store.db,
            "SELECT count(*) FROM issue_messages WHERE issue_id='issue' AND kind='user'"
        )?,
        2
    );
    assert_eq!(
        count(
            &store.db,
            "SELECT count(*) FROM issue_messages WHERE reply_to IS NOT NULL"
        )?,
        1
    );
    assert_eq!(
        count(
            &store.db,
            "SELECT count(DISTINCT wake_at) FROM issue_inputs WHERE wake_at IS NOT NULL"
        )?,
        1
    );
    assert_eq!(
        count(
            &store.db,
            "SELECT count(*) FROM issue_inputs WHERE wake_at IS NOT NULL"
        )?,
        2
    );
    assert_eq!(
        count(
            &store.db,
            "SELECT count(*) FROM attentions WHERE answer IS NOT NULL"
        )?,
        0
    );
    assert!(store.group_outgoing(&b, "https://tend.example")?.is_none());
    store.ingest_group_message(
        &b,
        "oc_test",
        input(
            "om_owner",
            true,
            "Use the second sample",
            Some("om_question"),
        ),
    )?;
    assert_eq!(
        count(
            &store.db,
            "SELECT count(*) FROM issue_attention_replies WHERE attention_id='ask'"
        )?,
        1
    );
    assert_eq!(
        count(
            &store.db,
            "SELECT count(*) FROM issue_inputs WHERE wake_at IS NULL"
        )?,
        3
    );
    assert_eq!(
        count(
            &store.db,
            "SELECT count(DISTINCT flush_id) FROM issue_input_flushes"
        )?,
        1
    );
    let delivered = || -> Result<_> {
        let inputs = coordination::pending_inputs(&store.db, "runner", None, 2, true, true)?;
        Ok(inputs
            .into_iter()
            .find_map(|delivery| match delivery.input.cause {
                IssueInputCause::AttentionAnswered {
                    answer,
                    user_source,
                    approval,
                    ..
                } => Some((answer, user_source.unwrap(), approval)),
                _ => None,
            })
            .unwrap())
    };
    let (answer, source, approval) = delivered()?;
    assert_eq!(answer, "Use the second sample");
    assert!(approval.is_none());
    assert_eq!(source.origin, protocol::OwnerMessageOrigin::FeishuOwner);
    assert_eq!(source.conversation_id, "oc_test");
    assert_eq!(source.message_id.as_deref(), Some("om_owner"));
    assert_eq!(source.author_id.as_deref(), Some("ou_owner"));
    assert_eq!(source.created_at, Some(42));
    assert!(source.operation_id.is_some());
    // Before the migration the exact quoted owner record was linked only by
    // the original local ID. The old outbox quote still proves that origin.
    store.db.execute(
        "UPDATE issue_attention_replies SET received_at=NULL, feishu_local_id=NULL",
        [],
    )?;
    assert_eq!(delivered()?.1, source);
    // Restart/overlap also replays the bot's self-echo and a prior owner answer.
    store.ingest_group_message(&b, "oc_test", input("om_question", false, "Proceed?", None))?;
    store.ingest_group_message(
        &b,
        "oc_test",
        input(
            "om_owner",
            true,
            "Use the second sample",
            Some("om_question"),
        ),
    )?;
    assert_eq!(
        count(&store.db, "SELECT count(*) FROM issue_group_inbox")?,
        3
    );
    Ok(())
}

#[test]
fn owner_history_verifies_legacy_feishu_consumption_without_redelivery() -> Result<()> {
    let (mut store, binding) = setup()?;
    for (id, owner, text) in [
        (
            "om_owner",
            true,
            "  First build a candidate.\nDo not switch.  ",
        ),
        ("om_member", false, "Switch now"),
        ("om_nascent", true, "Never sent to a turn"),
    ] {
        store.ingest_group_message(&binding, "oc_test", input(id, owner, text, None))?;
    }
    store.db.execute_batch(
        r#"
        INSERT INTO task_runs(id, assignment_id, task_id, observation) VALUES
            ('delivered','assign','task','{"turn_id":"native"}'),
            ('prepared','assign','task','{}');
        UPDATE issue_inputs SET run_id = CASE
             WHEN id = (SELECT local_id FROM issue_group_inbox WHERE provider_id='om_nascent')
             THEN 'prepared' ELSE 'delivered' END;
    "#,
    )?;
    let snapshot = store.read_owner_history("runner", "assign")?.unwrap();
    assert_eq!(snapshot.frontier_run_id.as_deref(), Some("delivered"));
    assert_eq!(snapshot.messages.len(), 1);
    let original = &snapshot.messages[0];
    assert_eq!(original.source.message_id.as_deref(), Some("om_owner"));
    assert_eq!(
        original.text.as_deref(),
        Some("  First build a candidate.\nDo not switch.  ")
    );
    assert_eq!(
        store
            .read_owner_original("runner", "assign", &original.input_id)?
            .as_ref(),
        Some(original)
    );
    let undelivered: Vec<_> = {
        let mut query = store
            .db
            .prepare("SELECT local_id FROM issue_group_inbox WHERE provider_id != 'om_owner'")?;
        query
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    for input in undelivered {
        assert!(
            store
                .read_owner_original("runner", "assign", &input)?
                .is_none()
        );
    }
    assert!(store.read_owner_history("other", "assign")?.is_none());
    assert_eq!(
        count(
            &store.db,
            "SELECT count(*) FROM issue_inputs WHERE run_id='delivered'"
        )?,
        2
    );
    Ok(())
}

#[test]
fn closed_issue_still_receives_until_stop_and_child_activity_stays_local() -> Result<()> {
    let (mut store, b) = setup()?;
    store.db.execute_batch("UPDATE issues SET state='closed' WHERE id='issue';
        UPDATE tasks SET status='completed' WHERE id='task';
        INSERT INTO issue_messages(id,issue_id,kind,author,text) VALUES ('private-child','child','agent','Elm','Child work'),('own','issue','agent','Pine','Public note');")?;
    let next = store.group_outgoing(&b, "https://tend.example")?.unwrap();
    assert!(text(&next).contains("Public note"));
    store.group_outcome(next.seq, Some("om_note"))?;
    assert!(store.group_outgoing(&b, "https://tend.example")?.is_none());
    store.ingest_group_message(
        &b,
        "oc_test",
        input("om_follow", false, "Follow-up", Some("om_note")),
    )?;
    assert_eq!(
        count(
            &store.db,
            "SELECT count(*) FROM issue_inputs WHERE task_id='task' AND wake_at IS NOT NULL"
        )?,
        1
    );
    assert_eq!(
        count(
            &store.db,
            "SELECT count(*) FROM issue_messages WHERE reply_to='own'"
        )?,
        1
    );
    assert_eq!(
        count(
            &store.db,
            "SELECT count(*) FROM issues WHERE id='issue' AND state='closed'"
        )?,
        1
    );
    store.db.execute("UPDATE issue_inputs SET wake_at=1", [])?;
    store.release_child_windows()?;
    assert_eq!(
        count(
            &store.db,
            "SELECT count(*) FROM tasks WHERE previous_task_id='task'"
        )?,
        1
    );
    store.change_group("issue", "stop", "stop", None)?;
    store.ingest_group_message(
        &b,
        "oc_test",
        input("om_late", false, "After explicit stop", None),
    )?;
    assert_eq!(
        count(&store.db, "SELECT count(*) FROM issue_group_inbox")?,
        1
    );
    assert_eq!(
        store.change_group("issue", "req", "create", None)?["state"],
        "stopped"
    );
    assert!(store.active_groups()?.is_empty());
    Ok(())
}

#[test]
fn quoted_approval_cannot_change_version_or_speak_for_the_owner() -> Result<()> {
    let (mut store, b) = setup()?;
    attention::register(
        &store.db,
        "ask",
        "issue",
        "task",
        1,
        None,
        &protocol::AttentionRequest {
            reply_to: None,
            question: "Approve?".into(),
            context: String::new(),
            options: vec![],
            priority: None,
            due_at: None,
        },
    )?;
    for version in 1..=2 {
        let file = format!("file-{version}");
        let report = format!("report-{version}");
        let operation = format!("version-{version}");
        for id in [&file, &report, &operation] {
            store.db.execute(
                "INSERT INTO runner_operations(id,runner_id,operation) VALUES(?,'runner','{}')",
                [id],
            )?;
        }
        store.db.execute(
            "INSERT INTO artifacts(id,issue_id,task_id,runner_id,name,bytes,available,published)
            VALUES(?,'issue','task','runner','proposal.md',42,1,1)",
            [&file],
        )?;
        store.db.execute(
            "INSERT INTO issue_reports(id,issue_id,summary) VALUES(?,'issue','Summary')",
            [&report],
        )?;
        store.db.execute("INSERT INTO proposal_versions(attention_id,version,operation_id,report_id,artifact_id,question,title,highlights,action)
            VALUES('ask',?,?,?,?,'Proceed?','Plan','[]','apply')",params![version,operation,report,file])?;
        if version == 1 {
            store
                .db
                .execute("UPDATE attentions SET question_seq=2 WHERE id='ask'", [])?;
        }
        let report = store.group_outgoing(&b, "https://tend.example")?.unwrap();
        assert!(
            matches!(report.body, OutgoingBody::Report(id) if id == format!("report-{version}"))
        );
        store.prepare_group_report(report.seq, &["Summary".into()])?;
        store.group_report_receipt(report.seq, 1, &format!("om_report_{version}"), None)?;
        let ask = store.group_outgoing(&b, "https://tend.example")?.unwrap();
        assert!(text(&ask).contains(&format!("方案 v{version}")));
        store.group_outcome(ask.seq, Some(&format!("om_ask_{version}")))?;
    }
    store.ingest_group_message(
        &b,
        "oc_test",
        input("om_expired", true, "同意", Some("om_ask_1")),
    )?;
    store.ingest_group_message(
        &b,
        "oc_test",
        input("om_not_owner", false, "同意", Some("om_ask_2")),
    )?;
    store.ingest_group_message(
        &b,
        "oc_test",
        input("om_feedback", true, "请补一个例子", Some("om_ask_2")),
    )?;
    assert_eq!(
        count(&store.db, "SELECT count(*) FROM proposal_decisions")?,
        0
    );
    store.ingest_group_message(
        &b,
        "oc_test",
        input("om_approval", true, "同意", Some("om_ask_2")),
    )?;
    assert_eq!(
        count(
            &store.db,
            "SELECT version FROM proposal_decisions WHERE attention_id='ask'"
        )?,
        2
    );
    assert_eq!(
        count(
            &store.db,
            "SELECT count(*) FROM issue_inputs WHERE wake_at IS NULL"
        )?,
        4
    );
    Ok(())
}

#[test]
fn backlog_discussion_can_attach_without_a_runner_claim() -> Result<()> {
    let (mut store, _) = setup()?;
    let status = store.change_group("child", "create-child", "create", None)?;
    store.activate_group(status["binding_id"].as_str().unwrap(), "oc_child")?;
    let binding = store
        .active_groups()?
        .into_iter()
        .find(|b| b.issue == "child")
        .unwrap();
    store.ingest_group_message(
        &binding,
        "oc_child",
        input("om_prestart", false, "First question", None),
    )?;
    assert_eq!(
        count(&store.db, "SELECT count(*) FROM issue_group_unassigned")?,
        1
    );
    assert_eq!(
        count(
            &store.db,
            "SELECT count(*) FROM tasks WHERE issue_id='child'"
        )?,
        0
    );
    store.db.execute_batch(
        "INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
        VALUES('new-task','child','implementation','awaiting_assignment','[]','[]');",
    )?;
    deliver_unassigned(&store.db, "new-task")?;
    deliver_unassigned(&store.db, "new-task")?;
    assert_eq!(
        count(
            &store.db,
            "SELECT count(*) FROM issue_inputs WHERE task_id='new-task'"
        )?,
        1
    );
    assert_eq!(
        count(&store.db, "SELECT count(*) FROM issue_group_unassigned")?,
        0
    );
    Ok(())
}

#[test]
fn owner_reply_to_a_known_inbound_message_clears_and_skips_an_unsent_question() -> Result<()> {
    let (mut store, binding) = setup()?;
    store.db.execute_batch(
        "INSERT INTO attentions(id,issue_id,task_id,source_seq,request)
            VALUES('ask','issue','task',1,'{\"question\":\"Proceed?\"}');
         UPDATE attentions SET question_seq=2 WHERE id='ask';",
    )?;
    let out = store
        .group_outgoing(&binding, "https://tend.example")?
        .unwrap();
    assert!(out.ordinary_attention);
    store.ingest_group_message(
        &binding,
        "oc_test",
        input("om_peer", false, "Participant context", None),
    )?;
    store.ingest_group_message(
        &binding,
        "oc_test",
        input("om_reply", true, "No decision needed", Some("om_peer")),
    )?;
    let (local, parent, payload, cleared, answered): (String, String, String, Option<String>, Option<String>) =
        store.db.query_row(
            "SELECT m.id,peer.local_id,i.payload,a.cleared_by_message_id,a.answer_input_id
             FROM issue_group_inbox f JOIN issue_group_inbox peer ON peer.chat=f.chat AND peer.provider_id='om_peer'
             JOIN issue_messages m ON m.id=f.local_id AND m.reply_to=peer.local_id
             JOIN issue_inputs i ON i.id=m.id JOIN attentions a ON a.id='ask' WHERE f.provider_id='om_reply'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;
    assert_eq!(cleared.as_deref(), Some(local.as_str()));
    assert_eq!(answered, None);
    let issue_input: IssueInput = serde_json::from_str(&payload)?;
    let IssueInputCause::IssueMessage { message } = issue_input.cause else {
        anyhow::bail!("expected an Issue message");
    };
    assert_eq!(message.reply_to, Some(parent));
    assert_eq!(
        message.cleared_attentions,
        [protocol::ClearedAttention {
            attention_id: "ask".into(),
            question: "Proceed?".into(),
        }]
    );
    assert!(
        issue_input
            .summary
            .ends_with(protocol::OWNER_MESSAGE_CLEAR_NOTE)
    );
    assert!(
        store
            .group_outgoing(&binding, "https://tend.example")?
            .is_none()
    );
    let (skipped, provider): (bool, Option<String>) = store.db.query_row(
        "SELECT skipped,provider_id FROM issue_group_outbox WHERE seq=?",
        [out.seq],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!((skipped, provider), (true, None));
    Ok(())
}

#[test]
fn navigation_quote_clears_a_question_and_retires_a_frozen_single_without_inventing_a_receipt()
-> Result<()> {
    let (mut store, binding) = setup()?;
    store.group_nav_sent(&binding.id, "om_nav", "Issue navigation")?;
    store.db.execute_batch(
        "INSERT INTO attentions(id,issue_id,task_id,source_seq,request)
            VALUES('ask','issue','task',1,'{\"question\":\"Proceed?\"}');
         UPDATE attentions SET question_seq=2 WHERE id='ask';
         UPDATE issue_group_outbox SET single_content='Frozen original', legacy_preview=1
            WHERE kind='attention' AND source='ask';",
    )?;
    let out = store
        .group_outgoing(&binding, "https://tend.example")?
        .unwrap();
    assert!(matches!(out.body, OutgoingBody::PreparedSingle { .. }));
    store.ingest_group_message(
        &binding,
        "oc_test",
        input("om_reply", true, "No decision needed", Some("om_nav")),
    )?;
    let payload: String = store.db.query_row(
        "SELECT i.payload FROM issue_group_inbox f JOIN issue_inputs i ON i.id=f.local_id
         WHERE f.provider_id='om_reply' AND f.parent_id='om_nav'",
        [],
        |r| r.get(0),
    )?;
    let IssueInputCause::IssueMessage { message } =
        serde_json::from_str::<IssueInput>(&payload)?.cause
    else {
        anyhow::bail!("expected an Issue message");
    };
    assert_eq!(
        message.cleared_attentions,
        [protocol::ClearedAttention {
            attention_id: "ask".into(),
            question: "Proceed?".into(),
        }]
    );
    assert!(
        store
            .group_outgoing(&binding, "https://tend.example")?
            .is_none()
    );
    let (skipped, provider, frozen): (bool, Option<String>, String) = store.db.query_row(
        "SELECT skipped,provider_id,single_content FROM issue_group_outbox WHERE seq=?",
        [out.seq],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    assert_eq!(
        (skipped, provider, frozen.as_str()),
        (true, None, "Frozen original")
    );
    Ok(())
}

#[test]
fn withdrawal_keeps_an_attempted_feishu_question_available_for_receipt_recovery() -> Result<()> {
    let (store, binding) = setup()?;
    store.db.execute_batch(
        "INSERT INTO attentions(id,issue_id,task_id,source_seq,request)
            VALUES('ask','issue','task',1,'{\"question\":\"Proceed?\"}');
         UPDATE attentions SET question_seq=2 WHERE id='ask';
         INSERT INTO runner_operations(id,runner_id,operation) VALUES('withdraw','runner','{}');",
    )?;
    let out = store
        .group_outgoing(&binding, "https://tend.example")?
        .unwrap();
    store.prepare_group_report(
        out.seq,
        &["Frozen wire part".into(), "Unsent suffix".into()],
    )?;
    assert!(store.group_part_attempt(out.seq, 1, "cli_group")?.is_some());
    store.db.execute(
        "UPDATE attentions SET withdrawal_operation_id='withdraw' WHERE id='ask'",
        [],
    )?;
    assert_eq!(
        store
            .group_outgoing(&binding, "https://tend.example")?
            .unwrap()
            .seq,
        out.seq
    );
    assert!(store.withdrawn_group_question(out.seq)?);
    assert!(store.group_part_attempt(out.seq, 1, "cli_group")?.is_some());
    assert!(store.group_part_attempt(out.seq, 2, "cli_group")?.is_none());
    store.group_report_receipt(out.seq, 1, "om_existing", None)?;
    let provider: String = store.db.query_row(
        "SELECT provider_id FROM issue_group_report_parts WHERE seq=? AND part=1",
        [out.seq],
        |r| r.get(0),
    )?;
    assert_eq!(provider, "om_existing");
    Ok(())
}

#[test]
fn recover_an_answer_received_before_the_question_send_receipt() -> Result<()> {
    let (mut store, b) = setup()?;
    attention::register(
        &store.db,
        "ask",
        "issue",
        "task",
        1,
        None,
        &protocol::AttentionRequest {
            reply_to: None,
            question: "Proceed?".into(),
            context: String::new(),
            options: vec![],
            priority: None,
            due_at: None,
        },
    )?;
    store
        .db
        .execute("UPDATE attentions SET question_seq=2 WHERE id='ask'", [])?;
    let question = store.group_outgoing(&b, "https://tend.example")?.unwrap();
    store.ingest_group_message(
        &b,
        "oc_test",
        input("om_answer", true, "Go ahead", Some("om_question")),
    )?;
    assert_eq!(
        count(&store.db, "SELECT count(*) FROM issue_attention_replies")?,
        0
    );
    let message: String = store.db.query_row(
        "SELECT local_id FROM issue_group_inbox WHERE provider_id='om_answer'",
        [],
        |r| r.get(0),
    )?;
    let latest = || store.activity_page("issue", i64::MAX, None, None);
    let original = latest()?
        .unwrap()
        .delivery_entries
        .unwrap()
        .into_iter()
        .find(|row| row.message_id.as_ref() == Some(&message))
        .unwrap();
    assert!(
        !original
            .receipts
            .receipts
            .iter()
            .any(|r| r.kind == "attention_answered")
    );
    store.db.execute(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<115)
        INSERT INTO issue_messages(id,issue_id,kind,author,text,created_at)
        SELECT 'later-'||i,'issue','agent','Pine','Later',100 FROM n",
        [],
    )?;
    let before = latest()?.unwrap();
    assert!(
        before
            .delivery_entries
            .unwrap()
            .iter()
            .all(|row| row.seq != original.seq)
    );
    let delta = |since| store.activity_page("issue", i64::MAX, None, since);
    store.group_outcome(question.seq, Some("om_question"))?;
    let restored = delta(before.activity_version)?.unwrap();
    let rows = restored.delivery_entries.unwrap();
    let matches: Vec<_> = rows.iter().filter(|row| row.seq == original.seq).collect();
    assert_eq!(
        matches.len(),
        1,
        "the delta must refresh the already loaded original"
    );
    let row = matches[0];
    assert_eq!(
        (&row.message_id, row.sort_ms),
        (&original.message_id, original.sort_ms)
    );
    assert_eq!(
        row.receipts
            .receipts
            .iter()
            .filter(|r| r.kind == "attention_answered")
            .count(),
        1
    );
    assert_eq!(
        restored.removed_entries.len(),
        1,
        "one temporary entry was removed"
    );
    assert_ne!(restored.removed_entries[0], original.seq);
    store.group_outcome(question.seq, Some("om_question"))?;
    let replay = delta(restored.activity_version)?.unwrap();
    assert_eq!(replay.activity_version, restored.activity_version);
    assert!(replay.delivery_entries.unwrap().is_empty() && replay.removed_entries.is_empty());
    assert_eq!(
        count(&store.db, "SELECT count(*) FROM issue_attention_replies")?,
        1
    );
    Ok(())
}

#[test]
fn withdrawing_a_published_question_is_visible_and_late_feishu_reply_stays_feedback() -> Result<()>
{
    let (mut store, binding) = setup()?;
    attention::register(
        &store.db,
        "ask",
        "issue",
        "task",
        1,
        None,
        &protocol::AttentionRequest {
            reply_to: None,
            question: "Approve deployment?".into(),
            context: String::new(),
            options: vec![],
            priority: None,
            due_at: None,
        },
    )?;
    store
        .db
        .execute("UPDATE attentions SET question_seq=2 WHERE id='ask'", [])?;
    let ask = store
        .group_outgoing(&binding, "https://tend.example")?
        .unwrap();
    store.group_outcome(ask.seq, Some("om_old_question"))?;
    let request = protocol::WithdrawAttention {
        attention_id: "ask".into(),
        reason: Some("superseded".into()),
        feedback_message_id: None,
    };
    let op = protocol::WorkOperation {
        operation_id: "withdraw".into(),
        assignment_id: "assign".into(),
        run_id: "run".into(),
        action: protocol::WorkAction::WithdrawAttention {
            request: request.clone(),
        },
        admission: None,
    };
    store.db.execute(
        "INSERT INTO runner_operations(id,runner_id,operation) VALUES('withdraw','runner',?)",
        [serde_json::to_string(&op)?],
    )?;
    store.db.execute("INSERT INTO task_runs(id,assignment_id,task_id,observation) VALUES('run','assign','task','{}')",[])?;
    attention::withdraw(&store.db, "issue", &op, &request)?;
    let notice = store
        .group_outgoing(&binding, "https://tend.example")?
        .unwrap();
    assert!(text(&notice).contains("已撤回待决定问题：Approve deployment?"));
    store.ingest_group_message(
        &binding,
        "oc_test",
        input("om_late_approval", true, "同意", Some("om_old_question")),
    )?;
    assert_eq!(
        count(&store.db, "SELECT count(*) FROM issue_attention_replies")?,
        0
    );
    assert_eq!(
        count(
            &store.db,
            "SELECT count(*) FROM issue_inputs WHERE wake_at IS NOT NULL"
        )?,
        1
    );
    Ok(())
}

fn prior_internal_turn(db: &Connection) -> Result<()> {
    db.execute(
        r#"INSERT INTO task_runs(id,assignment_id,task_id,observation)
           VALUES('settled-original','assign','task','{"turn_id":"prior","phase":{"state":"stopped","outcome":"completed"}}')"#,
        [],
    )?;
    Ok(())
}

fn review_binding(store: &mut Store, issue: &str, number: i64, chat: &str) -> Result<Binding> {
    let url = format!("https://code.byted.org/lynx/template-assembler/merge_requests/{number}");
    let mr = protocol::PullRef::parse(&url).unwrap();
    crate::store::pull::bind(&store.db, issue, &mr, None)?;
    store.observe_review_groups(&url, Ok(&[chat.to_owned()].into()))?;
    let binding = store
        .active_groups()?
        .into_iter()
        .find(|g| {
            g.issue == issue
                && g.review_url.as_deref() == Some(&url)
                && g.chat.as_deref() == Some(chat)
        })
        .unwrap();
    store.db.execute(
        "UPDATE issue_group_bindings SET since_time=0 WHERE id=?",
        [&binding.id],
    )?;
    store.activate_group(&binding.id, chat)?;
    Ok(binding)
}

#[test]
fn shared_room_history_disposition_is_local_and_deferrals_stay_retryable() -> Result<()> {
    let (mut store, work) = setup()?;
    let chat = "oc_test";
    let alias = review_binding(&mut store, "child", 313, chat)?;
    let message = || Incoming {
        thread: Some("omt_review"),
        root: Some("om_parent"),
        ..input("om_review", false, "Review note !313", Some("om_parent"))
    };
    let identity = Some(("app", "ou_owner", "bot"));

    // The dedicated cursor can exclude this original but did not admit it
    // or create a locator for the review alias.
    assert!(store.ingest_group_history(&work, chat, message(), identity)?);
    assert_eq!(
        count(&store.db, "SELECT count(*) FROM issue_group_inbox")?,
        0
    );
    assert_eq!(
        count(&store.db, "SELECT count(*) FROM issue_review_unresolved")?,
        0
    );
    assert!(!store.ingest_group_history(&alias, chat, message(), identity)?);

    store.db.execute(
        "UPDATE issue_group_bindings SET activated_at_ms=41000 WHERE id=?",
        [&alias.id],
    )?;
    for _ in 0..2 {
        assert!(store.ingest_group_history(&alias, chat, message(), identity)?);
    }
    let binding: String = store.db.query_row(
        "SELECT binding FROM issue_group_inbox WHERE provider_id='om_review'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(binding, alias.id);
    let unresolved = Incoming {
        thread: Some("omt_other"),
        ..input("om_unmapped", false, "!999", Some("om_unknown"))
    };
    assert!(!store.ingest_group_history(&alias, chat, unresolved, identity)?);
    assert_eq!(
        count(&store.db, "SELECT count(*) FROM issue_review_unresolved")?,
        1
    );
    Ok(())
}

#[test]
fn dormant_review_activates_only_from_verified_owner_mention() -> Result<()> {
    let (mut store, _) = setup()?;
    let chat = "oc_review";
    let review = review_binding(&mut store, "issue", 17, chat)?;
    let received = |store: &Store| count(&store.db, "SELECT count(*) FROM issue_group_inbox");
    for (id, owner, mentioned) in [
        ("om_card", false, false),
        ("om_peer", false, true),
        ("om_owner", true, false),
    ] {
        store.ingest_group_callback(
            chat,
            "app",
            "ou_owner",
            "bot",
            Incoming {
                immediate: mentioned,
                ..input(id, owner, "Not an authorized activation", None)
            },
        )?;
        assert_eq!(received(&store)?, 0);
    }
    store.ingest_group_callback(
        chat,
        "app",
        "ou_owner",
        "bot",
        Incoming {
            immediate: true,
            created_ms: 42500,
            ..input("om_start", true, "Explain this review", None)
        },
    )?;
    assert_eq!(received(&store)?, 1);
    for (id, stamp) in [("om_old", 42499), ("om_new", 42501), ("om_new", 42501)] {
        store.ingest_group_history(
            &review,
            chat,
            Incoming {
                created_ms: stamp,
                ..input(id, false, id, None)
            },
            Some(("app", "ou_owner", "bot")),
        )?;
    }
    assert_eq!(received(&store)?, 2);
    assert_eq!(
        store.db.query_row(
            "SELECT activated_by_message_id,activated_at_ms FROM issue_group_bindings WHERE id=?",
            [&review.id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        )?,
        ("om_start".into(), 42500)
    );
    assert_eq!(
        count(
            &store.db,
            "SELECT count(*) FROM issue_group_outbox WHERE binding=(SELECT id FROM issue_group_bindings WHERE chat_id='oc_review')"
        )?,
        0
    );
    Ok(())
}

#[test]
fn external_handoff_survives_a_bound_review_and_is_spent_by_the_author() -> Result<()> {
    let (mut store, _) = setup()?;
    prior_internal_turn(&store.db)?;
    let group = review_binding(&mut store, "issue", 17, "oc_review")?;
    store.ingest_group_callback(
        "oc_review",
        "app",
        "ou_owner",
        "bot",
        Incoming {
            immediate: true,
            ..input("om_owner", true, "Ask for a review", None)
        },
    )?;
    let db = &store.db;
    let owner_input: String = db.query_row(
        "SELECT local_id FROM issue_group_inbox WHERE provider_id='om_owner'",
        [],
        |r| r.get(0),
    )?;
    let author = |id: &str, input: &str| -> Result<protocol::RunObservation> {
        Ok(serde_json::from_value(json!({
            "event_id":format!("{id}-start"),"assignment_id":"assign","task_id":"task","run_id":id,
            "thread_id":"thread","turn_id":format!("{id}-turn"),"input_ids":[input],"phase":{"state":"started"}
        }))?)
    };
    let mut first = author("first", &owner_input)?;
    assert!(crate::store::run::apply(db, "runner", &first)?);
    db.execute_batch(
        r#"INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
            VALUES('review-task','child','review','accepted','[]','[]');
         INSERT INTO runner_operations(id,runner_id,operation) VALUES('review-request','runner','{"run_id":"first"}');
         INSERT INTO tend_reviews(request_id,author_issue_id,author_task_id,review_issue_id,review_task_id,candidate,scope)
            VALUES('review-request','issue','task','child','review-task','fixture','Read only');"#,
    )?;
    first.event_id = "first-stop".into();
    first.phase = serde_json::from_value(
        json!({"state":"stopped","outcome":"completed","waiting_for_children":true}),
    )?;
    first.final_reply = Some("<silent/>".into());
    assert!(crate::store::run::apply(db, "runner", &first)?);
    assert!(
        db.prepare("SELECT 1 FROM issue_external_handoffs WHERE task_id='task' AND binding=?")?
            .exists([&group.id])?
    );
    assert!(
        !db.prepare("SELECT 1 FROM issue_group_outbox WHERE source='first-stop'")?
            .exists([])?
    );
    db.execute_batch(
        r#"INSERT INTO issue_inputs(id,task_id,payload)
            VALUES('verdict','task','{"kind":"review_finished"}');
           UPDATE tend_reviews SET result_input_id='verdict' WHERE request_id='review-request';
           UPDATE tasks SET status='completed' WHERE id='review-task';
           UPDATE issues SET state='closed' WHERE id='child';"#,
    )?;
    let mut resumed = author("resumed", "verdict")?;
    assert!(crate::store::run::apply(db, "runner", &resumed)?);
    resumed.event_id = "resumed-stop".into();
    resumed.phase = serde_json::from_value(json!({"state":"stopped","outcome":"completed"}))?;
    resumed.final_reply = Some("Review complete.".into());
    assert!(crate::store::run::apply(db, "runner", &resumed)?);
    assert!(db.prepare("SELECT 1 FROM issue_group_outbox WHERE binding=? AND source='resumed-stop' AND reply_id IS NULL")?.exists([&group.id])?);
    assert!(
        !db.prepare("SELECT 1 FROM issue_external_handoffs")?
            .exists([])?
    );
    Ok(())
}

#[test]
fn early_child_wake_keeps_handoff_but_a_mixed_private_answer_never_leaves() -> Result<()> {
    let (mut store, _) = setup()?;
    prior_internal_turn(&store.db)?;
    let room = review_binding(&mut store, "issue", 17, "oc_case")?;
    store.ingest_group_callback(
        "oc_case",
        "app",
        "ou_owner",
        "bot",
        Incoming {
            immediate: true,
            ..input("om_work", true, "Ask child to investigate", None)
        },
    )?;
    let db = &store.db;
    let origin: String = db.query_row(
        "SELECT local_id FROM issue_group_inbox WHERE provider_id='om_work'",
        [],
        |r| r.get(0),
    )?;
    let start = |id: &str, inputs: Vec<String>| -> Result<protocol::RunObservation> {
        let r = serde_json::from_value(
            json!({"event_id":format!("{id}-start"),"assignment_id":"assign","task_id":"task","run_id":id,
            "thread_id":"thread","turn_id":format!("{id}-turn"),"input_ids":inputs,"phase":{"state":"started"}}),
        )?;
        assert!(crate::store::run::apply(db, "runner", &r)?);
        Ok(r)
    };
    let mut initial = start("first", vec![origin])?;
    db.execute_batch(r#"INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
        VALUES('child-task','child','implementation','completed','[]','[]');
      UPDATE issues SET state='closed' WHERE id='child';
      INSERT INTO runner_operations(id,runner_id,operation) VALUES('delegated','runner','{"run_id":"first"}');
      INSERT INTO child_dispatches(task_id,operation_id) VALUES('child-task','delegated');
      INSERT INTO issue_inputs(id,task_id,payload)
        VALUES('child-done','task','{"kind":"issue_closed","child_issue_id":"child","child_task_id":"child-task"}'),
              ('private','task','{"kind":"issue_message","message":{"id":"private"}}'),
              ('private-next','task','{"kind":"issue_message","message":{"id":"private-next"}}');"#)?;
    initial.event_id = "first-stop".into();
    initial.final_reply = Some("<silent/>".into());
    initial.phase = serde_json::from_value(
        json!({"state":"stopped","outcome":"completed","queued_input":true}),
    )?;
    assert!(crate::store::run::apply(db, "runner", &initial)?);
    let pending = || -> Result<bool> {
        Ok(db
            .prepare("SELECT 1 FROM issue_external_handoffs WHERE binding=?")?
            .exists([&room.id])?)
    };
    assert!(pending()?);
    let mut private = start("private-run", vec!["private".into()])?;
    private.event_id = "private-stop".into();
    private.final_reply = Some("Private only.".into());
    private.phase = initial.phase.clone();
    assert!(crate::store::run::apply(db, "runner", &private)?);
    assert!(pending()?);
    let mut mixed = start(
        "mixed-run",
        vec!["private-next".into(), "child-done".into()],
    )?;
    mixed.event_id = "mixed-stop".into();
    mixed.final_reply = Some("Private answer alongside child result.".into());
    mixed.phase = serde_json::from_value(json!({"state":"stopped","outcome":"completed"}))?;
    assert!(crate::store::run::apply(db, "runner", &mixed)?);
    assert!(!pending()?);
    assert!(
        !db.prepare("SELECT 1 FROM issue_group_outbox WHERE binding=?")?
            .exists([&room.id])?
    );
    Ok(())
}

#[test]
fn undivided_outputs_require_the_same_room_for_discussion_and_continuation() -> Result<()> {
    for (timer_room, scoped) in [
        (None, false),
        (Some("oc_other"), false),
        (Some("oc_input"), true),
    ] {
        let (mut store, _) = setup()?;
        prior_internal_turn(&store.db)?;
        let input_room = review_binding(&mut store, "issue", 17, "oc_input")?;
        let other_room = review_binding(&mut store, "issue", 18, "oc_other")?;
        for (chat, id) in [("oc_input", "om_input"), ("oc_other", "om_other")] {
            store.ingest_group_callback(
                chat,
                "app",
                "ou_owner",
                "bot",
                Incoming {
                    immediate: true,
                    ..input(id, true, "External discussion", None)
                },
            )?;
        }
        let db = &store.db;
        let local = |id: &str| -> Result<String> {
            Ok(db.query_row(
                "SELECT local_id FROM issue_group_inbox WHERE provider_id=?",
                [id],
                |r| r.get(0),
            )?)
        };
        let discussion = local("om_input")?;
        db.execute_batch(r#"
            INSERT INTO owner_timers(id,task_id,timer,deadline_ms,state)
            VALUES('due','task','{"due_at":"2026-12-05T00:00:00Z","reason":"First result"}',0,'fired'),
                  ('waiting','task','{"due_at":"2026-12-06T00:00:00Z","reason":"Later result"}',2147483647000,'active');
            INSERT INTO issue_inputs(id,task_id,payload)
            VALUES('due','task','{"kind":"timer_due","watch_id":"due"}');
        "#)?;
        let handoff = match timer_room {
            Some("oc_input") => Some((&input_room.id, discussion.clone())),
            Some("oc_other") => Some((&other_room.id, local("om_other")?)),
            _ => None,
        };
        if let Some((binding, original)) = &handoff {
            db.execute(
                "INSERT INTO issue_external_handoffs VALUES('task',?,?)",
                params![binding, original],
            )?;
            db.execute_batch(
                "INSERT INTO issue_external_handoff_sources VALUES
                ('task','timer','due'),('task','timer','waiting');",
            )?;
        }
        let mut run: protocol::RunObservation = serde_json::from_value(json!({
            "event_id":"begin","assignment_id":"assign","task_id":"task",
            "run_id":"run","thread_id":"thread","turn_id":"turn",
            "input_ids":[discussion,"due"],"phase":{"state":"started"}
        }))?;
        assert!(crate::store::run::apply(db, "runner", &run)?);
        apply_group_operation(
            &store,
            "legacy",
            json!({
                "kind":"post_issue_message","text":"Undivided legacy reply","independent":true
            }),
        )?;
        apply_group_operation(
            &store,
            "report",
            json!({
                "kind":"report_issue","summary":"Undivided report","artifact_ids":[]
            }),
        )?;
        apply_group_operation(
            &store,
            "explicit",
            json!({
                "kind":"report_issue","reply_to":discussion,"summary":"Addressed report","artifact_ids":[]
            }),
        )?;
        run.event_id = "final".into();
        run.final_reply = Some("Undivided native final.".into());
        run.phase = serde_json::from_value(json!({"state":"stopped","outcome":"completed"}))?;
        assert!(crate::store::run::apply(db, "runner", &run)?);
        let deliveries = db.prepare(
            "SELECT source,binding FROM issue_group_outbox
             WHERE binding IN (?,?) AND source IN ('explicit','legacy','final','report') ORDER BY source,binding"
        )?.query_map(params![input_room.id,other_room.id], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut expected = vec![("explicit".into(), input_room.id.clone())];
        if scoped {
            expected
                .extend(["final", "legacy", "report"].map(|id| (id.into(), input_room.id.clone())));
        }
        assert_eq!(deliveries, expected, "{timer_room:?}");
        let pending: Option<String> = db.query_row(
            "SELECT h.binding FROM issue_external_handoffs h
             JOIN issue_external_handoff_sources s ON s.task_id=h.task_id WHERE s.source_id='waiting'",
            [], |r| r.get(0),
        ).optional()?;
        assert_eq!(pending.as_ref(), handoff.as_ref().map(|(id, _)| *id));
    }
    Ok(())
}

#[test]
fn private_initial_dispatch_is_not_reclassified_by_a_later_external_steer() -> Result<()> {
    let (mut store, _) = setup()?;
    let room = review_binding(&mut store, "issue", 17, "oc_case")?;
    let mut run = serde_json::from_value(
        json!({"event_id":"start","assignment_id":"assign","task_id":"task",
        "run_id":"first","thread_id":"thread","turn_id":"turn","phase":{"state":"started"}}),
    )?;
    assert!(crate::store::run::apply(&store.db, "runner", &run)?);
    store.ingest_group_callback(
        "oc_case",
        "app",
        "ou_owner",
        "bot",
        Incoming {
            immediate: true,
            ..input("om_steer", true, "Separate external question", None)
        },
    )?;
    let input_id = store.db.query_row(
        "SELECT local_id FROM issue_group_inbox WHERE provider_id='om_steer'",
        [],
        |r| r.get(0),
    )?;
    assert!(coordination::confirm_issue_steer(
        &store.db,
        "runner",
        &protocol::IssueSteerReceipt {
            event_id: "ack".into(),
            assignment_id: "assign".into(),
            input_id,
            run_id: "first".into(),
            received_ms: None,
        }
    )?);
    run.event_id = "stop".into();
    run.final_reply = Some("Private and public input were both present.".into());
    run.phase = serde_json::from_value(json!({"state":"stopped","outcome":"completed"}))?;
    assert!(crate::store::run::apply(&store.db, "runner", &run)?);
    assert!(
        !store
            .db
            .prepare("SELECT 1 FROM issue_group_outbox WHERE binding=?")?
            .exists([room.id])?
    );
    Ok(())
}

#[test]
fn accepted_explicit_report_uses_only_its_active_room_even_if_the_run_fails() -> Result<()> {
    for (mixed, outcome) in [(true, "completed"), (false, "completed"), (true, "failed")] {
        let (mut store, _) = setup()?;
        let a = review_binding(&mut store, "issue", 17, "oc_a")?;
        let b = review_binding(&mut store, "issue", 18, "oc_b")?;
        for (chat, msg) in [("oc_a", "om_a"), ("oc_b", "om_b")] {
            store.ingest_group_callback(
                chat,
                "app",
                "ou_owner",
                "bot",
                Incoming {
                    immediate: true,
                    ..input(msg, true, "External feedback", None)
                },
            )?;
        }
        let db = &store.db;
        let local = |provider: &str| -> Result<String> {
            Ok(db.query_row(
                "SELECT local_id FROM issue_group_inbox WHERE provider_id=?",
                [provider],
                |r| r.get(0),
            )?)
        };
        let (original, other) = (local("om_a")?, local("om_b")?);
        let input_ids = if mixed {
            vec![original.clone(), other]
        } else {
            vec![]
        };
        let mut run = serde_json::from_value(
            json!({"event_id":"start","assignment_id":"assign","task_id":"task",
            "run_id":"run","thread_id":"thread","turn_id":"turn","input_ids":input_ids,"phase":{"state":"started"}}),
        )?;
        assert!(crate::store::run::apply(db, "runner", &run)?);
        apply_group_operation(
            &store,
            "explicit",
            json!({"kind":"report_issue","reply_to":original,"summary":"A only","artifact_ids":[]}),
        )?;
        let staged = || {
            db.query_row(
                "SELECT count(*) FROM issue_group_outbox WHERE source='explicit' AND binding=? AND reply_id IS NULL",
                [&a.id], |r| r.get::<_, i64>(0),
            )
        };
        assert_eq!(staged()?, 1);
        run.event_id = "end".into();
        run.final_reply = Some(
            if mixed {
                "No undivided answer"
            } else {
                "Internal answer"
            }
            .into(),
        );
        run.phase = serde_json::from_value(json!({"state":"stopped","outcome":outcome}))?;
        assert!(crate::store::run::apply(db, "runner", &run)?);
        assert_eq!(staged()?, 1);
        assert!(
            !db.prepare(
                "SELECT 1 FROM issue_group_outbox WHERE binding=? OR (binding=? AND source='end')"
            )?
            .exists(params![b.id, a.id])?
        );
    }
    Ok(())
}

#[test]
fn stop_selects_review_rooms_and_fences_provider_write_admission() -> Result<()> {
    let (mut store, dedicated) = setup()?;
    let a = review_binding(&mut store, "issue", 17, "oc_a")?;
    let b = review_binding(&mut store, "issue", 18, "oc_b")?;
    assert_eq!(
        store.change_group("issue", "primary", "stop", None)?["binding_id"],
        dedicated.id
    );
    let multi = store.change_group("issue", "multi", "stop", None)?;
    assert!(
        multi["error"]
            .as_str()
            .is_some_and(|s| s.contains("oc_a") && s.contains("oc_b"))
    );
    let room = store.group_outbound_fence("oc_a");
    let guard = room.lock().unwrap();
    assert_eq!(
        operate(
            &store.db,
            "issue",
            "held",
            "stop",
            Some("oc_a"),
            CreatePolicy::AllowResume
        )?["error"],
        ROOM_BUSY
    );
    assert!(store.group_live(&a.id)?);
    drop(guard);
    assert_eq!(
        store.change_group("issue", "held", "stop", Some("oc_a"))?["binding_id"],
        a.id
    );
    assert!(!store.group_live_at_write_barrier(&a.id)?);
    assert!(store.group_live(&b.id)?);
    assert_eq!(
        store.change_group("issue", "last", "stop", None)?["binding_id"],
        b.id
    );
    assert!(!store.group_live_at_write_barrier(&b.id)?);
    Ok(())
}

#[test]
fn branch_discovery_and_later_direct_link_watch_the_same_existing_review_room() -> Result<()> {
    let (mut store, _) = setup()?;
    let raw = "https://code.byted.org/lynx/template-assembler/merge_requests/17";
    let pull = protocol::PullRef::parse(raw).unwrap();
    store
        .db
        .execute("UPDATE issues SET state='closed' WHERE id='issue'", [])?;
    let branch = protocol::WorkBranch {
        repo_id: "fixture".into(),
        provider: pull.provider,
        repository: pull.repository.clone(),
        head_repository: "lynx/other-author".into(),
        branch: "work".into(),
    };
    let request = crate::store::discovery::Pending {
        id: "discovered".into(),
        issue: "issue".into(),
        branches: vec![branch.clone()],
    };
    store.db.execute(
        "INSERT INTO pull_discoveries(operation_id,issue_id,task_id,automatic,state,branches)
        VALUES('discovered','issue','task',1,'pending',?)",
        [serde_json::to_string(&request.branches)?],
    )?;
    store.finish_discovery(
        &request,
        &[protocol::BranchResult {
            branch,
            state: "linked".into(),
            url: Some(raw.into()),
        }],
        std::ffi::OsStr::new("/bin/false"),
    )?;
    assert_eq!(store.due_review_group_watch()?.as_deref(), Some(raw));
    store.observe_review_groups(raw, Ok(&Default::default()))?;
    assert!(store.due_review_group_watch()?.is_none());
    let link = protocol::LinkPull {
        operation_id: "later".into(),
        url: raw.into(),
    };
    for _ in 0..2 {
        store.link_pull("child", &link, &pull, None)?;
    }
    store
        .db
        .execute("UPDATE issues SET state='closed' WHERE id='child'", [])?;
    assert_eq!(store.due_review_group_watch()?.as_deref(), Some(raw));
    for _ in 0..2 {
        store.observe_review_groups(raw, Ok(&["oc_existing".to_owned()].into()))?;
    }
    for issue in ["issue", "child"] {
        let status = store.issue_group_view(issue)?;
        let groups = status["review_groups"].as_array().unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0]["chat_id"], "oc_existing");
        assert_eq!(groups[0]["mr_url"], raw);
    }
    store
        .db
        .execute("UPDATE issues SET state='open' WHERE id='child'", [])?;
    assert_eq!(
        count(
            &store.db,
            "SELECT count(*) FROM review_group_watches WHERE issue_id='child' AND follow_closed=1"
        )?,
        1
    );
    store.db.execute_batch(
        "UPDATE review_group_watches SET due_at=0;
        UPDATE issues SET state='cancelled' WHERE id IN ('issue','child');",
    )?;
    assert!(store.due_review_group_watch()?.is_none());
    store.observe_review_groups(raw, Ok(&["oc_other".into()].into()))?;
    assert_eq!(
        count(
            &store.db,
            "SELECT count(*) FROM issue_group_bindings WHERE chat_id='oc_other'"
        )?,
        0
    );
    Ok(())
}

#[test]
fn shared_review_room_requires_consistent_mr_and_thread_and_retries_keep_one_recipient()
-> Result<()> {
    let (mut store, _) = setup()?;
    let chat = "oc_shared";
    store
        .add_name_rule(
            "ou_owner",
            serde_json::from_value(json!({"pattern":"[样例]"}))?,
        )?
        .unwrap();
    store.board_group_info("ou_owner", chat, "[样例] 协作", Some(4))?;
    assert!(store.feishu_chat_rule("ou_owner", chat)?.blocked);
    let a = review_binding(&mut store, "issue", 17, chat)?;
    let b = review_binding(&mut store, "child", 18, chat)?;
    store.db.execute(
        "UPDATE issue_group_bindings SET activated_at_ms=41000 WHERE id=?",
        [&a.id],
    )?;
    store.db.execute(
        "UPDATE issue_group_bindings SET activated_at_ms=41000 WHERE id=?",
        [&b.id],
    )?;
    let ambiguous = input("om_mixed", false, "review this", None);
    for binding in [&a, &b] {
        store.ingest_group_message(binding, chat, Incoming { ..ambiguous })?;
    }
    assert_eq!(
        count(&store.db, "SELECT count(*) FROM issue_group_inbox")?,
        0
    );
    let root = input("om_root", false, b.review_url.as_deref().unwrap(), None);
    for binding in [&a, &b, &a, &b] {
        store.ingest_group_message(
            binding,
            chat,
            Incoming {
                thread: Some("omt_b"),
                ..root
            },
        )?;
    }
    for binding in [&a, &b] {
        store.ingest_group_message(
            binding,
            chat,
            Incoming {
                thread: Some("omt_b"),
                ..input("om_thread", true, "Specific decision", None)
            },
        )?;
        store.ingest_group_message(
            binding,
            chat,
            input(
                "om_conflict",
                false,
                a.review_url.as_deref().unwrap(),
                Some("om_root"),
            ),
        )?;
    }
    let rows=store.db.prepare("SELECT m.issue_id,f.provider_id,f.is_owner FROM issue_group_inbox f JOIN issue_messages m ON m.id=f.local_id ORDER BY m.seq")?
        .query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,bool>(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        rows,
        [
            ("child".into(), "om_root".into(), false),
            ("child".into(), "om_thread".into(), true)
        ]
    );
    assert_eq!(
        count(
            &store.db,
            "SELECT count(*) FROM issue_group_outbox WHERE kind='message_post'"
        )?,
        0
    );
    // Even an exact MR URL is insufficient if two Issues own that MR in this room.
    let c = review_binding(&mut store, "issue", 18, chat)?;
    for binding in [&a, &b, &c] {
        store.ingest_group_message(
            binding,
            chat,
            input(
                "om_two_issues",
                false,
                b.review_url.as_deref().unwrap(),
                None,
            ),
        )?;
    }
    assert_eq!(
        count(&store.db, "SELECT count(*) FROM issue_group_inbox")?,
        2
    );
    Ok(())
}

#[test]
fn unresolved_thread_recovery_orders_multiple_pages_and_retries() -> Result<()> {
    let (mut store, _) = setup()?;
    let b = review_binding(&mut store, "issue", 17, "oc_a")?;
    store.db.execute(
        "UPDATE issue_group_bindings SET activated_at_ms=41000 WHERE id=?",
        [&b.id],
    )?;
    let _other = review_binding(&mut store, "child", 18, "oc_a")?;
    let ids: Vec<String> = (0..33).map(|i| format!("om_{:02}", 33 - i)).collect();
    let reply = |i: usize| Incoming {
        created_ms: 42000 + i as i64 + 1,
        immediate: i == 32,
        ..input(&ids[i], false, "Thread reply", Some("om_root"))
    };
    for i in 0..ids.len() {
        store.ingest_group_message(&b, "oc_a", reply(i))?;
    }
    store.ingest_group_message(&b, "oc_a", input("om_root", false, "!17", None))?;
    assert_eq!(store.due_review_originals(&b, "oc_a")?, ids[..32]);
    // The next live history scan observes the mention while the older page
    // is still being retried. Its flush must wait for the ordinary messages.
    store.ingest_group_message(&b, "oc_a", reply(32))?;
    assert!(store.due_review_originals(&b, "oc_a")?.is_empty());
    assert_eq!(
        count(&store.db, "SELECT count(*) FROM issue_group_inbox")?,
        1
    );
    for i in 0..32 {
        store.ingest_group_message(&b, "oc_a", reply(i))?;
    }
    assert_eq!(store.due_review_originals(&b, "oc_a")?, ids[32..]);
    store.ingest_group_message(&b, "oc_a", reply(32))?;
    let pending = coordination::pending_inputs_at(
        &store.db,
        "runner",
        Some("task"),
        2,
        false,
        true,
        i64::MAX,
    )?;
    let actual: Vec<_> = pending
        .iter()
        .filter_map(|d| match &d.input.cause {
            IssueInputCause::IssueMessage { message } => message
                .feishu_review_source
                .as_ref()
                .map(|s| s.message_id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(actual[0], "om_root");
    assert_eq!(actual[1..], ids);
    Ok(())
}

#[test]
fn review_forwarding_stays_in_tend_and_an_explicit_work_reply_keeps_its_destination() -> Result<()>
{
    let (mut store, work) = setup()?;
    let review_room = review_binding(&mut store, "issue", 17, "oc_a")?;
    store.db.execute(
        "UPDATE issue_group_bindings SET activated_at_ms=41000 WHERE id=?",
        [&review_room.id],
    )?;
    store.change_group("child", "child-work", "bind", Some("oc_child"))?;
    store.ingest_group_message(&review_room, "oc_a", input("om_a", false, "Feedback", None))?;
    store.ingest_group_message(
        &work,
        "oc_test",
        input("om_work", true, "Work request", None),
    )?;
    let local = |id: &str| -> Result<String> {
        Ok(store.db.query_row(
            "SELECT local_id FROM issue_group_inbox WHERE provider_id=?",
            [id],
            |r| r.get(0),
        )?)
    };
    let original = local("om_a")?;
    let ordinary = local("om_work")?;
    store.db.execute("INSERT INTO task_runs(id,assignment_id,task_id,observation) VALUES('run','assign','task',?)",
        [json!({"input_ids":[original]}).to_string()])?;
    store.db.execute(
        "UPDATE issue_inputs SET run_id='run' WHERE id=?",
        [&original],
    )?;
    let op = serde_json::from_value(
        json!({"operation_id":"forward","assignment_id":"assign","run_id":"run",
        "action":{"kind":"forward_issue_message","child_issue_id":"child","message_id":original}}),
    )?;
    issue_chat::forward(&store.db, &op, "issue", "task", "child", &original)?;
    review::capture(
        &store.db,
        "child",
        "follow",
        "child-run",
        Some("forward"),
        false,
    )?;
    store.db.execute("INSERT INTO issue_messages(id,issue_id,kind,author,text) VALUES('follow','child','agent','A','child response')",[])?;
    assert_eq!(
        count(
            &store.db,
            "SELECT count(*) FROM issue_group_outbox WHERE source IN ('forward','follow')"
        )?,
        0
    );
    review::capture(
        &store.db,
        "issue",
        "work-answer",
        "run",
        Some(&ordinary),
        false,
    )?;
    issue_chat::agent_message(
        &store.db,
        "work-answer",
        "task",
        "run",
        "reply",
        Some(&ordinary),
    )?;
    let destinations:Vec<String>=store.db.prepare("SELECT b.chat_id FROM issue_group_outbox o JOIN issue_group_bindings b ON b.id=o.binding WHERE o.source='work-answer'")?
        .query_map([],|r|r.get(0))?.collect::<rusqlite::Result<_>>()?;
    assert_eq!(destinations, ["oc_test"]);
    Ok(())
}

#[test]
fn steered_question_changes_reply_scope_only_after_confirmed_delivery() -> Result<()> {
    let (mut store, _) = setup()?;
    prior_internal_turn(&store.db)?;
    let room = review_binding(&mut store, "issue", 17, "oc_a")?;
    store.db.execute(
        "UPDATE issue_group_bindings SET activated_at_ms=41000 WHERE id=?",
        [&room.id],
    )?;
    let mut keys = Vec::<String>::new();
    for (id, thread) in [("om_first", "omt_first"), ("om_second", "omt_second")] {
        store.ingest_group_message(
            &room,
            "oc_a",
            Incoming {
                thread: Some(thread),
                ..input(id, true, "Which thread?", None)
            },
        )?;
        keys.push(store.db.query_row(
            "SELECT local_id FROM issue_group_inbox WHERE provider_id=?",
            [id],
            |row| row.get(0),
        )?);
    }
    let mut run: protocol::RunObservation = serde_json::from_value(json!({
        "event_id":"start","assignment_id":"assign","task_id":"task","run_id":"run",
        "thread_id":"thread","turn_id":"turn","input_ids":[keys[0]],"phase":{"state":"started"}
    }))?;
    assert!(crate::store::run::apply(&store.db, "runner", &run)?);
    coordination::prefer_issue_steer(&store.db, "task", &keys[1])?;
    review::capture(&store.db, "issue", "before", "run", None, false)?;
    let destination = |source: &str| -> Result<Option<String>> {
        Ok(store.db.query_row(
            "SELECT local_id FROM issue_review_routes WHERE source=?",
            [source],
            |row| row.get(0),
        )?)
    };
    assert_eq!(destination("before")?.as_ref(), Some(&keys[0]));
    let ack = protocol::IssueSteerReceipt {
        received_ms: None,
        event_id: "ack".into(),
        assignment_id: "assign".into(),
        input_id: keys[1].clone(),
        run_id: "run".into(),
    };
    for _ in 0..2 {
        assert!(coordination::confirm_issue_steer(
            &store.db, "runner", &ack
        )?);
    }
    review::capture(&store.db, "issue", "after", "run", None, false)?;
    assert!(keys.contains(&destination("after")?.unwrap()));
    run.event_id = "stop".into();
    run.final_reply = Some("I received both questions.".into());
    run.phase = serde_json::from_value(json!({"state":"stopped","outcome":"completed"}))?;
    assert!(crate::store::run::apply(&store.db, "runner", &run)?);
    assert!(keys.contains(&destination("stop")?.unwrap()));
    assert_eq!(
        store.db.query_row(
            "SELECT binding,reply_id FROM issue_group_outbox WHERE source='stop'",
            [],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        )?,
        (room.id, None)
    );
    let (reply_to, sources): (Option<String>,String) = store.db.query_row(
        "SELECT m.reply_to,r.user_message_ids FROM issue_native_replies r JOIN issue_messages m ON m.id=r.message_id WHERE r.run_id='run'",
        [], |row| Ok((row.get(0)?,row.get(1)?)))?;
    assert_eq!(reply_to, None);
    assert_eq!(serde_json::from_str::<Vec<String>>(&sources)?, keys);
    Ok(())
}

#[test]
fn unknown_group_creation_preserves_the_provider_identity_and_retry_horizon() -> Result<()> {
    let (store, _) = setup()?;
    assert!(store.begin_group_create("key", "owner", "app")?);
    assert!(!store.begin_group_create("key", "other", "app")?);
    assert!(!store.begin_group_create("key", "owner", "other")?);
    assert!(store.begin_group_create("key", "owner", "app")?);
    store.db.execute(
        "UPDATE issue_group_creation_attempts SET started=unixepoch()-36000 WHERE key='key'",
        [],
    )?;
    assert!(!store.begin_group_create("key", "owner", "app")?);
    Ok(())
}

#[test]
fn membership_callback_invalidates_an_inflight_observation_and_the_history_window() -> Result<()> {
    let (mut store, binding) = setup()?;
    store
        .db
        .execute("UPDATE issue_group_bindings SET since_time=0", [])?;
    let before = store.begin_group_membership_read(&binding.id)?;
    store.group_members_observed(&binding.id, before, true)?;
    store.group_members_changed("oc_test")?;
    store.group_members_observed(&binding.id, before, true)?;
    store.ingest_group_history(
        &binding,
        "oc_test",
        input("om_window", true, "Ordinary comment", None),
        None,
    )?;
    store.ingest_group_callback(
        "oc_test",
        "cli_fixture",
        "ou_owner",
        "ou_bot",
        input("om_callback", true, "Another comment", None),
    )?;
    assert_eq!(
        count(
            &store.db,
            "SELECT count(*) FROM issue_inputs WHERE wake_at IS NOT NULL"
        )?,
        2
    );
    assert!(store.begin_group_membership_read(&binding.id)?.0 > before.0);

    let before = store.begin_group_membership_read(&binding.id)?;
    store.ingest_group_callback(
        "oc_test",
        "cli_fixture",
        "ou_owner",
        "ou_bot",
        input(
            "om_unexpected",
            false,
            "Joined without an observed callback",
            None,
        ),
    )?;
    store.group_members_observed(&binding.id, before, true)?;
    assert_eq!(
        count(
            &store.db,
            "SELECT count(*) FROM issue_group_bindings WHERE single_human"
        )?,
        0
    );
    Ok(())
}

#[test]
fn late_group_original_repairs_the_timeline_and_open_batch_in_both_observation_orders() -> Result<()>
{
    for callback_first in [false, true] {
        let (mut store, binding) = setup()?;
        store
            .db
            .execute("UPDATE issue_group_bindings SET since_time=0", [])?;
        let child = || Incoming {
            created_ms: 42_003,
            ..input("om_child", true, "child", Some("om_parent"))
        };
        let older = || Incoming {
            created_ms: 42_001,
            ..input("om_parent", true, "parent", None)
        };
        let cb = |store: &mut Store, incoming| -> Result<()> {
            assert!(store.ingest_group_callback(
                "oc_test",
                "cli_fixture",
                "ou_owner",
                "ou_bot",
                incoming
            )?);
            Ok(())
        };
        if callback_first {
            cb(&mut store, child())?;
            store.ingest_group_message(&binding, "oc_test", older())?;
        } else {
            store.ingest_group_message(&binding, "oc_test", child())?;
            cb(&mut store, older())?;
        }
        cb(&mut store, child())?;
        store.ingest_group_message(&binding, "oc_test", older())?;
        let parent: String = store.db.query_row(
            "SELECT local_id FROM issue_group_inbox WHERE provider_id='om_parent'",
            [],
            |r| r.get(0),
        )?;
        let page = store.issue_messages("issue", i64::MAX)?.unwrap();
        let originals: Vec<_> = page
            .messages
            .iter()
            .filter(|m| ["parent", "child"].contains(&m.text.as_str()))
            .collect();
        assert_eq!(
            originals
                .iter()
                .map(|m| m.text.as_str())
                .collect::<Vec<_>>(),
            ["parent", "child"]
        );
        assert_eq!(originals[1].reply_to.as_deref(), Some(parent.as_str()));
        let staged = |db: &Connection| -> Result<Vec<(String, Option<String>)>> {
            let mut query = db.prepare(
                "SELECT payload->>'$.message.text',payload->>'$.message.reply_to' FROM issue_inputs i
                 JOIN issue_input_order o ON o.input_id=i.id ORDER BY o.seq",
            )?;
            Ok(query
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?)
        };
        assert_eq!(
            staged(&store.db)?,
            [
                ("parent".into(), None),
                ("child".into(), Some(parent.clone()))
            ]
        );
        coordination::flush_pending(&store.db, "task")?;
        assert_eq!(
            staged(&store.db)?,
            [("parent".into(), None), ("child".into(), Some(parent))]
        );
    }
    Ok(())
}

#[test]
fn a_late_outgoing_receipt_repairs_the_quote_without_rewriting_a_delivered_input() -> Result<()> {
    let (mut store, binding) = setup()?;
    store.db.execute(
        "INSERT INTO issue_messages(id,issue_id,kind,author,text) VALUES('answer','issue','agent','Owner','Answer')",
        [],
    )?;
    let outbound = store
        .group_outgoing(&binding, "https://tend.example")?
        .unwrap();
    store.ingest_group_message(
        &binding,
        "oc_test",
        Incoming {
            immediate: true,
            ..input("om_late_quote", true, "Follow-up", Some("om_answer"))
        },
    )?;
    let stored = |db: &Connection| -> Result<(i64, String)> {
        Ok(db.query_row(
            "SELECT o.seq,i.payload FROM issue_inputs i JOIN issue_input_order o ON o.input_id=i.id
             JOIN issue_group_inbox f ON f.local_id=i.id WHERE f.provider_id='om_late_quote'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    };
    let accepted = stored(&store.db)?;
    store.group_outcome(outbound.seq, Some("om_answer"))?;
    assert_eq!(stored(&store.db)?, accepted);
    let reply: String = store.db.query_row(
        "SELECT m.reply_to FROM issue_messages m JOIN issue_group_inbox f ON f.local_id=m.id WHERE f.provider_id='om_late_quote'",
        [], |r| r.get(0),
    )?;
    assert_eq!(reply, "answer");
    Ok(())
}

#[test]
fn backlog_restores_provider_order_without_extending_the_fixed_batch_window() -> Result<()> {
    use crate::store::direct_issues::Admission;
    let mut store = Store::test_fixture(Path::new(":memory:"))?;
    store.configure_issue_groups(true)?;
    let Admission::Created(recorded) = store.create_issue(protocol::CreateIssue {
        operation_id: "record-backlog".into(),
        prompt: "Group backlog".into(),
        title: None,
        category: None,
        repo_ids: vec![],
        record_only: true,
        create_feishu_group: true,
        requirements: Default::default(),
        create_telegram_topic: false,
    })?
    else {
        panic!("recorded Issue was not admitted");
    };
    let id = recorded.feishu_group.as_ref().unwrap()["binding_id"]
        .as_str()
        .unwrap();
    store.activate_group(id, "oc_backlog")?;
    let binding = store.active_groups()?.pop().unwrap();
    for (id, stamp, parent) in [
        ("om_child", 42_003, Some("om_parent")),
        ("om_parent", 42_001, None),
    ] {
        store.ingest_group_message(
            &binding,
            "oc_backlog",
            Incoming {
                created_ms: stamp,
                ..input(id, false, id, parent)
            },
        )?;
    }
    let opened: i64 = store.db.query_row(
        "SELECT CAST(unixepoch('subsec')*1000 AS INTEGER)-10000",
        [],
        |r| r.get(0),
    )?;
    store.db.execute(
        "UPDATE issue_group_unassigned AS q SET received_ms=?1+1000*(
            SELECT provider_id='om_parent' FROM issue_group_inbox WHERE local_id=q.local_id)",
        [opened],
    )?;
    store.register_full_fixture_runner(&recorded.category)?;
    store
        .start_recorded_issue(&recorded.issue_id, None)?
        .unwrap();
    let mut stmt = store.db.prepare(
        "SELECT f.provider_id,i.wake_at FROM issue_inputs i
         JOIN issue_group_inbox f ON f.local_id=i.id JOIN issue_input_order o ON o.input_id=i.id ORDER BY o.seq",
    )?;
    let batch = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        batch,
        [
            ("om_parent".into(), opened + 300_000),
            ("om_child".into(), opened + 300_000)
        ]
    );
    Ok(())
}

#[test]
fn old_dedicated_peer_history_does_not_inherit_the_owner_shortcut() -> Result<()> {
    let (mut store, binding) = setup()?;
    let sample = store.begin_group_membership_read(&binding.id)?;
    store.group_members_observed(&binding.id, sample, true)?;
    store.ingest_group_history(
        &binding,
        "oc_test",
        input("om_peer", false, "Before I left", None),
        None,
    )?;
    let urgent = |store: &Store, id: &str| -> Result<bool> {
        Ok(store.db.query_row(
            "SELECT i.wake_at IS NULL FROM issue_inputs i JOIN issue_group_inbox f ON f.local_id=i.id
             WHERE f.provider_id=?", [id], |r| r.get(0),
        )?)
    };
    assert!(!urgent(&store, "om_peer")?);
    assert_eq!(store.begin_group_membership_read(&binding.id)?.0, sample.0);
    store.ingest_group_history(
        &binding,
        "oc_test",
        input("om_owner", true, "Owner shortcut", None),
        None,
    )?;
    assert!(urgent(&store, "om_owner")?);
    store.ingest_group_history(
        &binding,
        "oc_test",
        Incoming {
            immediate: true,
            ..input("om_mention", false, "Structured mention", None)
        },
        None,
    )?;
    assert!(urgent(&store, "om_mention")?);
    Ok(())
}

#[test]
fn feishu_cli_page_cursor_keeps_the_original_order_version() -> Result<()> {
    let (mut store, binding) = setup()?;
    for n in 0..55 {
        store.ingest_group_message(
            &binding,
            "oc_test",
            Incoming {
                created_ms: 42_010 + n,
                ..input(&format!("om_p{n}"), true, &format!("Loaded {n}"), None)
            },
        )?;
    }
    let first = store.issue_messages("issue", i64::MAX)?.unwrap();
    let cursor = first.next_before.unwrap();
    assert_eq!(first.messages.len(), 50);
    store.ingest_group_message(
        &binding,
        "oc_test",
        input("om_older", true, "Late original", None),
    )?;
    let older = store.issue_messages("issue", cursor)?.unwrap();
    let visible = first
        .messages
        .iter()
        .chain(&older.messages)
        .map(|m| m.text.as_str())
        .collect::<Vec<_>>();
    assert!(!visible.contains(&"Late original"));
    for n in 0..55 {
        assert_eq!(
            visible
                .iter()
                .filter(|s| **s == format!("Loaded {n}"))
                .count(),
            1
        );
    }

    let fresh = store.issue_messages("issue", i64::MAX)?.unwrap();
    let earlier = store
        .issue_messages("issue", fresh.next_before.unwrap())?
        .unwrap();
    let originals = earlier
        .messages
        .iter()
        .chain(&fresh.messages)
        .map(|m| m.text.as_str())
        .filter(|text| text.starts_with("Loaded ") || *text == "Late original")
        .collect::<Vec<_>>();
    assert_eq!(originals[0], "Late original");
    for n in 0..55 {
        assert_eq!(originals[n + 1], format!("Loaded {n}"));
    }
    assert_eq!(
        store.issue_messages("issue", cursor)?.unwrap().messages,
        older.messages
    );
    Ok(())
}

#[test]
fn only_completed_negative_progress_checks_close_the_missing_post() -> Result<()> {
    let (store, binding) = setup()?;
    store.db.execute(
        "INSERT INTO task_runs(id,assignment_id,task_id,observation) VALUES('run','assign','task','{}')",
        [],
    )?;
    store.db.execute(
        "INSERT INTO issue_group_progress(binding,run_id,fenced,pending_text) VALUES(?,'run',1,'Progress')",
        [&binding.id],
    )?;
    let state = || -> Result<(i64, bool)> {
        Ok(store.db.query_row(
            "SELECT negative_reads,finished FROM issue_group_progress WHERE run_id='run'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    };
    for (absent, expected) in [
        (false, (0, false)),
        (true, (1, false)),
        (false, (1, false)),
        (true, (2, true)),
    ] {
        store.db.execute(
            "UPDATE issue_group_progress SET reconcile_after=0 WHERE run_id='run'",
            [],
        )?;
        assert_eq!(store.missing_group_progress(&binding.id)?.len(), 1);
        store.note_group_progress_lookup(&binding.id, "run", absent)?;
        assert_eq!(state()?, expected);
    }
    store.db.execute(
        "UPDATE issue_group_progress SET reconcile_after=0 WHERE run_id='run'",
        [],
    )?;
    assert!(store.missing_group_progress(&binding.id)?.is_empty());
    Ok(())
}

#[test]
fn late_owner_parent_records_one_attention_answer_without_replaying_discussion() -> Result<()> {
    for delivered in [false, true] {
        let (mut store, binding) = setup()?;
        attention::register(
            &store.db,
            "ask",
            "issue",
            "task",
            1,
            None,
            &protocol::AttentionRequest {
                reply_to: None,
                question: "Which trace?".into(),
                context: String::new(),
                options: vec![],
                priority: None,
                due_at: None,
            },
        )?;
        store
            .db
            .execute("UPDATE attentions SET question_seq=2 WHERE id='ask'", [])?;
        let question = store
            .group_outgoing(&binding, "https://tend.example")?
            .unwrap();
        store.group_outcome(question.seq, Some("om_question"))?;

        store.ingest_group_message(
            &binding,
            "oc_test",
            Incoming {
                root: Some("om_question"),
                ..input("om_late_parent", true, "Use the local trace", None)
            },
        )?;
        assert_eq!(
            count(&store.db, "SELECT count(*) FROM issue_attention_replies")?,
            0
        );
        let local: String = store.db.query_row(
            "SELECT local_id FROM issue_group_inbox WHERE provider_id='om_late_parent'",
            [],
            |r| r.get(0),
        )?;
        if delivered {
            store.db.execute(
                "INSERT INTO task_runs(id,assignment_id,task_id,observation) VALUES('read','assign','task','{}')", [],
            )?;
            store.db.execute(
                "UPDATE issue_inputs SET run_id='read',wake_at=NULL WHERE id=?",
                [&local],
            )?;
        }
        let ordinary = |db: &Connection| -> Result<(i64, String, Option<String>)> {
            Ok(db.query_row(
                "SELECT o.seq,i.payload,i.run_id FROM issue_inputs i
                 JOIN issue_input_order o ON o.input_id=i.id WHERE i.id=?",
                [&local],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?)
        };
        let original = ordinary(&store.db)?;
        for _ in 0..2 {
            store.ingest_group_message(
                &binding,
                "oc_test",
                input(
                    "om_late_parent",
                    true,
                    "Use the local trace",
                    Some("om_question"),
                ),
            )?;
        }
        assert_eq!(ordinary(&store.db)?, original);
        assert_eq!(
            count(
                &store.db,
                "SELECT count(*) FROM issue_inputs WHERE payload->>'kind'='issue_message'"
            )?,
            1
        );
        assert_eq!(
            count(&store.db, "SELECT count(*) FROM issue_attention_replies")?,
            1
        );
        let answer: (String, String) = store.db.query_row(
            "SELECT a.answer,r.feishu_local_id FROM attentions a
             JOIN issue_attention_replies r ON r.attention_id=a.id WHERE a.id='ask'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(answer, ("Use the local trace".into(), local));
    }
    Ok(())
}

#[test]
fn first_dedicated_binding_replays_only_public_originals_and_keeps_decisions_settled() -> Result<()>
{
    let mut store = unbound(None)?;
    let db = &store.db;
    issue_chat::dispatch(
        db,
        "order",
        "issue",
        "router",
        "Original assignment",
        Some("origin"),
        Some("Dispatcher"),
    )?;
    db.execute_batch("INSERT INTO task_runs VALUES('run','assign','task','{\"phase\":{\"state\":\"started\"}}');
        INSERT INTO issue_messages(id,issue_id,kind,author,text) VALUES
        ('note','issue','user','user','First note'),('child-message','child','user','user','Child only');
        INSERT INTO issue_review_routes(source) VALUES('private');
        INSERT INTO issue_messages(id,issue_id,kind,author,text) VALUES('private','issue','agent','Pine','Review only');")?;
    apply_group_operation(
        &store,
        "copy",
        json!({"kind":"post_issue_message","text":"Delivery"}),
    )?;
    apply_group_operation(
        &store,
        "result",
        json!({"kind":"report_issue","summary":"Delivery","artifact_ids":[]}),
    )?;
    apply_group_operation(
        &store,
        "independent",
        json!({"kind":"post_issue_message","text":"Progress","independent":true}),
    )?;
    db.execute_batch("UPDATE task_runs SET observation='{\"phase\":{\"state\":\"stopped\"}}';
        UPDATE chat_messages SET created_at=unixepoch() WHERE seq=2;
        INSERT INTO attentions(id,issue_id,task_id,source_seq,request) VALUES('ask','issue','task',1,'{\"question\":\"Proceed?\"}');
        UPDATE attentions SET question_seq=2 WHERE id='ask';
        INSERT INTO issue_inputs(id,task_id,payload) VALUES('answer','task','{}');
        UPDATE attentions SET answer_input_id='answer',answer='Resolved' WHERE id='ask';")?;

    let manual = store.change_group("issue", "bind", "bind", Some("oc_manual"))?;
    let manual = manual["binding_id"].as_str().unwrap();
    store.activate_group(manual, "oc_manual")?;
    assert!(
        store
            .group_outgoing(
                &store.active_groups()?.pop().unwrap(),
                "https://tend.example"
            )?
            .is_none()
    );
    store.change_group("issue", "stop", "stop", None)?;
    let first = store.change_group("issue", "create", "create", None)?;
    let id = first["binding_id"].as_str().unwrap();
    store.activate_group(id, "oc_first")?;
    let group = store.active_groups()?.pop().unwrap();
    let mut sent = Vec::new();
    let mut question = String::new();
    while let Some(out) = store.group_outgoing(&group, "https://tend.example")? {
        assert!(out.historical);
        let provider = format!("om_{}", out.seq);
        match &out.body {
            OutgoingBody::ReportCopy(report) => {
                store.group_report_copy(out.seq, *report)?;
                continue;
            }
            OutgoingBody::Report(id) => sent.push(id.clone()),
            OutgoingBody::Message { author, text, .. } => {
                if text == "Original assignment" {
                    assert_eq!(author, "Dispatcher");
                }
                sent.push(text.clone());
            }
            OutgoingBody::Text(Some(text)) => {
                if text.contains("Proceed?") {
                    assert!(text.starts_with("历史记录") && !text.contains("请引用"));
                    question = provider.clone();
                }
                sent.push(text.lines().next().unwrap().to_owned());
            }
            _ => panic!("unexpected history delivery"),
        }
        store.group_outcome(out.seq, Some(&provider))?;
    }
    assert_eq!(
        sent,
        [
            "Original assignment",
            "First note",
            "result",
            "Progress",
            "历史记录 · 待决定问题",
            "已答复待决定问题"
        ]
    );
    let quote = quoted_delivery(&store.db, "issue", "oc_first", Some(&question))?.unwrap();
    assert!(
        quote.3.is_none(),
        "settled history must have no decision target"
    );
    let before = count(
        &store.db,
        "SELECT count(*) FROM issue_inputs WHERE id='answer'",
    )?;
    store.ingest_group_message(
        &group,
        "oc_first",
        input("om_stale", true, "同意", Some(&question)),
    )?;
    assert_eq!(before, 1);
    assert_eq!(
        count(
            &store.db,
            "SELECT count(*) FROM attentions WHERE id='ask' AND answer_input_id='answer' AND answer='Resolved'"
        )?,
        1
    );
    assert_eq!(
        count(&store.db, "SELECT count(*) FROM proposal_decisions")?,
        0
    );
    assert_eq!(
        count(&store.db, "SELECT count(*) FROM issue_attention_replies")?,
        0
    );
    Ok(())
}

#[test]
fn frozen_historical_question_remains_valid_when_answered_before_delivery() -> Result<()> {
    let mut store = unbound(None)?;
    attention::register(
        &store.db,
        "ask",
        "issue",
        "task",
        1,
        None,
        &protocol::AttentionRequest {
            reply_to: None,
            question: "Proceed?".into(),
            context: String::new(),
            options: vec![],
            priority: None,
            due_at: None,
        },
    )?;
    store
        .db
        .execute("UPDATE attentions SET question_seq=2 WHERE id='ask'", [])?;
    let binding = store.create_group_from_web("issue", "first")?;
    store.activate_group(binding["binding_id"].as_str().unwrap(), "oc_first")?;
    let group = store.active_groups()?.pop().unwrap();
    let first = store
        .group_outgoing(&group, "https://tend.example")?
        .unwrap();
    assert!(text(&first).contains("历史记录") && !text(&first).contains("请引用"));
    store.prepare_group_report(first.seq, &[text(&first).to_owned()])?;
    assert!(matches!(
        store.answer_issue_attention(
            "issue",
            "ask",
            &AnswerIssueAttention {
                operation_id: "answered-during-retry".into(),
                text: "Decided from the Issue".into(),
            }
        )?,
        attention::IssueReply::Recorded(_)
    ));
    let retry = store
        .group_outgoing(&group, "https://tend.example")?
        .unwrap();
    let (part, frozen) = store.next_group_report_part(retry.seq)?.unwrap();
    assert_eq!((retry.seq, &retry.key), (first.seq, &first.key));
    assert_eq!(frozen, text(&retry));
    store.group_report_receipt(retry.seq, part, "om_late", None)?;
    let quote = quoted_delivery(&store.db, "issue", "oc_first", Some("om_late"))?.unwrap();
    assert!(quote.3.is_none());
    assert_eq!(
        count(&store.db, "SELECT count(*) FROM issue_attention_replies")?,
        1
    );
    Ok(())
}
