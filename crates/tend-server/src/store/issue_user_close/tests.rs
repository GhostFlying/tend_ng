use super::*;
use protocol::{AttentionState, BoardStage, IssueMessagePage};
use std::path::Path;

fn fixture(store: &mut Store) -> Result<()> {
    let tx = store.db.transaction()?;
    tx.execute_batch(
        r#"INSERT INTO chat_messages (id,chat_id,text) VALUES
           ('source','main','Please deliver a report.'),
           ('report-note','main','Delivered report'),
           ('review-note','main','Please review'),
           ('unrelated-note','main','An unrelated question');
         INSERT INTO issues (id,source_seq,title,objective) VALUES ('parent',1,'Parent','');
         INSERT INTO issues (id,source_seq,title,objective,parent_issue_id)
         VALUES ('issue',1,'Review','Delivered for review','parent');
         INSERT INTO tasks (id,issue_id,category,status,repo_ids,required_capabilities) VALUES
           ('parent-task','parent','implementation','completed','[]','[]'),
           ('task','issue','implementation','waiting','["example"]','[]');
         INSERT INTO runners (id,host_id,profile,last_seen) VALUES ('runner','host','{}',0);
         INSERT INTO runner_assignments (id,task_id,runner_id,contract,state,expires_at)
         VALUES ('assignment','task','runner','{"placement":{"agent":{"id":"Aster"}}}','accepted',0);
         UPDATE tasks SET current_assignment='assignment' WHERE id='task';
         INSERT INTO task_runs(id,assignment_id,task_id,observation) VALUES
           ('run','assignment','task','{"phase":{"state":"stopped","outcome":"completed","waiting_for_attention":true}}');
         INSERT INTO runner_operations(id,runner_id,operation) VALUES
           ('report','runner','{}'),('review','runner','{}'),
           ('also','runner','{}'),('unrelated','runner','{}');
         INSERT INTO issue_reports VALUES ('report','issue','Delivered report');
         INSERT INTO issue_report_publications VALUES ('report-note','report');
         INSERT INTO issue_messages(id,issue_id,kind,author,text) VALUES
            ('report','issue','agent','Aster','Delivered report');
         INSERT INTO attentions (id,issue_id,task_id,source_seq,question_seq,request)
         VALUES ('review','issue','task',1,3,'{"question":"Please review"}'),
                ('also','issue','task',1,NULL,'{"question":"Also this report"}'),
                ('unrelated','issue','task',1,4,'{"question":"An unrelated question"}');
         INSERT INTO attention_report_dependencies VALUES ('review','report'),('also','report');
         INSERT INTO investigation_conclusions(message_id,issue_id,review_attention_id) VALUES ('report','issue','review');
         INSERT INTO router_inputs (chat_id,message_seq,attention_id,outcome)
         VALUES ('main',1,'review','completed'),('main',1,'unrelated','completed');"#,
    )?;
    board::commit(tx)
}

fn counts(db: &Connection) -> Result<(i64, i64, i64, i64, i64, i64)> {
    Ok(db.query_row(
        "SELECT (SELECT count(*) FROM tasks),(SELECT count(*) FROM task_runs),
                (SELECT count(*) FROM issue_inputs),(SELECT count(*) FROM router_inputs),
                (SELECT count(*) FROM task_controls),(SELECT count(*) FROM runner_operations)",
        [],
        |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        },
    )?)
}

fn recorded(result: CloseResult) -> IssueUserCloseReceipt {
    match result {
        CloseResult::Recorded(receipt) => receipt,
        _ => panic!("expected a closure receipt"),
    }
}

fn closure_events(page: IssueMessagePage) -> usize {
    page.delivery_entries
        .into_iter()
        .flatten()
        .filter(|entry| {
            entry
                .event
                .as_ref()
                .is_some_and(|event| event.fact["type"] == "user_closed")
        })
        .count()
}

