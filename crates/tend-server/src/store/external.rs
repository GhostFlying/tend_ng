use super::{Store, coordination};
use anyhow::Result;
use protocol::{
    ExternalCondition, ExternalFact, ExternalKind, GitHubPull, IssueInput, IssueInputCause,
    PullFacts, WatchMode,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};

struct Watch {
    id: String,
    task: String,
    condition: ExternalCondition,
    mode: WatchMode,
}

// PR readability gates mutable observations. A confirmed workflow attempt
// terminal stays valid for its exact identity even while the PR read fails.
pub(super) const REPLAYABLE: &str = "(p.observation_error IS NULL OR
    (f.fact->>'run_attempt'=?3 AND f.fact->>'state' IN ('success','failure','cancelled','skipped')))";

pub fn register(
    db: &Connection,
    id: &str,
    issue: &str,
    task: &str,
    condition: &ExternalCondition,
    mode: WatchMode,
) -> Result<()> {
    let mut normalized = condition.clone();
    anyhow::ensure!(
        normalized.normalize_owner() && &normalized == condition,
        "invalid external watch"
    );
    let pull = protocol::PullRef::parse(&condition.url).expect("normalized URL");
    super::pull::ensure_observed(db, &pull)?;
    let mode_name = match mode {
        WatchMode::Optional => "optional",
        WatchMode::Required => "required",
        WatchMode::Wait => "wait",
    };
    db.execute(
        "INSERT INTO external_watches (id, issue_id, task_id, url, condition, mode) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, issue, task, condition.url, serde_json::to_string(condition)?, mode_name],
    )?;
    if condition.event == ExternalKind::Cq {
        return super::cq::register(db, condition);
    }
    let watch = Watch {
        id: id.to_owned(),
        task: task.to_owned(),
        condition: condition.clone(),
        mode,
    };
    if condition.event == ExternalKind::Review {
        return request_poll(db, &condition.url);
    }
    let mut statement = db.prepare(&format!(
        "SELECT f.id, f.fact, f.error FROM external_latest l JOIN external_facts f ON f.id = l.fact_id
         JOIN pulls p ON p.url = l.url AND l.url = ?1
         WHERE f.error IS NOT NULL OR ({REPLAYABLE}
           AND (?2 IS NOT NULL OR json_extract(f.fact, '$.head_sha') = json_extract(p.facts, '$.head_sha')))
         ORDER BY f.rowid DESC",
    ))?;
    for saved in statement.query_map(
        params![condition.url, condition.head_sha, condition.run_attempt],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        },
    )? {
        let (fact_id, data, error) = saved?;
        let fact: ExternalFact = serde_json::from_str(&data)?;
        // Mutable state and PR conflicts must be observed for this registration.
        if mode == WatchMode::Wait
            && (condition.requires_fresh_wait() || fact.state == "conflicting" || error.is_some())
        {
            continue;
        }
        if matches(&watch, &fact, error.as_deref(), false) {
            queue(db, &watch, &fact_id)?;
            if mode == WatchMode::Wait {
                return Ok(());
            }
        }
    }
    request_poll(db, &condition.url)
}

fn request_poll(db: &Connection, url: &str) -> Result<()> {
    // A watch on an older head or on a completed PR can still require an observation.
    db.execute(
        "UPDATE pulls SET due_at = unixepoch() WHERE url = ?1
         AND (due_at IS NULL OR due_at > unixepoch())",
        [url],
    )?;
    Ok(())
}

pub fn clear_waits(db: &Connection, task: &str) -> Result<()> {
    super::timer::withdraw(db, task)?;
    db.execute(
        "UPDATE external_watches SET state = 'withdrawn'
         WHERE task_id = ?1 AND mode = 'wait' AND state IN ('active','matched')",
        [task],
    )?;
    Ok(())
}

