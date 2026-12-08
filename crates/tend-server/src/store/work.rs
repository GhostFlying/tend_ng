use super::Store;
use anyhow::Result;
use codex_app::ToolCall;
use protocol::{
    DispatchIssue, IssueDetail, IssueDispatch, RecordedIssue, RunObservation, TaskAssignment,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

// Keep category in the Router request, not the Runner work payload. Omit the
// legacy default when serializing so retries still match historical receipts.
#[derive(Serialize)]
pub(crate) struct DispatchRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub create_feishu_group: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub create_telegram_topic: bool,
    #[serde(flatten)]
    pub work: DispatchIssue,
}

impl DispatchRequest {
    pub fn parse(
        mut fields: serde_json::Map<String, serde_json::Value>,
    ) -> serde_json::Result<Self> {
        let category: Option<String> = fields
            .remove("category")
            .map(serde_json::from_value)
            .transpose()?;
        let create_feishu_group = fields
            .remove("create_feishu_group")
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or(false);
        let create_telegram_topic = fields
            .remove("create_telegram_topic")
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or(false);
        Ok(Self {
            create_feishu_group,
            create_telegram_topic,
            category,
            work: DispatchIssue::deserialize(serde_json::Value::Object(fields))?,
        })
    }

    fn check_new_work(&self, db: &Connection) -> Result<()> {
        let pin = self.work.agent.as_ref();
        super::runner::check_new_work(
            db,
            self.category(),
            true,
            &self.work,
            pin.and_then(|a| a.runner_id.as_deref()),
            pin.map(|a| a.id.as_str()),
            None,
        )
    }

    pub(crate) fn category(&self) -> &str {
        self.category.as_deref().unwrap_or("issue-router")
    }
}

/// Choose from the same current directory for Main Chat and direct Issue admissions.
pub(super) fn new_category<'a>(
    db: &Connection,
    catalogue: &'a [protocol::AgentCategory],
    requested: Option<&str>,
    record_only: bool,
    work: &DispatchIssue,
) -> Result<Result<&'a protocol::AgentCategory, String>> {
    if let Some(id) = requested {
        let entry = protocol::admitted_agent_category(catalogue, id, Some(true));
        if record_only
            && entry
                .as_ref()
                .is_ok_and(|entry| entry.role == protocol::AgentRole::Work)
        {
            return Ok(entry);
        }
        return Ok(
            protocol::check_agent_category(catalogue, id, Some(true)).and_then(|entry| {
                if entry.role == protocol::AgentRole::Work || entry.id == "issue-router" {
                    Ok(entry)
                } else {
                    Err(format!("New Issue dispatch requires a Work category: {id}"))
                }
            }),
        );
    }
    let mut choices: Vec<_> = catalogue
        .iter()
        .filter(|c| c.dispatchable(true) && c.role == protocol::AgentRole::Work)
        .collect();
    choices.sort_by_key(|c| (c.id != "implementation", &c.id));
    let selected = super::runner::preferred_registered_category(db, catalogue, &choices, work)?
        .or_else(|| choices.first().copied());
    Ok(selected.ok_or_else(|| "no enabled top-level Work category".to_owned()))
}

pub(super) const DISPATCH_QUERY: &str =
    "SELECT i.id, t.id, coalesce(d.operation_id, direct.dispatch_id,
            (SELECT c.operation_id FROM tasks original JOIN child_dispatches c ON c.task_id = original.id
             WHERE original.issue_id = i.id LIMIT 1)),
            m.id, m.chat_id, t.category, t.status,
            i.title, i.objective, t.repo_ids, t.required_capabilities, coalesce(d.request,direct.request), a.contract,
            i.state,
            (SELECT json_remove(run.observation, '$.stopped_execution') FROM task_runs run
              WHERE run.task_id = t.id ORDER BY run.rowid DESC LIMIT 1),
            i.parent_issue_id, t.base_refs, CASE WHEN t.requested_agent->>'id' IS NOT NULL THEN t.requested_agent END,
            n.number, t.requested_model, t.requested_effort,
            CASE WHEN t.status='awaiting_assignment' AND (t.requested_model IS NOT NULL OR t.requested_effort IS NOT NULL)
                 THEN EXISTS(SELECT 1 FROM task_agent_versions v WHERE v.task_id=t.id) END, t.resolved_effort
       FROM tasks t
       JOIN issues i ON i.id = t.issue_id
       JOIN issue_short_numbers n ON n.issue_id = i.id
       LEFT JOIN router_dispatches d ON i.id = d.issue_id
       LEFT JOIN direct_issue_admissions direct ON i.id = direct.issue_id
       JOIN chat_messages m ON m.seq = i.source_seq
       LEFT JOIN runner_assignments a ON a.id = t.current_assignment";