#[test]
fn records_only_the_user_closure_and_preserves_the_original_review_and_reports() -> Result<()> {
    let mut store = Store::test_fixture(Path::new(":memory:"))?;
    fixture(&mut store)?;
    let before = store.issue_overview("issue")?.unwrap();
    assert_eq!(
        before.user_close,
        Some(IssueCloseAvailability::Available {
            attention_id: "review".into()
        })
    );
    assert_eq!(before.stage, BoardStage::Waiting);
    assert_eq!(before.reports.len(), 1);
    let ledger = counts(&store.db)?;
    assert!(matches!(
        store.user_close_issue("issue", "unrelated")?,
        CloseResult::Blocked(IssueCloseAvailability::ReviewChanged)
    ));
    let receipt = recorded(store.user_close_issue("issue", "review")?);
    assert_eq!(receipt.issue_state, "closed");
    assert_eq!(
        recorded(store.user_close_issue("issue", "review")?),
        receipt
    );
    let after = store.issue_overview("issue")?.unwrap();
    assert_eq!(after.stage, BoardStage::Done);
    assert_eq!(after.user_close, Some(IssueCloseAvailability::Closed));
    assert_eq!(after.reports[0].message_id, before.reports[0].message_id);
    assert_eq!(
        after
            .decisions
            .iter()
            .map(|d| d.message_id.as_str())
            .collect::<Vec<_>>(),
        ["unrelated-note"]
    );
    assert_eq!(
        after.decisions[0].reply.as_ref().unwrap().attention_id,
        "unrelated"
    );
    let attention = store.attention("main", "review")?.unwrap();
    assert_eq!(attention.status.state, AttentionState::Withdrawn);
    let withdrawal = attention.status.withdrawal.unwrap();
    assert_eq!(withdrawal.operation_id, receipt.id);
    assert_eq!(withdrawal.feedback_message_id, None);
    let ended = store.db.query_row(
        "SELECT count(*) FROM attentions WHERE closed_by_user_id=? AND answer_input_id IS NULL AND withdrawal_operation_id IS NULL",
        [&receipt.id], |r| r.get::<_,i64>(0)
    )?;
    assert_eq!(ended, 1);
    assert_eq!(counts(&store.db)?, ledger);
    assert!(store.pending_chats()?.is_empty());
    assert_eq!(
        closure_events(store.activity_dialogue_page("issue")?.unwrap()),
        1
    );

    // A later open state does not grant the old request a second write.
    store
        .db
        .execute("UPDATE issues SET state='open' WHERE id='issue'", [])?;
    let replay = recorded(store.user_close_issue("issue", "review")?);
    assert_eq!(replay.id, receipt.id);
    assert_eq!(replay.issue_state, "open");
    assert_eq!(counts(&store.db)?, ledger);
    assert_eq!(
        closure_events(store.activity_dialogue_page("issue")?.unwrap()),
        1
    );
    Ok(())
}

#[test]
fn rechecks_running_and_pending_work_from_a_second_writer() -> Result<()> {
    use crate::store::feishu_usage::tests::TempDir;
    let dir = TempDir::new()?;
    for (i, mutation, expected) in [
        (0, "UPDATE tasks SET status='running' WHERE id='task'", IssueCloseAvailability::Running),
        (1, "UPDATE task_runs SET observation=json_set(observation,'$.phase.state','started') WHERE id='run'", IssueCloseAvailability::Running),
        (2, "INSERT INTO issue_inputs (id,task_id,payload,wake_at) VALUES ('queued','task','{}',9999999999999)", IssueCloseAvailability::Queued),
        (3, "INSERT INTO issues(id,source_seq,title,objective,parent_issue_id) VALUES ('child',1,'Child','','issue');
             INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities) VALUES ('next','child','implementation','awaiting_assignment','[]','[]')", IssueCloseAvailability::Queued),
    ] {
        let db = dir.0.join(format!("{i}.sqlite"));
        let mut store = Store::test_fixture(&db)?;
        fixture(&mut store)?;
        assert!(matches!(store.issue_overview("issue")?.unwrap().user_close,
            Some(IssueCloseAvailability::Available { .. })));
        let writer = Store::open(&db)?;
        writer.db.execute_batch(mutation)?;
        let before = counts(&store.db)?;
        assert!(matches!(store.user_close_issue("issue", "review")?, CloseResult::Blocked(reason) if reason==expected));
        assert_eq!(counts(&store.db)?, before);
        assert_eq!(store.attention("main", "review")?.unwrap().status.state, AttentionState::AwaitingUser);
        assert_eq!(closure_events(store.activity_dialogue_page("issue")?.unwrap()), 0);
    }
    Ok(())
}

