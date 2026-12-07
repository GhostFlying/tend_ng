use super::{Store, backlog, control, coordination, issue_chat, runner, work};
use anyhow::Result;
use protocol::{IssueAssignmentChange, IssueDetail, ModelRequirements, TaskAssignment};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};

pub(crate) const CONFLICT: &str = "Issue assignment conflict: verify the Issue and operation ID, and stop or wait for current execution to settle before switching";

#[derive(Clone, Copy)]
pub(super) enum Actor<'a> {
    User,
    Router,
    Parent { issue: &'a str, agent: &'a str },
}

impl Actor<'_> {
    fn key(self) -> String {
        match self {
            Self::User => "user".into(),
            Self::Router => "router".into(),
            Self::Parent { issue, .. } => format!("parent:{issue}"),
        }
    }
}

impl Store {
    pub(crate) fn assign_issue(
        &mut self,
        issue: &str,
        router: bool,
        operation: &str,
        change: &IssueAssignmentChange,
        start_command: bool,
    ) -> Result<control::ResultState<Value>> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let actor = if router { Actor::Router } else { Actor::User };
        let result = apply(&tx, issue, actor, operation, change, start_command)?;
        if matches!(result, control::ResultState::Found(_)) {
            super::board::commit(tx)?;
            crate::feishu::wake_issue_groups();
        }
        Ok(result)
    }
}

fn preferences(
    category: &str,
    agent: Option<&str>,
    previous: &ModelRequirements,
    change: &IssueAssignmentChange,
) -> (String, Option<String>, ModelRequirements) {
    let selected_category = change.category.as_deref().unwrap_or(category);
    let selected_agent = change
        .agent_id
        .as_deref()
        .or(if selected_category == category {
            agent
        } else {
            None
        });
    let inherit = selected_category == category && selected_agent == agent;
    let requirements = ModelRequirements {
        model: change
            .requirements
            .model
            .clone()
            .or_else(|| inherit.then(|| previous.model.clone()).flatten()),
        reasoning_effort: change.requirements.reasoning_effort.clone().or_else(|| {
            (inherit
                && change
                    .requirements
                    .model
                    .as_ref()
                    .is_none_or(|model| Some(model) == previous.model.as_ref()))
            .then(|| previous.reasoning_effort.clone())
            .flatten()
        }),
    };
    (
        selected_category.to_owned(),
        selected_agent.map(str::to_owned),
        requirements,
    )
}

