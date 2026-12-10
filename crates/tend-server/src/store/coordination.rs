use anyhow::Result;
use protocol::{
    AgentRole, IssueDelivery, IssueInput, IssueInputCause, RUNNER_SYNC_BATCH, RunObservation,
    RunOutcome, RunPhase, RunnerProfile, TaskAssignment, WorkAction, WorkOperation,
    matching_task_agent,
};
use rusqlite::{Connection, OptionalExtension, params};

const CHILD_WINDOW_MS: i64 = 300_000;
// The outer Issue is i. Walking upward also covers cancellation of an intermediate Issue.
const CANCELLED_TREE: &str = "EXISTS (WITH RECURSIVE lineage(parent,state) AS (
    SELECT i.parent_issue_id,i.state UNION ALL
    SELECT p.parent_issue_id,p.state FROM issues p JOIN lineage l ON p.id=l.parent
) SELECT 1 FROM lineage WHERE state='cancelled')";
const NOW_MS: &str = "CAST(unixepoch('subsec') * 1000 AS INTEGER)";

pub fn apply(
    db: &Connection,
    runner: &RunnerProfile,
    operation: &WorkOperation,
    comment_baselines: &super::codebase_comments::Prelinks,
) -> Result<bool> {
    let runner_id = runner.runner_id.as_str();
    let serialized = serde_json::to_string(operation)?;
    let prior = db
        .query_row(
            "SELECT runner_id, operation FROM runner_operations WHERE id = ?1",
            [&operation.operation_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;
    if let Some((origin, content)) = prior {
        let matches = origin == runner_id && serialized == content;
        if matches
            && let WorkAction::LinkPull { url } = &operation.action
            && let Some(url) = protocol::PullRef::parse(url).map(|pull| pull.url())
            && let Some(prelink) = comment_baselines.get(&url)
        {
            super::codebase_comments::record_existing_prelink(db, &url, prelink)?;
        }
        return Ok(matches);
    }

    let source = db
        .query_row(
            "SELECT i.id, i.source_seq, i.parent_issue_id, t.category, t.id, a.contract,
                json_extract(r.observation, '$.turn_id') IS NOT NULL, i.depth
         FROM task_runs r JOIN runner_assignments a ON a.id = r.assignment_id
         JOIN tasks t ON t.id = r.task_id AND t.id = a.task_id
         JOIN issues i ON i.id = t.issue_id
         WHERE r.id = ?1 AND a.id = ?2 AND a.runner_id = ?3 AND a.state = 'accepted'",
            params![operation.run_id, operation.assignment_id, runner_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, bool>(6)?,
                    row.get::<_, u32>(7)?,
                ))
            },
        )
        .optional()?;
    let Some((
        source_issue,
        source_message,
        parent_issue,
        category,
        source_task,
        contract,
        has_turn,
        depth,
    )) = source
    else {
        return Ok(false);
    };
    let role = if let Some(role) = protocol::legacy_agent_role(&category) {
        role
    } else {
        let assignment: TaskAssignment = serde_json::from_str(&contract)?;
        let Some(role @ (AgentRole::Coordinator | AgentRole::Work | AgentRole::Review)) =
            assignment.role()
        else {
            return Ok(false);
        };
        if assignment.placement.agent.category != category {
            return Ok(false);
        }
        role
    };
    let owner = matches!(role, AgentRole::Coordinator | AgentRole::Work);
    let owns_root = parent_issue.is_none() && owner;
    if !owner
        && matches!(
            operation.action,
            WorkAction::ReportIssue { .. }
                | WorkAction::ForwardIssueMessage { .. }
                | WorkAction::EscalateAttention { .. }
                | WorkAction::AnswerChildAttention { .. }
        )
        || !owns_root
            && matches!(
                operation.action,
                WorkAction::PublishInvestigation { .. }
                    | WorkAction::AskAttention {
                        proposal: Some(_),
                        ..
                    }
            )
    {
        return Ok(false);
    }
    if let WorkAction::PublishInvestigation { text, corrects, .. } = &operation.action
        && (!has_turn || text.trim().is_empty() || !db.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM investigation_conclusions WHERE issue_id=?1 AND corrects IS ?2)
             AND (?2 IS NULL OR EXISTS(SELECT 1 FROM investigation_conclusions WHERE issue_id=?1 AND message_id=?2))",
            params![source_issue, corrects], |r| r.get::<_,bool>(0))?)
    {
        return Ok(false);
    }
    if let WorkAction::AskStageAttention { report_id, .. } = &operation.action
        && (!owns_root
            || !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM issue_reports report
                 JOIN runner_operations op ON op.id = report.id
                 JOIN task_runs run ON run.id = json_extract(op.operation, '$.run_id')
                 WHERE report.id = ?1 AND report.issue_id = ?2 AND (run.task_id = ?3 OR EXISTS(
                    SELECT 1 FROM investigation_conclusions c WHERE c.message_id=report.id)))",
                params![report_id, source_issue, source_task],
                |row| row.get::<_, bool>(0),
            )?)
    {
        return Ok(false);
    }
    if let WorkAction::Delegate {
        category: requested,
        additional_work_reason,
        work,
        ..
    } = &operation.action
    {
        anyhow::ensure!(
            depth < protocol::MAX_ISSUE_DEPTH,
            protocol::DELEGATION_DEPTH_ERROR
        );
        if !owner
            || !work.requirements.valid()
            || !super::categories::read(db)?.iter().any(|entry| {
                entry.id == *requested
                    && entry.delegated
                    && runner.supports_category(entry, false)
                    && (additional_work_reason.is_none() || entry.role == AgentRole::Work)
            })
            || work
                .agent
                .as_ref()
                .is_some_and(|agent| !agent.valid() || agent.runner_id.is_some())
            || (matches!(additional_work_reason, Some(reason) if
                role != AgentRole::Work || !protocol::valid_additional_work_reason(reason)))
        {
            return Ok(false);
        }
    }

    match &operation.action {
        WorkAction::RequestReview {
            issue_id,
            task_id,
            candidate,
            scope,
            work,
            rereview,
        } if role == AgentRole::Review
            || !protocol::valid_id(issue_id)
            || !protocol::valid_id(task_id)
            || !protocol::valid_tend_review(candidate, scope, work)
            || *rereview && work.agent.is_some()
            || !work.repo_ids.iter().all(|repo| {
                db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM tasks WHERE id = ?1
                         AND EXISTS(SELECT 1 FROM json_each(tasks.repo_ids) j WHERE j.value = ?2))",
                    params![source_task, repo],
                    |row| row.get::<_, bool>(0),
                )
                .unwrap_or(false)
            }) =>
        {
            return Ok(false);
        }
        WorkAction::DeliverReview { result, request_id } => {
            let bound = super::tend_review::request_for_run(db, &operation.run_id)?;
            if role != AgentRole::Review
                || !result.valid()
                || bound.is_none()
                || request_id
                    .as_ref()
                    .is_some_and(|id| Some(id) != bound.as_ref())
            {
                return Ok(false);
            }
        }
        _ => {}
    }
    let rereview_author = if let WorkAction::RequestReview {
        issue_id,
        task_id,
        candidate,
        rereview: true,
        ..
    } = &operation.action
    {
        let author: TaskAssignment = serde_json::from_str(&contract)?;
        let Some(ready) = super::tend_review::can_request_again(
            db,
            task_id,
            issue_id,
            &author,
            candidate,
            &operation.run_id,
        )?
        else {
            return Ok(false);
        };
        Some((author, ready))
    } else {
        None
    };
    if let WorkAction::RequestReview { candidate, .. } = &operation.action
        && let Some(file) = candidate.strip_prefix("artifact:")
        && (!protocol::valid_id(file) || !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM artifacts WHERE id = ?1 AND issue_id = ?2 AND task_id = ?3)",
            params![file, source_issue, source_task], |row| row.get::<_, bool>(0),
        )?)
    {
        return Ok(false);
    }
    if let WorkAction::WithdrawAttention { request } = &operation.action {
        let claimed: TaskAssignment = serde_json::from_str(&contract)?;
        let current_owner = db.query_row(
            "SELECT current_assignment = ?2 AND NOT EXISTS(
                 SELECT 1 FROM admitted_tasks newer WHERE newer.issue_id = t.issue_id AND newer.rowid > t.rowid
             ) FROM tasks t WHERE t.id = ?1",
            params![source_task, operation.assignment_id],
            |row| row.get::<_, Option<bool>>(0),
        )? == Some(true);
        if !has_turn
            || !current_owner
            || !request.valid()
            || !protocol::valid_id(&operation.operation_id)
            || claimed.role() != Some(role)
            || claimed.issue_id != source_issue
            || claimed.task_id != source_task
            || claimed.placement.assignment_id != operation.assignment_id
            || claimed.placement.runner_id != runner_id
            || claimed.placement.agent.category != category
            || !protocol::valid_id(&claimed.placement.agent.id)
        {
            return Ok(false);
        }
    }
    if let WorkAction::ManageFeishuGroup { change } = &operation.action
        && (!has_turn || !change.valid() || !protocol::valid_id(&operation.operation_id))
    {
        return Ok(false);
    }
    if matches!(operation.action, WorkAction::ManageSchedule { .. })
        && (!has_turn || role == AgentRole::Review)
    {
        return Ok(false);
    }
    let rename_agent = if let WorkAction::RenameIssue { issue_id, title } = &operation.action {
        if issue_id != &source_issue
            || !has_turn
            || protocol::normalize_issue_title(title) != Some(title.as_str())
            || !protocol::valid_id(&operation.operation_id)
        {
            return Ok(false);
        }
        let claimed: TaskAssignment = serde_json::from_str(&contract)?;
        if claimed.issue_id != source_issue
            || claimed.task_id != source_task
            || claimed.placement.assignment_id != operation.assignment_id
            || claimed.placement.runner_id != runner_id
            || claimed.placement.agent.category != category
            || !protocol::valid_id(&claimed.placement.agent.id)
        {
            return Ok(false);
        }
        Some(claimed.placement.agent.id)
    } else {
        None
    };
    db.execute(
        "INSERT INTO runner_operations (id, runner_id, operation) VALUES (?1, ?2, ?3)",
        params![operation.operation_id, runner_id, serialized],
    )?;
    use super::feishu_groups::review;
    let attention_reply = if owns_root
        && let WorkAction::PostIssueMessage {
            reply_to: Some(input),
            ..
        } = &operation.action
    {
        super::attention::answer_origin(db, &source_issue, input)?
    } else {
        None
    };
    let route = match &operation.action {
        WorkAction::PublishInvestigation { corrects, .. } => Some((corrects.as_deref(), false)),
        WorkAction::ReportIssue { reply_to, .. } => Some((reply_to.as_deref(), reply_to.is_some())),
        WorkAction::PostIssueMessage { reply_to, .. } => Some((
            attention_reply
                .as_ref()
                .and_then(|r| r.feishu_message.as_deref())
                .or(reply_to.as_deref()),
            false,
        )),
        WorkAction::WithdrawAttention { request } => {
            Some((Some(request.attention_id.as_str()), false))
        }
        WorkAction::SubmitArtifact { .. } => Some((None, false)),
        _ => None,
    };
    if let Some((origin, explicit_review)) = route {
        review::capture(
            db,
            &source_issue,
            &operation.operation_id,
            &operation.run_id,
            origin,
            explicit_review,
        )?;
    }
    match &operation.action {
        WorkAction::AssignChildIssue {
            child_issue_id,
            change,
        } => {
            if !owner
                || depth >= protocol::MAX_ISSUE_DEPTH
                || !change.valid()
                || super::backlog::old_task(db, &source_task)?
                || !db
                    .prepare_cached(
                        "SELECT 1 FROM tasks t JOIN issues i ON i.id=t.issue_id
                    WHERE t.id=?1 AND t.current_assignment=?2 AND i.state!='cancelled'",
                    )?
                    .exists(params![source_task, operation.assignment_id])?
            {
                return Ok(true);
            }
            let assigned: TaskAssignment = serde_json::from_str(&contract)?;
            let result = super::reassign::apply(
                db,
                child_issue_id,
                super::reassign::Actor::Parent {
                    issue: &source_issue,
                    agent: &assigned.placement.agent.id,
                },
                &operation.operation_id,
                change,
                false,
            );
            use super::control::ResultState;
            let reason = match result {
                Ok(ResultState::Found(_)) => None,
                Ok(ResultState::Missing) => {
                    Some("Only a direct child Issue can be reassigned".to_owned())
                }
                Ok(ResultState::Conflict) => Some(super::reassign::CONFLICT.to_owned()),
                Err(error)
                    if error.is::<protocol::SelectionError>()
                        || error.is::<super::categories::Unavailable>() =>
                {
                    Some(error.to_string())
                }
                Err(error) => return Err(error),
            };
            if let Some(reason) = reason
                && let Some(target) = target_task(db, &source_issue)?
            {
                enqueue(
                    db,
                    &target,
                    IssueInput {
                        input_id: operation.operation_id.clone(),
                        child_issue_id: child_issue_id.clone(),
                        child_task_id: latest_task(db, child_issue_id)?.unwrap_or_default(),
                        cause: IssueInputCause::NoCandidate {
                            missing_repo_ids: vec![],
                            category: change.category.clone().unwrap_or_default(),
                            required_capabilities: vec![],
                            agent_id: change.agent_id.clone(),
                        },
                        summary: format!(
                            "Could not reassign child Issue {child_issue_id}. {reason}"
                        ),
                    },
                )?;
            }
        }
        WorkAction::Delegate {
            issue_id,
            task_id,
            category: requested,
            isolated_workspace,
            work,
            ..
        } => {
            if !super::backlog::old_task(db, &source_task)? {
                flush_pending(db, &source_task)?;
            }
            delegate(
                db,
                runner,
                operation,
                &source_issue,
                &source_task,
                source_message,
                issue_id,
                task_id,
                requested,
                isolated_workspace.then_some(issue_id.as_str()),
                work,
            )?;
        }
        WorkAction::RequestReview {
            issue_id,
            task_id,
            candidate,
            scope,
            work,
            ..
        } => {
            if !super::backlog::old_task(db, &source_task)? {
                flush_pending(db, &source_task)?;
            }
            if let Some((author, ready)) = rereview_author {
                if !super::tend_review::author_can_request(db, operation, task_id, &source_task)? {
                    super::tend_review::decline_rereview(
                        db,
                        operation,
                        &author,
                        "Review was not run because its Issue tree or author Task was cancelled, stopping, or no longer assigned to the request's Runner.",
                    )?;
                } else if !ready {
                    super::tend_review::decline_rereview(
                        db,
                        operation,
                        &author,
                        "Re-review was not run because the latest candidate is unchanged or the previous review has not settled.",
                    )?;
                } else {
                    super::tend_review::request_again(
                        db, runner, operation, &author, issue_id, task_id, work,
                    )?;
                }
            } else {
                let author: TaskAssignment = serde_json::from_str(&contract)?;
                let workspace = author.workspace_path();
                // N-1 groups handoffs by immediate parent and handles Review questions at the root.
                let review_parent = if runner.recursive_issue_trees {
                    &source_issue
                } else {
                    parent_issue.as_ref().unwrap_or(&source_issue)
                };
                let unavailable = delegate(
                    db,
                    runner,
                    operation,
                    review_parent,
                    &source_task,
                    source_message,
                    issue_id,
                    task_id,
                    "review",
                    workspace.strip_prefix("workspaces/"),
                    work,
                )?;
                super::tend_review::bind(
                    db,
                    &operation.operation_id,
                    &source_issue,
                    &source_task,
                    issue_id,
                    task_id,
                    candidate,
                    scope,
                    &workspace,
                )?;
                if let Some(reason) = unavailable {
                    super::tend_review::not_run(db, task_id, operation, &reason)?;
                } else if !super::tend_review::author_can_request(
                    db,
                    operation,
                    task_id,
                    &source_task,
                )? {
                    db.execute(
                        "UPDATE tasks SET status = 'cancelled' WHERE id = ?1",
                        [task_id],
                    )?;
                    super::tend_review::not_run(
                        db,
                        task_id,
                        operation,
                        "Review was not run because its Issue tree or author Task was cancelled, stopping, or no longer assigned to the request's Runner.",
                    )?;
                } else {
                    super::runner::assign_task(db, task_id)?;
                }
            }
        }
        WorkAction::DeliverReview { result, .. } => {
            let request = super::tend_review::request_for_run(db, &operation.run_id)?;
            super::tend_review::finish(
                db,
                &source_task,
                request.as_deref(),
                &operation.operation_id,
                Some(&operation.run_id),
                Some(result),
                &result.conclusion,
            )?;
        }
        WorkAction::ManageFeishuGroup { change } => {
            if super::work::accepted_owner(db, &source_issue)?
                .is_some_and(|(id, _)| id == operation.assignment_id)
            {
                super::feishu_groups::operate_owner(
                    db,
                    &source_issue,
                    &operation.operation_id,
                    change.action.as_str(),
                    change.chat_id.as_deref(),
                )?;
            }
        }
        WorkAction::ManageSchedule { change } => {
            super::schedules::owner(
                db,
                &source_issue,
                &operation.assignment_id,
                &operation.operation_id,
                change,
            )?;
        }
        WorkAction::RenameIssue { title, .. } => {
            super::issue_title::apply_owner(
                db,
                &source_issue,
                &operation.assignment_id,
                &operation.operation_id,
                rename_agent
                    .as_deref()
                    .expect("rename source was validated"),
                title,
            )?;
        }
        WorkAction::CloseIssue { .. } => {
            super::issue_completion::request(
                db,
                &source_issue,
                &source_task,
                &operation.run_id,
                &operation.operation_id,
            )?;
        }
        WorkAction::SubmitArtifact { name, bytes } => {
            db.execute(
                "INSERT INTO artifacts (id, issue_id, task_id, runner_id, name, bytes)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    operation.operation_id,
                    source_issue,
                    source_task,
                    runner_id,
                    name,
                    bytes
                ],
            )?;
        }
        WorkAction::PublishInvestigation {
            text,
            corrects,
            artifact_ids,
        } => {
            let id = &operation.operation_id;
            super::issue_chat::agent_message(
                db,
                id,
                &source_task,
                &operation.run_id,
                text,
                corrects.as_deref(),
            )?;
            db.execute(
                "INSERT INTO investigation_conclusions(message_id,issue_id,corrects) VALUES(?,?,?)",
                params![id, source_issue, corrects],
            )?;
            if corrects.is_none() {
                // Replies can precede the first publication. Project explicit
                // answers to genuine Chat relays.
                super::reports::project_relayed_answers(db, &source_issue, None)?;
            }
            // The ordinary message and report triggers run in this transaction.
            // Only multipart report delivery owns the body, even for a deferred review thread.
            db.execute(
                "DELETE FROM issue_group_outbox WHERE kind='message_post' AND source=?",
                [id],
            )?;
            db.execute(
                "DELETE FROM issue_review_deferred WHERE kind='message_post' AND source=?",
                [id],
            )?;
            super::reports::enqueue(
                db,
                operation,
                &source_issue,
                source_message,
                text,
                artifact_ids,
            )?;
        }
        WorkAction::ReportIssue {
            summary,
            artifact_ids,
            reply_to,
        } => {
            super::reports::enqueue(
                db,
                operation,
                &source_issue,
                source_message,
                summary,
                artifact_ids,
            )?;
            if reply_to.is_some() {
                super::feishu_groups::collaborative::stage_explicit(
                    db,
                    &source_issue,
                    &operation.operation_id,
                    "report_parts",
                )?;
            }
        }
        WorkAction::AskAttention {
            request,
            proposal: Some(proposal),
            ..
        } => {
            super::proposals::register(
                db,
                operation,
                &source_issue,
                &source_task,
                source_message,
                parent_issue.as_deref(),
                request,
                proposal,
            )?;
        }
        WorkAction::AskAttention {
            request,
            proposal: None,
        }
        | WorkAction::AskStageAttention { request, .. } => {
            if let WorkAction::AskStageAttention { report_id, .. } = &operation.action {
                super::reports::enqueue_for_router(db, source_message, report_id)?;
            }
            super::attention::register(
                db,
                &operation.operation_id,
                &source_issue,
                &source_task,
                source_message,
                parent_issue.as_deref(),
                request,
            )?;
            if let WorkAction::AskStageAttention { report_id, .. } = &operation.action {
                super::attention::depend_on_report(db, &operation.operation_id, report_id)?;
                if matches!(
                    operation.action,
                    WorkAction::AskStageAttention {
                        investigation_review: true,
                        ..
                    }
                ) {
                    anyhow::ensure!(
                        db.execute(
                            "UPDATE investigation_conclusions SET review_attention_id=?
                        WHERE message_id=? AND review_attention_id IS NULL",
                            params![operation.operation_id, report_id]
                        )? == 1,
                        "The saved investigation already has its review"
                    );
                }
            }
        }
        WorkAction::WithdrawAttention { request } => {
            super::attention::withdraw(db, &source_issue, operation, request)?;
        }
        WorkAction::EscalateAttention { attention_id } => {
            super::attention::apply_parent(
                db,
                &source_issue,
                &source_task,
                attention_id,
                &operation.operation_id,
                None,
            )?;
        }
        WorkAction::AnswerChildAttention {
            attention_id,
            answer,
        } => {
            super::attention::apply_parent(
                db,
                &source_issue,
                &source_task,
                attention_id,
                &operation.operation_id,
                Some(answer),
            )?;
        }
        WorkAction::ForwardIssueMessage {
            child_issue_id,
            message_id,
        } => {
            super::issue_chat::forward(
                db,
                operation,
                &source_issue,
                &source_task,
                child_issue_id,
                message_id,
            )?;
        }
        WorkAction::ObserveSubagent { .. } | WorkAction::RecordReview { .. } => {
            super::review::record(db, &source_issue, operation)?;
        }
        WorkAction::StopTask { task_id } => {
            let related = db.query_row(
                "WITH RECURSIVE tree(id) AS (SELECT ?1 UNION ALL
                   SELECT i.id FROM issues i JOIN tree p ON i.parent_issue_id = p.id)
                 SELECT EXISTS(SELECT 1 FROM tasks JOIN tree ON tree.id = tasks.issue_id WHERE tasks.id = ?2)
                     OR EXISTS(SELECT 1 FROM tend_reviews WHERE review_task_id = ?2 AND author_task_id = ?3)",
                params![source_issue, task_id, source_task], |row| row.get::<_, bool>(0),
            )?;
            if related {
                super::control::submit(
                    db,
                    &operation.operation_id,
                    task_id,
                    None,
                    &protocol::ControlAction::Stop,
                )?;
            }
        }
        WorkAction::SetIssueState { state, reason } => {
            if super::backlog::old_task(db, &source_task)? {
                return Ok(true);
            }
            super::control::transition(
                db,
                &source_issue,
                &protocol::IssueTransition {
                    operation_id: operation.operation_id.clone(),
                    state: state.clone(),
                    reason: reason.clone(),
                },
            )?;
            if state == "cancelled" {
                super::control::stop_subtree(db, &source_issue, Some(&source_task))?;
                super::timer::withdraw(db, &source_task)?;
                super::timer::discard_unread(db, &source_task)?;
            }
        }
        WorkAction::WatchExternal { condition, mode } => {
            if condition.event == protocol::ExternalKind::Review && !runner.review_watches {
                return Ok(false);
            }
            super::external::register(
                db,
                &operation.operation_id,
                &source_issue,
                &source_task,
                condition,
                *mode,
            )?;
            if *mode == protocol::WatchMode::Wait && super::backlog::old_task(db, &source_task)? {
                super::external::clear_waits(db, &source_task)?;
            }
        }
        WorkAction::ConfirmExternal { .. } => {}
        WorkAction::WaitUntil { timer } => {
            let Some(deadline) = timer.deadline_ms() else {
                return Ok(false);
            };
            if !runner.timer_waits
                || !has_turn
                || !matches!(role, AgentRole::Work | AgentRole::Coordinator)
            {
                return Ok(false);
            }
            super::timer::register(db, &operation.operation_id, &source_task, timer, deadline)?;
        }
        WorkAction::ClearExternalWaits => {
            super::external::clear_waits(db, &source_task)?;
            super::timer::discard_unread(db, &source_task)?;
        }
        WorkAction::FindPull { task_id } => {
            super::discovery::queue(
                db,
                &source_issue,
                &protocol::FindPull {
                    operation_id: operation.operation_id.clone(),
                    task_id: task_id.clone(),
                },
            )?;
        }
        WorkAction::LinkPull { url } => {
            let Some(pull) = protocol::PullRef::parse(url) else {
                return Ok(false);
            };
            super::pull::bind(db, &source_issue, &pull, comment_baselines.get(&pull.url()))?;
        }
        WorkAction::PostIssueMessage {
            text,
            reply_to,
            independent,
        } => {
            // A native-first comment can be referenced before Feishu has
            // confirmed its local Issue message. Keep the delivery origin on
            // the operation while the timeline waits for a real message ID.
            let local_reply = if let Some(reply) = &attention_reply {
                reply.issue_message.clone()
            } else if let Some(id) = reply_to {
                db.query_row("SELECT local_id FROM issue_review_routes WHERE source=? AND source=native_input",[id],|r|r.get::<_,Option<String>>(0)).optional()?.unwrap_or_else(||Some(id.clone()))
            } else {
                None
            };
            super::issue_chat::agent_message(
                db,
                &operation.operation_id,
                &source_task,
                &operation.run_id,
                text,
                local_reply.as_deref(),
            )?;
            let feishu_answer = attention_reply
                .as_ref()
                .and_then(|r| r.feishu_message.as_deref());
            if let Some(local) = feishu_answer.or(local_reply.as_deref()) {
                super::feishu_groups::quote_work_group_reply(
                    db,
                    &operation.operation_id,
                    local,
                    feishu_answer.is_some(),
                )?;
            }
            if let Some(chat_message) = attention_reply.and_then(|reply| reply.chat_message) {
                db.execute(
                    "INSERT INTO chat_messages(id,chat_id,text,reply_to)
                    SELECT ?1,chat_id,?2,id FROM chat_messages WHERE id=?3",
                    params![operation.operation_id, text, chat_message],
                )?;
            } else if owns_root && local_reply.is_some() {
                // A question relayed from Chat keeps that original destination. Issue-only
                // questions and work-group posts have no such Chat message to answer.
                super::reports::project_relayed_answers(
                    db,
                    &source_issue,
                    Some(&operation.operation_id),
                )?;
            }
            if reply_to.is_some() {
                super::feishu_groups::collaborative::stage_explicit(
                    db,
                    &source_issue,
                    &operation.operation_id,
                    "message_post",
                )?;
            } else {
                super::feishu_groups::collaborative::stage_legacy_unquoted(
                    db,
                    &operation.run_id,
                    &source_task,
                    &operation.operation_id,
                )?;
            }
            if owns_root && !independent {
                super::feishu_groups::report_copies::stage_post(
                    db,
                    &operation.operation_id,
                    &operation.run_id,
                )?;
            }
        }
    }
    if matches!(
        operation.action,
        WorkAction::PostIssueMessage { .. }
            | WorkAction::ReportIssue { .. }
            | WorkAction::PublishInvestigation { .. }
            | WorkAction::DeliverReview { .. }
    ) {
        super::native_replies::refresh_primary(db, &operation.run_id)?;
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn delegate(
    db: &Connection,
    runner: &RunnerProfile,
    operation: &WorkOperation,
    parent_issue: &str,
    source_task: &str,
    source_message: i64,
    issue_id: &str,
    task_id: &str,
    requested: &str,
    workspace_key: Option<&str>,
    work: &protocol::DispatchIssue,
) -> Result<Option<String>> {
    let runner_id = &runner.runner_id;
    // Older Runners can upload a durable intent without a matching version.
    // Acknowledge its synchronization and deliver the admission result on the
    // originating Task, without materializing a child that cannot be claimed.
    if matches!(operation.action, WorkAction::Delegate { .. })
        && operation
            .admission
            .as_ref()
            .and_then(|a| a.agent.as_ref())
            .is_none()
        && let Err(reason) = protocol::admit_child_agent(
            runner,
            &super::categories::read(db)?,
            &super::categories::capabilities(db)?,
            requested,
            work,
        )
    {
        let summary = format!(
            "Delegation was rejected ({}): {}",
            reason.code, reason.error
        );
        enqueue(
            db,
            source_task,
            IssueInput {
                input_id: operation.operation_id.clone(),
                child_issue_id: issue_id.into(),
                child_task_id: task_id.into(),
                cause: IssueInputCause::NoCandidate {
                    category: requested.into(),
                    required_capabilities: work.required_capabilities.clone(),
                    agent_id: work.agent.as_ref().map(|a| a.id.clone()),
                    missing_repo_ids: work
                        .repo_ids
                        .iter()
                        .filter(|id| !runner.repos.contains(id))
                        .cloned()
                        .collect(),
                },
                summary: summary.clone(),
            },
        )?;
        return Ok(Some(summary));
    }
    db.execute(
        "INSERT INTO issues (id, source_seq, title, objective, parent_issue_id)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            issue_id,
            source_message,
            work.title,
            work.objective,
            parent_issue
        ],
    )?;
    db.execute(
        "INSERT INTO tasks (id, issue_id, category, status, repo_ids, required_capabilities,
                            pinned_runner_id, workspace_key, base_refs, requested_agent, pinned_agent_id, requested_model, requested_effort)
         SELECT ?1, ?2, ?3, 'awaiting_assignment', ?4, ?5, ?6, ?7, ?8,
                CASE WHEN source.requested_agent->>'reassignment' IS NOT NULL THEN
                    json_set(coalesce(?9,'{}'), '$.reassignment', source.requested_agent->>'reassignment')
                ELSE ?9 END, ?10, ?11, ?12 FROM tasks source WHERE source.id=?13",
        params![task_id, issue_id, requested, serde_json::to_string(&work.repo_ids)?,
                serde_json::to_string(&work.required_capabilities)?, runner_id, workspace_key,
                serde_json::to_string(&work.base_refs)?, work.agent.as_ref().map(serde_json::to_string).transpose()?,
                work.agent.as_ref().map(|agent| &agent.id), work.requirements.model, work.requirements.reasoning_effort, source_task],
    )?;
    db.execute(
        "INSERT INTO child_dispatches (task_id, operation_id) VALUES (?1, ?2)",
        params![task_id, operation.operation_id],
    )?;
    let agent: String = db.query_row(
        "SELECT json_extract(contract, '$.placement.agent.id') FROM runner_assignments WHERE id = ?1",
        [&operation.assignment_id], |row| row.get(0),
    )?;
    super::issue_chat::dispatch(
        db,
        &operation.operation_id,
        issue_id,
        &agent,
        &work.objective,
        None,
        Some(&agent),
    )?;
    if super::backlog::parked(db, parent_issue)? || super::backlog::old_task(db, source_task)? {
        super::backlog::park_late_child(db, issue_id, task_id)?;
        return Ok(None);
    }
    if matches!(operation.action, WorkAction::Delegate { .. })
        && db.query_row(
            &format!("SELECT {CANCELLED_TREE} FROM issues i WHERE i.id=?1"),
            [parent_issue],
            |row| row.get::<_, bool>(0),
        )?
    {
        // Keep the offline operation and dispatch receipt, but settle the unclaimed Task here.
        db.execute("UPDATE tasks SET status='cancelled' WHERE id=?", [task_id])?;
        db.execute("UPDATE issues SET state='cancelled' WHERE id=?", [issue_id])?;
        return Ok(None);
    }
    let catalogue = super::categories::read(db)?;
    // Runner-side admission is durable. A disable or removal between local
    // acceptance and upload does not change the child's execution contract.
    // Older clients have no local catalogue and admission is decided here.
    if operation.admission.is_none()
        && let Err(reason) = protocol::check_agent_category(&catalogue, requested, Some(false))
    {
        let summary = format!("Delegation was not started: {reason}.");
        db.execute(
            "UPDATE tasks SET status = 'cancelled' WHERE id = ?1",
            [task_id],
        )?;
        db.execute(
            "UPDATE issues SET state = 'cancelled' WHERE id = ?1",
            [issue_id],
        )?;
        if matches!(operation.action, WorkAction::Delegate { .. }) {
            enqueue(
                db,
                source_task,
                IssueInput {
                    input_id: operation.operation_id.clone(),
                    child_issue_id: issue_id.to_owned(),
                    child_task_id: task_id.to_owned(),
                    cause: IssueInputCause::IssueClosed,
                    summary: summary.clone(),
                },
            )?;
        }
        return Ok(Some(summary));
    }
    if let Some(agent) = operation
        .admission
        .as_ref()
        .and_then(|admission| admission.agent.as_ref())
    {
        anyhow::ensure!(
            agent.category == requested
                && work.requirements.matches(agent)
                && work.agent.as_ref().is_none_or(|pin| pin.id == agent.id),
            "offline admission does not match requested Agent"
        );
        super::runner::freeze_task_agent_for_runner(db, task_id, runner, agent)?;
        return Ok(None);
    }
    super::runner::freeze_task_agents(db, task_id)?;
    let reason = match protocol::admitted_agent_category(&catalogue, requested, Some(false)) {
        Err(error) => Some(error),
        Ok(category) if category.role == AgentRole::Review && !runner.shared_reviews => Some(
            format!("Runner {runner_id} does not yet support shared review"),
        ),
        Ok(category) if !runner.supports_category(category, false) => Some(format!(
            "Runner {runner_id} cannot interpret Agent category {requested}"
        )),
        Ok(category)
            if matching_task_agent(
                runner,
                category,
                &catalogue,
                work,
                work.agent.as_ref().map(|agent| agent.id.as_str()),
            )
            .is_none() =>
        {
            Some(format!(
                "Runner {runner_id}: {}",
                work.requirements.no_match()
            ))
        }
        _ => None,
    };
    if let Some(reason) = reason {
        let missing_repo_ids = work
            .repo_ids
            .iter()
            .filter(|repo| !runner.repos.contains(repo))
            .cloned()
            .collect();
        enqueue(
            db,
            source_task,
            IssueInput {
                input_id: operation.operation_id.clone(),
                child_issue_id: issue_id.to_owned(),
                child_task_id: task_id.to_owned(),
                cause: IssueInputCause::NoCandidate {
                    missing_repo_ids,
                    category: requested.to_owned(),
                    required_capabilities: work.required_capabilities.clone(),
                    agent_id: work.agent.as_ref().map(|agent| agent.id.clone()),
                },
                summary: format!("{reason}. The original dispatch remains pending."),
            },
        )?;
    }
    Ok(None)
}