const RECORD_QUERY: &str =
    "SELECT i.id, d.operation_id, m.id, m.chat_id, i.state, d.request, n.number, i.title
       FROM issue_admissions d JOIN issues i ON i.id = d.issue_id
       JOIN issue_short_numbers n ON n.issue_id = i.id
       JOIN chat_messages m ON m.seq = i.source_seq";

impl Store {
    pub(crate) fn correct_dispatch_capabilities(
        &mut self,
        attempt: &str,
        call: &ToolCall,
        issue: &str,
        task: &str,
        previous: &[String],
        required: &[String],
    ) -> Result<serde_json::Value> {
        use serde_json::json;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let origin = tx.prepare_cached("SELECT 1 FROM router_attempts a JOIN router_inputs i ON i.seq=a.seq
            WHERE a.id=?1 AND a.thread_id=?2 AND a.turn_id=?3 AND i.chat_id='main' AND i.is_request AND i.outcome IS NULL")?
            .exists(params![attempt,call.thread_id,call.turn_id])?;
        let conflict = || json!({"code":"dispatch_not_correctable","error":"Read the original Main Chat dispatch and current Task. Correction requires an open, unsent first Task with the expected capabilities and no Run."});
        if !origin {
            return Ok(conflict());
        }
        let receipt = json!({"issue_id":issue,"task_id":task,"previous_capabilities":previous,"required_capabilities":required});
        if let Some(saved) = tx.query_row("SELECT receipt FROM dispatch_capability_corrections WHERE attempt=?1 AND call_id=?2",
            params![attempt,call.call_id], |r| r.get::<_,String>(0)).optional()? {
            return Ok(if saved == receipt.to_string() { receipt } else { conflict() });
        }
        let eligible = tx.prepare_cached("SELECT 1 FROM tasks t JOIN issues i ON i.id=t.issue_id
            JOIN router_dispatches d ON d.task_id=t.id AND d.issue_id=i.id
            JOIN chat_messages m ON m.seq=i.source_seq
            WHERE i.id=?1 AND t.id=?2 AND i.state='open' AND i.parent_issue_id IS NULL AND m.chat_id='main'
            AND json(t.required_capabilities)=?3 AND t.previous_task_id IS NULL
            AND ((t.status='awaiting_assignment' AND t.current_assignment IS NULL) OR
                 (t.status='reserved' AND EXISTS(SELECT 1 FROM runner_assignments a WHERE a.id=t.current_assignment AND a.task_id=t.id AND a.state='reserved')))
            AND NOT EXISTS(SELECT 1 FROM runner_assignments a WHERE a.task_id=t.id AND a.state NOT IN ('reserved','revoked'))
            AND NOT EXISTS(SELECT 1 FROM task_runs r WHERE r.task_id=t.id)
            AND NOT EXISTS(SELECT 1 FROM admitted_tasks other WHERE other.issue_id=i.id AND other.id!=t.id)
            AND NOT EXISTS(SELECT 1 FROM issue_parks p WHERE p.issue_id=i.id)")?
            .exists(params![issue,task,serde_json::to_string(previous)?])?;
        if !eligible {
            return Ok(conflict());
        }
        // Roll back this tentative edit (including existing reservations) on rejection.
        tx.execute(
            "UPDATE tasks SET required_capabilities=?2 WHERE id=?1",
            params![task, serde_json::to_string(required)?],
        )?;
        super::runner::validate_task_requirements(&tx, task)?;
        tx.execute(
            "UPDATE runner_assignments SET state='revoked' WHERE task_id=?1 AND state='reserved'",
            [task],
        )?;
        tx.execute(
            "UPDATE tasks SET current_assignment=NULL,status='awaiting_assignment' WHERE id=?1",
            [task],
        )?;
        tx.execute("DELETE FROM task_agent_versions WHERE task_id=?1", [task])?;
        super::runner::freeze_task_agents(&tx, task)?;
        super::runner::assign_task(&tx, task)?;
        tx.execute(
            "INSERT INTO dispatch_capability_corrections VALUES (?1,?2,?3,?4)",
            params![attempt, call.call_id, task, receipt.to_string()],
        )?;
        super::board::commit(tx)?;
        Ok(receipt)
    }

    pub fn dispatch_issue(
        &mut self,
        attempt_id: &str,
        call: &ToolCall,
        mut dispatch: DispatchRequest,
        record_only: bool,
        dispatcher_name: Option<&str>,
    ) -> Result<Option<IssueDetail>> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let source = tx
            .query_row(
                "SELECT i.message_seq, a.seq, a.number,
                        NOT i.is_request,
                        EXISTS(SELECT 1 FROM chat_messages m JOIN legacy_chat_handoffs h ON h.message_id=m.id WHERE m.seq=i.message_seq AND h.generated)
                 FROM router_attempts a
             JOIN router_inputs i ON i.seq = a.seq
             WHERE a.id = ?1 AND a.thread_id = ?2 AND a.turn_id = ?3
               AND i.outcome IS NULL",
                params![attempt_id, call.thread_id, call.turn_id],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?, row.get::<_, bool>(3)?, row.get::<_, bool>(4)?)),
            )
            .optional()?;
        let Some((source, input_seq, attempt_number, background, quick)) = source else {
            return Ok(None);
        };
        if quick && background {
            return Ok(None);
        }
        // The caller may lose a tool receipt and try a different call ID in
        // the same turn. One confirmed todo has one durable admission.
        if let Some(mode) = tx.query_row(
            "SELECT d.mode FROM feishu_todo_deliveries d JOIN chat_messages m ON m.id=d.message_id WHERE m.seq=?1",
            [source], |r| r.get::<_,String>(0)).optional()? {
            if background || record_only || mode != "work" {
                return Ok(None);
            }
            if let Some(operation) = tx.query_row(
                "SELECT d.operation_id FROM issues w JOIN router_dispatches d ON d.issue_id=w.id WHERE w.source_seq=?1",
                [source], |r| r.get::<_,String>(0)).optional()? {
                return Ok(Some(receipt(&tx, &operation)?));
            }
        }
        // Do not use wording to guess whether a new call after native history
        // loss represents the same work. The previous receipts remain readable.
        if quick && attempt_number > 1 && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM router_attempts old JOIN router_dispatches d ON d.attempt_id=old.id
                           WHERE old.seq=?1 AND old.number<?2)",
            params![input_seq, attempt_number], |row| row.get::<_, bool>(0),
        )? {
            return Ok(None);
        }
        // Prior to v120 an explicit issue-router was stored as an omitted category.
        let submitted = dispatch.category.take();
        let legacy_request = serde_json::to_string(&dispatch)?;
        dispatch.category = submitted;
        let request = serde_json::to_string(&dispatch)?;
        let legacy_replay = dispatch.category.as_deref() == Some("issue-router");
        let work = &dispatch.work;
        let prior = tx
            .query_row(
                "SELECT operation_id, replay_request, recorded, category_defaulted FROM router_dispatches WHERE attempt_id=?1 AND call_id=?2",
                params![attempt_id, call.call_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, bool>(2)?,
                        row.get::<_, bool>(3)?,
                    ))
                },
            )
            .optional()?;
        if let Some((operation_id, saved, recorded, defaulted)) = prior {
            return if (saved == request || (legacy_replay && !defaulted && saved == legacy_request))
                && recorded == record_only
            {
                Ok(Some(receipt(&tx, &operation_id)?))
            } else {
                Ok(None)
            };
        }

        // A replacement native turn generates new call IDs. Return the existing
        // receipt for the exact same admission on this input, while allowing a
        // separate, still outstanding part of a multi-Issue request.
        if attempt_number > 1 && let Some(operation) = tx.query_row(
            "SELECT d.operation_id FROM router_attempts old JOIN router_dispatches d ON d.attempt_id=old.id
             WHERE old.seq=?1 AND old.number<?2 AND (d.replay_request=?3 OR (?5 AND NOT d.category_defaulted AND d.request=?6)) AND d.recorded=?4
             ORDER BY old.number,d.rowid LIMIT 1",
            params![input_seq, attempt_number, request, record_only, legacy_replay, legacy_request], |row| row.get::<_,String>(0),
        ).optional()? {
            return Ok(Some(receipt(&tx, &operation)?));
        }

        if attempt_number > 1 {
            let mut stmt = tx.prepare(
                "SELECT d.operation_id FROM router_attempts a JOIN router_inputs i ON i.seq=a.seq
                 JOIN router_dispatches d ON d.attempt_id=a.id
                 WHERE i.chat_id='main' AND i.seq=?1 AND a.number<?2",
            )?;
            let prior = stmt
                .query_map(params![input_seq, attempt_number], |r| {
                    r.get::<_, String>(0)
                })?
                .collect::<rusqlite::Result<std::collections::BTreeSet<_>>>()?;
            if !prior.is_empty() {
                let acknowledged = call
                    .arguments
                    .get("remaining_after")
                    .cloned()
                    .and_then(|ids| {
                        serde_json::from_value::<std::collections::BTreeSet<String>>(ids).ok()
                    });
                if acknowledged.as_ref() != Some(&prior) {
                    return Ok(None);
                }
            }
        }
        if dispatch.create_feishu_group && !super::feishu_groups::enabled(&tx)? {
            return Err(super::feishu_groups::Unavailable.into());
        }
        if dispatch.create_telegram_topic && !super::telegram_topics::enabled(&tx)? {
            return Err(super::telegram_topics::Unavailable.into());
        }
        let defaulted = dispatch.category.is_none();
        let catalogue = super::categories::read(&tx)?;
        let selected = new_category(
            &tx,
            &catalogue,
            dispatch.category.as_deref(),
            record_only,
            work,
        )?
        .map_err(super::categories::Unavailable)?;
        dispatch.category = Some(selected.id.clone());
        let request = serde_json::to_string(&dispatch)?;
        if !record_only {
            dispatch.check_new_work(&tx)?;
        }
        let issue_id = protocol::new_id();
        let operation_id = protocol::new_id();
        tx.execute(
            "INSERT INTO issues (id, source_seq, title, objective) VALUES (?1, ?2, ?3, ?4)",
            params![issue_id, source, work.title, work.objective],
        )?;
        tx.execute(
            "INSERT INTO router_dispatches (operation_id, issue_id, attempt_id, call_id, request, recorded, category_defaulted)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![operation_id, issue_id, attempt_id, call.call_id, request, record_only, defaulted],
        )?;
        let (source_id, source_chat): (String, String) = tx.query_row(
            "SELECT id, chat_id FROM chat_messages WHERE seq = ?1",
            [source],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        super::issue_chat::dispatch(
            &tx,
            &operation_id,
            &issue_id,
            "router",
            &work.objective,
            Some(&source_id),
            dispatcher_name.filter(|_| source_chat == "main"),
        )?;
        if !record_only {
            start_first_task(&tx, &issue_id, &dispatch, &protocol::new_id())?;
            if !background {
                super::router_feedback::accept_work(
                    &tx,
                    attempt_id,
                    &source_id,
                    &issue_id,
                    "已受理派发，等待 Agent 接手。",
                )?;
            }
        }
        if dispatch.create_feishu_group {
            super::feishu_realtime::request_group(&tx, &issue_id, &operation_id)?;
        }
        if dispatch.create_telegram_topic {
            super::telegram_topics::request_topic(&tx, &issue_id)?;
        }
        let result = receipt(&tx, &operation_id)?;
        super::board::commit(tx)?;
        Ok(Some(result))
    }

    #[cfg(test)]
    pub fn start_recorded_issue(
        &mut self,
        id: &str,
        chat: Option<&str>,
    ) -> Result<Option<IssueDetail>> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = start_first_recorded(&tx, id, chat, &Default::default())?;
        super::board::commit(tx)?;
        Ok(result)
    }

    pub fn issue(&self, id: &str) -> Result<Option<IssueDetail>> {
        let issue = self
            .db
            .query_row(
                &format!(
                    "{DISPATCH_QUERY} WHERE t.id=coalesce(
                    (SELECT id FROM admitted_tasks WHERE issue_id=?1 ORDER BY rowid DESC LIMIT 1),
                    (SELECT id FROM tasks WHERE issue_id=?1 ORDER BY rowid DESC LIMIT 1))"
                ),
                [id],
                read_dispatch,
            )
            .optional()?;
        if let Some(mut issue) = issue {
            issue.artifacts = self.issue_artifacts(id)?;
            return Ok(Some(IssueDetail::Dispatched(Box::new(issue))));
        }
        Ok(self
            .db
            .query_row(
                &format!("{RECORD_QUERY} WHERE i.id = ?1 AND d.task_id IS NULL"),
                [id],
                |row| {
                    let mut record = read_record(row)?;
                    record.work.title = row.get(7)?;
                    Ok(record)
                },
            )
            .optional()?
            .map(IssueDetail::Recorded))
    }

    pub fn read_dispatch(
        &self,
        attempt_id: &str,
        call: &ToolCall,
        operation_id: &str,
    ) -> Result<Option<IssueDetail>> {
        let authorized = self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM router_dispatches d JOIN issues i ON i.id = d.issue_id
             JOIN router_inputs r ON r.message_seq = i.source_seq
             JOIN router_attempts a ON a.seq = r.seq
             WHERE d.operation_id = ?1 AND a.id = ?2 AND a.thread_id = ?3 AND a.turn_id = ?4)",
            params![operation_id, attempt_id, call.thread_id, call.turn_id],
            |row| row.get::<_, bool>(0),
        )?;
        authorized
            .then(|| receipt(&self.db, operation_id))
            .transpose()
    }

    pub fn main_user_request(&self, attempt: &str, call: &ToolCall) -> Result<Option<String>> {
        verified_main_user_request(&self.db, attempt, call)
    }

    pub fn router_chat(&self, attempt: &str, call: &ToolCall) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row(
                "SELECT i.chat_id FROM router_attempts a JOIN router_inputs i ON i.seq = a.seq
             WHERE a.id = ?1 AND a.thread_id = ?2 AND a.turn_id = ?3 AND i.outcome IS NULL",
                params![attempt, call.thread_id, call.turn_id],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn dispatches_for_input(&self, source: i64) -> Result<Vec<IssueDetail>> {
        let mut statement = self.db.prepare(
            "SELECT d.operation_id FROM router_dispatches d JOIN issues i ON i.id = d.issue_id
             JOIN router_attempts o ON o.id = d.attempt_id WHERE o.seq = ?1 ORDER BY i.rowid",
        )?;
        statement
            .query_map([source], |row| row.get::<_, String>(0))?
            .map(|id| receipt(&self.db, &id?))
            .collect()
    }
}

