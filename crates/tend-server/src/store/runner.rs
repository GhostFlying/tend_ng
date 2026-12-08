use super::{
    Store, categories, coordination, run,
    work::{DISPATCH_QUERY, read_dispatch},
};
use anyhow::{Result, ensure};
use protocol::{
    AgentCandidate, AgentQuery, AgentRole, ClaimDecision, IssueDispatch, Placement, RunnerProfile,
    RunnerRecord, RunnerSync, RunnerSyncReply, TaskAssignment, matching_agents,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

// Registered configurations eligible to take new work, including offline/full Runners.
fn registered_profiles(
    db: &Connection,
    category: Option<&str>,
) -> Result<Vec<(RunnerProfile, u32)>> {
    let mut q = db.prepare(
        "SELECT r.profile, r.protocol FROM runners r
        WHERE NOT EXISTS (SELECT 1 FROM runner_replacements p WHERE p.predecessor=r.id)
        AND (coalesce(json_extract(r.profile,'$.standby'),0)=0 OR EXISTS (
            SELECT 1 FROM runner_replacements p WHERE p.successor=r.id))
        AND (?1 IS NULL OR EXISTS (SELECT 1 FROM json_each(r.profile,'$.agents') a WHERE a.value->>'category'=?1))
        ORDER BY r.last_seen DESC, r.id",
    )?;
    q.query_map([category], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?))
    })?
    .map(|row| {
        let (raw, version) = row?;
        Ok((serde_json::from_str(&raw)?, version))
    })
    .collect()
}

struct Requirements<'a> {
    category: &'a protocol::AgentCategory,
    catalogue: &'a [protocol::AgentCategory],
    repos: &'a [String],
    capabilities: &'a [String],
    placement: &'a protocol::ModelRequirements,
    named: Option<&'a str>,
    top_level: bool,
    guidance: bool,
}

impl Requirements<'_> {
    fn matches<'a>(
        &self,
        profile: &'a RunnerProfile,
        version: u32,
    ) -> Vec<&'a protocol::AgentProfile> {
        if !profile.supports_category(self.category, self.top_level)
            || (self.guidance && !profile.repo_guidance)
            || (self.category.role == AgentRole::Review && version < 2)
        {
            return Vec::new();
        }
        matching_agents(
            profile,
            self.category,
            self.catalogue,
            self.repos,
            self.capabilities,
            self.placement,
            self.named,
        )
        .collect()
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn check_new_work(
    db: &Connection,
    id: &str,
    top_level: bool,
    work: &protocol::DispatchIssue,
    pinned_runner: Option<&str>,
    named: Option<&str>,
    task: Option<&str>,
) -> Result<()> {
    protocol::check_capabilities(&categories::capabilities(db)?, &work.required_capabilities)?;
    let catalogue = categories::read(db)?;
    let category = protocol::check_agent_category(&catalogue, id, Some(top_level))
        .map_err(categories::Unavailable)?;
    let mountable = protocol::can_mount_registered_repo(category.role, top_level);
    let guidance = match task {
        Some(task) => super::repo_guidance::required(db, task, &work.repo_ids, mountable)?,
        None => super::repo_guidance::required_for_new(db, &work.repo_ids, mountable)?,
    };
    let required = Requirements {
        category,
        catalogue: &catalogue,
        repos: &work.repo_ids,
        capabilities: &work.required_capabilities,
        placement: &work.requirements,
        named,
        top_level,
        guidance,
    };
    for (profile, version) in registered_profiles(db, Some(id))? {
        if pinned_runner.is_none_or(|id| id == profile.runner_id)
            && !required.matches(&profile, version).is_empty()
        {
            return Ok(());
        }
    }
    Err(work.requirements.selection_error(id).into())
}

// Use the same profile/Agent matching as first-Task binding, but no live
// heartbeat, capacity, or reservation test. This informs the default only.
pub(super) fn preferred_registered_category<'a>(
    db: &Connection,
    catalogue: &[protocol::AgentCategory],
    preferred: &[&'a protocol::AgentCategory],
    work: &protocol::DispatchIssue,
) -> Result<Option<&'a protocol::AgentCategory>> {
    let profiles = registered_profiles(db, None)?;
    Ok(preferred.iter().copied().find(|category| {
        profiles.iter().any(|(profile, _)| {
            profile.supports_category(category, true)
                && protocol::matching_task_agent(profile, category, catalogue, work, None).is_some()
        })
    }))
}

pub(super) const FRESH_SECONDS: i64 = 15;
const RESERVATION_SECONDS: i64 = 10;
const HEARTBEAT_WRITE_SECONDS: i64 = 3;
const PAGE_SIZE: usize = protocol::RUNNER_SYNC_BATCH;

struct AvailableRunner {
    profile: RunnerProfile,
    execution_limit: u32,
    last_seen: i64,
    protocol: u32,
}

fn available_runners(db: &Connection, include_full: bool) -> Result<Vec<AvailableRunner>> {
    let mut statement = db.prepare(
        "SELECT r.profile, r.last_seen, r.protocol, l.limit_slots FROM runners r
         LEFT JOIN runner_handoff_limits l ON l.successor = r.id
         WHERE r.last_seen > unixepoch() - ?1
           AND NOT EXISTS(SELECT 1 FROM runner_replacements p WHERE p.predecessor = r.id)
           AND (coalesce(json_extract(r.profile, '$.standby'), 0) = 0 OR
                EXISTS(SELECT 1 FROM runner_replacements p WHERE p.successor = r.id))
           AND (l.limit_slots IS NULL OR
               (l.limit_slots > 0 AND json_extract(r.profile, '$.handoff_slots') = 1))
           AND ((?2 AND json_extract(r.profile, '$.shared_reviews') = 1 AND r.protocol >= 2
                     AND json_extract(r.profile, '$.slot_limit') > 0)
             OR json_extract(r.profile, '$.available_for_assignment')
                - coalesce(max(0, json_extract(r.profile, '$.slot_limit') - l.limit_slots), 0) > (
                SELECT COUNT(*) FROM runner_assignments a
                WHERE a.runner_id = r.id AND a.state IN ('reserved', 'issued')
           ))
         ORDER BY r.id",
    )?;
    let rows = statement.query_map(params![FRESH_SECONDS, include_full], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, u32>(2)?,
            row.get::<_, Option<u32>>(3)?,
        ))
    })?;
    rows.map(|row| {
        let (profile, last_seen, protocol, shared_limit) = row?;
        let profile: RunnerProfile = serde_json::from_str(&profile)?;
        Ok(AvailableRunner {
            execution_limit: profile.slot_limit.min(shared_limit.unwrap_or(u32::MAX)),
            profile,
            last_seen,
            protocol,
        })
    })
    .collect()
}

// The reassignment marker carries locality through follow-ups, schedules and
// new child dispatches. Resolve those pins through their own replacement chain
// without moving the remaining tree off its original handoff root.
const TASK_RUNNER: &str = "CASE WHEN t.requested_agent->>'reassignment' IS NOT NULL THEN
    (WITH RECURSIVE route(id, depth) AS (
        SELECT t.pinned_runner_id, 0 UNION ALL
        SELECT r.successor, route.depth+1 FROM runner_replacements r JOIN route ON r.predecessor=route.id
      ) SELECT id FROM route ORDER BY depth DESC LIMIT 1)
    ELSE coalesce(h.runner_id,t.pinned_runner_id) END";

pub(super) struct ReassignScope<'a> {
    pub host: Option<&'a str>,
    pub runner: Option<&'a str>,
    pub workspace_root: Option<&'a str>,
    pub depth: u32,
    pub task_workspace: bool,
}