// A bound review for a direct Owner already delivers a result (including
// failure without a verdict) to that original parent Task. Its ordinary
// close/stop fact remains visible on the review Issue without a second wake.
pub(super) fn review_reports_directly(
    db: &Connection,
    review_task: &str,
    parent_issue: &str,
) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM tend_reviews v JOIN tasks author ON author.id = v.author_task_id
         LEFT JOIN runner_assignments assignment ON assignment.id = author.current_assignment
         WHERE v.review_task_id = ?1 AND author.issue_id = ?2 AND author.category != 'issue-router'
           AND coalesce(json_extract(assignment.contract, '$.agent_role'), '') != 'coordinator')",
        params![review_task, parent_issue],
        |row| row.get(0),
    )?)
}

pub(super) fn report_task_stop(
    db: &Connection,
    observation: &RunObservation,
    pending_owner: &[String],
) -> Result<()> {
    let RunPhase::Stopped {
        outcome,
        error,
        waiting_for_children,
        waiting_for_attention,
        waiting_for_external,
        queued_input,
    } = &observation.phase
    else {
        return Ok(());
    };
    let waiting =
        *waiting_for_attention || *waiting_for_children || *waiting_for_external || *queued_input;
    if waiting && *outcome != RunOutcome::Failed {
        return Ok(());
    }
    let child = db.query_row(
        "SELECT i.id, i.parent_issue_id, i.state FROM tasks t JOIN issues i ON t.issue_id = i.id
         WHERE t.id = ?1",
        [&observation.task_id],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, String>(2)?,
            ))
        },
    )?;
    let (child_issue_id, parent_issue, state) = child;
    if (!waiting || observation.failed_before_turn())
        && let Some(request) = super::tend_review::request_for_run(db, &observation.run_id)?
    {
        super::tend_review::finish(
            db,
            &observation.task_id,
            Some(&request),
            &observation.event_id,
            Some(&observation.run_id),
            None,
            error
                .as_deref()
                .unwrap_or("Review Task stopped without a structured conclusion."),
        )?;
    }
    if !pending_owner.is_empty() {
        if let Some(successor) = target_due_task(db, &child_issue_id)?
            && successor != observation.task_id
        {
            // An already queued owner instruction can recover the Issue even
            // if intake had batched it with ordinary background messages.
            db.execute(
                "UPDATE issue_inputs SET wake_at=NULL WHERE task_id=?1
                 AND id IN (SELECT value FROM json_each(?2))",
                params![successor, serde_json::to_string(pending_owner)?],
            )?;
        }
    } else if !waiting && *outcome != RunOutcome::Cancelled
        && db.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM issue_inputs WHERE task_id = ?1 AND run_id IS NULL AND NOT withheld
                AND NOT EXISTS (SELECT 1 FROM proposal_decisions d WHERE d.input_id = issue_inputs.id)
                AND NOT EXISTS (SELECT 1 FROM issue_attention_replies r WHERE r.input_id = issue_inputs.id)
                AND NOT EXISTS (SELECT 1 FROM attentions a WHERE a.task_id=issue_inputs.task_id
                    AND a.id GLOB 'run-failed-*' AND a.answer_input_id IS NULL AND a.withdrawal_operation_id IS NULL
                    AND a.cleared_by_message_id IS NULL AND a.closed_by_user_id IS NULL)
                AND ({})
                AND (wake_at IS NULL OR wake_at <= CAST(unixepoch('subsec') * 1000 AS INTEGER)))", super::external::CAN_FOLLOW_TASK),
            [&observation.task_id],
            |row| row.get::<_, bool>(0),
        )?
    {
        target_due_task(db, &child_issue_id)?;
    }
    let Some(parent_issue) = parent_issue else {
        return Ok(());
    };
    // A successful close carries the owner's outcome, including when it is
    // waiting for this Run's original files. Don't send a second Task fact
    // that tells the parent the child intentionally stayed open.
    if *outcome == RunOutcome::Completed
        && (state == "closed"
            || db
                .prepare_cached("SELECT 1 FROM issue_run_closures WHERE run_id=?")?
                .exists([&observation.run_id])?)
        || review_reports_directly(db, &observation.task_id, &parent_issue)?
    {
        return Ok(());
    }
    let parent_task = if *outcome == RunOutcome::Completed {
        latest_task(db, &parent_issue)?
    } else {
        target_task(db, &parent_issue)?
    };
    let Some(parent_task) = parent_task else {
        return Ok(());
    };
    enqueue(
        db,
        &parent_task,
        IssueInput {
            input_id: observation.event_id.clone(),
            child_issue_id,
            child_task_id: observation.task_id.clone(),
            cause: IssueInputCause::TaskStopped {
                run_id: observation.run_id.clone(),
                outcome: *outcome,
            },
            summary: if *outcome == RunOutcome::Failed {
                super::run::failure_details(db, observation)?
            } else {
                error.clone().unwrap_or_else(|| {
                    "The child Task completed. Its Issue is still open.".to_owned()
                })
            },
        },
    )
}