fn matches(watch: &Watch, fact: &ExternalFact, error: Option<&str>, pinned_only: bool) -> bool {
    if error.is_some() {
        watch.mode == WatchMode::Wait
            && watch.condition.event != ExternalKind::Review
            && (fact.run_attempt.is_none()
                || watch.condition.run_attempt == fact.run_attempt
                    && watch.condition.run_id == fact.run_id
                    && watch.condition.head_sha == fact.head_sha)
    } else if fact.event == ExternalKind::Pull && fact.state == "conflicting" {
        watch.mode == WatchMode::Wait
            && watch.condition.event == ExternalKind::Ci
            && watch
                .condition
                .head_sha
                .as_ref()
                .is_none_or(|sha| Some(sha) == fact.head_sha.as_ref())
    } else {
        (!pinned_only || watch.condition.head_sha.is_some()) && watch.condition.matches(fact)
    }
}

fn queue(db: &Connection, watch: &Watch, fact: &str) -> Result<()> {
    queue_delivery(db, &watch.id, &watch.task, fact, 300)?;
    if watch.mode == WatchMode::Wait {
        db.execute(
            "UPDATE external_watches SET state = 'matched' WHERE id = ?1",
            [&watch.id],
        )?;
    }
    Ok(())
}

pub(super) fn queue_delivery(
    db: &Connection,
    watch: &str,
    task: &str,
    fact: &str,
    delay: i64,
) -> Result<()> {
    let due = db.query_row("SELECT unixepoch()+?1", [delay], |r| r.get(0))?;
    queue_delivery_at(db, watch, task, fact, &protocol::new_id(), due)
}

pub(super) fn queue_delivery_at(
    db: &Connection,
    watch: &str,
    task: &str,
    fact: &str,
    delivery: &str,
    due: i64,
) -> Result<()> {
    if db.execute(
        "INSERT INTO external_deliveries(id, watch_id, fact_id) VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING",
        params![delivery, watch, fact],
    )? == 0 {
        return Ok(());
    }
    coordination::record_intake(db, delivery)?;
    db.execute(
        "INSERT INTO external_batches(task_id, due_at) VALUES (?1, ?2)
         ON CONFLICT(task_id) DO UPDATE SET due_at=excluded.due_at WHERE excluded.due_at < due_at",
        params![task, due],
    )?;
    Ok(())
}

pub(super) fn queue_required(
    db: &Connection,
    route: &str,
    fact: &str,
    url: &str,
    issue: &str,
    origin: &str,
    task: &str,
) -> Result<()> {
    db.execute(
        "INSERT INTO external_watches(id, issue_id, task_id, url, condition, mode, state, route_id, origin_issue)
         SELECT ?2, ?3, ?4, ?5, condition, 'required', 'routed', id, ?6 FROM external_routes WHERE id = ?1
         ON CONFLICT DO NOTHING",
        params![route, protocol::new_id(), issue, task, url, origin],
    )?;
    let watch: String = db.query_row(
        "SELECT id FROM external_watches WHERE route_id = ?1 AND task_id = ?2",
        params![route, task],
        |row| row.get(0),
    )?;
    queue_delivery(db, &watch, task, fact, 300)
}