pub(super) fn verified_main_user_request(
    db: &Connection,
    attempt: &str,
    call: &ToolCall,
) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT m.id FROM router_attempts a JOIN router_inputs i ON i.seq=a.seq
         JOIN chat_messages m ON m.seq=i.message_seq WHERE a.id=? AND a.thread_id=? AND a.turn_id=?
         AND i.outcome IS NULL AND i.is_request AND i.chat_id='main' AND m.chat_id='main'
         AND NOT EXISTS(SELECT 1 FROM legacy_chat_handoffs WHERE message_id=m.id)
         AND NOT EXISTS(SELECT 1 FROM feishu_todo_deliveries WHERE message_id=m.id)",
            params![attempt, call.thread_id, call.turn_id],
            |r| r.get(0),
        )
        .optional()?)
}

pub(super) fn start_first_recorded(
    db: &Connection,
    id: &str,
    chat: Option<&str>,
    requirements: &protocol::ModelRequirements,
) -> Result<Option<IssueDetail>> {
    let record = db
        .query_row(
            "SELECT d.operation_id, d.task_id, d.request, i.state
             FROM issue_admissions d JOIN issues i ON i.id = d.issue_id
             JOIN chat_messages m ON m.seq = i.source_seq
             WHERE i.id = ?1 AND d.recorded = 1 AND (?2 IS NULL OR m.chat_id = ?2)",
            params![id, chat],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((operation, task, raw, state)) = record else {
        return Ok(None);
    };
    if task.is_some() && requirements.requested() {
        return Ok(None);
    }
    if task.is_none() {
        if state != "open" {
            return Ok(None);
        }
        let mut dispatch = DispatchRequest::parse(serde_json::from_str(&raw)?)?;
        for (original, explicit) in [
            (&mut dispatch.work.requirements.model, &requirements.model),
            (
                &mut dispatch.work.requirements.reasoning_effort,
                &requirements.reasoning_effort,
            ),
        ] {
            if let Some(value) = explicit {
                if original.as_ref().is_some_and(|saved| saved != value) {
                    return Ok(None);
                }
                *original = Some(value.clone());
            }
        }
        dispatch.check_new_work(db)?;
        start_first_task(db, id, &dispatch, &protocol::new_id())?;
    }
    Ok(Some(receipt(db, &operation)?))
}

pub(super) fn start_first_task(
    db: &Connection,
    issue: &str,
    dispatch: &DispatchRequest,
    task: &str,
) -> Result<()> {
    insert_first_task(db, issue, dispatch, task, false)?;
    bind_first_task(db, issue, task)?;
    // The first Task becomes a Queue target at commit, even without a
    // Runner. Attach earlier group inputs before later inputs can flush it.
    super::feishu_groups::deliver_unassigned(db, task)?;
    super::runner::freeze_task_agents(db, task)?;
    let issue = db.query_row(
        &format!("{DISPATCH_QUERY} WHERE t.id = ?1"),
        [&task],
        read_dispatch,
    )?;
    super::runner::assign(db, issue)
}

pub(super) fn bind_first_task(db: &Connection, issue: &str, task: &str) -> Result<()> {
    db.execute(
        "UPDATE router_dispatches SET task_id=?1 WHERE issue_id=?2 AND task_id IS NULL",
        params![task, issue],
    )?;
    db.execute(
        "UPDATE direct_issue_admissions SET task_id=?1 WHERE issue_id=?2 AND task_id IS NULL",
        params![task, issue],
    )?;
    super::pull_review::bind_first_task(db, issue, task)
}

pub(super) fn insert_first_task(
    db: &Connection,
    issue: &str,
    dispatch: &DispatchRequest,
    task: &str,
    queued: bool,
) -> Result<()> {
    let work = &dispatch.work;
    let catalogue = super::categories::read(db)?;
    let category = if queued {
        protocol::admitted_agent_category(&catalogue, dispatch.category(), Some(true))
    } else {
        protocol::check_agent_category(&catalogue, dispatch.category(), Some(true))
    }
    .map_err(super::categories::Unavailable)?;
    // An interactive root keeps its workspace across ordinary follow-up
    // Tasks even when its explicitly selected Owner is a coordinator.
    let workspace = (category.role == protocol::AgentRole::Work
        || db
            .prepare_cached("SELECT 1 FROM direct_issue_admissions WHERE issue_id=?1")?
            .exists([issue])?)
    .then_some(issue);
    db.execute(
        "INSERT INTO tasks (id, issue_id, category, status, repo_ids, required_capabilities, base_refs,
                            requested_agent, pinned_runner_id, pinned_agent_id, workspace_key, requested_model, requested_effort)
         VALUES (?1, ?2, ?9, ?11, ?3, ?4, ?5, ?6, ?7, ?8, ?10, ?12, ?13)",
        params![
            task, issue,
            serde_json::to_string(&work.repo_ids)?,
            serde_json::to_string(&work.required_capabilities)?,
            serde_json::to_string(&work.base_refs)?,
            work.agent.as_ref().map(serde_json::to_string).transpose()?,
            work.agent.as_ref().and_then(|agent| agent.runner_id.as_ref()),
            work.agent.as_ref().map(|agent| &agent.id),
            dispatch.category(),
            workspace,
            if queued {"schedule_queued"} else {"awaiting_assignment"},
            work.requirements.model, work.requirements.reasoning_effort,
        ],
    )?;
    Ok(())
}