// Ordinary facts attach to the existing task even if it is terminal. Only a
// due window (or an independent immediate input) can create a follow-up.
pub(super) fn latest_task(db: &Connection, issue: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT t.id FROM admitted_tasks t JOIN issues i ON i.id = t.issue_id
         WHERE t.issue_id = ?1 AND i.state != 'cancelled' ORDER BY t.rowid DESC LIMIT 1",
            [issue],
            |row| row.get(0),
        )
        .optional()?)
}

pub(super) fn target_task(db: &Connection, issue: &str) -> Result<Option<String>> {
    find_target_task(db, issue, true, true, true)
}

pub(super) fn target_answer_task(db: &Connection, issue: &str) -> Result<Option<String>> {
    find_target_task(db, issue, true, false, true)
}

pub(super) fn target_due_task(db: &Connection, issue: &str) -> Result<Option<String>> {
    find_target_task(db, issue, false, false, true)
}

pub(super) fn existing_due_task(db: &Connection, issue: &str) -> Result<Option<String>> {
    find_target_task(db, issue, false, false, false)
}

fn find_target_task(
    db: &Connection,
    issue: &str,
    barrier: bool,
    withdraw_failure: bool,
    admit: bool,
) -> Result<Option<String>> {
    let original = db
        .query_row(
            &format!(
                "SELECT t.id, t.status, a.contract, {CANCELLED_TREE} FROM admitted_tasks t
             JOIN issues i ON i.id = t.issue_id AND i.state != 'cancelled'
             LEFT JOIN runner_assignments a ON a.id = t.current_assignment
             WHERE t.issue_id = ?1
             ORDER BY t.rowid DESC LIMIT 1"
            ),
            [issue],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, bool>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((previous, status, contract, cancelled_tree)) = original else {
        return Ok(None);
    };
    if !matches!(status.as_str(), "completed" | "failed" | "cancelled")
        || cancelled_tree
        || super::backlog::parked(db, issue)?
        || super::control::stop_on_current(db, &previous, "pending")?
    {
        return Ok(Some(previous));
    }
    if super::tend_review::binding(db, &previous)?.is_some() {
        // Keep discussion on the original Task, but only an explicit
        // candidate can bring a completed bound review off the queue boundary.
        return Ok(Some(previous));
    }
    let prior: Option<TaskAssignment> =
        contract.as_deref().map(serde_json::from_str).transpose()?;
    // Cancelling an unclaimed direct Issue revokes its offer without saving a
    // current assignment. After reopening, its first new input can queue a
    // fresh Task from the existing admission rather than requiring old Runner
    // state that never existed.
    if prior.is_none()
        && (status != "cancelled"
            || !db
                .prepare_cached("SELECT 1 FROM direct_issue_admissions WHERE issue_id=?")?
                .exists([issue])?)
    {
        return Ok(None);
    }
    if !admit {
        // Read-only arbitration uses the terminal Task as the continuation
        // anchor. move_pending will carry its unconsumed non-Wait inputs to
        // the follow-up when the winning delivery actually admits it.
        return Ok(Some(previous));
    }
    if barrier {
        // The immediate input will group the prefix after it moves to the
        // new recipient, including the input that caused the continuation.
        release_pending(db, &previous)?;
    }
    let task = protocol::new_id();
    // Copy requested_agent with the pin so a reassigned Owner and its newly
    // delegated children keep their Runner affinity on ordinary follow-ups.
    db.execute(
        "INSERT INTO tasks (id, issue_id, category, status, repo_ids, required_capabilities,
                            pinned_runner_id, pinned_agent_id, previous_task_id, workspace_key, base_refs, requested_agent, requested_model, requested_effort, resolved_effort)
         SELECT ?1, issue_id, category, 'awaiting_assignment', repo_ids,
                CASE WHEN ?5 THEN '[]' ELSE required_capabilities END,
                coalesce(?3,pinned_runner_id), coalesce(?4,pinned_agent_id), id, coalesce(workspace_key,?6), base_refs, requested_agent, requested_model, requested_effort, resolved_effort
         FROM tasks WHERE id = ?2",
        params![
            task,
            previous,
            prior.as_ref().map(|p| &p.placement.runner_id),
            prior.as_ref().map(|p| &p.placement.agent.id),
            prior.as_ref().is_some_and(|p| p.role() == Some(AgentRole::Coordinator)),
            prior.as_ref().filter(|p| status == "failed" && p.workspace_key().is_none()).map(TaskAssignment::workspace_path),
        ],
    )?;
    if prior.is_none() {
        super::runner::freeze_task_agents(db, &task)?;
    }
    move_pending(db, &previous, &task)?;
    if withdraw_failure && status == "failed" {
        super::attention::withdraw_failed_runs(db, issue)?;
    }
    Ok(Some(task))
}

