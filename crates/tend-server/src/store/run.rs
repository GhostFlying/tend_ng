use anyhow::Result;
use protocol::{RunObservation, RunOutcome, RunPhase};
use rusqlite::{Connection, OptionalExtension, params};

#[cfg(test)]
pub fn apply(db: &Connection, runner: &str, observation: &RunObservation) -> Result<bool> {
    apply_receipt(db, runner, observation, &mut ReceiptEffects::default())
}

#[derive(Default)]
pub(super) struct ReceiptEffects {
    pub newly_stopped: Vec<String>,
    pub reopened_issue: bool,
}

pub(super) fn apply_receipt(
    db: &Connection,
    runner: &str,
    observation: &RunObservation,
    effects: &mut ReceiptEffects,
) -> Result<bool> {
    if observation.stopped_execution.is_some()
        && (observation.phase == RunPhase::Started
            || observation.thread_id.is_none()
            || observation.turn_id.is_none())
    {
        return Ok(false);
    }
    if observation.startup_retry.is_some() && !observation.failed_before_turn() {
        return Ok(false);
    }
    let original = serde_json::to_string(observation)?;
    let prior = db
        .query_row(
            "SELECT runner_id, observation FROM runner_run_events WHERE id = ?1",
            [&observation.event_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;
    if let Some((source, prior)) = prior {
        if source != runner {
            return Ok(false);
        }
        if prior == original {
            return Ok(true);
        }
        return if observation.phase == RunPhase::Started {
            compatible_start_receipt(&prior, &original)
        } else {
            super::native_replies::reconcile_stop(
                db,
                &prior,
                observation,
                &mut effects.newly_stopped,
            )
        };
    }

    let authorized = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM runner_assignments a JOIN tasks t ON a.task_id = t.id
         WHERE a.id = ?1 AND a.runner_id = ?2 AND t.id = ?3 AND a.state = 'accepted'
           AND t.current_assignment = a.id)",
        params![observation.assignment_id, runner, observation.task_id],
        |row| row.get::<_, bool>(0),
    )?;
    if !authorized {
        return Ok(false);
    }

    let previous = db
        .query_row(
            "SELECT observation FROM task_runs WHERE id = ?1",
            [&observation.run_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|value| serde_json::from_str::<RunObservation>(&value))
        .transpose()?;
    if let Some(old) = &previous {
        if old.assignment_id != observation.assignment_id
            || old.thread_id != observation.thread_id
            || old.turn_id != observation.turn_id
            || old.input_ids != observation.input_ids
            || old.phase != RunPhase::Started
        {
            return Ok(false);
        }
    }
    // The Runner may not yet have received a withdrawal ACK or the owner
    // message carrying a clear when it observes the stop. Leave the raw
    // receipt intact and reconcile only the current wait projection.
    // An already recorded real answer remains owed.
    let mut reconciled = None;
    if let RunPhase::Stopped {
        waiting_for_attention: true,
        ..
    } = &observation.phase
        && super::attention::withdrawal_removes_last_wait(db, &observation.task_id)?
    {
        let mut copy = observation.clone();
        if let RunPhase::Stopped {
            waiting_for_attention,
            ..
        } = &mut copy.phase
        {
            *waiting_for_attention = false;
        }
        reconciled = Some(copy);
    }
    let effective = reconciled.as_ref().unwrap_or(observation);
    let projection = reconciled.as_ref().map(serde_json::to_string).transpose()?;
    let status = match &effective.phase {
        RunPhase::Started
            if previous.is_none()
                && observation.thread_id.is_some()
                && observation.turn_id.is_some() =>
        {
            "running"
        }
        RunPhase::Stopped {
            outcome,
            waiting_for_children: true,
            ..
        }
        | RunPhase::Stopped {
            outcome,
            waiting_for_attention: true,
            ..
        }
        | RunPhase::Stopped {
            outcome,
            waiting_for_external: true,
            ..
        }
        | RunPhase::Stopped {
            outcome,
            queued_input: true,
            ..
        } if previous.is_some() || *outcome == RunOutcome::Failed => "waiting",
        RunPhase::Stopped {
            outcome: RunOutcome::Completed,
            ..
        } if previous.is_some() => "completed",
        RunPhase::Stopped {
            outcome: RunOutcome::Failed,
            ..
        } => "failed",
        RunPhase::Stopped {
            outcome: RunOutcome::Cancelled,
            ..
        } => "cancelled",
        _ => return Ok(false),
    };
    let updated = db.execute(
        "UPDATE tasks SET status = ?2, resolved_effort=coalesce(resolved_effort,?5) WHERE id = ?1
         AND (?5 IS NULL OR (requested_model IS NOT NULL AND requested_effort IS NULL AND (resolved_effort IS NULL OR resolved_effort=?5))) AND (
            (?3 AND status = 'running') OR
            (NOT ?3 AND (status = 'accepted' OR (?4 AND status = 'waiting')))
         )",
        params![
            observation.task_id,
            status,
            previous.is_some(),
            !observation.input_ids.is_empty(), observation.resolved_effort
        ],
    )?;
    if updated == 0 {
        return Ok(false);
    }
    // An older Runner can stop its native Run yet keep the cancelling Owner waiting
    // locally. Preserve any accepted input for the Owner's next turn.
    if status == "waiting"
        && matches!(
            effective.phase,
            RunPhase::Stopped {
                queued_input: false,
                ..
            }
        )
        && db
            .prepare_cached(
                "SELECT 1 FROM tasks t JOIN issues i ON i.id=t.issue_id
            WHERE t.id=? AND i.state='cancelled'",
            )?
            .exists([&observation.task_id])?
        && !super::control::stop_on_current(db, &observation.task_id, "pending")?
    {
        super::control::submit(
            db,
            &protocol::new_id(),
            &observation.task_id,
            None,
            &protocol::ControlAction::Stop,
        )?;
    }
    // Keep the hot task status projection small. The exact receipt and Issue
    // timeline retain the final text independently of board and scheduler reads.
    db.execute(
        "INSERT INTO task_runs (id, assignment_id, task_id, observation)
         VALUES (?1, ?2, ?3, json_remove(?4, '$.final_reply'))
         ON CONFLICT(id) DO UPDATE SET observation = excluded.observation",
        params![
            observation.run_id,
            observation.assignment_id,
            observation.task_id,
            projection.as_deref().unwrap_or(&original)
        ],
    )?;
    for input in &observation.input_ids {
        if db.execute(
            "UPDATE issue_inputs SET run_id = ?2 WHERE id = ?1 AND task_id = ?3
             AND (run_id IS NULL OR run_id = ?2)",
            params![input, observation.run_id, observation.task_id],
        )? != 1
        {
            return Ok(false);
        }
    }
    if observation.phase == RunPhase::Started {
        super::issue_chat::record_run(db, &observation.run_id)?;
        super::issue_completion::supersede_on_start(db, &observation.task_id, &observation.run_id)?;
        if let Some(issue) =
            super::notification::reopen_on_start(db, &observation.task_id, &observation.run_id)?
        {
            super::board::record_reopen(db, issue)?;
            effects.reopened_issue = true;
        }
    } else {
        super::native_replies::record(db, effective)?;
        super::feishu_groups::scheduled_runs::enqueue(db, &observation.run_id)?;
        super::issue_completion::settle(db, &observation.run_id)?;
    }
    db.execute(
        "INSERT INTO runner_run_events (id, runner_id, observation) VALUES (?1, ?2, ?3)",
        params![observation.event_id, runner, original],
    )?;
    if matches!(status, "completed" | "failed") && observation.turn_id.is_some() {
        super::discovery::queue_automatic(db, observation)?;
    }
    if observation.failed_before_turn() {
        enqueue_failed_start(db, observation)?;
    }
    let pending_owner = if status == "failed" && observation.turn_id.is_some() {
        let pending = super::issue_chat::pending_owner_instructions(db, &observation.task_id)?;
        if pending.is_empty() {
            register_failed_turn(db, effective)?;
        }
        pending
    } else {
        Vec::new()
    };
    super::coordination::report_task_stop(db, effective, &pending_owner)?;
    if previous.is_some() && observation.stopped_execution.is_some() {
        effects.newly_stopped.push(observation.run_id.clone());
    }
    Ok(true)
}

pub(super) fn failure_details(db: &Connection, observation: &RunObservation) -> Result<String> {
    let (agent, category, model, effort): (String, String, String, String) = db.query_row(
        "SELECT coalesce(a.contract->'$.placement.agent'->>'id','unknown'), t.category,
                coalesce(a.contract->'$.placement.agent'->>'model','native default'),
                coalesce(a.contract->'$.placement'->>'reasoning_effort',t.resolved_effort,
                         a.contract->'$.placement.agent'->>'reasoning_effort','native default')
         FROM tasks t JOIN runner_assignments a ON a.task_id=t.id WHERE a.id=?1",
        [&observation.assignment_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    let reason = match &observation.phase {
        RunPhase::Stopped { error, .. } => error.as_deref(),
        _ => None,
    }
    .unwrap_or("No error detail was reported.");
    Ok(format!(
        "Run {} failed ({agent}, category {category}, model {model}, effort {effort}). {reason}",
        observation.run_id
    ))
}

fn register_failed_turn(db: &Connection, observation: &RunObservation) -> Result<()> {
    let target = db.query_row(
        "SELECT i.id,i.source_seq FROM tasks t JOIN issues i ON i.id=t.issue_id
         WHERE t.id=?1 AND i.parent_issue_id IS NULL AND i.state='open'
           AND NOT EXISTS(SELECT 1 FROM issue_parks p WHERE p.issue_id=i.id)
           AND NOT EXISTS(SELECT 1 FROM tend_reviews v WHERE v.review_task_id=t.id)
           AND NOT EXISTS(SELECT 1 FROM schedule_occurrences x WHERE x.task_id=t.id)
           AND NOT EXISTS(SELECT 1 FROM attentions a WHERE a.issue_id=i.id
                           AND a.answer_input_id IS NULL AND a.withdrawal_operation_id IS NULL
                           AND a.cleared_by_message_id IS NULL AND a.closed_by_user_id IS NULL)
           AND t.id=(SELECT latest.id FROM admitted_tasks latest WHERE latest.issue_id=i.id ORDER BY latest.rowid DESC LIMIT 1)",
        [&observation.task_id],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
    ).optional()?;
    if let Some((issue, source)) = target
        && !super::control::stop_on_current(db, &observation.task_id, "pending")?
    {
        let context = failure_details(db, observation)?;
        let detail: String = context.chars().take(480).collect();
        let question = format!(
            "{detail}{} How would you like to continue?",
            if detail.len() < context.len() {
                "…"
            } else {
                ""
            }
        );
        let id = format!("run-failed-{}", observation.run_id);
        let operation = serde_json::json!({"operation_id":id, "run_id":observation.run_id,
            "assignment_id":observation.assignment_id, "action":{"kind":"register_failed_run_attention"}});
        db.execute(
            "INSERT INTO runner_operations(id,runner_id,operation)
            SELECT ?1,runner_id,?2 FROM runner_assignments WHERE id=?3 ON CONFLICT(id) DO NOTHING",
            params![id, operation.to_string(), observation.assignment_id],
        )?;
        super::attention::register(
            db,
            &id,
            &issue,
            &observation.task_id,
            source,
            None,
            &protocol::AttentionRequest {
                reply_to: None,
                question,
                context,
                options: vec![
                    "Retry in a clean session".into(),
                    "Switch Agent or model on the same Host".into(),
                    "Park the Issue in backlog".into(),
                ],
                priority: None,
                due_at: None,
            },
        )?;
    }
    Ok(())
}

pub(super) fn enqueue_failed_start(db: &Connection, observation: &RunObservation) -> Result<()> {
    if super::direct_issues::record_failed_start(db, observation)? {
        return Ok(());
    }
    db.execute(
        "INSERT INTO router_inputs(chat_id, message_seq, failed_start_run)
             SELECT 'main', i.source_seq, ?2 FROM tasks t JOIN issues i ON i.id=t.issue_id
             JOIN chat_messages source ON source.seq=i.source_seq
             WHERE t.id=?1 AND i.parent_issue_id IS NULL
               AND NOT EXISTS(SELECT 1 FROM issue_group_origins g WHERE g.legacy_origin=source.chat_id)
               AND NOT EXISTS(SELECT 1 FROM schedule_occurrences WHERE task_id=t.id)
             ON CONFLICT(failed_start_run) WHERE failed_start_run IS NOT NULL DO NOTHING",
        params![observation.task_id, observation.run_id],
    )?;
    Ok(())
}

pub(super) fn describe_startup_retry(retry: Option<&protocol::StartupRetry>) -> String {
    use protocol::StartupRetry;
    match retry {
        None => "not reported by Runner".to_owned(),
        Some(StartupRetry::NotRetried) => "not retried".to_owned(),
        Some(StartupRetry::Retried { first_error }) => {
            format!("retried once\n\nFirst error\n\n{first_error}")
        }
        Some(StartupRetry::Interrupted { first_error }) => {
            format!("retry interrupted\n\nFirst error\n\n{first_error}")
        }
    }
}

pub(super) fn publish_failed_start_fallback(db: &Connection, input: i64) -> Result<()> {
    let evidence = db
        .prepare_cached(
            "SELECT source.chat_id, source.id, n.number, r.id,
                    r.observation->'phase'->>'error', r.observation->>'startup_retry'
             FROM router_inputs i JOIN chat_messages source ON source.seq=i.message_seq
             JOIN task_runs r ON r.id=i.failed_start_run JOIN tasks t ON t.id=r.task_id
             JOIN issue_short_numbers n ON n.issue_id=t.issue_id
             WHERE i.seq=?1 AND i.outcome='failed'",
        )?
        .query_row([input], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
            ))
        })
        .optional()?;
    if let Some((chat, source, issue, run, reason, retry)) = evidence {
        let retry = retry.as_deref().map(serde_json::from_str).transpose()?;
        let retry = describe_startup_retry(retry.as_ref());
        let reason = reason.as_deref().unwrap_or("No cause reported.");
        let text = format!(
            "Runner startup failed before the model turn for Issue [#{issue}](/issues/{issue}).\n\n\
             Run `{run}`\n\n{reason}\n\nFetch retry status: {retry}\n\n\
             Once the cause is resolved, leave a message on the Issue to continue."
        );
        db.execute(
            "INSERT INTO chat_messages(id,chat_id,text,reply_to) VALUES(?1,?2,?3,?4)",
            params![protocol::new_id(), chat, text, source],
        )?;
    }
    Ok(())
}