pub fn observe(
    db: &Connection,
    pull: &GitHubPull,
    facts: Result<&PullFacts, &'static str>,
    checks: &[ExternalFact],
    watch_frontier: i64,
) -> Result<()> {
    let url = pull.url();
    let summary = match facts {
        Ok(facts) => facts,
        Err(error) if matches!(error, "not_accessible" | "github_cli_unavailable") => {
            return save_fact(
                db,
                "unavailable",
                &ExternalFact {
                    url,
                    event: ExternalKind::Pull,
                    state: "unavailable".to_owned(),
                    run_attempt: None,
                    approved_by: Vec::new(),
                    review_passed: None,
                    cq_node: None,
                    head_sha: None,
                    check: None,
                    run_id: None,
                },
                Some(error),
                false,
                watch_frontier,
            );
        }
        Err(_) => return Ok(()),
    };
    db.execute(
        "DELETE FROM external_latest WHERE url = ?1 AND stream = 'unavailable'",
        [&url],
    )?;
    let mut fact = ExternalFact {
        url,
        event: ExternalKind::Pull,
        state: summary.state.clone(),
        run_attempt: None,
        approved_by: Vec::new(),
        review_passed: None,
        cq_node: None,
        head_sha: Some(summary.head_sha.clone()),
        check: None,
        run_id: None,
    };
    save_fact(db, "pull", &fact, None, false, watch_frontier)?;
    if summary.state == "open" && summary.mergeable == Some(false) {
        fact.state = "conflicting".into();
        save_fact(db, "mergeability", &fact, None, false, watch_frontier)?;
    } else {
        db.execute(
            "DELETE FROM external_latest WHERE url=?1 AND stream='mergeability'",
            [&fact.url],
        )?;
    }
    let current_ci_stream = format!("ci:{}", summary.head_sha);
    if let Some(ci) = &summary.ci {
        fact.event = ExternalKind::Ci;
        fact.state.clone_from(ci);
        save_fact(db, &current_ci_stream, &fact, None, false, watch_frontier)?;
    } else {
        db.execute(
            "DELETE FROM external_latest WHERE url = ?1 AND stream = ?2",
            params![fact.url, current_ci_stream],
        )?;
    }
    for check in checks {
        let pinned_only = check.head_sha.as_deref() != Some(&summary.head_sha);
        if let (Some(sha), Some(run), Some(attempt)) =
            (&check.head_sha, &check.run_id, check.run_attempt)
        {
            let stream = format!("workflow:{sha}:{run}:{attempt}");
            observe_workflow_attempt(db, &stream, check, pinned_only, watch_frontier)?;
        } else {
            let stream = match (&check.head_sha, &check.check) {
                (Some(sha), None) => format!("ci:{sha}"),
                _ => serde_json::to_string(&(&check.head_sha, &check.check, &check.run_id))?,
            };
            save_fact(db, &stream, check, None, pinned_only, watch_frontier)?;
        }
    }
    Ok(())
}

/// Once this immutable attempt completes, its original fact ID stays current.
fn observe_workflow_attempt(
    db: &Connection,
    workflow: &str,
    fact: &ExternalFact,
    pinned_only: bool,
    watch_frontier: i64,
) -> Result<()> {
    if db.query_row("SELECT EXISTS(SELECT 1 FROM external_latest l JOIN external_facts f ON f.id=l.fact_id
        WHERE l.url=?1 AND l.stream=?2 AND f.error IS NULL AND f.fact->>'state' IN ('success','failure','cancelled','skipped'))",
        params![fact.url,workflow], |r| r.get::<_,bool>(0))? {
        return Ok(());
    }
    if fact.has_terminal_conclusion() {
        // This result remains valid for its exact identity, including waits
        // registered after the poll began and before this transaction.
        return save_fact(db, workflow, fact, None, pinned_only, i64::MAX);
    }
    let error = match fact.state.as_str() {
        "pr_association_unknown" => "pr_association_unknown",
        "unavailable" => "not_accessible",
        _ => return save_fact(db, workflow, fact, None, pinned_only, watch_frontier),
    };
    // A read error invalidates the previous pending snapshot. Keep each
    // diagnostic under its own identity across retries and intervening reads.
    db.execute(
        "DELETE FROM external_latest WHERE url=?1 AND stream=?2",
        params![fact.url, workflow],
    )?;
    save_fact(
        db,
        &format!("{workflow}:{error}"),
        fact,
        Some(error),
        pinned_only,
        watch_frontier,
    )
}

fn save_fact(
    db: &Connection,
    stream: &str,
    fact: &ExternalFact,
    error: Option<&str>,
    pinned_only: bool,
    watch_frontier: i64,
) -> Result<()> {
    save_observed_fact(db, stream, fact, error, pinned_only, watch_frontier).map(|_| ())
}

pub(super) fn save_review_fact(
    db: &Connection,
    stream: &str,
    fact: &ExternalFact,
    watch_frontier: i64,
) -> Result<String> {
    save_observed_fact(db, stream, fact, None, false, watch_frontier)
}