pub(super) fn reassignment_candidate(
    db: &Connection,
    category: &str,
    work: &protocol::DispatchIssue,
    named: Option<&str>,
    scope: ReassignScope<'_>,
) -> Result<(RunnerProfile, protocol::AgentProfile)> {
    protocol::check_capabilities(&categories::capabilities(db)?, &work.required_capabilities)?;
    let catalogue = categories::read(db)?;
    let top_level = scope.depth == 0;
    let entry = protocol::check_agent_category(&catalogue, category, Some(top_level))
        .map_err(categories::Unavailable)?;
    let required = Requirements {
        category: entry,
        catalogue: &catalogue,
        repos: &work.repo_ids,
        capabilities: &work.required_capabilities,
        placement: &work.requirements,
        named,
        top_level,
        guidance: super::repo_guidance::required_for_new(
            db,
            &work.repo_ids,
            protocol::can_mount_registered_repo(entry.role, top_level),
        )?,
    };
    let mut runners = available_runners(db, false)?;
    runners.sort_by_key(|r| Some(r.profile.runner_id.as_str()) != scope.runner);
    for r in runners {
        if scope.host.is_some_and(|host| host != r.profile.host_id)
            || (scope.depth > 1 && !r.profile.recursive_issue_trees)
            || (scope.task_workspace && !r.profile.task_workspace_continuation)
            || (scope.host.is_some()
                && Some(r.profile.runner_id.as_str()) != scope.runner
                && (scope.workspace_root.is_none()
                    || scope.workspace_root != r.profile.workspace_root.as_deref()))
        {
            continue;
        }
        if let Some(agent) = required.matches(&r.profile, r.protocol).first() {
            let agent = (*agent).clone();
            return Ok((r.profile, agent));
        }
    }
    let mut error = work.requirements.selection_error(category);
    if let Some(host) = scope.host {
        error.error.push_str(&format!(
            ". No available matching Runner on bound Host {host} can use this workspace"
        ));
    } else {
        error
            .error
            .push_str(". No matching Runner is currently available");
    }
    Err(error.into())
}

#[derive(Clone, Copy)]
struct RunnerLoad {
    occupied: u64,
    limit: u64,
    last_selected: Option<i64>,
}

impl RunnerLoad {
    fn read(db: &Connection, runner: &AvailableRunner) -> Result<Self> {
        let profile = &runner.profile;
        let (pending, last_selected) = db.query_row(
            "SELECT (SELECT COUNT(*) FROM runner_assignments a
                      WHERE a.runner_id = ?1 AND a.state IN ('reserved', 'issued')),
                    (SELECT last_selected FROM runner_auto_assignment_order WHERE runner_id = ?1)",
            [&profile.runner_id],
            |row| Ok((row.get::<_, u32>(0)?, row.get(1)?)),
        )?;
        // Eligibility keeps occupied + pending below the effective limit.
        Ok(Self {
            occupied: u64::from(profile.slot_limit - profile.available_for_assignment + pending),
            limit: u64::from(runner.execution_limit),
            last_selected,
        })
    }

    fn precedes(self, other: Self) -> bool {
        (self.occupied * other.limit)
            .cmp(&(other.occupied * self.limit))
            .then_with(|| self.last_selected.cmp(&other.last_selected))
            .is_lt()
    }
}

pub(super) fn validate_task_requirements(db: &Connection, task: &str) -> Result<()> {
    let dispatch = db.query_row(
        &format!("{DISPATCH_QUERY} WHERE t.id=?1"),
        [task],
        read_dispatch,
    )?;
    let (runner, named): (Option<String>, Option<String>) = db.query_row(
        &format!("SELECT {TASK_RUNNER}, t.pinned_agent_id FROM tasks t JOIN issues i ON i.id=t.issue_id LEFT JOIN handoff_roots h ON h.root_id=i.root_issue_id WHERE t.id=?1"),
        [task], |r| Ok((r.get(0)?,r.get(1)?)))?;
    check_new_work(
        db,
        &dispatch.category,
        dispatch.parent_issue_id.is_none(),
        &dispatch.work,
        runner.as_deref(),
        named.as_deref(),
        Some(task),
    )
}