pub(super) fn move_pending(db: &Connection, previous: &str, task: &str) -> Result<()> {
    db.execute(
        &format!("UPDATE issue_inputs SET task_id = ?2 WHERE task_id = ?1 AND run_id IS NULL AND NOT withheld
           AND NOT EXISTS (SELECT 1 FROM proposal_decisions d WHERE d.input_id = issue_inputs.id)
           AND NOT EXISTS (SELECT 1 FROM issue_attention_replies r WHERE r.input_id = issue_inputs.id)
           AND ({})", super::external::CAN_FOLLOW_TASK),
        params![previous, task],
    )?;
    Ok(())
}

// Releasing a window is a durable readiness change, not a scheduling call.
pub(super) fn flush_pending(db: &Connection, task: &str) -> Result<Option<String>> {
    release_pending(db, task)?;
    let group = protocol::new_id();
    let changed = db.execute(
        "INSERT OR IGNORE INTO issue_input_flushes(input_id, flush_id)
         SELECT id, ?2 FROM issue_inputs WHERE task_id = ?1 AND run_id IS NULL AND NOT withheld",
        params![task, group],
    )?;
    Ok((changed > 0).then_some(group))
}

fn release_pending(db: &Connection, task: &str) -> Result<()> {
    super::codebase_comments::flush_for_task(db, task)?;
    super::external::release_task_deliveries(db, task, true, None)?;
    super::issue_review_receipts::release_window(db, task)
}

pub(super) fn record_intake(db: &Connection, input: &str) -> Result<()> {
    db.execute(
        "INSERT OR IGNORE INTO issue_input_order(input_id) VALUES (?1)",
        [input],
    )?;
    Ok(())
}

pub(super) fn enqueue_released_external(
    db: &Connection,
    task: &str,
    input: IssueInput,
) -> Result<()> {
    db.execute(
        "INSERT OR IGNORE INTO issue_inputs (id, task_id, payload) VALUES (?1, ?2, ?3)",
        params![input.input_id, task, serde_json::to_string(&input)?],
    )?;
    Ok(())
}

pub(super) fn enqueue(db: &Connection, task: &str, input: IssueInput) -> Result<()> {
    let now = db.query_row(&format!("SELECT {NOW_MS}"), [], |row| row.get(0))?;
    enqueue_at(db, task, input, now)
}

fn enqueue_at(db: &Connection, task: &str, input: IssueInput, now: i64) -> Result<()> {
    let ordinary = match &input.cause {
        IssueInputCause::IssueClosed
        | IssueInputCause::ArtifactAvailable { .. }
        | IssueInputCause::ChildReport { .. }
        | IssueInputCause::TaskStopped {
            outcome: RunOutcome::Completed,
            ..
        } => true,
        IssueInputCause::IssueMessage { message } => {
            message.kind == protocol::IssueMessageKind::Agent
        }
        _ => false,
    };
    enqueue_with_window(db, task, input, now, ordinary)
}

pub(super) fn enqueue_with_window(
    db: &Connection,
    task: &str,
    input: IssueInput,
    now: i64,
    ordinary: bool,
) -> Result<()> {
    let group = if !ordinary {
        let duplicate = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM issue_inputs WHERE id = ?1)",
            [&input.input_id],
            |row| row.get::<_, bool>(0),
        )?;
        if duplicate {
            return Ok(());
        }
        flush_pending(db, task)?
    } else {
        None
    };
    if db.execute(
        "INSERT INTO issue_inputs (id, task_id, payload, wake_at)
         VALUES (?1, ?2, ?3, CASE WHEN ?4 THEN coalesce((
             SELECT min(wake_at) FROM issue_inputs
             WHERE task_id = ?2 AND run_id IS NULL AND NOT withheld AND wake_at > ?5
         ), ?6) END)
         ON CONFLICT(id) DO NOTHING",
        params![
            input.input_id,
            task,
            serde_json::to_string(&input)?,
            ordinary,
            now,
            now + CHILD_WINDOW_MS
        ],
    )? > 0
    {
        if ordinary && let IssueInputCause::IssueMessage { message } = &input.cause {
            super::issue_receipts::record(db, &input.input_id, &message.issue_id)?;
        }
        record_intake(db, &input.input_id)?;
        if let Some(group) = group {
            db.execute(
                "INSERT INTO issue_input_flushes VALUES (?1, ?2)",
                params![input.input_id, group],
            )?;
        }
    }
    Ok(())
}

