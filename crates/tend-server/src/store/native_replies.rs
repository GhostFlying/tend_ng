use anyhow::Result;
use protocol::{
    Artifact, IssueMessage, IssueMessageKind, IssueNativeReply, IssueReplyPrimary, RunObservation,
    RunOutcome, RunPhase,
};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashMap;

fn completed(run: &RunObservation) -> bool {
    matches!(
        run.phase,
        RunPhase::Stopped {
            outcome: RunOutcome::Completed,
            ..
        }
    ) && run.turn_id.is_some()
}

/// Older peers can omit newer optional stop evidence. Enrich the same durable
/// receipt after an upgrade without applying the Run or its lifecycle again.
pub(super) fn reconcile_stop(
    db: &Connection,
    prior: &str,
    supplied: &RunObservation,
    newly_stopped: &mut Vec<String>,
) -> Result<bool> {
    let mut old: RunObservation = serde_json::from_str(prior)?;
    if old.phase == RunPhase::Started
        || (old.final_reply.is_some() != supplied.final_reply.is_some() && !completed(&old))
    {
        return Ok(false);
    }
    let mut comparable: RunObservation = serde_json::from_value(serde_json::to_value(supplied)?)?;
    if comparable.startup_retry.is_none() {
        comparable.startup_retry.clone_from(&old.startup_retry);
    }
    let new_retry = old.startup_retry.is_none() && comparable.startup_retry.is_some();
    if new_retry {
        old.startup_retry.clone_from(&comparable.startup_retry);
    }
    // Older Servers drop optional evidence when serializing an accepted receipt.
    // Preserve its first accepted clock and accept the same event from either generation.
    if old.stopped_ms.is_none() || comparable.stopped_ms.is_none() {
        comparable.stopped_ms = old.stopped_ms;
    }
    if comparable.final_reply.is_none() {
        comparable.final_reply.clone_from(&old.final_reply);
    }
    if comparable.stopped_execution.is_none() {
        comparable
            .stopped_execution
            .clone_from(&old.stopped_execution);
    }
    let new_reply = old.final_reply.is_none() && comparable.final_reply.is_some();
    let new_execution = old.stopped_execution.is_none() && comparable.stopped_execution.is_some();
    if new_reply {
        old.final_reply.clone_from(&comparable.final_reply);
    }
    if new_execution {
        old.stopped_execution
            .clone_from(&comparable.stopped_execution);
    }
    if old != comparable {
        return Ok(false);
    }
    if new_reply || new_execution || new_retry {
        db.execute(
            "UPDATE runner_run_events SET observation = ?2 WHERE id = ?1",
            params![old.event_id, serde_json::to_string(&old)?],
        )?;
    }
    if new_execution {
        db.execute(
            "UPDATE task_runs SET observation = json_set(observation, '$.stopped_execution', json(?2))
             WHERE id = ?1 AND json_extract(observation, '$.event_id') = ?3",
            params![old.run_id, serde_json::to_string(&old.stopped_execution)?, old.event_id],
        )?;
        newly_stopped.push(old.run_id.clone());
    }
    if new_retry {
        db.execute(
            "UPDATE task_runs SET observation=json_set(observation,'$.startup_retry',json(?2))
             WHERE id=?1 AND observation->>'event_id'=?3",
            params![
                old.run_id,
                serde_json::to_string(&old.startup_retry)?,
                old.event_id
            ],
        )?;
        super::run::enqueue_failed_start(db, &old)?;
    }
    if new_reply {
        record(db, &old)?;
    }
    Ok(true)
}