fn save_observed_fact(
    db: &Connection,
    stream: &str,
    fact: &ExternalFact,
    error: Option<&str>,
    pinned_only: bool,
    watch_frontier: i64,
) -> Result<String> {
    let data = serde_json::to_string(fact)?;
    let previous: Option<String> = db
        .query_row(
            "SELECT f.id FROM external_latest l JOIN external_facts f ON f.id=l.fact_id
         WHERE l.url=?1 AND l.stream=?2 AND f.fact=?3 AND f.error IS ?4",
            params![fact.url, stream, data, error],
            |row| row.get(0),
        )
        .optional()?;
    let changed = previous.is_none();
    let id = if let Some(id) = previous {
        id
    } else {
        let id = protocol::new_id();
        db.execute(
            "INSERT INTO external_facts (id, url, fact, error) VALUES (?1, ?2, ?3, ?4)",
            params![id, fact.url, data, error],
        )?;
        db.execute(
            "INSERT INTO external_latest(url, stream, fact_id) VALUES (?1, ?2, ?3)
             ON CONFLICT(url, stream) DO UPDATE SET fact_id = excluded.fact_id",
            params![fact.url, stream, id],
        )?;
        id
    };
    let mut statement = db.prepare(
        "SELECT id, task_id, condition, mode FROM external_watches
        WHERE url=?1 AND state='active'
          AND ((mode!='wait' AND NOT ?4) OR rowid<=?2)
          AND (?3 OR mode='wait' OR ?4)",
    )?;
    let review = fact.event == ExternalKind::Review;
    let rows = statement.query_map(params![fact.url, watch_frontier, changed, review], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;
    let rows = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    let mut wait_recheck = None;
    for (watch_id, task, condition, mode) in rows {
        let watch = Watch {
            id: watch_id,
            task,
            condition: serde_json::from_str(&condition)?,
            mode: watch_mode(&mode),
        };
        if matches(&watch, fact, error, pinned_only) {
            if error == Some("pr_association_unknown") {
                queue_delivery(db, &watch.id, &watch.task, &id, 300)?;
            } else if review
                && watch.mode == WatchMode::Wait
                && review_already_delivered(db, &watch.task, &id)?
            {
                // A later explicit wait can ask for fresh confirmation of a
                // gate it already received. Keep the subscription stream's ID.
                if wait_recheck.is_none() {
                    let rechecked = protocol::new_id();
                    db.execute(
                        "INSERT INTO external_facts(id,url,fact) VALUES(?1,?2,?3)",
                        params![rechecked, fact.url, data],
                    )?;
                    wait_recheck = Some(rechecked);
                }
                queue(db, &watch, wait_recheck.as_ref().unwrap())?;
            } else {
                queue(db, &watch, &id)?;
            }
        }
    }
    if changed && error.is_none() && !review {
        super::external_routing::observe(db, &id, fact, pinned_only)?;
    }
    Ok(id)
}

fn watch_mode(mode: &str) -> WatchMode {
    match mode {
        "optional" => WatchMode::Optional,
        "required" => WatchMode::Required,
        _ => WatchMode::Wait,
    }
}

#[cfg(test)]
mod github_tests;

#[cfg(test)]
mod ordering_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn explicit_barrier_keeps_external_and_child_acceptance_order() -> Result<()> {
        let store = Store::test_fixture(Path::new(":memory:"))?;
        let db = &store.db;
        db.execute_batch(
            "INSERT INTO chat_messages (id, chat_id, text) VALUES ('source', 'main', 'Fixture');
             INSERT INTO issues (id, source_seq, title, objective) VALUES ('issue', 1, 'Issue', '');
             INSERT INTO tasks (id, issue_id, category, status, repo_ids, required_capabilities)
                VALUES ('task', 'issue', 'fixture', 'waiting', '[]', '[]');
             INSERT INTO runners (id, host_id, profile, last_seen) VALUES ('runner', 'host', '{}', 0);
             INSERT INTO runner_assignments (id, task_id, runner_id, contract, state, expires_at)
                VALUES ('claim', 'task', 'runner', '{}', 'accepted', 0);
             UPDATE tasks SET current_assignment = 'claim' WHERE id = 'task';",
        )?;
        let url = "https://github.com/example/repo/pull/1";
        let condition = ExternalCondition {
            url: url.into(),
            event: ExternalKind::Pull,
            state: "open".into(),
            head_sha: None,
            check: None,
            run_id: None,
            run_attempt: None,
        };
        register(
            db,
            "watch",
            "issue",
            "task",
            &condition,
            WatchMode::Optional,
        )?;
        let observed = |head: &str| {
            save_fact(
                db,
                "pr",
                &ExternalFact {
                    url: url.into(),
                    event: ExternalKind::Pull,
                    state: "open".into(),
                    run_attempt: None,
                    approved_by: Vec::new(),
                    review_passed: None,
                    cq_node: None,
                    head_sha: Some(head.repeat(40)),
                    check: None,
                    run_id: None,
                },
                None,
                false,
                i64::MAX,
            )
        };
        let enqueue = |id: &str, cause| {
            coordination::enqueue(
                db,
                "task",
                IssueInput {
                    input_id: id.into(),
                    child_issue_id: "issue".into(),
                    child_task_id: "task".into(),
                    summary: id.into(),
                    cause,
                },
            )
        };
        observed("a")?;
        enqueue("child", IssueInputCause::IssueClosed)?;
        assert!(coordination::pending_inputs(db, "runner", None, 2, true, true)?.is_empty());
        enqueue(
            "barrier",
            IssueInputCause::TaskCancelled {
                control_id: "stop-note".into(),
            },
        )?;
        observed("b")?;
        let received = coordination::pending_inputs(db, "runner", None, 2, true, true)?;
        assert!(
            matches!(&received[0].input.cause, IssueInputCause::ExternalFact { fact, .. }
                         if fact.head_sha.as_deref() == Some(&"a".repeat(40)))
        );
        assert_eq!(
            received
                .iter()
                .skip(1)
                .map(|r| r.input.input_id.as_str())
                .collect::<Vec<_>>(),
            ["child", "barrier"]
        );
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM external_deliveries WHERE released_at IS NULL",
                [],
                |r| r.get::<_, u32>(0)
            )?,
            1
        );
        Ok(())
    }
}