impl super::Store {
    pub fn release_child_windows(&mut self) -> Result<()> {
        let due = due_terminal();
        let exists = self
            .db
            .query_row(&format!("SELECT EXISTS({due})"), [], |row| {
                row.get::<_, bool>(0)
            })?;
        if exists {
            let tx = self
                .db
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            release_terminal_windows(&tx)?;
            super::board::commit(tx)?;
        }
        Ok(())
    }
}

fn due_terminal() -> String {
    format!("SELECT DISTINCT t.issue_id FROM issue_inputs
     JOIN tasks t ON t.id = issue_inputs.task_id JOIN issues i ON i.id = t.issue_id
     WHERE issue_inputs.run_id IS NULL AND NOT issue_inputs.withheld AND issue_inputs.wake_at <= CAST(unixepoch('subsec') * 1000 AS INTEGER)
       AND t.status IN ('completed', 'failed', 'cancelled') AND t.current_assignment IS NOT NULL
       AND (t.status != 'cancelled' OR issue_inputs.payload->>'kind' NOT IN ('codebase_review_comment','external_fact'))
       AND ({})
       AND NOT EXISTS (SELECT 1 FROM tend_reviews v WHERE v.review_task_id = t.id)
       AND NOT {CANCELLED_TREE}
       AND NOT EXISTS(SELECT 1 FROM issue_parks p WHERE p.issue_id = t.issue_id)
       AND NOT EXISTS(SELECT 1 FROM attentions a WHERE a.task_id=t.id AND a.id GLOB 'run-failed-*'
                       AND a.answer_input_id IS NULL AND a.withdrawal_operation_id IS NULL
                       AND a.cleared_by_message_id IS NULL AND a.closed_by_user_id IS NULL)
       AND NOT EXISTS(SELECT 1 FROM task_controls c WHERE c.task_id = t.id AND c.state = 'pending'
         AND json_extract(c.action, '$.kind') = 'stop') LIMIT 32", super::external::CAN_FOLLOW_TASK)
}

fn release_terminal_windows(db: &Connection) -> Result<()> {
    let mut statement = db.prepare(&due_terminal())?;
    let issues = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for issue in issues {
        if let Some(target) = target_due_task(db, &issue)? {
            db.execute(
                &format!(
                    "UPDATE issue_inputs SET task_id = ?2
                 WHERE run_id IS NULL AND NOT withheld AND wake_at IS NOT NULL AND task_id IN (
                    SELECT id FROM tasks WHERE issue_id = ?1 AND id != ?2
                       AND status IN ('completed','failed','cancelled')
                 ) AND ({})",
                    super::external::CAN_FOLLOW_TASK
                ),
                params![issue, target],
            )?;
        }
    }
    Ok(())
}

pub(super) fn prefer_issue_steer(db: &Connection, task: &str, input: &str) -> Result<()> {
    db.execute(
        "INSERT OR IGNORE INTO issue_input_steers(input_id,run_id)
         SELECT ?2,r.id FROM tasks t JOIN task_runs r ON r.assignment_id=t.current_assignment
         WHERE t.id=?1 AND r.task_id=t.id AND t.status='running'
           AND r.observation->'phase'->>'state'='started'
           AND r.observation->>'turn_id' IS NOT NULL AND r.observation->>'thread_id' IS NOT NULL
           AND NOT EXISTS(SELECT 1 FROM issue_parks WHERE issue_id=t.issue_id)
           AND NOT EXISTS(SELECT 1 FROM task_controls c WHERE c.assignment_id=t.current_assignment
               AND c.state='pending' AND c.action->>'kind'='stop')
         ORDER BY r.rowid DESC LIMIT 1",
        params![task, input],
    )?;
    Ok(())
}

pub(super) const CONSUMED_INPUTS: &str = "
    SELECT ids.value AS id,0 AS phase,ids.key AS seq FROM task_runs run_observation
    CROSS JOIN json_each(run_observation.observation,'$.input_ids') ids WHERE run_observation.id=:run
    UNION ALL SELECT input_id,1,rowid FROM issue_input_steers
    WHERE run_id=:run AND receipt_id IS NOT NULL";

pub(super) const SUPERSEDED_ROOM_PROGRESS: &str = "↳ 已合并后续追问，见下方回复";

// Both channels use the actual input's local message, not the final reply's
// single quote target (which can be absent for a combined answer).
pub(super) fn consumed_room_messages(run: &str, attention_origin: &str) -> String {
    let consumed = CONSUMED_INPUTS.replace(":run", run);
    format!(
        "SELECT CASE input.payload->>'kind'
            WHEN 'issue_message' THEN input.payload->'message'->>'id'
            WHEN 'attention_answered' THEN ({attention_origin})
         END AS local_id
         FROM ({consumed}) ids JOIN issue_inputs input ON input.id=ids.id"
    )
}

pub(super) fn confirm_issue_steer(
    db: &Connection,
    runner: &str,
    ack: &protocol::IssueSteerReceipt,
) -> Result<bool> {
    let changed = db.execute(
        "UPDATE issue_input_steers SET receipt_id=?1,runner_received_ms=CASE WHEN receipt_id IS NULL THEN ?6 ELSE runner_received_ms END,received_ms=coalesce(received_ms,?6,CAST(unixepoch('subsec')*1000 AS INTEGER))
         WHERE input_id=?2 AND run_id=?3 AND (receipt_id IS NULL OR receipt_id=?1)
           AND EXISTS(SELECT 1 FROM task_runs r JOIN runner_assignments a ON a.id=r.assignment_id
               JOIN issue_inputs p ON p.id=?2 AND p.task_id=r.task_id AND (p.run_id IS NULL OR p.run_id=r.id)
               WHERE r.id=?3 AND a.id=?4 AND a.runner_id=?5)",
        params![ack.event_id,ack.input_id,ack.run_id,ack.assignment_id,runner,ack.received_ms],
    )?;
    if changed != 0 {
        db.execute(
            "UPDATE issue_inputs SET run_id=?2 WHERE id=?1 AND run_id IS NULL",
            params![ack.input_id, ack.run_id],
        )?;
    }
    Ok(changed != 0)
}

#[cfg(test)]
pub fn pending_inputs(
    db: &Connection,
    runner: &str,
    task: Option<&str>,
    protocol: u32,
    shared_reviews: bool,
    codebase_review_comments: bool,
) -> Result<Vec<IssueDelivery>> {
    let now = input_cutoff(db)?;
    pending_inputs_at(
        db,
        runner,
        task,
        protocol,
        shared_reviews,
        codebase_review_comments,
        now,
    )
}

pub(super) fn input_cutoff(db: &Connection) -> Result<i64> {
    Ok(db.query_row(&format!("SELECT {NOW_MS}"), [], |row| row.get(0))?)
}

pub(super) fn needs_serialized_wake(
    db: &Connection,
    runner: &str,
    task: Option<&str>,
    cutoff: i64,
) -> Result<bool> {
    // A wake window on a Codebase-linked Issue can get a companion in an
    // observation transaction that started just before the deadline. Unlike
    // the WAL fast path, the serialized path cannot overtake that writer.
    Ok(db.query_row(
        "SELECT EXISTS (
             SELECT 1 FROM runner_assignments a JOIN tasks t ON t.current_assignment=a.id
             JOIN issue_inputs p ON p.task_id=t.id
             WHERE a.runner_id=?1 AND (?2 IS NULL OR t.id=?2)
               AND a.state IN ('issued','accepted')
               AND t.status IN ('awaiting_receipt','accepted','waiting','running')
               AND p.run_id IS NULL AND NOT p.withheld AND p.wake_at <= ?3
               AND p.payload->>'kind' NOT IN ('codebase_review_comment','external_fact')
               AND EXISTS(SELECT 1 FROM codebase_comment_links WHERE issue_id=t.issue_id)
         )",
        params![runner, task, cutoff],
        |row| row.get(0),
    )?)
}