pub(super) fn record(db: &Connection, run: &RunObservation) -> Result<()> {
    if !completed(run) {
        return Ok(());
    }
    let Some(text) = run
        .final_reply
        .as_ref()
        .filter(|s| !matches!(s.trim(), "" | "<silent/>"))
    else {
        return super::feishu_groups::collaborative::settle(db, run, None);
    };
    // A later Run (including a replacement Runner) may quote a saved
    // conclusion without replaying the publication tool.
    let mut history = db.prepare_cached(
        "SELECT m.text FROM tasks t
        JOIN investigation_conclusions c ON c.issue_id=t.issue_id
        JOIN issue_messages m ON m.id=c.message_id WHERE t.id=?
        ORDER BY length(m.text) DESC",
    )?;
    let mut text = text.clone();
    for body in history.query_map([&run.task_id], |r| r.get::<_, String>(0))? {
        protocol::remove_conclusion_echo(&mut text, &body?);
    }
    if text.trim().is_empty() {
        return super::feishu_groups::collaborative::settle(db, run, None);
    }
    super::feishu_groups::review::capture(db, "", &run.event_id, &run.run_id, None, false)?;
    // Use the exact consumed inputs; several questions may be batched in a turn.
    let mut messages = Vec::new();
    let mut unanswered = Vec::new();
    let mut chat_source = None;
    let issue: String = db.query_row(
        "SELECT issue_id FROM tasks WHERE id=?",
        [&run.task_id],
        |r| r.get(0),
    )?;
    let mut inputs = db.prepare_cached(&format!(
        "WITH consumed AS ({}) SELECT input.id,input.payload->>'kind',m.id,c.id
         FROM consumed ids JOIN issue_inputs input ON input.id=ids.id AND input.run_id=:run
         LEFT JOIN issue_messages m ON m.id=input.payload->'message'->>'id'
            AND m.issue_id=:issue AND m.kind IN ('user','relay')
         LEFT JOIN issues owner ON owner.id=:issue AND owner.parent_issue_id IS NULL
         LEFT JOIN chat_messages c ON c.id=m.source_message_id AND m.kind='relay' AND owner.id IS NOT NULL
         ORDER BY ids.phase,ids.seq",
        super::coordination::CONSUMED_INPUTS
    ))?;
    for input in inputs.query_map(
        rusqlite::named_params! {":run":run.run_id,":issue":issue},
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        },
    )? {
        let (id, kind, mut message, mut chat) = input?;
        if kind == "attention_answered"
            && let Some(origin) = super::attention::answer_origin(db, &issue, &id)?
        {
            message = origin.issue_message;
            chat = origin.chat_message;
        }
        if let Some(message) = message
            && !messages.contains(&message)
        {
            let already_answered=db.prepare_cached(
                "SELECT 1 FROM issue_messages a JOIN runner_operations op ON op.id=a.id
                 WHERE a.run_id=?1 AND a.reply_to=?2 AND op.operation->'action'->>'kind'='post_issue_message'",
            )?.exists(params![run.run_id,message])?;
            if !already_answered {
                unanswered.push(message.clone());
            }
            messages.push(message);
        }
        if let Some(chat) = chat
            && chat_source.is_none()
        {
            let already_mirrored = db
                .prepare_cached(
                    "SELECT 1 FROM chat_messages c JOIN issue_messages a ON a.id=c.id
                 WHERE c.reply_to=?1 AND a.run_id=?2",
                )?
                .exists(params![chat, run.run_id])?;
            if !already_mirrored {
                chat_source = Some(chat);
            }
        }
    }
    if messages.is_empty() {
        // The first turn consumes the Issue objective, rather than an Issue
        // input. Its native answer still belongs to the original Feishu mention.
        if let Some(message) = db
            .query_row(
                "SELECT f.local_id FROM tasks t JOIN direct_issue_admissions d
             ON d.issue_id=t.issue_id AND d.task_id=t.id JOIN chat_messages c ON c.seq=d.source_seq
             JOIN issue_group_inbox f ON f.local_id=c.id
             WHERE t.id=?1 AND ?2=(SELECT id FROM task_runs WHERE task_id=t.id
                 AND observation->>'turn_id' IS NOT NULL ORDER BY rowid LIMIT 1)",
                params![run.task_id, run.run_id],
                |r| r.get(0),
            )
            .optional()?
        {
            messages.push(message);
        }
    }
    let parent = match (messages.as_slice(), unanswered.as_slice()) {
        ([single], _) | (_, [single]) => Some(single.as_str()),
        _ => None,
    };
    let user_messages = serde_json::to_string(&messages)?;
    db.execute(
        "INSERT INTO issue_messages(id, issue_id, kind, author, text, reply_to, run_id)
         SELECT ?1, t.issue_id, 'agent', json_extract(a.contract, '$.placement.agent.id'), ?3,
                ?4, r.id
         FROM task_runs r JOIN runner_assignments a ON a.id = r.assignment_id
         JOIN tasks t ON t.id = r.task_id WHERE r.id = ?2",
        params![run.event_id, run.run_id, text, parent],
    )?;
    if let Some(source) = chat_source {
        db.execute(
            "INSERT INTO chat_messages(id,chat_id,text,reply_to)
             SELECT ?1,chat_id,?2,id FROM chat_messages WHERE id=?3 ON CONFLICT(id) DO NOTHING",
            params![run.event_id, text, source],
        )?;
    }
    db.execute(
        "INSERT INTO issue_native_replies(run_id,message_id,user_message_ids) VALUES(?1,?2,?3)",
        params![run.run_id, run.event_id, user_messages],
    )?;
    refresh_primary(db, &run.run_id)?;
    super::feishu_groups::collaborative::settle(db, run, Some(&run.event_id))
}