// An old Server or Runner omits the optional clock evidence on replay.
fn compatible_start_receipt(prior: &str, supplied: &str) -> Result<bool> {
    let mut prior: RunObservation = serde_json::from_str(prior)?;
    let mut supplied: RunObservation = serde_json::from_str(supplied)?;
    let a = (prior.started_at.take(), prior.started_ms.take());
    let b = (supplied.started_at.take(), supplied.started_ms.take());
    if prior.phase != RunPhase::Started || prior != supplied || a == b {
        return Ok(false);
    }
    // A missing field can be a legacy serialization. Any clocks supplied by
    // both peers must agree, including the seconds represented by a precise sample.
    let agrees = |a: Option<i64>, b: Option<i64>| a.zip(b).is_none_or(|(a, b)| a == b);
    Ok(
        agrees(a.0, b.0)
            && agrees(a.1, b.1)
            && agrees(a.0.or(b.0), a.1.or(b.1).map(|ms| ms / 1000)),
    )
}

pub(crate) struct RunReader {
    pub origin: String,
    pub reader: String,
    pub url: Option<String>,
    pub native: protocol::NativeTurnRef,
}

impl super::Store {
    pub fn run_origin(&self, run: &str) -> Result<Option<RunReader>> {
        run_reader(&self.db, run)
    }
}