// Store one matching execution profile per registered Runner, independently of free slots.
// Host balancing remains a scheduling decision. A later Host can supply the
// same execution profile, including after same-Host replacement.
pub(super) fn freeze_task_agents(db: &Connection, task: &str) -> Result<()> {
    let dispatch = db.query_row(
        &format!("{DISPATCH_QUERY} WHERE t.id = ?1"),
        [task],
        read_dispatch,
    )?;
    let catalogue = categories::read(db)?;
    let top_level = dispatch.parent_issue_id.is_none();
    let Ok(category) =
        protocol::admitted_agent_category(&catalogue, &dispatch.category, Some(top_level))
    else {
        return Ok(());
    };
    let (pinned_runner, named): (Option<String>, Option<String>) = db.query_row(
        &format!("SELECT {TASK_RUNNER}, t.pinned_agent_id FROM tasks t JOIN issues i ON i.id=t.issue_id LEFT JOIN handoff_roots h ON h.root_id=i.root_issue_id WHERE t.id=?1"),
        [task],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let required = Requirements {
        category,
        catalogue: &catalogue,
        repos: &dispatch.work.repo_ids,
        capabilities: &dispatch.work.required_capabilities,
        placement: &dispatch.work.requirements,
        named: named.as_deref(),
        top_level,
        guidance: super::repo_guidance::required(
            db,
            task,
            &dispatch.work.repo_ids,
            protocol::can_mount_registered_repo(category.role, top_level),
        )?,
    };
    for (profile, version) in registered_profiles(db, Some(&category.id))? {
        if pinned_runner
            .as_ref()
            .is_none_or(|id| id == &profile.runner_id)
            && let Some(agent) = required.matches(&profile, version).into_iter().next()
        {
            db.execute(
                "INSERT OR IGNORE INTO task_agent_versions VALUES (?1, ?2, ?3, ?4)",
                params![
                    task,
                    profile.host_id,
                    profile.runner_id,
                    serde_json::to_string(agent)?
                ],
            )?;
        }
    }
    Ok(())
}

// An offline delegation may have already bound a version on its originating Host.
pub(super) fn freeze_task_agent_for_runner(
    db: &Connection,
    task: &str,
    profile: &RunnerProfile,
    agent: &protocol::AgentProfile,
) -> Result<()> {
    db.execute(
        "INSERT INTO task_agent_versions VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(task_id, host_id, runner_id) DO UPDATE SET agent = excluded.agent",
        params![
            task,
            profile.host_id,
            profile.runner_id,
            serde_json::to_string(agent)?
        ],
    )?;
    Ok(())
}

fn task_agent(
    db: &Connection,
    profile: &RunnerProfile,
    category: &protocol::AgentCategory,
    catalogue: &[protocol::AgentCategory],
    dispatch: &IssueDispatch,
    named: Option<&str>,
) -> Result<Option<protocol::AgentProfile>> {
    if dispatch.work.requirements.requested() && !profile.task_model_requirements {
        return Ok(None);
    }
    if !dispatch
        .work
        .repo_ids
        .iter()
        .all(|id| profile.repos.contains(id))
    {
        return Ok(None);
    }
    if !profile.repo_guidance
        && super::repo_guidance::required(
            db,
            &dispatch.task_id,
            &dispatch.work.repo_ids,
            protocol::can_mount_registered_repo(category.role, dispatch.parent_issue_id.is_none()),
        )?
    {
        return Ok(None);
    }
    // An accepted handoff or Owner follow-up retains the exact prior execution
    // identity, even for a Task created before the version table existed.
    let bound: Option<String> = db.query_row(
        "SELECT json_extract(a.contract, '$.placement.agent') FROM tasks t
         JOIN runner_assignments a ON a.task_id = t.id OR
             (a.task_id = t.previous_task_id AND t.requested_agent->>'reassignment' IS NOT t.previous_task_id AND NOT EXISTS (
                 SELECT 1 FROM parked_tasks p WHERE p.task_id = t.previous_task_id))
         WHERE t.id = ?1 AND a.state = 'accepted' AND json_extract(a.contract, '$.placement.host_id') = ?2
         ORDER BY (a.task_id = t.id) DESC, a.rowid DESC LIMIT 1",
        params![dispatch.task_id, profile.host_id], |r| r.get(0),
    ).optional()?;
    let frozen = match bound {
        Some(bound) => Some(bound),
        None => db
            .query_row(
                "WITH RECURSIVE origin(id,depth) AS (
                    VALUES (?3,0) UNION ALL SELECT r.predecessor, o.depth+1 FROM runner_replacements r
                    JOIN origin o ON r.successor=o.id)
                 SELECT v.agent FROM task_agent_versions v LEFT JOIN origin o ON o.id=v.runner_id
                 WHERE v.task_id=?1 AND v.host_id=?2 AND (v.runner_id='' OR o.id IS NOT NULL)
                 ORDER BY o.depth IS NULL, o.depth LIMIT 1",
                params![dispatch.task_id, profile.host_id, profile.runner_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?,
    };
    if let Some(raw) = frozen {
        let agent: protocol::AgentProfile = serde_json::from_str(&raw)?;
        return Ok((dispatch.work.requirements.matches(&agent)
            && agent.category == category.id
            && named.is_none_or(|id| id == agent.id)
            && (profile.dynamic_categories || profile.agents.contains(&agent)))
        .then_some(agent));
    }
    let mut saved = db.prepare("SELECT agent FROM task_agent_versions WHERE task_id = ?1")?;
    let known = saved
        .query_map([&dispatch.task_id], |row| row.get::<_, String>(0))?
        .map(|row| Ok(serde_json::from_str::<protocol::AgentProfile>(&row?)?.execution_config()))
        .collect::<Result<Vec<_>>>()?;
    for agent in matching_agents(
        profile,
        category,
        catalogue,
        &dispatch.work.repo_ids,
        &dispatch.work.required_capabilities,
        &dispatch.work.requirements,
        named,
    ) {
        if known.is_empty() || known.contains(&agent.clone().execution_config()) {
            return Ok(Some(agent.clone()));
        }
    }
    Ok(None)
}

pub(super) fn assign_task(db: &Connection, task: &str) -> Result<()> {
    let dispatch = db.query_row(
        &format!("{DISPATCH_QUERY} WHERE t.id = ?1"),
        [task],
        read_dispatch,
    )?;
    assign(db, dispatch)
}

fn apply_review_round(
    db: &Connection,
    dispatch: &mut IssueDispatch,
) -> Result<Option<protocol::TendReview>> {
    let review = super::tend_review::binding(db, &dispatch.task_id)?;
    if let Some(review) = &review {
        // A handoff may allocate the same Task after round one. Its new
        // contract must describe the active round, not the original pins.
        dispatch.work = super::tend_review::work_for_round(db, review)?;
    }
    Ok(review)
}

pub(super) fn assign(db: &Connection, mut dispatch: IssueDispatch) -> Result<()> {
    if dispatch.status != "awaiting_assignment" {
        return Ok(());
    }
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM tasks t JOIN issue_parks p ON p.issue_id = t.issue_id WHERE t.id = ?1)
         OR EXISTS(SELECT 1 FROM tasks t JOIN task_controls c ON c.task_id=t.previous_task_id
             WHERE t.id=?1 AND c.state='pending' AND c.action->>'kind'='stop')
         OR EXISTS(SELECT 1 FROM tasks t JOIN issues i ON i.id = t.issue_id
             JOIN workspace_reclaims w ON w.issue_id = i.root_issue_id AND w.receipt IS NULL
             WHERE t.id = ?1)",
        [&dispatch.task_id], |row| row.get::<_, bool>(0),
    )? { return Ok(()) }
    let catalogue = categories::read(db)?;
    let top_level = dispatch.parent_issue_id.is_none();
    let Ok(category) =
        protocol::admitted_agent_category(&catalogue, &dispatch.category, Some(top_level))
    else {
        return Ok(());
    };
    let (pinned, named, previous, workspace_key, continuation, root_issue_id, depth) = db.query_row(
        &format!("SELECT {TASK_RUNNER}, t.pinned_agent_id, t.previous_task_id, t.workspace_key, t.handoff,
                CASE WHEN i.parent_issue_id IS NOT NULL THEN i.root_issue_id END, i.depth
         FROM tasks t JOIN issues i ON i.id = t.issue_id
         LEFT JOIN handoff_roots h ON h.root_id = i.root_issue_id
         WHERE t.id = ?1"),
        [&dispatch.task_id],
        |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<String>>(1)?,
                  row.get::<_, Option<String>>(2)?, row.get::<_, Option<String>>(3)?, row.get::<_, Option<String>>(4)?,
                  row.get::<_, Option<String>>(5)?, row.get::<_, u32>(6)?)),
    )?;
    let review = apply_review_round(db, &mut dispatch)?;
    let bound_author = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM tend_reviews WHERE author_task_id = ?1)",
        [&dispatch.task_id],
        |row| row.get::<_, bool>(0),
    )?;
    // The effective pin includes any existing Issue-tree binding. Shared
    // reviews use separate capacity eligibility and are not first dispatches.
    let balance = dispatch.parent_issue_id.is_none()
        && pinned.is_none()
        && previous.is_none()
        && continuation.is_none()
        && review.is_none();
    let mut selected = None;
    let mut lowest_load: Option<RunnerLoad> = None;
    for available in available_runners(db, review.is_some())? {
        if available.protocol < 2 && (category.role == AgentRole::Review || bound_author) {
            continue;
        }
        let profile = &available.profile;
        if !profile.supports_category(category, top_level)
            || depth > 1 && review.is_none() && !profile.recursive_issue_trees
            || workspace_key
                .as_ref()
                .is_some_and(|key| key.starts_with("tasks/"))
                && !profile.task_workspace_continuation
        {
            continue;
        }
        if pinned.as_ref().is_some_and(|id| id != &profile.runner_id) {
            continue;
        }
        if let Some(review) = &review {
            if !profile.shared_reviews
                || !super::handoff::review_released_to(db, &dispatch.task_id, &profile.runner_id)?
            {
                continue;
            }
            let author_contract: Option<String> = db.query_row(
                "SELECT a.contract FROM tasks t JOIN runner_assignments a ON a.id = t.current_assignment
                  WHERE t.id = ?1 AND a.state = 'accepted' AND a.runner_id = ?2 AND t.status != 'cancelled'",
                params![review.author_task_id, profile.runner_id], |row| row.get(0),
            ).optional()?;
            let Some(author_contract) = author_contract else {
                continue;
            };
            let author: TaskAssignment = serde_json::from_str(&author_contract)?;
            let path = author.workspace_path();
            if review
                .author_workspace
                .as_ref()
                .is_some_and(|bound| bound != &path)
            {
                continue;
            }
        }
        // A task-local handoff can retain a workspace before it is claimed,
        // without changing the tree binding. After the author claims it on
        // this Runner, its scheduler enforces the hold and can queue its bound
        // Reviewer without granting concurrent access.
        if db.query_row(
            "SELECT EXISTS(
               SELECT 1 FROM tasks candidate JOIN issues c ON c.id = candidate.issue_id
               JOIN issues i ON i.root_issue_id = c.root_issue_id
               JOIN tasks holder ON holder.issue_id = i.id AND holder.id != candidate.id
               LEFT JOIN runner_assignments a ON a.id = holder.current_assignment
               WHERE candidate.id = ?1
                 AND coalesce(holder.workspace_key, CASE WHEN i.parent_issue_id IS NOT NULL THEN i.root_issue_id END,'tasks/'||holder.id)
                    = coalesce(candidate.workspace_key, CASE WHEN c.parent_issue_id IS NOT NULL THEN c.root_issue_id END,'tasks/'||candidate.id)
                 AND holder.status NOT IN ('completed','failed','cancelled')
                 AND (a.runner_id IS NULL OR a.runner_id != ?2 OR a.state != 'accepted')
                 AND (((candidate.requested_agent->>'reassignment' IS NOT NULL OR holder.requested_agent->>'reassignment' IS NOT NULL)
                       AND a.runner_id != ?2 AND a.state IN ('reserved','issued','accepted'))
                    OR ((holder.handoff IS NOT NULL OR EXISTS(SELECT 1 FROM handoff_roots h WHERE h.root_id=c.root_issue_id))
                       AND ((a.state IS NOT 'accepted' AND holder.handoff->>'phase' = 'waiting_external')
                         OR (SELECT json_extract(r.observation, '$.phase.waiting_for_external')
                             FROM task_runs r WHERE r.task_id = holder.id ORDER BY r.rowid DESC LIMIT 1) = 1
                         OR EXISTS(SELECT 1 FROM tend_reviews v LEFT JOIN issue_inputs p ON p.id = v.result_input_id
                                   WHERE v.author_task_id = holder.id AND p.run_id IS NULL))))
            )",
            params![dispatch.task_id, profile.runner_id], |row| row.get::<_, bool>(0),
        )? { continue; }
        let path = review
            .as_ref()
            .and_then(|review| review.author_workspace.clone())
            .unwrap_or_else(|| match workspace_key.as_ref().or(root_issue_id.as_ref()) {
                Some(key) if key.starts_with("tasks/") => key.clone(),
                Some(key) => format!("workspaces/{key}"),
                None => format!("tasks/{}", dispatch.task_id),
            });
        if super::retention::blocks_path(db, &profile.host_id, &path)? {
            continue;
        }
        let Some(agent) = task_agent(
            db,
            profile,
            category,
            &catalogue,
            &dispatch,
            named.as_deref(),
        )?
        else {
            continue;
        };
        if balance {
            let load = RunnerLoad::read(db, &available)?;
            if lowest_load.is_some_and(|best| !load.precedes(best)) {
                continue;
            }
            lowest_load = Some(load);
        }
        selected = Some((available, agent));
        if !balance {
            break;
        }
    }
    if let Some((available, agent)) = selected {
        let profile = available.profile;
        freeze_task_agent_for_runner(db, &dispatch.task_id, &profile, &agent)?;
        let effort = if dispatch.work.requirements.needs_native_default(&agent) {
            db.query_row(
                "SELECT resolved_effort FROM tasks WHERE id=?1",
                [&dispatch.task_id],
                |r| r.get(0),
            )?
        } else {
            dispatch.work.requirements.reasoning_effort.clone()
        };
        let placement = Placement {
            reasoning_effort: effort,
            assignment_id: protocol::new_id(),
            runner_id: profile.runner_id,
            host_id: profile.host_id,
            agent,
        };
        let review_history = if profile.shared_reviews
            && (review.is_some() || previous.is_some() || continuation.is_some())
        {
            super::tend_review::history(db, &dispatch.task_id, review.is_some())?
        } else {
            Vec::new()
        };
        let workspace_key = if let Some(path) = review
            .as_ref()
            .and_then(|review| review.author_workspace.as_deref())
        {
            path.strip_prefix("workspaces/").map(str::to_owned)
        } else if depth > 1 {
            // Retention and older workspace claim readers know only the explicit key
            // and the immediate parent. Freeze the shared root in recursive contracts.
            workspace_key.or_else(|| root_issue_id.clone())
        } else {
            workspace_key
        };
        let issue_cancelled_at_assignment =
            profile.timer_waits && dispatch.issue_state == "cancelled";
        let followup = previous
            .map(|id| {
                super::followup::context(
                    db,
                    &dispatch.issue_id,
                    &dispatch.task_id,
                    id,
                    dispatch.issue_state,
                    &placement,
                )
            })
            .transpose()?;
        let (owner_message_history, inherited_owner_refs) = if matches!(
            category.role,
            protocol::AgentRole::Work | protocol::AgentRole::Coordinator
        ) && (followup.is_some()
            || continuation.is_some())
        {
            let refs = if profile.recursive_issue_trees {
                super::handoff::owner_routing_refs(db, &dispatch.issue_id, &placement.runner_id)?
            } else {
                None
            };
            (
                super::issue_chat::owner_message_history(db, &dispatch.issue_id)?,
                refs,
            )
        } else {
            (Vec::new(), None)
        };
        let feishu_group_source = db
            .prepare_cached(
                "SELECT 1 FROM issue_group_bindings b JOIN issue_group_origins g ON g.binding=b.id
             WHERE b.issue_id=? AND b.state='active'",
            )?
            .exists([&dispatch.issue_id])?;
        let scheduled = if let Some((name, planned, objective)) = db
            .query_row(
                "SELECT s.name,o.planned_ms,o.objective FROM schedule_occurrences o
            JOIN issue_schedules s ON s.seq=o.schedule WHERE o.task_id=?",
                [&dispatch.task_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?
        {
            dispatch.work.objective = format!(
                "Execute this occurrence of Issue schedule {name} (planned Unix milliseconds {planned}). Stay within the fixed authorization below. Keep the long-lived Issue open between occurrences.\n\n{objective}"
            );
            Some(protocol::ScheduledOccurrence {
                schedule_id: name,
                planned_ms: planned,
            })
        } else {
            None
        };
        let assignment = TaskAssignment {
            repo_guidance_version: if profile.repo_guidance {
                db.query_row(
                    "SELECT repo_guidance_version FROM tasks WHERE id=?",
                    [&dispatch.task_id],
                    |r| r.get(0),
                )?
            } else {
                None
            },
            feishu_group_source,
            scheduled,
            placement,
            issue_cancelled_at_assignment,
            agent_role: protocol::legacy_agent_role(&category.id)
                .is_none()
                .then_some(category.role),
            task_id: dispatch.task_id,
            investigation: super::reports::latest_investigation(db, &dispatch.issue_id)?,
            issue_id: dispatch.issue_id,
            source_message_id: dispatch.source_message_id,
            chat_id: dispatch.chat_id,
            depth: root_issue_id.as_ref().map(|_| depth),
            root_issue_id,
            parent_issue_id: dispatch.parent_issue_id,
            workspace_key,
            handoff: continuation
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?,
            followup,
            review,
            review_history,
            owner_message_history,
            inherited_owner_refs,
            work: dispatch.work,
        };
        let contract = serde_json::to_string(&assignment)?;
        db.execute(
            "INSERT INTO runner_assignments (id, task_id, runner_id, contract, state, expires_at)
             VALUES (?1, ?2, ?3, ?4, 'reserved', min(unixepoch() + ?5, ?6))",
            params![
                assignment.placement.assignment_id,
                assignment.task_id,
                assignment.placement.runner_id,
                contract,
                RESERVATION_SECONDS,
                available.last_seen + FRESH_SECONDS,
            ],
        )?;
        db.execute(
            "UPDATE tasks SET current_assignment = ?1, status = 'reserved', workspace_key = ?3 WHERE id = ?2",
            params![assignment.placement.assignment_id, assignment.task_id, assignment.workspace_key],
        )?;
        db.execute(
            "UPDATE task_controls SET assignment_id = ?2 WHERE task_id = ?1 AND state = 'pending' AND run_id IS NULL",
            params![assignment.task_id, assignment.placement.assignment_id],
        )?;
        if balance {
            db.execute(
                "INSERT INTO runner_auto_assignment_order (runner_id, last_selected)
                 VALUES (?1, (SELECT coalesce(max(last_selected), 0) + 1 FROM runner_auto_assignment_order))
                 ON CONFLICT(runner_id) DO UPDATE SET last_selected = excluded.last_selected",
                [&assignment.placement.runner_id],
            )?;
        }
    }
    Ok(())
}

impl Store {
    pub fn registered_repo_ids(&self) -> Result<Vec<String>> {
        let mut statement = self.db.prepare(
            "SELECT DISTINCT repo.value FROM runners r CROSS JOIN json_each(r.profile, '$.repos') repo
             WHERE NOT EXISTS(SELECT 1 FROM runner_replacements p WHERE p.predecessor = r.id)
             ORDER BY repo.value",
        )?;
        let ids = statement
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    pub fn agent_candidates(
        &self,
        query: &AgentQuery,
        root_only: bool,
    ) -> Result<serde_json::Value> {
        let snapshot = self.db.unchecked_transaction()?;
        let catalogue = categories::read(&snapshot)?;
        let directory = categories::capabilities(&snapshot)?;
        protocol::check_capabilities(&directory, &query.required_capabilities)?;
        let category =
            protocol::check_agent_category(&catalogue, &query.category, root_only.then_some(true))
                .map_err(categories::Unavailable)?;
        let available: std::collections::HashSet<_> = available_runners(&snapshot, false)?
            .into_iter()
            .map(|runner| runner.profile.runner_id)
            .collect();
        let top_level = root_only || !category.delegated;
        let guidance = super::repo_guidance::required_for_new(
            &snapshot,
            &query.repo_ids,
            protocol::can_mount_registered_repo(category.role, top_level),
        )?;
        let required = Requirements {
            category,
            catalogue: &catalogue,
            repos: &query.repo_ids,
            capabilities: &query.required_capabilities,
            placement: &query.requirements,
            named: query.agent_id.as_deref(),
            top_level,
            guidance,
        };
        let mut candidates = Vec::new();
        for (profile, version) in registered_profiles(&snapshot, Some(&category.id))? {
            for agent in required.matches(&profile, version) {
                let mut agent = agent.clone();
                // Older Runners may still advertise undeclared labels.
                agent
                    .capabilities
                    .retain(|id| directory.iter().any(|c| c.id == *id));
                candidates.push(AgentCandidate {
                    runner_id: profile.runner_id.clone(),
                    host_id: profile.host_id.clone(),
                    available: available.contains(&profile.runner_id),
                    agent,
                });
            }
        }
        let no_match = query.requirements.no_match();
        let reason = if candidates.is_empty() {
            Some(no_match.as_str())
        } else if candidates.iter().all(|candidate| !candidate.available) {
            Some("Matching Runners are offline, draining, or have no available slot")
        } else {
            None
        };
        Ok(
            serde_json::json!({"category": category, "candidates": candidates, "reason": reason, "code": candidates.is_empty().then_some("no_matching_configuration")}),
        )
    }

    pub fn reconcile_scope(&self, task: &str, request: &RunnerSync) -> Result<bool> {
        let mut statement = self
            .db
            .prepare("SELECT id FROM runner_assignments WHERE task_id = ?1 AND runner_id = ?2")?;
        let registered = statement
            .query_map(params![task, request.profile.runner_id], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<std::collections::HashSet<_>>>()?;
        if registered.is_empty() {
            return Ok(request.repair_host_artifacts
                && request.receipts.is_empty()
                && request.runs.is_empty()
                && request.records.is_empty()
                && request.commentary.is_empty()
                && request.workspace_preparations.is_empty()
                && request.token_usage.is_empty()
                && self.has_repairable_artifacts(task, &request.profile.runner_id)?);
        }
        let records = request.records.iter().map(|record| match record {
            RunnerRecord::Run(run) => &run.assignment_id,
            RunnerRecord::Operation(op) => &op.assignment_id,
            RunnerRecord::Control(ack) => &ack.assignment_id,
            RunnerRecord::IssueSteered(ack) => &ack.assignment_id,
            RunnerRecord::Handoff(proof) => &proof.assignment_id,
        });
        Ok(request
            .receipts
            .iter()
            .map(|r| &r.assignment_id)
            .chain(request.runs.iter().map(|run| &run.assignment_id))
            .chain(
                request
                    .workspace_preparations
                    .iter()
                    .map(|p| &p.assignment_id),
            )
            .chain(records)
            .all(|id| registered.contains(id))
            && request
                .token_usage
                .iter()
                .all(|usage| usage.task_id == task && registered.contains(&usage.assignment_id)))
    }

    pub fn schedule_assignments(&mut self, after: &mut i64) -> Result<()> {
        if self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM runner_assignments
             WHERE state = 'reserved' AND expires_at <= unixepoch())",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            let tx = self
                .db
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            expire(&tx)?;
            super::board::commit(tx)?;
        }

        let runners = available_runners(&self.db, true)?;
        if runners.is_empty() {
            *after = 0;
            return Ok(());
        }
        let pending = {
            let mut statement = self.db.prepare(
                &format!("SELECT t.rowid, t.id, {TASK_RUNNER}, t.pinned_agent_id
                 FROM tasks t JOIN issues i ON i.id = t.issue_id LEFT JOIN handoff_roots h ON h.root_id = i.root_issue_id
                 WHERE t.status = 'awaiting_assignment' AND t.rowid > ?1
                 ORDER BY t.rowid LIMIT ?2"),
            )?;
            statement
                .query_map(params![*after, PAGE_SIZE], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        *after = pending.last().map_or(0, |(seq, ..)| *seq);
        let query = format!("{DISPATCH_QUERY} WHERE t.id = ?1");
        let catalogue = categories::read(&self.db)?;
        for (_, id, pinned, named) in pending {
            let Some(mut dispatch) = self.db.query_row(&query, [&id], read_dispatch).optional()?
            else {
                continue;
            };
            let top_level = dispatch.parent_issue_id.is_none();
            let Ok(category) =
                protocol::admitted_agent_category(&catalogue, &dispatch.category, Some(top_level))
            else {
                continue;
            };
            if category.role == AgentRole::Review {
                apply_review_round(&self.db, &mut dispatch)?;
            }
            let mut eligible = false;
            for runner in &runners {
                if runner.profile.supports_category(category, top_level)
                    && pinned
                        .as_ref()
                        .is_none_or(|id| *id == runner.profile.runner_id)
                    && task_agent(
                        &self.db,
                        &runner.profile,
                        category,
                        &catalogue,
                        &dispatch,
                        named.as_deref(),
                    )?
                    .is_some()
                {
                    eligible = true;
                    break;
                }
            }
            if eligible {
                let tx = self
                    .db
                    .transaction_with_behavior(TransactionBehavior::Immediate)?;
                let current = tx.query_row(&query, [&id], read_dispatch)?;
                assign(&tx, current)?;
                super::board::commit(tx)?;
            }
        }
        Ok(())
    }

    pub fn sync_runner(
        &mut self,
        request: RunnerSync,
        task: Option<&str>,
        codebase_cli: Option<&std::ffi::OsStr>,
    ) -> Result<Option<RunnerSyncReply>> {
        let profile = &request.profile;
        let profile_json = serde_json::to_string(profile)?;
        let issue_feishu_group = self.issue_groups_enabled()?;
        let backfill = request.token_backfill.as_ref().filter(|_| task.is_none());
        let stored = self
            .db
            .query_row(
                "SELECT host_id, profile, last_seen + ?2 > unixepoch(), protocol,
                 EXISTS(SELECT 1 FROM token_backfill_readers WHERE runner_id = ?1) FROM runners WHERE id = ?1",
                params![profile.runner_id, HEARTBEAT_WRITE_SECONDS],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, bool>(2)?,
                        row.get::<_, u32>(3)?,
                        row.get::<_, bool>(4)?,
                    ))
                },
            )
            .optional()?;
        if stored
            .as_ref()
            .is_some_and(|(host, _, _, _, _)| host != &profile.host_id)
        {
            return Ok(None);
        }
        let refresh = task.is_none()
            && !stored.is_some_and(|(_, previous, recent, version, supported)| {
                recent
                    && previous == profile_json
                    && version == request.protocol
                    && supported == backfill.is_some()
            });
        let reserved = task.is_none()
            && self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM runner_assignments
             WHERE runner_id = ?1 AND state = 'reserved' AND expires_at > unixepoch())",
                [&profile.runner_id],
                |row| row.get::<_, bool>(0),
            )?;
        let drain_slots = request
            .drain_active_slots
            .filter(|_| task.is_none() && profile.handoff_slots);
        let release_slots = if let Some(slots) = drain_slots {
            self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM runner_replacements
                 WHERE predecessor = ?1 AND drained_at IS NULL AND occupied_slots > ?2)",
                params![profile.runner_id, slots],
                |row| row.get(0),
            )?
        } else {
            false
        };
        let cutoff = coordination::input_cutoff(&self.db)?;
        if !refresh
            && !reserved
            && !release_slots
            && request.receipts.is_empty()
            && request.runs.is_empty()
            && request.records.is_empty()
            && request.commentary.is_empty()
            && request.workspace_preparations.is_empty()
            && request.token_usage.is_empty()
            && !request.drained
            && request.reclaim_receipts.is_empty()
            && backfill.is_none_or(|feature| feature.page.is_none())
            && !coordination::needs_serialized_wake(&self.db, &profile.runner_id, task, cutoff)?
        {
            // An issued contract and its pending Stop must be read from the
            // same snapshot. A retransmission can be the Runner's first copy.
            let snapshot = self.db.unchecked_transaction()?;
            let assignments = if task.is_none() {
                assignments_to_send(
                    &snapshot,
                    &profile.runner_id,
                    false,
                    request.protocol,
                    profile.shared_reviews,
                    profile.direct_issue_owners,
                    profile.dynamic_categories,
                    profile.repo_guidance,
                    profile.task_model_requirements,
                )?
            } else {
                Vec::new()
            };
            let controls =
                super::control::pending(&snapshot, &profile.runner_id, task, &assignments)?;
            return Ok(Some(RunnerSyncReply {
                repo_guidance_delta: super::repo_guidance::delta(
                    &snapshot,
                    &request.repo_guidance_cursors,
                )?,
                run_commentary: true,
                confirmed_commentary: Vec::new(),
                workspace_preparation: true,
                confirmed_preparations: Vec::new(),
                issue_schedules: true,
                issue_reassignment: true,
                execution_slot_limit: super::handoff::execution_slot_limit(&snapshot, profile)?,
                drain_acknowledged: None,
                proposal_approval: true,
                stage_attention: true,
                issue_rename: true,
                attention_withdrawal: true,
                applied_attention_withdrawals: Vec::new(),
                issue_feishu_group,
                review_group_replies: true,
                independent_group_posts: true,
                task_model_requirements: true,
                recursive_issue_trees: true,
                inline_investigations: true,
                github_attempts: profile.github_attempts,
                cq_watches: profile.cq_watches,
                review_watches: profile.review_watches,
                timer_waits: profile.timer_waits,
                additional_work_delegation: true,
                agent_capabilities: profile
                    .dynamic_categories
                    .then(|| categories::capabilities(&snapshot))
                    .transpose()?,
                agent_categories: profile
                    .dynamic_categories
                    .then(|| categories::read(&snapshot))
                    .transpose()?,
                workspace_reclaims: if task.is_none() {
                    super::reclaim::pending(&snapshot, &profile.runner_id)?
                } else {
                    Vec::new()
                },
                confirmed_reclaims: Vec::new(),
                assignments,
                confirmed_receipts: Vec::new(),
                confirmed_runs: Vec::new(),
                confirmed_operations: Vec::new(),
                confirmed_token_usage: Vec::new(),
                token_usage_supported: true,
                token_backfill: if backfill.is_some() {
                    super::token_usage::backfill::pending(&self.db, &profile.runner_id)?
                } else {
                    None
                },
                inputs: coordination::pending_inputs_for(
                    &snapshot,
                    &profile.runner_id,
                    task,
                    request.protocol,
                    profile.shared_reviews,
                    profile.codebase_review_comments,
                    profile.cq_watches,
                    profile.review_watches,
                    profile.timer_waits,
                    cutoff,
                )?,
                controls,
                drain_to: super::handoff::drain_target(&snapshot, &profile.runner_id)?,
                uploads: super::artifacts::pending(
                    &snapshot,
                    &profile.runner_id,
                    request.repair_host_artifacts,
                    task,
                )?,
            }));
        }

        let comment_baselines = if let Some(program) = codebase_cli {
            self.preflight_comment_baselines(&request, program)?
        } else {
            std::collections::BTreeMap::new()
        };
        let operation = if task.is_some() {
            "runner_full"
        } else {
            "runner_incremental"
        };
        let (tx, timing) = super::timing::begin(&mut self.db, operation)?;
        if refresh {
            tx.execute(
                "INSERT INTO runners (id, host_id, profile, last_seen, protocol)
                 VALUES (?1, ?2, ?3, unixepoch(), ?4) ON CONFLICT(id) DO UPDATE SET
                   profile = excluded.profile, last_seen = excluded.last_seen, protocol = excluded.protocol",
                params![profile.runner_id, profile.host_id, profile_json, request.protocol],
            )?;
        }
        if refresh {
            if backfill.is_some() {
                tx.execute(
                    "INSERT INTO token_backfill_readers VALUES (?1) ON CONFLICT DO NOTHING",
                    [&profile.runner_id],
                )?;
            } else {
                tx.execute(
                    "DELETE FROM token_backfill_readers WHERE runner_id = ?1",
                    [&profile.runner_id],
                )?;
            }
        }
        let mut confirmed_receipts = Vec::new();
        for receipt in request.receipts {
            let recorded = tx.query_row(
                "SELECT state, task_id, decision FROM runner_assignments WHERE id = ?1 AND runner_id = ?2",
                params![receipt.assignment_id, profile.runner_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, Option<String>>(2)?)),
            ).optional()?;
            let Some((state, task, recorded_decision)) = recorded else {
                return Ok(None);
            };
            let decision = serde_json::to_string(&receipt.decision)?;
            if state == "issued" {
                let (state, status) = match receipt.decision {
                    ClaimDecision::Accepted => {
                        let waiting = tx.query_row(
                            "SELECT coalesce(json_extract(contract, '$.handoff.phase') IN ('waiting','waiting_external'), 0)
                             FROM runner_assignments WHERE id = ?1", [&receipt.assignment_id], |row| row.get::<_, bool>(0))?;
                        ("accepted", if waiting { "waiting" } else { "accepted" })
                    }
                    ClaimDecision::Rejected { .. } => {
                        let cancelled = tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM task_controls WHERE assignment_id = ?1 AND state = 'pending'
                                  AND json_extract(action, '$.kind') = 'stop')",
                            [&receipt.assignment_id], |row| row.get::<_, bool>(0))?;
                        (
                            "rejected",
                            if cancelled {
                                "cancelled"
                            } else {
                                "awaiting_assignment"
                            },
                        )
                    }
                };
                tx.execute(
                    "UPDATE runner_assignments SET state = ?2, decision = ?3 WHERE id = ?1",
                    params![receipt.assignment_id, state, decision],
                )?;
                ensure!(tx.execute(
                    "UPDATE tasks SET status = ?2,
                            current_assignment = CASE WHEN ?2 IN ('accepted','waiting') THEN current_assignment END
                     WHERE id = ?1 AND current_assignment = ?3",
                    params![task, status, receipt.assignment_id],
                )? == 1, "delivered assignment changed before receipt");
                if state == "accepted" {
                    super::issue_chat::record_takeover(&tx, &receipt.assignment_id)?;
                    // Older Servers could create the Task without attaching
                    // its backlog. Keep that pending intake recoverable.
                    super::feishu_groups::deliver_unassigned(&tx, &task)?;
                    super::implementation_usage::record_claim(&tx, &task, &receipt.assignment_id)?;
                    super::implementation_usage::record_additional_claim(
                        &tx,
                        &task,
                        &receipt.assignment_id,
                    )?;
                    super::codebase_comments::reattach_stopped(&tx, &task)?;
                } else if status == "cancelled" {
                    super::control::settle_proven_stops(
                        &tx,
                        &profile.runner_id,
                        &receipt.assignment_id,
                    )?;
                }
            } else if recorded_decision.as_deref() != Some(&decision) {
                return Ok(None);
            }
            confirmed_receipts.push(receipt.assignment_id);
        }
        let mut confirmed_runs = Vec::new();
        let mut observations = Vec::new();
        let mut run_effects = run::ReceiptEffects::default();
        for observation in request.runs {
            if !run::apply_receipt(&tx, &profile.runner_id, &observation, &mut run_effects)? {
                return Ok(None);
            }
            confirmed_runs.push(observation.event_id.clone());
            observations.push(observation);
        }
        let mut confirmed_operations = Vec::new();
        let mut applied_attention_withdrawals = Vec::new();
        for record in request.records {
            match record {
                RunnerRecord::Run(observation) => {
                    if !run::apply_receipt(&tx, &profile.runner_id, &observation, &mut run_effects)?
                    {
                        return Ok(None);
                    }
                    confirmed_runs.push(observation.event_id.clone());
                    observations.push(observation);
                }
                RunnerRecord::Handoff(proof) => {
                    use super::handoff::ProofReceipt;
                    match super::handoff::apply(&tx, &profile.runner_id, &proof)? {
                        ProofReceipt::Accepted => confirmed_operations.push(proof.id),
                        ProofReceipt::AwaitingOriginals => {}
                        ProofReceipt::Rejected => return Ok(None),
                    }
                }
                RunnerRecord::IssueSteered(ack) => {
                    if !coordination::confirm_issue_steer(&tx, &profile.runner_id, &ack)? {
                        return Ok(None);
                    }
                    confirmed_operations.push(ack.event_id);
                }
                RunnerRecord::Control(ack) => {
                    if !super::control::acknowledge(&tx, &profile.runner_id, &ack)? {
                        return Ok(None);
                    }
                    confirmed_operations.push(if ack.event_id.is_empty() {
                        ack.id
                    } else {
                        ack.event_id
                    });
                }
                RunnerRecord::Operation(operation) => {
                    if !coordination::apply(&tx, profile, &operation, &comment_baselines)? {
                        return Ok(None);
                    }
                    if matches!(
                        operation.action,
                        protocol::WorkAction::WithdrawAttention { .. }
                    ) && super::attention::withdrawal_applied(&tx, &operation.operation_id)?
                    {
                        applied_attention_withdrawals.push(operation.operation_id.clone());
                    }
                    confirmed_operations.push(operation.operation_id);
                }
            }
        }
        let confirmed_commentary =
            super::run_commentary::apply(&tx, &profile.runner_id, task, &request.commentary)?;
        let confirmed_preparations =
            super::preparation::apply(&tx, &profile.runner_id, &request.workspace_preparations)?;
        let confirmed_token_usage = super::token_usage::apply_batch(
            &tx,
            &profile.runner_id,
            &observations,
            &request.token_usage,
        )?;
        for run in run_effects.newly_stopped {
            super::token_usage::backfill::queue_stopped(&tx, &run)?;
        }

        let token_backfill = if let Some(feature) = backfill {
            if let Some(page) = &feature.page {
                super::token_usage::backfill::receive(&tx, &profile.runner_id, page)?;
            }
            super::token_usage::backfill::pending(&tx, &profile.runner_id)?
        } else {
            None
        };

        let mut confirmed_reclaims = Vec::new();
        for receipt in request.reclaim_receipts {
            if !super::reclaim::accept(&tx, &profile.runner_id, &receipt)? {
                return Ok(None);
            }
            confirmed_reclaims.push(receipt.id);
        }
        let workspace_reclaims = if task.is_none() {
            super::reclaim::pending(&tx, &profile.runner_id)?
        } else {
            Vec::new()
        };
        let catalogue = (task.is_none() || profile.dynamic_categories)
            .then(|| categories::read(&tx))
            .transpose()?;
        let mut assignments = if task.is_none() {
            assignments_to_send(
                &tx,
                &profile.runner_id,
                true,
                request.protocol,
                profile.shared_reviews,
                profile.direct_issue_owners,
                profile.dynamic_categories,
                profile.repo_guidance,
                profile.task_model_requirements,
            )?
        } else {
            Vec::new()
        };
        if let Some(catalogue) = &catalogue {
            // Retransmit issued contracts unchanged. Only an unissued reservation
            // can be revoked when the refreshed directory/config cannot serve it.
            let mut deliverable = Vec::with_capacity(assignments.len());
            for assignment in assignments {
                let agent = &assignment.placement.agent;
                let top_level = assignment.parent_issue_id.is_none();
                let valid =
                    protocol::admitted_agent_category(catalogue, &agent.category, Some(top_level))
                        .is_ok_and(|category| {
                            profile.supports_category(category, top_level)
                                && (!assignment.work.requirements.requested()
                                    || profile.task_model_requirements)
                                && assignment.work.requirements.matches(agent)
                                && Some(category.role) == assignment.role()
                                && assignment
                                    .work
                                    .repo_ids
                                    .iter()
                                    .all(|id| profile.repos.contains(id))
                                && (profile.dynamic_categories || profile.agents.contains(agent))
                        });
                if valid
                    || !revoke_reserved(
                        &tx,
                        &assignment.placement.assignment_id,
                        &assignment.task_id,
                    )?
                {
                    deliverable.push(assignment);
                }
            }
            assignments = deliverable;
        }
        for assignment in &assignments {
            let id = &assignment.placement.assignment_id;
            if tx.execute(
                "UPDATE runner_assignments SET state = 'issued' WHERE id = ?1 AND state = 'reserved'",
                [id],
            )? == 1 {
                tx.execute(
                    "UPDATE tasks SET status = 'awaiting_receipt' WHERE current_assignment = ?1",
                    [id],
                )?;
            }
        }
        let inputs = coordination::pending_inputs_for(
            &tx,
            &profile.runner_id,
            task,
            request.protocol,
            profile.shared_reviews,
            profile.codebase_review_comments,
            profile.cq_watches,
            profile.review_watches,
            profile.timer_waits,
            coordination::input_cutoff(&tx)?,
        )?;
        let uploads = super::artifacts::pending(
            &tx,
            &profile.runner_id,
            request.repair_host_artifacts,
            task,
        )?;
        let controls = super::control::pending(&tx, &profile.runner_id, task, &assignments)?;
        let drain_to = super::handoff::drain_target(&tx, &profile.runner_id)?;
        if let Some(slots) = drain_slots.filter(|_| release_slots) {
            super::handoff::note_drain_slots(&tx, &profile.runner_id, slots)?;
        }
        // Only a Runner-wide exchange can settle its retirement. If a Runner
        // last talked to a legacy Server it may still report drain with usage.
        let drain_acknowledged = if task.is_none() && request.drained {
            if request.token_usage.is_empty()
                && super::retention::can_drain(&tx, &profile.runner_id)?
            {
                super::handoff::note_drained(&tx, &profile.runner_id)?;
                Some(super::handoff::drain_acknowledged(&tx, &profile.runner_id)?)
            } else {
                Some(false)
            }
        } else {
            None
        };
        let repo_guidance_delta = super::repo_guidance::delta(&tx, &request.repo_guidance_cursors)?;
        let synced_capabilities = profile
            .dynamic_categories
            .then(|| categories::capabilities(&tx))
            .transpose()?;
        let execution_slot_limit = super::handoff::execution_slot_limit(&tx, profile)?;
        super::board::refresh(&tx)?;
        super::timing::commit(tx, timing)?;
        if run_effects.reopened_issue {
            crate::feishu::wake_issue_group_history();
        }
        if !confirmed_runs.is_empty()
            || !confirmed_operations.is_empty()
            || !confirmed_commentary.is_empty()
            || !confirmed_preparations.is_empty()
        {
            crate::feishu::wake_issue_groups();
        }
        Ok(Some(RunnerSyncReply {
            repo_guidance_delta,
            run_commentary: true,
            confirmed_commentary,
            workspace_preparation: true,
            confirmed_preparations,
            issue_schedules: true,
            issue_reassignment: true,
            execution_slot_limit,
            drain_acknowledged,
            proposal_approval: true,
            stage_attention: true,
            issue_rename: true,
            attention_withdrawal: true,
            applied_attention_withdrawals,
            issue_feishu_group,
            review_group_replies: true,
            independent_group_posts: true,
            task_model_requirements: true,
            recursive_issue_trees: true,
            inline_investigations: true,
            github_attempts: profile.github_attempts,
            cq_watches: profile.cq_watches,
            review_watches: profile.review_watches,
            timer_waits: profile.timer_waits,
            additional_work_delegation: true,
            agent_capabilities: synced_capabilities,
            agent_categories: catalogue.filter(|_| profile.dynamic_categories),
            workspace_reclaims,
            confirmed_reclaims,
            assignments,
            confirmed_receipts,
            confirmed_runs,
            confirmed_operations,
            confirmed_token_usage,
            token_usage_supported: true,
            token_backfill,
            inputs,
            controls,
            drain_to,
            uploads,
        }))
    }
}