// The stop receipt and publishing operations can arrive in either order.
// Only accepted reports/reviews and explicit replies qualify. History
// events that cite feedback do not replace the genuine native final reply.
pub(super) fn refresh_primary(db: &Connection, run: &str) -> Result<()> {
    db.execute(
        "UPDATE issue_native_replies AS f SET
          explicit_message_id = (SELECT m.id FROM issue_messages m
            WHERE m.run_id = f.run_id AND m.kind = 'agent' AND m.id <> f.message_id
              AND NOT EXISTS (SELECT 1 FROM attentions a WHERE a.withdrawal_operation_id = m.id)
              AND m.reply_to IN (SELECT value FROM json_each(f.user_message_ids))
              AND NOT EXISTS(SELECT 1 FROM issue_messages q WHERE q.id=m.reply_to AND q.kind='relay')
              AND NOT EXISTS (
                  SELECT 1 FROM json_each(f.user_message_ids) question WHERE NOT EXISTS (
                      SELECT 1 FROM issue_messages answer
                      WHERE answer.run_id = f.run_id AND answer.kind = 'agent'
                        AND answer.id <> f.message_id AND answer.reply_to = question.value
                        AND NOT EXISTS (SELECT 1 FROM attentions a WHERE a.withdrawal_operation_id = answer.id)))
            ORDER BY m.seq DESC LIMIT 1),
          result_id = CASE WHEN json_array_length(f.user_message_ids) = 0 THEN coalesce(
            (SELECT report.id FROM task_runs r JOIN tasks t ON t.id = r.task_id
             JOIN issue_reports report ON report.issue_id = t.issue_id JOIN runner_operations op ON op.id = report.id
             WHERE r.id = f.run_id AND json_extract(op.operation, '$.run_id') = f.run_id
               AND NOT EXISTS (SELECT 1 FROM investigation_conclusions c WHERE c.message_id=report.id)
             ORDER BY report.rowid DESC LIMIT 1),
            (SELECT json_extract(input.payload, '$.source_id') FROM task_runs r
             JOIN tend_reviews v ON v.review_task_id = r.task_id JOIN issue_inputs input ON input.id = v.result_input_id
             WHERE r.id = f.run_id AND json_extract(input.payload, '$.run_id') = f.run_id
               AND json_type(input.payload, '$.result') = 'object'
             ORDER BY v.rowid DESC LIMIT 1)
          ) END WHERE f.run_id = ?1",
        [run],
    )?;
    Ok(())
}