#[cfg(test)]
pub(super) fn pending_inputs_at(
    db: &Connection,
    runner: &str,
    task: Option<&str>,
    protocol: u32,
    shared_reviews: bool,
    codebase_review_comments: bool,
    now: i64,
) -> Result<Vec<IssueDelivery>> {
    pending_inputs_for(
        db,
        runner,
        task,
        protocol,
        shared_reviews,
        codebase_review_comments,
        false,
        false,
        false,
        now,
    )
}

pub(super) fn pending_inputs_for(
    db: &Connection,
    runner: &str,
    task: Option<&str>,
    protocol: u32,
    shared_reviews: bool,
    codebase_review_comments: bool,
    cq_watches: bool,
    review_watches: bool,
    timer_waits: bool,
    now: i64,
) -> Result<Vec<IssueDelivery>> {
    // An ordinary Codebase cohort can become partly staged when its Issue
    // is cancelled. Withhold those members until the release transaction
    // stages the rest and removes the outstanding batch, even if a successor
    // has already reattached the older inputs.
    let mut statement = db.prepare(&format!(
        "WITH ready AS MATERIALIZED (
           SELECT i.rowid AS seq, coalesce(o.seq, 0) AS received, i.task_id, i.wake_at, f.flush_id, i.payload, a.id AS assignment_id,
                  coalesce(a.contract->>'agent_role', t.category) != 'review' AS owner_input
           FROM issue_inputs i JOIN tasks t ON t.id = i.task_id
           LEFT JOIN issue_input_order o ON o.input_id = i.id
           LEFT JOIN issue_input_flushes f ON f.input_id = i.id
           JOIN runner_assignments a ON a.id = t.current_assignment
           WHERE i.run_id IS NULL AND NOT i.withheld AND a.runner_id = ?1 AND (?3 IS NULL OR t.id = ?3)
             AND t.status IN ('awaiting_receipt', 'accepted', 'waiting', 'running')
             AND NOT EXISTS(SELECT 1 FROM issue_parks p WHERE p.issue_id = t.issue_id)
             AND NOT EXISTS(SELECT 1 FROM retention_bindings b JOIN retention_operations o
                  ON o.workspace_id=b.workspace_id AND o.receipt IS NULL WHERE b.assignment_id=a.id)
             AND NOT EXISTS(SELECT 1 FROM task_controls c WHERE c.task_id = t.id
                 AND c.assignment_id = a.id AND c.state = 'pending' AND json_extract(c.action, '$.kind') = 'stop')
             AND (?4 >= 2 OR json_extract(i.payload, '$.kind') NOT IN ('review_finished','review_requested'))
             AND (?6 OR json_extract(i.payload, '$.kind') != 'review_requested')
             AND (?8 OR i.payload->'fact'->>'event' IS NOT 'cq')
             AND (?10 OR i.payload->'fact'->>'event' IS NOT 'review')
             AND (?9 OR i.payload->>'kind' != 'timer_due')
             AND (i.payload->>'kind' != 'child_report' OR (SELECT profile->>'recursive_issue_trees' FROM runners WHERE id=?1))
             AND (i.payload->>'kind' != 'codebase_review_comment' OR (?7 AND ?4 >= 2))
             AND ((i.payload->>'kind' != 'codebase_review_comment'
                   AND NOT EXISTS(SELECT 1 FROM mr_state_deliveries d WHERE d.input_id=i.id))
                  OR (({eligible})
                      AND NOT EXISTS (
                          SELECT 1 FROM codebase_comment_batches b
                          WHERE b.issue_id=t.issue_id AND b.due_at=i.wake_at
                            AND b.ordinary_task_id IS NULL
                      )))
             AND (i.wake_at IS NULL OR i.wake_at <= ?5)
         ), page AS MATERIALIZED (
           SELECT seq, task_id, wake_at, flush_id FROM ready ORDER BY received, seq LIMIT ?2
         )
         SELECT payload, assignment_id, owner_input, received,
                (SELECT s.run_id FROM issue_input_steers s JOIN task_runs r ON r.id=s.run_id
                 WHERE s.input_id=ready.payload->>'input_id' AND r.assignment_id=ready.assignment_id) FROM ready
         WHERE seq IN (SELECT seq FROM page)
            OR (?4 >= 2 AND (task_id, wake_at) IN (SELECT task_id, wake_at FROM page WHERE wake_at IS NOT NULL))
            OR (?4 >= 2 AND (task_id, flush_id) IN (SELECT task_id, flush_id FROM page WHERE flush_id IS NOT NULL))
         ORDER BY received, seq",
        eligible = super::codebase_comments::CAN_RECEIVE,
    ))?;
    statement
        .query_map(
            params![
                runner,
                RUNNER_SYNC_BATCH,
                task,
                protocol,
                now,
                shared_reviews,
                codebase_review_comments,
                cq_watches,
                timer_waits,
                review_watches,
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, bool>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            },
        )?
        .map(|value| {
            let (payload, assignment_id, owner_input, received, steer_run_id) = value?;
            let mut input: IssueInput = serde_json::from_str(&payload)?;
            if owner_input {
                match input.cause {
                    IssueInputCause::IssueMessage { .. }
                    | IssueInputCause::CodebaseReviewComment { .. } => {
                        super::issue_chat::project_owner_source(db, &mut input)?
                    }
                    IssueInputCause::AttentionAnswered { .. } => {
                        super::attention::project_owner_answer(db, &mut input)?
                    }
                    _ => {}
                }
            }
            Ok(IssueDelivery {
                closed_review_waits: super::issue_user_close::waits_for_delivery(
                    db,
                    &assignment_id,
                )?,
                steer_run_id,
                order_seq: (received > 0).then_some(received),
                assignment_id,
                input,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;
    use protocol::{AttentionRequest, IssueMessage, IssueMessageKind};

    fn input(id: &str, cause: IssueInputCause) -> IssueInput {
        IssueInput {
            input_id: id.to_owned(),
            child_issue_id: "child".to_owned(),
            child_task_id: "child-task".to_owned(),
            summary: id.to_owned(),
            cause,
        }
    }

    fn message(kind: IssueMessageKind) -> IssueInputCause {
        IssueInputCause::IssueMessage {
            message: IssueMessage {
                id: "original".into(),
                issue_id: "child".into(),
                short_number: None,
                issue_title: "Child".into(),
                kind,
                author: "sender".into(),
                owner_source: None,
                feishu_report_quote: None,
                feishu_review_source: None,
                external_feishu_group: None,
                agent_link: None,
                agent_preview: None,
                artifacts: Vec::new(),
                text: "message".into(),
                reply_to: None,
                run_id: None,
                source_message_id: None,
                forwarded_from: None,
                dispatch_provenance: None,
                native_reply: None,
                attention_withdrawal: None,
                cleared_attentions: Vec::new(),
                review_comment_receipts: Vec::new(),
                created_at: None,
            },
        }
    }

    #[test]
    fn offline_child_uses_locally_admitted_version_after_disable() -> Result<()> {
        let store = Store::test_fixture(std::path::Path::new(":memory:"))?;
        let db = store.db;
        db.execute_batch(r#"
            INSERT INTO chat_messages (id, chat_id, text) VALUES ('source','main','Fixture');
            INSERT INTO issues (id, source_seq, title, objective) VALUES ('root',1,'Fixture','');
            INSERT INTO tasks (id, issue_id, category, status, repo_ids, required_capabilities)
                VALUES ('owner','root','issue-router','running','[]','[]');
            INSERT INTO runners (id, host_id, profile, last_seen) VALUES ('runner','host','{}',0);
            INSERT INTO runner_assignments (id, task_id, runner_id, contract, state, expires_at)
                VALUES ('assignment','owner','runner','{"placement":{"agent":{"id":"owner"}}}','accepted',0);
            INSERT INTO task_runs (id, assignment_id, task_id, observation)
                VALUES ('run','assignment','owner','{"turn_id":"turn"}');
        "#)?;
        let mut catalogue = protocol::default_agent_categories();
        catalogue
            .iter_mut()
            .find(|e| e.id == "implementation")
            .unwrap()
            .enabled = false;
        db.execute(
            "INSERT INTO agent_category_snapshot VALUES (1, ?1)",
            [serde_json::to_string(&catalogue)?],
        )?;
        let runner: RunnerProfile = serde_json::from_value(serde_json::json!({
            "runner_id": "runner", "host_id":"host", "repos":[], "slot_limit":1,
            "running_slots":1, "available_for_assignment":0, "dynamic_categories": true,
            "agents":[{"id":"dev","category":"implementation","revision":"v2","model":"new"}]
        }))?;
        for (id, admitted) in [("offline", true), ("legacy", false)] {
            let mut operation = serde_json::json!({
                "operation_id": id, "assignment_id":"assignment", "run_id":"run",
                "action":{"kind":"delegate","issue_id": id, "task_id":id,"category":"implementation",
                    "isolated_workspace":false,"work":{"title":"Child","objective":"Implement"}},
            });
            if admitted {
                operation["admission"] = serde_json::json!({
                    "agent":{"id":"dev","category":"implementation","revision":"v1","model":"original"}
                });
            }
            let op: WorkOperation = serde_json::from_value(operation)?;
            // Synchronization and response-loss replay must accept the original record.
            for _ in 0..2 {
                assert!(apply(&db, &runner, &op, &Default::default())?);
            }
        }
        let version = db.query_row(
            "SELECT json_extract(agent,'$.model') FROM task_agent_versions WHERE task_id = 'offline' AND host_id = 'host'",
            [], |r| r.get::<_, String>(0),
        )?;
        assert_eq!(version, "original");
        assert!(
            !db.prepare("SELECT 1 FROM issues WHERE id='legacy'")?
                .exists([])?
        );
        let input: String = db.query_row(
            "SELECT payload FROM issue_inputs WHERE id = 'legacy' AND task_id = 'owner'",
            [],
            |r| r.get(0),
        )?;
        assert!(
            serde_json::from_str::<IssueInput>(&input)?
                .summary
                .contains("disabled")
        );
        Ok(())
    }

    #[test]
    fn codebase_comment_batches_require_an_advertising_runner() -> Result<()> {
        let store = Store::test_fixture(std::path::Path::new(":memory:"))?;
        let db = store.db;
        db.execute_batch(
            "INSERT INTO chat_messages (id, chat_id, text) VALUES ('source','main','Fixture');
             INSERT INTO issues (id, source_seq, title, objective) VALUES ('issue',1,'Fixture','');
             INSERT INTO runners (id, host_id, profile, last_seen) VALUES ('runner','host','{}',0);
             INSERT INTO tasks (id, issue_id, category, status, repo_ids, required_capabilities)
                 VALUES ('owner','issue','fixture','waiting','[]','[]');
             INSERT INTO runner_assignments (id, task_id, runner_id, contract, state, expires_at)
                 VALUES ('assignment','owner','runner','{}','accepted',0);
             UPDATE tasks SET current_assignment = 'assignment' WHERE id = 'owner';",
        )?;
        let comment = protocol::CodebaseReviewComment {
            feishu_source: None,
            id: "id".into(),
            source: protocol::CodebaseCommentSource::ThreadComment,
            repository: "example/guide".into(),
            number: 1,
            url: "https://code.byted.org/example/guide/merge_requests/1".into(),
            created_at: String::new(),
            body: "test".into(),
            thread_id: None,
            username: None,
            display_name: None,
            positions: Vec::new(),
            diff: None,
            outdating_diff: None,
        };
        let due = 1234;
        enqueue_at(
            &db,
            "owner",
            input("user", message(IssueMessageKind::User)),
            1,
        )?;
        for row in 0..(RUNNER_SYNC_BATCH + 2) {
            let id = format!("comment-{row}");
            let payload = serde_json::to_string(&input(
                &id,
                IssueInputCause::CodebaseReviewComment {
                    review_message: None,
                    mode: protocol::WatchMode::Required,
                    comment: comment.clone(),
                },
            ))?;
            db.execute(
                "INSERT INTO issue_inputs (id, task_id, payload, wake_at) VALUES (?1,'owner',?2,?3)",
                params![id, payload, due],
            )?;
            record_intake(&db, &id)?;
        }
        assert_eq!(
            pending_inputs_at(&db, "runner", None, 1, false, true, due)?.len(),
            1
        );
        assert_eq!(
            pending_inputs_at(&db, "runner", None, 2, true, false, due)?.len(),
            1
        );
        assert_eq!(
            pending_inputs_at(&db, "runner", None, 2, true, true, due - 1)?.len(),
            1
        );
        let ready = pending_inputs_at(&db, "runner", None, 2, true, true, due)?;
        assert_eq!(ready.len(), RUNNER_SYNC_BATCH + 3);
        assert_eq!(ready[0].input.input_id, "user");
        for delivery in ready {
            let seq: i64 = db.query_row(
                "SELECT seq FROM issue_input_order WHERE input_id = ?1",
                [&delivery.input.input_id],
                |row| row.get(0),
            )?;
            assert_eq!(delivery.order_seq, Some(seq));
        }
        let cq = serde_json::json!({"kind":"external_fact","input_id":"cq","child_issue_id":"issue","child_task_id":"owner",
            "summary":"CQ","mode":"wait","watch_id":"watch","fact_id":"fact","fact":{"event":"cq","state":"failure",
            "url":"https://code.byted.org/example/guide/merge_requests/1","run_id":"71"}});
        db.execute(
            "INSERT INTO issue_inputs(id,task_id,payload) VALUES ('cq','owner',?1)",
            [cq.to_string()],
        )?;
        for (capable, expected) in [(false, 1), (true, 2)] {
            let received = pending_inputs_for(
                &db,
                "runner",
                Some("owner"),
                2,
                true,
                false,
                capable,
                false,
                false,
                due,
            )?;
            assert_eq!(received.len(), expected);
            assert!(
                received
                    .iter()
                    .any(|delivery| delivery.input.input_id == "user")
            );
            if capable {
                let legacy = received
                    .iter()
                    .find(|delivery| delivery.input.input_id == "cq")
                    .unwrap();
                assert_eq!(legacy.order_seq, None);
                assert!(serde_json::to_value(legacy)?.get("order_seq").is_none());
            }
        }
        Ok(())
    }

    #[test]
    fn ordinary_window_is_fixed_atomic_and_cut_by_immediate_inputs() -> Result<()> {
        let store = Store::test_fixture(std::path::Path::new(":memory:"))?;
        let db = store.db;
        db.execute_batch(
            "INSERT INTO chat_messages (id, chat_id, text) VALUES ('source', 'main', 'Fixture');
             INSERT INTO issues (id, source_seq, title, objective) VALUES ('root', 1, 'Fixture', '');
             INSERT INTO runners (id, host_id, profile, last_seen) VALUES ('runner', 'host', '{}', 0);
             INSERT INTO tasks (id, issue_id, category, status, repo_ids, required_capabilities)
                VALUES ('parent', 'root', 'fixture', 'waiting', '[]', '[]'),
                       ('other-parent', 'root', 'fixture', 'waiting', '[]', '[]');
             INSERT INTO runner_assignments (id, task_id, runner_id, contract, state, expires_at)
                VALUES ('assignment', 'parent', 'runner', '{}', 'accepted', 0),
                       ('other-assignment', 'other-parent', 'runner', '{}', 'accepted', 0);
             UPDATE tasks SET current_assignment = (SELECT id FROM runner_assignments WHERE task_id = tasks.id);",
        )?;
        let start = 100_000;
        let due = start + CHILD_WINDOW_MS;
        let later_due = due + CHILD_WINDOW_MS - 1;
        enqueue_at(
            &db,
            "parent",
            input("first", message(IssueMessageKind::Agent)),
            start,
        )?;
        let immediate = [
            input("user", message(IssueMessageKind::User)),
            input("relay", message(IssueMessageKind::Relay)),
            input(
                "question",
                IssueInputCause::AttentionRequested {
                    attention_id: "question".into(),
                    request: AttentionRequest {
                        reply_to: None,
                        question: "Blocked on a decision".into(),
                        context: String::new(),
                        options: vec![],
                        priority: None,
                        due_at: None,
                    },
                },
            ),
            input(
                "answer",
                IssueInputCause::AttentionAnswered {
                    attention_id: "question".into(),
                    answer: "Yes".into(),
                    user_message_id: None,
                    user_text: None,
                    user_source: None,
                    approval: None,
                },
            ),
            input(
                "stop",
                IssueInputCause::TaskCancelled {
                    control_id: "control".into(),
                },
            ),
            input(
                "failure",
                IssueInputCause::TaskStopped {
                    run_id: "run".into(),
                    outcome: RunOutcome::Failed,
                },
            ),
            input(
                "no-candidate",
                IssueInputCause::NoCandidate {
                    missing_repo_ids: vec![],
                    category: "review".into(),
                    required_capabilities: vec![],
                    agent_id: None,
                },
            ),
        ];
        for fact in immediate {
            enqueue_at(&db, "parent", fact, start + 1)?;
        }
        for i in 0..(RUNNER_SYNC_BATCH + 1) {
            enqueue_at(
                &db,
                "parent",
                input(&format!("close-{i}"), IssueInputCause::IssueClosed),
                due - 1,
            )?;
        }
        enqueue_at(
            &db,
            "other-parent",
            input("other", IssueInputCause::IssueClosed),
            due - 1,
        )?;
        enqueue_at(
            &db,
            "parent",
            input("next", IssueInputCause::IssueClosed),
            later_due,
        )?;
        enqueue_at(
            &db,
            "parent",
            input("first", message(IssueMessageKind::Agent)),
            due + 1,
        )?;

        let keys = |now| -> Result<Vec<String>> {
            Ok(pending_inputs_at(&db, "runner", None, 2, true, false, now)?
                .into_iter()
                .map(|delivery| delivery.input.input_id)
                .collect())
        };
        let fast = keys(due - 1)?;
        assert_eq!(
            fast,
            [
                "first",
                "user",
                "relay",
                "question",
                "answer",
                "stop",
                "failure",
                "no-candidate"
            ]
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM issue_inputs", [], |row| row
                .get::<_, usize>(0))?,
            fast.len() + RUNNER_SYNC_BATCH + 3
        );
        assert_eq!(keys(due)?, fast);
        assert_eq!(keys(due + 1)?, fast);
        // Delete the offered prefix to simulate consumption in the next sync.
        db.execute(
            "DELETE FROM issue_inputs WHERE task_id = 'parent' AND wake_at IS NULL",
            [],
        )?;
        assert!(keys(later_due - 1)?.is_empty());
        let batch = keys(later_due)?;
        assert_eq!(
            batch.iter().filter(|id| id.starts_with("close-")).count(),
            RUNNER_SYNC_BATCH + 1,
            "{batch:?}"
        );
        assert_eq!(batch.first().map(String::as_str), Some("close-0"));
        assert!(!batch.iter().any(|id| id == "next"));
        db.execute(
            "DELETE FROM issue_inputs WHERE task_id = 'parent' AND wake_at = ?1",
            [later_due],
        )?;
        assert_eq!(keys(later_due)?, ["other"]);
        assert_eq!(keys(later_due + CHILD_WINDOW_MS)?, ["other", "next"]);
        Ok(())
    }
}