fn expire(db: &Connection) -> Result<()> {
    let mut statement = db.prepare(
        "UPDATE runner_assignments SET state = 'revoked' WHERE id IN (
            SELECT id FROM runner_assignments
            WHERE state = 'reserved' AND expires_at <= unixepoch() ORDER BY expires_at LIMIT ?1
         ) RETURNING task_id, id",
    )?;
    let expired = statement
        .query_map([PAGE_SIZE], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (task, id) in expired {
        db.execute(
            "UPDATE tasks SET current_assignment = NULL, status = 'awaiting_assignment'
             WHERE id = ?1 AND current_assignment = ?2",
            params![task, id],
        )?;
    }
    Ok(())
}

fn revoke_reserved(db: &Connection, assignment: &str, task: &str) -> Result<bool> {
    let changed = db.execute(
        "UPDATE runner_assignments SET state = 'revoked' WHERE id = ?1 AND state = 'reserved'",
        [assignment],
    )? != 0;
    if changed {
        db.execute(
            "UPDATE tasks SET current_assignment = NULL, status = 'awaiting_assignment'
             WHERE id = ?1 AND current_assignment = ?2",
            params![task, assignment],
        )?;
    }
    Ok(changed)
}

fn assignments_to_send(
    db: &Connection,
    runner: &str,
    include_reserved: bool,
    version: u32,
    shared_reviews: bool,
    direct_issue_owners: bool,
    dynamic_categories: bool,
    repo_guidance: bool,
    task_model_requirements: bool,
) -> Result<Vec<TaskAssignment>> {
    let mut statement = db.prepare(
        "SELECT contract FROM runner_assignments WHERE runner_id = ?1 AND
         (state = 'issued' OR (?2 AND state = 'reserved' AND expires_at > unixepoch()))
         AND (?4 >= 2 OR (json_extract(contract, '$.placement.agent.category') != 'review'
                              AND coalesce(json_extract(contract, '$.agent_role'), '') != 'review'))
         AND (?8 OR json_extract(contract,'$.repo_guidance_version') IS NULL)
         AND (?9 OR (json_extract(contract, '$.work.model') IS NULL AND json_extract(contract, '$.work.reasoning_effort') IS NULL))
         AND (?7 OR json_extract(contract, '$.placement.agent.category') IN
                    ('issue-router', 'implementation', 'implementation-economy', 'investigation', 'review'))
         AND (?5 OR json_extract(contract, '$.review.author_workspace') IS NULL)
         AND (?6 OR json_extract(contract, '$.parent_issue_id') IS NOT NULL
                 OR json_extract(contract, '$.workspace_key') IS NULL
                 OR json_extract(contract, '$.placement.agent.category') = 'issue-router'
                 OR json_extract(contract, '$.agent_role') = 'coordinator')
         ORDER BY rowid LIMIT ?3",
    )?;
    statement
        .query_map(
            params![
                runner,
                include_reserved,
                PAGE_SIZE,
                version,
                shared_reviews,
                direct_issue_owners,
                dynamic_categories,
                repo_guidance,
                task_model_requirements,
            ],
            |row| row.get::<_, String>(0),
        )?
        .map(|contract| Ok(serde_json::from_str(&contract?)?))
        .collect()
}