pub(super) fn enrich_page(db: &Connection, page: &mut [(i64, IssueMessage)]) -> Result<()> {
    let mut by_id: HashMap<_, _> = page
        .iter_mut()
        .map(|(_, message)| message)
        .filter(|m| m.kind == IssueMessageKind::Agent)
        .map(|m| (m.id.clone(), m))
        .collect();
    if by_id.is_empty() {
        return Ok(());
    }
    let ids: Vec<_> = by_id.keys().collect();
    let mut stmt = db.prepare(
        "SELECT m.id, f.user_message_ids, f.explicit_message_id, f.result_id, native.text,
                json_extract(op.operation,'$.action.summary'),
                json_extract(op.operation,'$.action.result.conclusion'),
                json_extract(op.operation,'$.action.result.evidence')
         FROM json_each(?1) ids JOIN issue_messages m ON m.id = ids.value
         JOIN issue_native_replies f ON f.run_id = m.run_id AND m.id = coalesce(f.explicit_message_id, f.message_id)
         JOIN issue_messages native ON native.id = f.message_id LEFT JOIN runner_operations op ON op.id = f.result_id",
    )?;
    let mut rows = stmt.query([serde_json::to_string(&ids)?])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let msg = by_id.get_mut(&id).expect("selected page message");
        let explicit: Option<String> = row.get(2)?;
        let result: Option<String> = row.get(3)?;
        let (primary, source_id) = if explicit.is_some() {
            (IssueReplyPrimary::Message, explicit)
        } else if let Some(summary) = row.get::<_, Option<String>>(5)? {
            msg.text = summary;
            (IssueReplyPrimary::Report, result)
        } else if let Some(conclusion) = row.get::<_, Option<String>>(6)? {
            let evidence: String = row.get(7)?;
            msg.text = format!("{conclusion}\n\n{evidence}");
            (IssueReplyPrimary::Review, result)
        } else {
            (IssueReplyPrimary::Native, None)
        };
        msg.native_reply = Some(IssueNativeReply {
            primary,
            original_text: if primary == IssueReplyPrimary::Native {
                None
            } else {
                Some(row.get(4)?)
            },
            source_id,
            user_message_ids: serde_json::from_str(&row.get::<_, String>(1)?)?,
        });
    }
    drop(by_id);
    project_report_artifacts(db, page)?;
    Ok(())
}