fn run_reader(db: &Connection, run: &str) -> Result<Option<RunReader>> {
    Ok(db.query_row(
        "WITH RECURSIVE readers(origin, reader, host) AS (
             SELECT a.runner_id, r.id, r.host_id
             FROM task_runs t JOIN runner_assignments a ON a.id = t.assignment_id
             JOIN runners r ON r.id = a.runner_id WHERE t.id = ?1
             UNION
             SELECT readers.origin, r.id, r.host_id FROM readers
             JOIN runner_replacements p ON p.predecessor = readers.reader AND p.retired_at IS NOT NULL
             JOIN runners r ON r.id = p.successor AND r.host_id = readers.host
         )
         SELECT readers.origin, readers.reader, json_extract(r.profile, '$.inspect_url'),
                json_extract(t.observation, '$.thread_id'), json_extract(t.observation, '$.turn_id')
         FROM readers JOIN runners r ON r.id = readers.reader JOIN task_runs t ON t.id = ?1
         WHERE NOT EXISTS(SELECT 1 FROM runner_replacements p WHERE p.predecessor = r.id AND p.retired_at IS NOT NULL)
           AND json_extract(t.observation, '$.thread_id') IS NOT NULL
           AND json_extract(t.observation, '$.turn_id') IS NOT NULL",
        [run],
        |row| Ok(RunReader {
            origin: row.get(0)?, reader: row.get(1)?, url: row.get(2)?,
            native: protocol::NativeTurnRef { thread_id: row.get(3)?, turn_id: row.get(4)? },
        }),
    ).optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_start_clock_does_not_change_an_existing_receipt_identity() -> Result<()> {
        let mut run = RunObservation {
            resolved_effort: None,
            startup_retry: None,
            event_id: "event".to_owned(),
            assignment_id: "assignment".to_owned(),
            task_id: "task".to_owned(),
            run_id: "run".to_owned(),
            thread_id: Some("thread".to_owned()),
            turn_id: Some("turn".to_owned()),
            input_ids: vec![],
            branches: vec![],
            started_at: None,
            started_ms: None,
            stopped_ms: None,
            final_reply: None,
            stopped_execution: None,
            phase: RunPhase::Started,
        };
        let legacy = serde_json::to_string(&run)?;
        assert!(!legacy.contains("started_at"));
        run.started_at = Some(10);
        let current = serde_json::to_string(&run)?;
        assert!(compatible_start_receipt(&legacy, &current)?);
        assert!(compatible_start_receipt(&current, &legacy)?);
        run.started_ms = Some(10_375);
        let precise = serde_json::to_string(&run)?;
        assert!(compatible_start_receipt(&current, &precise)?);
        assert!(compatible_start_receipt(&precise, &legacy)?);
        run.started_ms = Some(10_380);
        assert!(!compatible_start_receipt(
            &precise,
            &serde_json::to_string(&run)?
        )?);
        run.started_ms = None;
        run.started_at = Some(11);
        assert!(!compatible_start_receipt(
            &current,
            &serde_json::to_string(&run)?
        )?);
        run.task_id = "another-task".to_owned();
        assert!(!compatible_start_receipt(
            &legacy,
            &serde_json::to_string(&run)?
        )?);
        Ok(())
    }

    #[test]
    fn retired_run_reader_follows_only_confirmed_same_host_replacements() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            r#"CREATE TABLE runners(id TEXT PRIMARY KEY,host_id TEXT,profile TEXT);
            CREATE TABLE runner_replacements(predecessor TEXT PRIMARY KEY,successor TEXT,retired_at INTEGER);
            CREATE TABLE runner_assignments(id TEXT PRIMARY KEY,runner_id TEXT);
            CREATE TABLE task_runs(id TEXT PRIMARY KEY,assignment_id TEXT,observation TEXT);
            INSERT INTO runners VALUES('old','dev','{"inspect_url":"http://a"}'),
                                      ('middle','dev','{"inspect_url":"http://b"}'),
                                      ('new','dev','{"inspect_url":"http://c"}');
            INSERT INTO runner_assignments VALUES('assignment','old');
            INSERT INTO task_runs VALUES('run','assignment','{"thread_id":"thread","turn_id":"turn"}');
            INSERT INTO runner_replacements VALUES('old','middle',1),('middle','new',NULL);"#,
        )?;
        let during = run_reader(&db, "run")?.unwrap();
        assert_eq!(during.reader, "middle");
        db.execute(
            "UPDATE runner_replacements SET retired_at=2 WHERE predecessor='middle'",
            [],
        )?;
        let after = run_reader(&db, "run")?.unwrap();
        assert_eq!(
            (
                after.origin.as_str(),
                after.reader.as_str(),
                after.url.as_deref()
            ),
            ("old", "new", Some("http://c"))
        );
        assert_eq!(
            (
                after.native.thread_id.as_str(),
                after.native.turn_id.as_str()
            ),
            ("thread", "turn")
        );
        db.execute("UPDATE runners SET host_id='other' WHERE id='new'", [])?;
        assert!(run_reader(&db, "run")?.is_none());
        Ok(())
    }
}