#[test]
fn requires_publication_and_an_unanswered_current_review() -> Result<()> {
    for mutation in [
        "DELETE FROM issue_report_publications",
        "UPDATE attentions SET question_seq=NULL WHERE id='review'",
        "DELETE FROM attention_report_dependencies",
        "UPDATE investigation_conclusions SET review_attention_id=NULL",
        "UPDATE issues SET state='cancelled' WHERE id='issue'",
        "INSERT INTO issue_parks(issue_id) VALUES ('issue')",
    ] {
        let mut store = Store::test_fixture(Path::new(":memory:"))?;
        fixture(&mut store)?;
        store.db.execute_batch(mutation)?;
        let before = counts(&store.db)?;
        assert!(matches!(
            store.user_close_issue("issue", "review")?,
            CloseResult::Blocked(
                IssueCloseAvailability::NotReviewing | IssueCloseAvailability::Cancelled
            )
        ));
        assert_eq!(counts(&store.db)?, before);
        assert_eq!(
            closure_events(store.activity_dialogue_page("issue")?.unwrap()),
            0
        );
    }
    Ok(())
}

#[test]
fn two_simultaneous_confirms_share_one_committed_receipt() -> Result<()> {
    use crate::store::feishu_usage::tests::TempDir;
    use std::sync::Barrier;
    let dir = TempDir::new()?;
    let path = dir.0.join("concurrent.sqlite");
    let mut store = Store::test_fixture(&path)?;
    fixture(&mut store)?;
    let start = Barrier::new(2);
    let before = counts(&store.db)?;
    let (first, second) = std::thread::scope(|scope| {
        let attempt = || -> Result<_> {
            let mut writer = Store::open(&path)?;
            start.wait();
            Ok(recorded(writer.user_close_issue("issue", "review")?))
        };
        let first = scope.spawn(attempt);
        let second = scope.spawn(attempt);
        (first.join().unwrap(), second.join().unwrap())
    });
    assert_eq!(first?, second?);
    assert_eq!(counts(&store.db)?, before);
    assert_eq!(
        closure_events(store.activity_dialogue_page("issue")?.unwrap()),
        1
    );
    assert!(matches!(
        store.answer_issue_attention(
            "issue",
            "review",
            &protocol::AnswerIssueAttention {
                operation_id: "late-answer".into(),
                text: "should not be delivered".into(),
            },
        )?,
        attention::IssueReply::Conflict(_)
    ));
    assert_eq!(counts(&store.db)?, before);
    Ok(())
}

#[test]
fn only_the_current_manual_close_keeps_unrelated_replies_available() -> Result<()> {
    let mut store = Store::test_fixture(Path::new(":memory:"))?;
    fixture(&mut store)?;
    recorded(store.user_close_issue("issue", "review")?);
    assert!(
        store.issue_overview("issue")?.unwrap().decisions[0]
            .reply
            .is_some()
    );

    // A later round opens the Issue. An unrelated Owner close must not
    // inherit the prior manual closure's reply policy.
    store.db.execute_batch(
        "UPDATE issues SET state='open' WHERE id='issue';
         UPDATE issues SET state='closed' WHERE id='issue';",
    )?;
    assert!(
        store.issue_overview("issue")?.unwrap().decisions[0]
            .reply
            .is_none()
    );
    let before = counts(&store.db)?;
    assert!(matches!(
        store.answer_issue_attention(
            "issue",
            "unrelated",
            &protocol::AnswerIssueAttention {
                operation_id: "after-owner-close".into(),
                text: "should not be delivered".into(),
            },
        )?,
        attention::IssueReply::Conflict(_)
    ));
    assert_eq!(counts(&store.db)?, before);
    Ok(())
}