fn project_report_artifacts(db: &Connection, page: &mut [(i64, IssueMessage)]) -> Result<()> {
    let reports: std::collections::HashSet<_> = page
        .iter()
        .filter_map(|(_, message)| {
            let reply = message.native_reply.as_ref()?;
            (reply.primary == IssueReplyPrimary::Report)
                .then_some(reply.source_id.as_deref())
                .flatten()
                .map(str::to_owned)
        })
        .collect();
    if reports.is_empty() {
        return Ok(());
    }
    let mut files = HashMap::<String, Vec<Artifact>>::new();
    let mut statement = db.prepare(
        "SELECT link.report_id, a.id, a.name, a.bytes, a.available
         FROM json_each(?1) reports
         JOIN report_artifacts link ON link.report_id = reports.value
         JOIN artifacts a ON a.id = link.artifact_id
         ORDER BY link.rowid",
    )?;
    for row in statement.query_map([serde_json::to_string(&reports)?], |row| {
        Ok((
            row.get::<_, String>(0)?,
            Artifact {
                id: row.get(1)?,
                name: row.get(2)?,
                bytes: row.get(3)?,
                available: row.get(4)?,
            },
        ))
    })? {
        let (report, artifact) = row?;
        files.entry(report).or_default().push(artifact);
    }
    for (_, message) in page {
        let Some(reply) = message.native_reply.as_mut() else {
            continue;
        };
        if reply.primary != IssueReplyPrimary::Report {
            continue;
        }
        if let Some(report) = reply.source_id.as_ref() {
            message.artifacts = files.remove(report).unwrap_or_default();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Store, run};
    use std::path::Path;

    fn fixture() -> Result<Store> {
        let store = Store::test_fixture(Path::new(":memory:"))?;
        let db = &store.db;
        db.execute_batch(r#"
            INSERT INTO chat_messages(id, chat_id, text) VALUES('source','main','Synthetic request');
            INSERT INTO runners(id,host_id,profile,last_seen) VALUES('runner','local','{}',0);
            INSERT INTO issues(id,source_seq,title,objective) VALUES('root',1,'Root','');
            INSERT INTO issues(id,source_seq,title,objective,parent_issue_id,state)
                VALUES('child',1,'Child','','root','closed');
            INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
                VALUES('task','child','implementation','accepted','[]','[]');
            INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at)
                VALUES('assign','task','runner','{"placement":{"agent":{"id":"Laurel"}}}','accepted',0);
            UPDATE tasks SET current_assignment='assign' WHERE id='task';
        "#)?;
        Ok(store)
    }

    fn run_to_stop(db: &Connection, input_ids: Vec<String>) -> Result<RunObservation> {
        let mut observation = RunObservation {
            resolved_effort: None,
            startup_retry: None,
            event_id: "start".into(),
            assignment_id: "assign".into(),
            task_id: "task".into(),
            run_id: "run".into(),
            thread_id: Some("thread".into()),
            turn_id: Some("turn".into()),
            input_ids,
            branches: vec![],
            started_at: None,
            started_ms: None,
            stopped_ms: None,
            final_reply: None,
            stopped_execution: None,
            phase: RunPhase::Started,
        };
        assert!(run::apply(db, "runner", &observation)?);
        observation.event_id = "stop".into();
        observation.phase = RunPhase::Stopped {
            outcome: RunOutcome::Completed,
            error: None,
            waiting_for_children: false,
            waiting_for_attention: false,
            queued_input: false,
            waiting_for_external: false,
        };
        Ok(observation)
    }

    #[test]
    fn silent_turn_has_a_stop_receipt_but_no_public_message() -> Result<()> {
        for final_reply in [" \n ", "  <silent/> \n"] {
            let store = fixture()?;
            let db = &store.db;
            let mut stopped = run_to_stop(db, vec![])?;
            stopped.final_reply = Some(final_reply.into());
            assert!(run::apply(db, "runner", &stopped)?);
            assert!(
                db.prepare("SELECT 1 FROM runner_run_events WHERE id='stop'")?
                    .exists([])?
            );
            assert!(
                !db.prepare("SELECT 1 FROM issue_messages WHERE id='stop'")?
                    .exists([])?
            );
            assert!(
                !db.prepare("SELECT 1 FROM issue_group_outbox WHERE source='stop'")?
                    .exists([])?
            );
        }
        Ok(())
    }

    #[test]
    fn attention_followup_uses_the_original_chat_answer_without_a_post_operation() -> Result<()> {
        let store = fixture()?;
        let db = &store.db;
        db.execute_batch(
            r#"INSERT INTO chat_messages(id,chat_id,text) VALUES('answer','main','Yes. What changed?');
               INSERT INTO issue_inputs(id,task_id,payload)
                 VALUES('input','task','{"kind":"attention_answered","attention_id":"question"}');
               INSERT INTO runner_operations(id,runner_id,operation) VALUES('question','runner','{}');
               INSERT INTO attentions(id,issue_id,task_id,source_seq,request,answer_input_id,answer_seq)
                 SELECT 'question','child','task',1,'{}','input',seq FROM chat_messages WHERE id='answer';"#,
        )?;
        let mut stopped = run_to_stop(db, vec!["input".into()])?;
        stopped.final_reply = Some("The fixture changed.".into());
        assert!(run::apply(db, "runner", &stopped)?);
        assert_eq!(
            db.query_row(
                "SELECT chat_id,reply_to,text FROM chat_messages WHERE id='stop'",
                [],
                |r| Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?
                )),
            )?,
            (
                "main".into(),
                "answer".into(),
                "The fixture changed.".into()
            )
        );
        Ok(())
    }

    #[test]
    fn startup_retry_evidence_survives_mixed_version_stop_replay() -> Result<()> {
        let store = fixture()?;
        verify_failed_start_replay(&store.db, 1)
    }

    #[test]
    fn group_issue_startup_failure_stays_out_of_main_on_replay() -> Result<()> {
        let store = fixture()?;
        store.db.execute_batch(
            "UPDATE chat_messages SET chat_id='legacy-group-origin' WHERE seq=(SELECT source_seq FROM issues WHERE id='root');
             INSERT INTO issue_group_bindings(id,issue_id,chat_id,state) VALUES('group','root','oc_group','active');
             INSERT INTO issue_group_origins VALUES('group','app','owner','bot',1000,'legacy-group-origin');"
        )?;
        verify_failed_start_replay(&store.db, 0)
    }

    fn verify_failed_start_replay(db: &Connection, expected_notifications: i64) -> Result<()> {
        db.execute("UPDATE tasks SET issue_id='root' WHERE id='task'", [])?;
        let mut observation = RunObservation {
            resolved_effort: None,
            event_id: "failed-event".into(),
            assignment_id: "assign".into(),
            task_id: "task".into(),
            run_id: "failed-run".into(),
            thread_id: None,
            turn_id: None,
            input_ids: vec![],
            branches: vec![],
            started_at: None,
            started_ms: None,
            stopped_ms: None,
            final_reply: None,
            startup_retry: None,
            stopped_execution: None,
            phase: RunPhase::Stopped {
                outcome: RunOutcome::Failed,
                error: Some("final fetch error".into()),
                waiting_for_children: false,
                waiting_for_attention: false,
                waiting_for_external: false,
                queued_input: false,
            },
        };
        let legacy = observation.clone();
        assert!(run::apply(db, "runner", &legacy)?);
        observation.startup_retry = Some(protocol::StartupRetry::Retried {
            first_error: "first fetch error".into(),
        });
        assert!(run::apply(db, "runner", &observation)?);
        assert!(run::apply(db, "runner", &legacy)?);
        observation.startup_retry = Some(protocol::StartupRetry::NotRetried);
        assert!(!run::apply(db, "runner", &observation)?);
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM router_inputs WHERE failed_start_run='failed-run'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            expected_notifications
        );
        assert_eq!(db.query_row("SELECT observation->'startup_retry'->>'first_error' FROM task_runs WHERE id='failed-run'", [], |r| r.get::<_, String>(0))?, "first fetch error");
        Ok(())
    }

    #[test]
    fn reconciled_final_survives_old_receipt_and_groups_only_with_its_answer() -> Result<()> {
        let store = fixture()?;
        let db = &store.db;
        db.execute_batch(r#"INSERT INTO issue_messages(id,issue_id,kind,author,text) VALUES
                ('question','child','user','user','First?'), ('other','child','user','user','Second?');
            INSERT INTO issue_inputs(id,task_id,payload) VALUES
                ('input','task','{"kind":"issue_message","message":{"id":"question"}}');"#)?;
        let mut observation = run_to_stop(db, vec!["input".into()])?;
        assert!(run::apply(db, "runner", &observation)?);
        let old = serde_json::to_string(&observation)?;
        observation.final_reply = Some("Native final".into());
        assert!(run::apply(db, "runner", &observation)?);
        let stamp = protocol::NativeExecutionStamp {
            host_id: "local".into(),
            workspace: protocol::WorkspaceStamp {
                path: "/fixture/workspace".into(),
                device: 1,
                inode: 2,
            },
            codex_home: protocol::WorkspaceStamp {
                path: "/fixture/codex".into(),
                device: 1,
                inode: 3,
            },
            compatibility: "fixture".into(),
        };
        observation.stopped_execution = Some(stamp.clone());
        // Evidence can arrive after the original stop, but must not create a
        // second final answer or reopen an Issue that was already settled.
        db.execute("UPDATE issues SET state = 'closed' WHERE id = 'child'", [])?;
        let mut verified = run::ReceiptEffects::default();
        assert!(run::apply_receipt(
            db,
            "runner",
            &observation,
            &mut verified
        )?);
        assert!(run::apply_receipt(
            db,
            "runner",
            &observation,
            &mut verified
        )?);
        assert!(run::apply_receipt(
            db,
            "runner",
            &serde_json::from_str(&old)?,
            &mut verified
        )?);
        assert_eq!(verified.newly_stopped, ["run"]);
        assert!(!verified.reopened_issue);
        let saved: (String, String) = db.query_row(
            "SELECT i.state, r.observation FROM issues i JOIN tasks t ON t.issue_id = i.id
             JOIN task_runs r ON r.task_id = t.id WHERE r.id = 'run'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(saved.0, "closed");
        assert_eq!(
            serde_json::from_str::<RunObservation>(&saved.1)?.stopped_execution,
            Some(stamp)
        );
        observation.stopped_execution.as_mut().unwrap().host_id = "other".into();
        assert!(!run::apply(db, "runner", &observation)?);
        observation.stopped_execution = None;
        observation.final_reply = Some("Conflict".into());
        assert!(!run::apply(db, "runner", &observation)?);

        let agent_messages = || -> Result<Vec<IssueMessage>> {
            Ok(store
                .issue_messages("root", i64::MAX)?
                .unwrap()
                .messages
                .into_iter()
                .filter(|m| m.kind == IssueMessageKind::Agent)
                .collect())
        };
        let messages = agent_messages()?;
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].reply_to.as_deref(), Some("question"));
        assert_eq!(
            messages[0].native_reply.as_ref().unwrap().user_message_ids,
            ["question"]
        );
        assert_eq!(messages[0].author, "Laurel");
        assert_eq!(messages[0].text, "Native final");
        assert_eq!(
            db.query_row("SELECT count(*) FROM issue_inputs", [], |r| r
                .get::<_, i64>(0))?,
            1
        );

        db.execute(
            "INSERT INTO issue_messages(id,issue_id,kind,author,text,reply_to,run_id)
            VALUES ('wrong','child','agent','Laurel','Separate discussion','other','run')",
            [],
        )?;
        refresh_primary(db, "run")?;
        assert_eq!(agent_messages()?.len(), 2);
        db.execute(
            "INSERT INTO issue_messages(id,issue_id,kind,author,text,reply_to,run_id)
            VALUES ('reply','child','agent','Laurel','Explicit answer','question','run')",
            [],
        )?;
        refresh_primary(db, "run")?;
        let messages = agent_messages()?;
        assert_eq!(messages.len(), 2);
        let answer = messages.iter().find(|m| m.id == "reply").unwrap();
        assert_eq!(answer.text, "Explicit answer");
        let native = answer.native_reply.as_ref().unwrap();
        assert_eq!(native.primary, IssueReplyPrimary::Message);
        assert_eq!(native.original_text.as_deref(), Some("Native final"));
        Ok(())
    }

    #[test]
    fn all_consumed_questions_need_explicit_replies_before_grouping() -> Result<()> {
        let store = fixture()?;
        let db = &store.db;
        db.execute_batch(r#"INSERT INTO issue_messages(id,issue_id,kind,author,text) VALUES
                ('first','child','user','user','First?'), ('second','child','user','user','Second?');
            INSERT INTO issue_inputs(id,task_id,payload) VALUES
                ('a','task','{"kind":"issue_message","message":{"id":"first"}}'),
                ('b','task','{"kind":"issue_message","message":{"id":"second"}}');"#)?;
        let mut stopped = run_to_stop(db, vec!["a".into(), "b".into()])?;
        stopped.final_reply = Some("Both answers".into());
        assert!(run::apply(db, "runner", &stopped)?);
        let projection = || -> Result<IssueMessage> {
            Ok(store
                .issue_messages("child", i64::MAX)?
                .unwrap()
                .messages
                .into_iter()
                .find(|m| m.native_reply.is_some())
                .unwrap())
        };
        db.execute(
            "INSERT INTO issue_messages(id,issue_id,kind,author,text,reply_to,run_id)
            VALUES('reply1','child','agent','Laurel','One','first','run')",
            [],
        )?;
        refresh_primary(db, "run")?;
        let partial = projection()?;
        assert_eq!(partial.text, "Both answers");
        assert_eq!(
            partial.native_reply.unwrap().primary,
            IssueReplyPrimary::Native
        );
        db.execute(
            "INSERT INTO issue_messages(id,issue_id,kind,author,text,reply_to,run_id)
            VALUES('reply2','child','agent','Laurel','Two','second','run')",
            [],
        )?;
        refresh_primary(db, "run")?;
        let complete = projection()?;
        assert_eq!(complete.id, "reply2");
        assert_eq!(
            complete.native_reply.unwrap().user_message_ids,
            ["first", "second"]
        );
        Ok(())
    }

    #[test]
    fn only_published_results_replace_native_primary() -> Result<()> {
        let store = fixture()?;
        let db = &store.db;
        let mut observation = run_to_stop(db, vec![])?;
        observation.final_reply = Some("Full final".into());
        assert!(run::apply(db, "runner", &observation)?);
        let projected = || -> Result<IssueMessage> {
            Ok(store
                .issue_messages("child", i64::MAX)?
                .unwrap()
                .messages
                .into_iter()
                .find(|m| m.native_reply.is_some())
                .unwrap())
        };
        db.execute_batch(r#"
            INSERT INTO runner_operations(id,runner_id,operation) VALUES
                ('request','runner','{"run_id":"run","action":{"kind":"request_review"}}'),
                ('review','runner','{"run_id":"run","action":{"kind":"deliver_review","result":{"conclusion":"Findings","evidence":"Check"}}}'),
                ('report','runner','{"run_id":"run","action":{"kind":"report_issue","summary":"Published result"}}');
        "#)?;
        refresh_primary(db, "run")?;
        assert_eq!(
            projected()?.native_reply.unwrap().primary,
            IssueReplyPrimary::Native
        );
        db.execute_batch(r#"
            INSERT INTO issue_inputs(id,task_id,payload) VALUES
                ('result','task','{"kind":"review_finished","run_id":"run","result":{},"source_id":"review"}');
            INSERT INTO tend_reviews(request_id, author_issue_id, author_task_id, review_issue_id, review_task_id, candidate, scope, result_input_id)
               VALUES('request','root','task','child','task','commit','scope','result');
        "#)?;
        refresh_primary(db, "run")?;
        let review = projected()?;
        assert_eq!(review.text, "Findings\n\nCheck");
        assert_eq!(
            review.native_reply.unwrap().primary,
            IssueReplyPrimary::Review
        );
        db.execute("INSERT INTO issue_reports(id,issue_id,summary) VALUES('report','child','Published result')",[])?;
        refresh_primary(db, "run")?;
        let report = projected()?;
        assert_eq!(report.text, "Published result");
        let native = report.native_reply.unwrap();
        assert_eq!(native.primary, IssueReplyPrimary::Report);
        assert_eq!(native.original_text.as_deref(), Some("Full final"));
        Ok(())
    }

    #[test]
    fn report_primary_projects_only_its_exact_registered_files() -> Result<()> {
        let store = fixture()?;
        let db = &store.db;
        db.execute_batch(
            r#"
            INSERT INTO runner_operations(id,runner_id,operation) VALUES
                ('report','runner','{}'), ('first','runner','{}'),
                ('second','runner','{}'), ('unrelated','runner','{}');
            INSERT INTO issue_reports(id,issue_id,summary)
                VALUES('report','child','Published result');
            INSERT INTO artifacts
                (id,issue_id,task_id,runner_id,name,bytes,published,available) VALUES
                ('first','child','task','runner','first.png',1,1,1),
                ('second','child','task','runner','second.png',2,1,1),
                ('unrelated','child','task','runner','other.png',3,1,1);
            INSERT INTO report_artifacts(report_id,artifact_id)
                VALUES('report','first'), ('report','second');
        "#,
        )?;
        let message = |id: &str, report: Option<&str>| IssueMessage {
            id: id.into(),
            issue_id: "child".into(),
            short_number: None,
            issue_title: "Child".into(),
            kind: IssueMessageKind::Agent,
            author: "Laurel".into(),
            owner_source: None,
            feishu_report_quote: None,
            feishu_review_source: None,
            external_feishu_group: None,
            agent_link: None,
            agent_preview: None,
            artifacts: Vec::new(),
            text: "Published result".into(),
            reply_to: None,
            run_id: None,
            source_message_id: None,
            forwarded_from: None,
            dispatch_provenance: None,
            attention_withdrawal: None,
            cleared_attentions: Vec::new(),
            review_comment_receipts: Vec::new(),
            native_reply: Some(IssueNativeReply {
                primary: IssueReplyPrimary::Report,
                original_text: None,
                source_id: report.map(str::to_owned),
                user_message_ids: Vec::new(),
            }),
            created_at: None,
        };
        let mut page = vec![
            (1, message("report", Some("report"))),
            (2, message("missing", Some("missing"))),
        ];
        project_report_artifacts(db, &mut page)?;
        assert_eq!(
            page[0]
                .1
                .artifacts
                .iter()
                .map(|artifact| artifact.id.as_str())
                .collect::<Vec<_>>(),
            ["first", "second"]
        );
        assert!(page[1].1.artifacts.is_empty());
        Ok(())
    }
}