pub(super) fn accepted_owner(
    db: &Connection,
    issue: &str,
) -> Result<Option<(String, Option<String>)>> {
    Ok(db
        .query_row(
            "SELECT a.id, json_extract(a.contract, '$.placement.agent.id')
         FROM tasks t JOIN runner_assignments a ON a.task_id = t.id
         WHERE t.issue_id = ?1 AND a.state = 'accepted'
         ORDER BY t.rowid DESC, a.rowid DESC LIMIT 1",
            [issue],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

pub(super) fn receipt(db: &Connection, operation: &str) -> Result<IssueDetail> {
    let task: Option<String> = db.query_row(
        "SELECT task_id FROM issue_admissions WHERE operation_id=?1",
        [operation],
        |r| r.get(0),
    )?;
    if let Some(task) = task {
        let issue = db.query_row(&format!("{DISPATCH_QUERY} WHERE t.id=?1"), [task], |row| {
            let mut issue = read_dispatch(row)?;
            // This is a projection of the original dispatch receipt.
            // The live Issue read and newly issued assignments use i.title instead.
            let raw: String = row.get(11)?;
            let original = original_dispatch(11, &raw)?.work;
            issue.work.title = original.title;
            issue.work.required_capabilities = original.required_capabilities;
            Ok(issue)
        })?;
        return Ok(IssueDetail::Dispatched(Box::new(issue)));
    }
    Ok(IssueDetail::Recorded(db.query_row(
        &format!("{RECORD_QUERY} WHERE d.operation_id = ?1"),
        [operation],
        read_record,
    )?))
}

fn original_dispatch(column: usize, raw: &str) -> rusqlite::Result<DispatchRequest> {
    serde_json::from_str(raw)
        .and_then(DispatchRequest::parse)
        .map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                column,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })
}

fn read_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<RecordedIssue> {
    let dispatch = original_dispatch(5, row.get_ref(5)?.as_str()?)?;
    Ok(RecordedIssue {
        issue_id: row.get(0)?,
        short_number: row.get(6)?,
        operation_id: row.get(1)?,
        source_message_id: row.get(2)?,
        chat_id: row.get(3)?,
        issue_state: row.get(4)?,
        work: dispatch.work,
    })
}

fn waiting_for_capacity(category: &str) -> String {
    format!(
        "A matching Agent is registered in category {category}. Waiting for an eligible Runner and available workspace or slot."
    )
}

pub(super) fn read_dispatch(row: &rusqlite::Row<'_>) -> rusqlite::Result<IssueDispatch> {
    let mut placement = row
        .get::<_, Option<String>>(12)?
        .map(|contract| serde_json::from_str::<TaskAssignment>(&contract))
        .transpose()
        .map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                12,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })?
        .map(|assignment| assignment.placement);
    if let Some(placement) = &mut placement
        && placement.reasoning_effort.is_none()
    {
        placement.reasoning_effort = row.get(22)?;
    }
    let run = row
        .get::<_, Option<String>>(14)?
        .map(|value| serde_json::from_str::<RunObservation>(&value))
        .transpose()
        .map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                14,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })?;
    let category: String = row.get(5)?;
    let status: String = row.get(6)?;
    let requirements = protocol::ModelRequirements {
        model: row.get(19)?,
        reasoning_effort: row.get(20)?,
    };
    let known_match: Option<bool> = row.get(21)?;
    let assignment_reason = (status == "awaiting_assignment").then(|| {
        if let Some(known) = known_match {
            return if known {
                waiting_for_capacity(&category)
            } else { requirements.no_match() };
        }
        format!("Waiting for assignment in category {category}. Check eligible Runners, available slots, required repositories and capabilities, and any pinned Agent.")
    });
    Ok(IssueDispatch {
        issue_id: row.get(0)?,
        short_number: row.get(18)?,
        task_id: row.get(1)?,
        operation_id: row.get(2)?,
        source_message_id: row.get(3)?,
        chat_id: row.get(4)?,
        category,
        status,
        assignment_reason,
        placement,
        issue_state: row.get(13)?,
        parent_issue_id: row.get(15)?,
        run,
        artifacts: Vec::new(),
        work: DispatchIssue {
            requirements,
            title: row.get(7)?,
            objective: row.get(8)?,
            repo_ids: read_list(row, 9)?,
            required_capabilities: read_list(row, 10)?,
            agent: row
                .get::<_, Option<String>>(17)?
                .map(|value| serde_json::from_str(&value))
                .transpose()
                .map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        17,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })?,
            base_refs: serde_json::from_str(row.get_ref(16)?.as_str()?).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    16,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })?,
        },
    })
}

pub(super) fn read_list(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Vec<String>> {
    serde_json::from_str(row.get_ref(index)?.as_str()?).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })
}