// A barrier releases the exact already-received inputs on their original
// Task before the controlling operation can decide what should run.
pub(super) fn release_task_deliveries(
    db: &Connection,
    task: &str,
    force: bool,
    shared: Option<&super::codebase_comments::SharedWake>,
) -> Result<()> {
    let Some(due_at) = db
        .query_row(
            "SELECT due_at FROM external_batches WHERE task_id=?1",
            [task],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
    else {
        return Ok(());
    };
    let cohort = format!("external:{task}:{}", protocol::new_id());
    let deliveries = {
        let mut statement = db.prepare(
            "SELECT d.id, coalesce(w.route_id, w.id), w.issue_id, w.mode, w.state, f.id, f.fact, f.error,
                    t.status, w.origin_issue, m.chat_id
             FROM external_deliveries d JOIN external_watches w ON w.id = d.watch_id
             JOIN external_facts f ON f.id = d.fact_id JOIN tasks t ON t.id = w.task_id
             LEFT JOIN external_routes r ON r.id = w.route_id
             LEFT JOIN chat_messages m ON m.seq = r.message_seq
             WHERE w.task_id = ?1 AND d.released_at IS NULL
             ORDER BY CASE WHEN f.fact->>'event'='review' THEN min(d.rowid) OVER (PARTITION BY f.id)
                      ELSE d.rowid END,
                      CASE WHEN f.fact->>'event'='review' THEN
                           CASE w.mode WHEN 'wait' THEN 0 WHEN 'required' THEN 1 ELSE 2 END END,
                      d.rowid",
        )?;
        statement
            .query_map([task], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, Option<String>>(9)?,
                    row.get::<_, Option<String>>(10)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let recipient = BatchRecipient::load(db, task)?;
    for (id, watch_id, issue, mode, state, fact_id, raw, error, task_state, origin, chat) in
        deliveries
    {
        let watch_mode = watch_mode(&mode);
        let target = recipient.resolve(
            db,
            &issue,
            &task_state,
            &state,
            watch_mode,
            force,
            coordination::target_due_task,
        )?;
        if let Some(target) = target {
            let fact: ExternalFact = serde_json::from_str(&raw)?;
            if fact.event == ExternalKind::Review
                && (review_already_delivered(db, &target, &fact_id)?
                    || review_has_priority_candidate(
                        db, &recipient, &issue, &fact_id, &id, &mode, &target, force,
                    )?)
            {
                db.execute(
                    "UPDATE external_deliveries SET released_at=unixepoch() WHERE id=?1",
                    [&id],
                )?;
                continue;
            }
            let summary = if fact.event == ExternalKind::Review {
                super::pull_review::summary(&fact)
            } else if fact.event == ExternalKind::Cq {
                format!(
                    "CQ build {}: {}{} on {}",
                    fact.run_id.as_deref().unwrap_or(""),
                    fact.state,
                    fact.check
                        .as_ref()
                        .map(|name| format!(" ({name})"))
                        .unwrap_or_default(),
                    fact.url
                )
            } else if error.as_deref() == Some("pr_association_unknown") {
                format!(
                    "GitHub could not confirm the PR association for run {} attempt {} at {} on {}. The CI wait is still active.",
                    fact.run_id.as_deref().unwrap_or_default(),
                    fact.run_attempt.unwrap_or_default(),
                    fact.head_sha.as_deref().unwrap_or_default(),
                    fact.url
                )
            } else if let Some(error) = &error {
                format!("GitHub observation unavailable for {} ({error})", fact.url)
            } else if fact.state == "conflicting" {
                format!(
                    "GitHub confirmed a merge conflict on {} at {}",
                    fact.url,
                    fact.head_sha.as_deref().unwrap_or_default()
                )
            } else if let (Some(run), Some(attempt)) = (&fact.run_id, fact.run_attempt) {
                format!(
                    "GitHub Actions run {run} attempt {attempt} on {} is {}",
                    fact.url, fact.state
                )
            } else {
                format!("GitHub observed {} on {}", fact.state, fact.url)
            };
            coordination::enqueue_released_external(
                db,
                &target,
                IssueInput {
                    input_id: id.clone(),
                    child_issue_id: origin.unwrap_or(issue),
                    child_task_id: task.to_owned(),
                    summary,
                    cause: IssueInputCause::ExternalFact {
                        watch_id,
                        fact_id,
                        mode: watch_mode,
                        fact,
                        error,
                    },
                },
            )?;
            super::issue_deliveries::record_external_window(db, &id, &cohort, due_at)?;
            if let Some(shared) = shared
                && shared.task == target
            {
                db.execute(
                    "UPDATE issue_inputs SET wake_at=?2 WHERE id=?1 AND run_id IS NULL",
                    params![id, shared.at],
                )?;
            }
        } else if let Some(chat) = chat {
            super::external_routing::queue_router(
                db,
                &watch_id,
                &fact_id,
                &chat,
                origin.as_deref(),
                Some(0),
            )?;
        }
        db.execute(
            "UPDATE external_deliveries SET released_at = unixepoch() WHERE id = ?1",
            [&id],
        )?;
    }
    db.execute("DELETE FROM external_batches WHERE task_id = ?1", [task])?;
    Ok(())
}

struct BatchRecipient<'a> {
    task: &'a str,
    historical: bool,
    parked: bool,
    stopping: bool,
    stopped: bool,
}

impl<'a> BatchRecipient<'a> {
    fn load(db: &Connection, task: &'a str) -> Result<Self> {
        let historical = super::backlog::old_task(db, task)?;
        let parked = super::backlog::parked_task_scope(db, task)?;
        let current = !parked && !historical;
        Ok(Self {
            task,
            historical,
            parked,
            stopping: current && super::control::stop_on_current(db, task, "pending")?,
            stopped: current && super::control::stop_on_current(db, task, "stopped")?,
        })
    }

    fn resolve(
        &self,
        db: &Connection,
        issue: &str,
        task_state: &str,
        watch_state: &str,
        mode: WatchMode,
        force: bool,
        due_task: fn(&Connection, &str) -> Result<Option<String>>,
    ) -> Result<Option<String>> {
        // A flush changes readiness, not the original recipient or its
        // Stop disposition. Parked work deliberately keeps its facts local.
        if self.parked || self.historical && force || self.historical && mode == WatchMode::Wait {
            Ok(Some(self.task.to_owned()))
        } else if self.historical {
            // A late matching fact cannot readmit its old Task.
            Ok(coordination::latest_task(db, issue)?.or_else(|| Some(self.task.to_owned())))
        } else if watch_state == "withdrawn"
            || !self.stopping && (self.stopped || task_state == "cancelled")
        {
            Ok(None)
        } else if !self.stopping && !force && matches!(task_state, "completed" | "failed") {
            if mode == WatchMode::Wait {
                Ok(None)
            } else {
                due_task(db, issue)
            }
        } else {
            Ok(Some(self.task.to_owned()))
        }
    }
}

fn review_has_priority_candidate(
    db: &Connection,
    recipient: &BatchRecipient<'_>,
    issue: &str,
    fact: &str,
    delivery: &str,
    mode: &str,
    target: &str,
    force: bool,
) -> Result<bool> {
    if mode == "wait" {
        return Ok(false);
    }
    let mut stmt = db.prepare_cached(
        "SELECT t.id, t.status, w.state, w.mode
         FROM tasks t JOIN external_watches w ON w.task_id=t.id
         JOIN external_deliveries d ON d.watch_id=w.id
         WHERE t.issue_id=?1 AND d.fact_id=?2 AND d.id!=?3 AND d.released_at IS NULL
           AND (w.mode='wait' OR (?4='optional' AND w.mode='required'))",
    )?;
    let candidates = stmt.query_map(params![issue, fact, delivery, mode], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    for row in candidates {
        let (task, task_state, state, mode) = row?;
        let same_batch = task == recipient.task;
        let candidate = if same_batch {
            recipient
        } else {
            &BatchRecipient::load(db, &task)?
        };
        if candidate
            .resolve(
                db,
                issue,
                &task_state,
                &state,
                watch_mode(&mode),
                same_batch && force,
                coordination::existing_due_task,
            )?
            .as_deref()
            == Some(target)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn review_already_delivered(db: &Connection, task: &str, fact: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM issue_inputs i
         WHERE i.task_id=?1 AND i.payload->>'kind'='external_fact' AND i.payload->>'fact_id'=?2)",
        params![task, fact],
        |r| r.get(0),
    )?)
}

/// An ordinary Stop retains the flushed input on its original Task. Once the
/// exact stop is known, only still-unconsumed required routes fall back to the
/// original Chat, with the provider's existing route/fact deduplication key.
pub(super) fn route_stopped_required(db: &Connection, task: &str) -> Result<()> {
    if super::backlog::old_task(db, task)? || super::backlog::parked_task_scope(db, task)? {
        return Ok(());
    }
    let pending = {
        let mut statement = db.prepare(
            "SELECT w.route_id, d.fact_id, m.chat_id, w.origin_issue
             FROM external_watches w JOIN external_deliveries d ON d.watch_id = w.id
             JOIN issue_inputs p ON p.id = d.id AND p.task_id = w.task_id AND p.run_id IS NULL
             JOIN external_routes r ON r.id = w.route_id JOIN chat_messages m ON m.seq = r.message_seq
             WHERE w.task_id = ?1 AND w.mode = 'required'
               AND NOT EXISTS(SELECT 1 FROM external_route_deliveries rd
                 WHERE rd.route_id = w.route_id AND rd.fact_id = d.fact_id)
             ORDER BY d.rowid",
        )?;
        statement
            .query_map([task], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (route, fact, chat, origin) in pending {
        super::external_routing::queue_router(
            db,
            &route,
            &fact,
            &chat,
            origin.as_deref(),
            Some(0),
        )?;
    }
    Ok(())
}

// Exact waits and already rerouted required facts stay in the original
// Task's history. A new Task cannot fulfill another Task's wait or delivery.
pub(super) const CAN_FOLLOW_TASK: &str =
    "coalesce(issue_inputs.payload->>'kind', '') NOT IN ('timer_due','review_requested','review_finished','attention_answered') AND (coalesce(issue_inputs.payload->>'kind', '') != 'external_fact' OR (
    coalesce(issue_inputs.payload->>'mode', '') != 'wait' AND NOT EXISTS(
        SELECT 1 FROM external_deliveries d JOIN external_watches w ON w.id = d.watch_id
        JOIN external_route_deliveries rd ON rd.route_id = w.route_id AND rd.fact_id = d.fact_id
        WHERE d.id = issue_inputs.id
    )
))";

impl Store {
    pub fn release_external(&mut self) -> Result<()> {
        let Some(task) = self.db.query_row(
            "SELECT task_id FROM external_batches WHERE due_at <= unixepoch() ORDER BY due_at LIMIT 1",
            [],
            |row| row.get::<_, String>(0),
        ).optional()? else { return Ok(()) };
        let mut tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM external_batches WHERE task_id = ?1 AND due_at <= unixepoch())",
            [&task], |row| row.get::<_, bool>(0),
        )? {
            let shared = {
                let mut companion = tx.savepoint()?;
                match super::codebase_comments::release_for_external_batch(&companion, &task) {
                    Ok(shared) => { companion.commit()?; shared }
                    Err(error) => {
                        companion.rollback()?;
                        eprintln!("Release Codebase companion: {error:#}");
                        None
                    }
                }
            };
            release_task_deliveries(&tx, &task, false, shared.as_ref())?;
        }
        super::board::commit(tx)?;
        Ok(())
    }

    pub fn external_watches(&self, issue: &str) -> Result<Vec<Value>> {
        let mut statement = self.db.prepare(
            "SELECT w.id, task_id, mode, state, condition, CASE WHEN w.state='active' THEN p.due_at END,
              p.last_error, f.fact, f.observed_at FROM external_watches w
             LEFT JOIN cq_polls p ON p.url=w.url AND p.build=w.condition->>'run_id'
             AND w.condition->>'event'='cq' LEFT JOIN external_facts f ON f.id=p.last_terminal
             WHERE issue_id = ?1 ORDER BY w.rowid DESC LIMIT 50",
        )?;
        let mut watches = statement
            .query_map([issue], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, Option<i64>>(8)?,
                ))
            })?
            .map(|row| {
                let (id, task, mode, state, condition, due, error, terminal, observed_at) = row?;
                let mut view = json!({"id":id,"task_id":task,"mode":mode,"state":state,
                "condition":serde_json::from_str::<Value>(&condition)?});
                if view["condition"]["event"] == "cq" {
                    view["next_check_at"] = json!(due);
                    view["observation_error"] = json!(error);
                    if let Some(raw)=terminal {
                        view["last_observed_build_result"] = json!({"fact":serde_json::from_str::<Value>(&raw)?,"observed_at":observed_at});
                    }
                }
                Ok(view)
            })
            .collect::<Result<Vec<_>>>()?;
        watches.extend(super::codebase_comments::status(&self.db, issue)?);
        watches.extend(super::codebase_lifecycle::status(&self.db, issue)?);
        watches.extend(super::timer::status(&self.db, issue)?);
        Ok(watches)
    }
}