#[cfg(test)]
mod scheduling_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{ClaimReceipt, IssueMessageKind};
    use serde_json::json;
    use std::path::Path;

    #[test]
    fn takeover_is_atomic_with_accepted_receipt_and_replay_is_idempotent() -> Result<()> {
        let mut store = Store::test_fixture(Path::new(":memory:"))?;
        store.db.execute_batch(
            r#"INSERT INTO chat_messages (seq,id,chat_id,text) VALUES (1,'source','main','Request');
               INSERT INTO issues (id,source_seq,title,objective) VALUES ('issue',1,'Test issue','Test objective');
               INSERT INTO tasks (id,issue_id,category,status,repo_ids,required_capabilities)
                 VALUES ('task','issue','issue-router','assigned','[]','[]');
               INSERT INTO runners (id,host_id,profile,last_seen) VALUES ('runner','host','{}',0);
               INSERT INTO runner_assignments (id,task_id,runner_id,contract,state,expires_at)
                 VALUES ('assignment','task','runner',
                   '{"placement":{"agent":{"id":"frozen-agent","category":"issue-router"}}}', 'reserved', unixepoch()+60);
               UPDATE tasks SET current_assignment='assignment' WHERE id='task';"#,
        )?;
        super::super::issue_chat::dispatch(
            &store.db,
            "dispatch",
            "issue",
            "router",
            "Test objective",
            Some("source"),
            None,
        )?;
        let request = |ids: &[&str]| RunnerSync {
            repo_guidance_cursors: Default::default(),
            repair_host_artifacts: false,
            drain_active_slots: None,
            protocol: protocol::RUNNER_PROTOCOL,
            profile: RunnerProfile {
                runner_id: "runner".into(),
                host_id: "host".into(),
                repos: vec![],
                agents: vec![],
                slot_limit: 1,
                running_slots: 0,
                available_for_assignment: 0,
                inspect_url: None,
                workspace_root: None,
                standby: false,
                shared_reviews: false,
                handoff_slots: false,
                codebase_review_comments: false,
                direct_issue_owners: false,
                github_attempts: false,
                cq_watches: false,
                review_watches: false,
                timer_waits: false,
                dynamic_categories: false,
                task_model_requirements: false,
                task_workspace_continuation: false,
                recursive_issue_trees: false,
                terminal_usage: false,
                repo_guidance: false,
            },
            drained: false,
            reclaim_receipts: vec![],
            receipts: ids
                .iter()
                .map(|id| ClaimReceipt {
                    assignment_id: (*id).into(),
                    decision: ClaimDecision::Accepted,
                })
                .collect(),
            runs: vec![],
            records: vec![],
            token_usage: vec![],
            commentary: vec![],
            workspace_preparations: vec![],
            token_backfill: None,
        };
        let kinds = |store: &Store| -> Result<Vec<IssueMessageKind>> {
            Ok(store
                .issue_messages("issue", i64::MAX)?
                .unwrap()
                .messages
                .into_iter()
                .map(|row| row.kind)
                .collect())
        };
        assert_eq!(kinds(&store)?, [IssueMessageKind::Dispatch]);
        assert!(
            store
                .sync_runner(request(&["assignment"]), Some("task"), None)?
                .is_none()
        );
        store
            .db
            .execute("UPDATE runner_assignments SET state='issued'", [])?;
        assert_eq!(kinds(&store)?, [IssueMessageKind::Dispatch]);

        // A later invalid receipt aborts the batch, including the first acceptance and event.
        assert!(
            store
                .sync_runner(request(&["assignment", "unknown"]), Some("task"), None)?
                .is_none()
        );
        assert_eq!(kinds(&store)?, [IssueMessageKind::Dispatch]);
        let state: String = store.db.query_row(
            "SELECT state FROM runner_assignments WHERE id = 'assignment'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(state, "issued");
        let claim = store
            .sync_runner(request(&["assignment"]), None, None)?
            .unwrap();
        assert_eq!(claim.confirmed_receipts, ["assignment"]);
        assert_eq!(
            kinds(&store)?,
            [IssueMessageKind::Dispatch, IssueMessageKind::Takeover]
        );
        let page = store.issue_messages("issue", i64::MAX)?.unwrap();
        assert_eq!(page.messages[1].author, "frozen-agent");
        assert!(page.messages[1].created_at.is_some());
        let replay = store
            .sync_runner(request(&["assignment", "assignment"]), Some("task"), None)?
            .unwrap();
        assert_eq!(replay.confirmed_receipts, ["assignment", "assignment"]);
        assert_eq!(
            store.issue_messages("issue", i64::MAX)?.unwrap().messages,
            page.messages
        );
        assert!(super::super::issue_chat::record_takeover(&store.db, "assignment").is_err());
        Ok(())
    }

    #[test]
    fn review_delivery_respects_v1_and_the_v2_capability() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE runner_assignments (runner_id TEXT, contract TEXT, state TEXT, expires_at INTEGER)")?;
        for (task, category, review) in [
            ("work", "implementation", serde_json::Value::Null),
            (
                "legacy",
                "review",
                json!({"request_id":"legacy-op", "author_issue_id":"work", "author_task_id":"work", "candidate":"old", "scope":"scope"}),
            ),
            (
                "shared",
                "review",
                json!({"request_id":"shared-op", "author_issue_id":"work", "author_task_id":"work", "candidate":"new", "scope":"scope", "author_workspace":"tasks/work"}),
            ),
        ] {
            let contract = json!({
                "placement": {"runner_id":"runner", "host_id":"host", "assignment_id":task,
                    "agent":{"id":"agent", "category":category, "revision":"revision"}},
                "task_id":task, "issue_id":task, "source_message_id":"message", "chat_id":"main",
                "work":{"title":"title", "objective":"objective"}, "review":review,
            });
            db.execute(
                "INSERT INTO runner_assignments VALUES ('runner', ?1, 'issued', 0)",
                [contract.to_string()],
            )?;
        }
        let ids = |protocol, shared| -> Result<Vec<String>> {
            Ok(assignments_to_send(
                &db, "runner", true, protocol, shared, false, false, false, false,
            )?
            .into_iter()
            .map(|task| task.task_id)
            .collect())
        };
        assert_eq!(ids(1, false)?, ["work"]);
        assert_eq!(ids(2, false)?, ["work", "legacy"]);
        assert_eq!(ids(2, true)?, ["work", "legacy", "shared"]);
        Ok(())
    }
}