pub(super) fn apply(
    db: &Connection,
    issue: &str,
    actor: Actor<'_>,
    operation: &str,
    change: &IssueAssignmentChange,
    start_command: bool,
) -> Result<control::ResultState<Value>> {
    use control::ResultState::{Conflict, Found, Missing};
    if !change.valid() {
        return Ok(Conflict);
    }
    let Some((state, parent, depth, root)) = db
        .query_row(
            "SELECT state,parent_issue_id,depth,root_issue_id FROM issues WHERE id=?1",
            [issue],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, u32>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?
    else {
        return Ok(Missing);
    };
    if let Actor::Parent { issue: caller, .. } = actor
        && parent.as_deref() != Some(caller)
    {
        return Ok(Missing);
    }
    let actor_key = actor.key();
    let action = if start_command { "start" } else { "assign" };
    let raw = serde_json::to_string(change)?;
    if let Some(saved) = backlog::original(db, &actor_key, operation, issue, action, Some(&raw))? {
        return Ok(saved);
    }
    if state == "cancelled"
        || db
            .prepare_cached("SELECT 1 FROM tend_reviews WHERE review_issue_id=?")?
            .exists([issue])?
    {
        return Ok(Conflict);
    }
    let parked = backlog::parked(db, issue)?;
    let prompt = change
        .prompt
        .as_deref()
        .filter(|text| !text.trim().is_empty());
    let start = start_command || change.start_now.unwrap_or(!parked || prompt.is_some());
    let record = db.query_row("SELECT operation_id,request FROM issue_admissions WHERE issue_id=?1 AND task_id IS NULL AND recorded=1",
        [issue], |r| Ok((r.get::<_,String>(0)?, r.get::<_,String>(1)?))).optional()?;
    let scope = |host, runner, workspace_root| runner::ReassignScope {
        host,
        runner,
        workspace_root,
        depth,
        task_workspace: false,
    };
    let (detail, task, stop) = if let Some((original, request)) = record {
        if state != "open" {
            return Ok(Conflict);
        }
        let mut dispatch = work::DispatchRequest::parse(serde_json::from_str(&request)?)?;
        let (category, name, requirements) = preferences(
            dispatch.category(),
            dispatch.work.agent.as_ref().map(|a| a.id.as_str()),
            &dispatch.work.requirements,
            change,
        );
        dispatch.work.requirements = requirements;
        let preferred = dispatch
            .work
            .agent
            .as_ref()
            .and_then(|a| a.runner_id.as_deref());
        let (profile, agent) = runner::reassignment_candidate(
            db,
            &category,
            &dispatch.work,
            name.as_deref(),
            scope(None, preferred, None),
        )?;
        dispatch.work.agent = name.map(|id| protocol::AgentPin {
            id,
            runner_id: None,
        });
        dispatch.category = Some(category);
        let request = serde_json::to_string(&dispatch)?;
        db.execute(
            "UPDATE direct_issue_admissions SET request=?2 WHERE issue_id=?1",
            params![issue, request],
        )?;
        db.execute(
            "UPDATE router_dispatches SET request=?2 WHERE issue_id=?1",
            params![issue, request],
        )?;
        if let Some(prompt) = prompt {
            write_prompt(db, issue, actor, None, prompt)?;
        }
        let task = if start {
            dispatch.work.agent = Some(protocol::AgentPin {
                id: agent.id,
                runner_id: Some(profile.runner_id),
            });
            let task = protocol::new_id();
            work::start_first_task(db, issue, &dispatch, &task)?;
            Some(task)
        } else {
            None
        };
        (work::receipt(db, &original)?, task, None)
    } else {
        if start_command && !parked {
            return Ok(Conflict);
        }
        let Some((previous, old_status, pin, pinned_agent, workspace)) = db.query_row(
            "SELECT id,status,pinned_runner_id,pinned_agent_id,workspace_key FROM admitted_tasks WHERE issue_id=?1 ORDER BY rowid DESC LIMIT 1",
            [issue], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?,r.get::<_,Option<String>>(3)?,r.get::<_,Option<String>>(4)?))
        ).optional()? else { return Ok(Conflict) };
        if !matches!(
            old_status.as_str(),
            "completed" | "failed" | "cancelled" | "waiting"
        ) || db.query_row(
            "SELECT EXISTS(SELECT 1 FROM task_runs r JOIN tasks t ON t.id=r.task_id
                    WHERE t.issue_id=?1 AND r.observation->'phase'->>'state'='started')
                 OR EXISTS(SELECT 1 FROM task_controls c JOIN tasks t ON t.id=c.task_id
                    WHERE t.issue_id=?1 AND c.state='pending' AND c.action->>'kind'='stop')",
            [issue],
            |r| r.get::<_, bool>(0),
        )? || start && parked && !backlog::can_unpark(db, issue)?
        {
            return Ok(Conflict);
        }
        let accepted = db.query_row(
            "SELECT a.contract, r.host_id, r.profile->>'workspace_root'
             FROM tasks t JOIN runner_assignments a ON a.task_id=t.id AND a.state='accepted'
             JOIN runners r ON r.id=a.runner_id WHERE t.issue_id=?1 ORDER BY t.rowid DESC,a.rowid DESC LIMIT 1",
            [issue], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?)),
        ).optional()?;
        let prior: Option<TaskAssignment> = accepted
            .as_ref()
            .map(|(raw, _, _)| serde_json::from_str(raw))
            .transpose()?;
        let binding_runner = prior
            .as_ref()
            .map(|a| a.placement.runner_id.clone())
            .or(pin)
            .or(db
                .query_row(
                    "SELECT runner_id FROM handoff_roots WHERE root_id=?1",
                    [&root],
                    |r| r.get(0),
                )
                .optional()?);
        let binding = match accepted {
            Some((_, host, directory)) => Some((host, directory)),
            None => {
                if let Some(id) = &binding_runner {
                    db.query_row(
                        "SELECT host_id,profile->>'workspace_root' FROM runners WHERE id=?1",
                        [id],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
                    )
                    .optional()?
                } else {
                    None
                }
            }
        };
        let mut dispatch = db.query_row(
            &format!("{} WHERE t.id=?1", work::DISPATCH_QUERY),
            [&previous],
            work::read_dispatch,
        )?;
        let old_agent = pinned_agent
            .as_deref()
            .or(prior.as_ref().map(|a| a.placement.agent.id.as_str()));
        let (category, name, requirements) = preferences(
            &dispatch.category,
            old_agent,
            &dispatch.work.requirements,
            change,
        );
        dispatch.work.requirements = requirements;
        let workspace = workspace.or_else(|| {
            prior.as_ref().map(|a| {
                a.workspace_key()
                    .map(str::to_owned)
                    .unwrap_or_else(|| a.workspace_path())
            })
        });
        let scope = runner::ReassignScope {
            depth,
            host: binding.as_ref().map(|b| b.0.as_str()),
            runner: binding_runner.as_deref(),
            workspace_root: binding.as_ref().and_then(|b| b.1.as_deref()),
            task_workspace: workspace
                .as_ref()
                .is_some_and(|key| key.starts_with("tasks/")),
        };
        let (profile, agent) =
            runner::reassignment_candidate(db, &category, &dispatch.work, name.as_deref(), scope)?;
        let task = protocol::new_id();
        let stop = if old_status == "waiting" {
            let id = format!("supersede-{task}");
            let Found(control) =
                control::submit(db, &id, &previous, None, &protocol::ControlAction::Stop)?
            else {
                anyhow::bail!("could not persist Stop for superseded Task {previous}");
            };
            db.execute("INSERT INTO parked_tasks(task_id,control_id) VALUES(?1,?2) ON CONFLICT(task_id) DO UPDATE SET control_id=excluded.control_id", params![previous, id])?;
            super::external::clear_waits(db, &previous)?;
            super::attention::withdraw_idle_wait(db, issue, &previous)?;
            (control.state == "pending").then_some(id)
        } else {
            None
        };
        db.execute(
            "INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities,base_refs,pinned_runner_id,
                               pinned_agent_id,previous_task_id,workspace_key,requested_agent,requested_model,requested_effort)
             SELECT ?1,issue_id,?3,?4,repo_ids,required_capabilities,base_refs,?5,?6,id,?7,?8,?9,?10 FROM tasks WHERE id=?2",
            params![task, previous, category, if start { "awaiting_assignment" } else { "cancelled" }, profile.runner_id,
                agent.id, workspace, json!({"id": agent.id, "reassignment": previous}).to_string(),
                dispatch.work.requirements.model, dispatch.work.requirements.reasoning_effort],
        )?;
        runner::freeze_task_agent_for_runner(db, &task, &profile, &agent)?;
        coordination::flush_pending(db, &previous)?;
        // Already delivered inputs may still start a Run before the Runner
        // receives Stop. Leave their ownership intact until the Stop receipt.
        if stop.is_none() {
            coordination::move_pending(db, &previous, &task)?;
        }
        if let Some(prompt) = prompt {
            write_prompt(db, issue, actor, Some(&task), prompt)?;
        }
        if start {
            db.execute("DELETE FROM issue_parks WHERE issue_id=?1", [issue])?;
            runner::assign_task(db, &task)?;
        } else {
            db.execute("INSERT OR IGNORE INTO issue_parks VALUES (?1)", [issue])?;
        }
        (
            IssueDetail::Dispatched(Box::new(db.query_row(
                &format!("{} WHERE t.id=?1", work::DISPATCH_QUERY),
                [&task],
                work::read_dispatch,
            )?)),
            Some(task),
            stop,
        )
    };
    if start {
        super::attention::withdraw_failed_runs(db, issue)?;
    }
    let mut receipt = serde_json::to_value(detail)?;
    receipt["assignment_operation_id"] = json!(operation);
    receipt["start_now"] = json!(start);
    if let Some(stop) = stop {
        receipt["stop_control_id"] = json!(stop);
    }
    if let Some(task) = task {
        receipt["task_id"] = json!(task);
    }
    backlog::save(
        db,
        &actor_key,
        operation,
        issue,
        action,
        Some(&raw),
        &receipt,
    )?;
    Ok(Found(receipt))
}

fn write_prompt(
    db: &Connection,
    issue: &str,
    actor: Actor<'_>,
    task: Option<&str>,
    prompt: &str,
) -> Result<()> {
    let id = protocol::new_id();
    let (kind, author) = match actor {
        Actor::Parent { agent, .. } => ("relay", agent),
        _ => ("user", "user"),
    };
    db.execute(
        "INSERT INTO issue_messages(id,issue_id,kind,author,text) VALUES (?1,?2,?3,?4,?5)",
        params![id, issue, kind, author, prompt],
    )?;
    if let Some(task) = task {
        issue_chat::enqueue(db, task, task, &issue_chat::message(db, &id)?)?;
    } else {
        // The first Task drains this durable unassigned Issue-message queue.
        db.execute(
            "INSERT INTO issue_group_unassigned(local_id,issue_id,summary,urgent,received_ms)
                    VALUES(?1,?2,?3,1,CAST(unixepoch('subsec')*1000 AS INTEGER))",
            params![id, issue, prompt],
        )?;
    }
    Ok(())
}
