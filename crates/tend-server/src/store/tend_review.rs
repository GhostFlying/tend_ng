use super::coordination;
use anyhow::Result;
use protocol::{
    DispatchIssue, IssueInput, IssueInputCause, RunnerProfile, TaskAssignment, TendReview,
    TendReviewConclusion, WorkAction, WorkOperation,
};
use rusqlite::{Connection, OptionalExtension, params};

#[allow(clippy::too_many_arguments)]
pub(super) fn bind(
    db: &Connection,
    request: &str,
    author_issue: &str,
    author_task: &str,
    review_issue: &str,
    review_task: &str,
    candidate: &str,
    scope: &str,
    author_workspace: &str,
) -> Result<()> {
    db.execute(
        "INSERT INTO tend_reviews (request_id, author_issue_id, author_task_id, review_issue_id,
                                   review_task_id, candidate, scope, author_workspace)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            request,
            author_issue,
            author_task,
            review_issue,
            review_task,
            candidate,
            scope,
            author_workspace
        ],
    )?;
    Ok(())
}

pub(super) fn binding(db: &Connection, review_task: &str) -> Result<Option<TendReview>> {
    round(db, review_task, None)
}

pub(super) fn work_for_round(db: &Connection, review: &TendReview) -> Result<DispatchIssue> {
    let raw: String = db.query_row(
        "SELECT json_extract(operation, '$.action.work') FROM runner_operations WHERE id = ?1",
        [&review.request_id],
        |row| row.get(0),
    )?;
    Ok(serde_json::from_str(&raw)?)
}

pub(super) fn history(db: &Connection, task: &str, reviewer: bool) -> Result<Vec<IssueInput>> {
    // Give an author the latest consumed result for each review of its Issue.
    // Include a settled latest round left unread by a terminal predecessor so
    // its successor can explicitly re-review without replaying the old input.
    let mut statement = db.prepare(if reviewer {
        "SELECT i.payload FROM tend_reviews v JOIN issue_inputs i ON i.id = v.result_input_id
         WHERE v.review_task_id = ?1 ORDER BY v.rowid DESC LIMIT 1"
    } else {
        "SELECT i.payload FROM tend_reviews v JOIN issue_inputs i ON i.id = v.result_input_id
         JOIN tasks reviewer ON reviewer.id = v.review_task_id
         JOIN tasks author ON author.id = v.author_task_id
         WHERE v.author_issue_id = (SELECT issue_id FROM tasks WHERE id = ?1) AND (
             (i.run_id IS NOT NULL AND v.rowid = (
                 SELECT max(p.rowid) FROM tend_reviews p JOIN issue_inputs consumed ON consumed.id = p.result_input_id
                 WHERE p.review_task_id = v.review_task_id AND consumed.run_id IS NOT NULL))
             OR (i.run_id IS NULL AND author.id != ?1 AND author.status IN ('completed','failed','cancelled')
                 AND reviewer.status IN ('completed','failed')
                 AND NOT EXISTS(SELECT 1 FROM tend_reviews p WHERE p.review_task_id = v.review_task_id
                                 AND (p.rowid > v.rowid OR p.result_input_id IS NULL)))
         )
         ORDER BY v.rowid DESC LIMIT 32"
    })?;
    statement
        .query_map([task], |row| row.get::<_, String>(0))?
        .map(|payload| Ok(serde_json::from_str(&payload?)?))
        .collect()
}

pub(super) fn author_can_request(
    db: &Connection,
    operation: &WorkOperation,
    task: &str,
    author_task: &str,
) -> Result<bool> {
    Ok(db.query_row(
        "WITH RECURSIVE ancestors(id, parent, state) AS (
           SELECT i.id, i.parent_issue_id, i.state FROM issues i JOIN tasks t ON t.issue_id = i.id
            WHERE t.id = ?1 OR t.id = ?2
           UNION SELECT i.id, i.parent_issue_id, i.state FROM issues i JOIN ancestors a ON a.parent = i.id
         )
         SELECT NOT EXISTS(SELECT 1 FROM ancestors a LEFT JOIN issue_parks p ON p.issue_id = a.id
                            WHERE state = 'cancelled' OR p.issue_id IS NOT NULL)
            AND EXISTS(SELECT 1 FROM tasks t JOIN task_runs r ON r.task_id = t.id
                        WHERE r.id = ?3 AND t.current_assignment = ?4
                          AND t.status NOT IN ('completed','failed','cancelled')
                          AND NOT EXISTS(SELECT 1 FROM parked_tasks p WHERE p.task_id = t.id)
                          AND NOT EXISTS(SELECT 1 FROM task_controls c WHERE c.task_id = t.id
                             AND c.assignment_id = ?4 AND c.state = 'pending'
                             AND json_extract(c.action, '$.kind') = 'stop'))",
        params![task, author_task, operation.run_id, operation.assignment_id], |row| row.get(0),
    )?)
}

fn round(db: &Connection, review_task: &str, request: Option<&str>) -> Result<Option<TendReview>> {
    Ok(db
        .query_row(
            "SELECT request_id, author_issue_id, author_task_id, candidate, scope, author_workspace
         FROM tend_reviews WHERE review_task_id = ?1 AND (?2 IS NULL OR request_id = ?2)
         ORDER BY rowid DESC LIMIT 1",
            params![review_task, request],
            |row| {
                Ok(TendReview {
                    request_id: row.get(0)?,
                    author_issue_id: row.get(1)?,
                    author_task_id: row.get(2)?,
                    candidate: row.get(3)?,
                    scope: row.get(4)?,
                    author_workspace: row.get(5)?,
                })
            },
        )
        .optional()?)
}

/// Prefer the last explicit round assigned to this Run (or a preceding Run
/// of the same assignment). The immutable original contract covers round one.
pub(super) fn request_for_run(db: &Connection, run: &str) -> Result<Option<String>> {
    Ok(db.query_row(
        "SELECT coalesce((
             SELECT i.id FROM issue_inputs i JOIN task_runs prior ON prior.id = i.run_id
             WHERE i.task_id = r.task_id AND prior.assignment_id = r.assignment_id AND prior.rowid <= r.rowid
               AND json_extract(i.payload, '$.kind') = 'review_requested'
             ORDER BY prior.rowid DESC LIMIT 1
         ), json_extract(a.contract, '$.review.request_id'))
         FROM task_runs r JOIN runner_assignments a ON a.id = r.assignment_id
         WHERE r.id = ?1 AND json_extract(a.contract, '$.review.request_id') IS NOT NULL",
        [run], |row| row.get(0),
    ).optional()?.flatten())
}

pub(super) fn can_request_again(
    db: &Connection,
    review_task: &str,
    review_issue: &str,
    author: &TaskAssignment,
    candidate: &str,
    author_run: &str,
) -> Result<Option<bool>> {
    // No matching binding is an invalid target. A matching binding whose
    // latest round cannot be superseded is a settled business rejection.
    Ok(db
        .query_row(
            "SELECT v.review_issue_id = ?2 AND v.author_issue_id = ?3 AND v.author_workspace IS ?4,
                v.candidate != ?5 AND p.id IS NOT NULL AND reviewer.status IN ('completed','failed')
                AND NOT EXISTS(SELECT 1 FROM tend_reviews earlier
                               WHERE earlier.review_task_id = v.review_task_id AND earlier.rowid < v.rowid
                                 AND earlier.result_input_id IS NULL)
                AND (EXISTS(SELECT 1 FROM task_runs consumed JOIN task_runs submitted ON submitted.id = ?6
                            WHERE consumed.id = p.run_id AND consumed.rowid <= submitted.rowid)
                     OR (p.run_id IS NULL AND prior.id != ?7 AND prior.status IN ('completed','failed','cancelled')))
           FROM tend_reviews v LEFT JOIN issue_inputs p ON p.id = v.result_input_id
           JOIN tasks reviewer ON reviewer.id = v.review_task_id JOIN tasks prior ON prior.id = v.author_task_id
          WHERE v.review_task_id = ?1 ORDER BY v.rowid DESC LIMIT 1",
            params![review_task, review_issue, author.issue_id, author.workspace_path(), candidate, author_run, author.task_id],
            |row| Ok((row.get::<_, bool>(0)?, row.get::<_, bool>(1)?)),
        )
        .optional()?
        .and_then(|(bound, ready)| bound.then_some(ready)))
}

pub(super) fn request_again(
    db: &Connection,
    runner: &RunnerProfile,
    operation: &WorkOperation,
    author: &TaskAssignment,
    issue: &str,
    task: &str,
    work: &DispatchIssue,
) -> Result<()> {
    let prior = db
        .query_row(
            "SELECT a.runner_id, json_extract(a.contract, '$.placement.agent.id'),
                json_extract(a.contract, '$.review.author_workspace') IS NOT NULL,
                json_extract(a.contract, '$.repo_guidance_version') IS NOT NULL
         FROM tasks t JOIN runner_assignments a ON a.id = t.current_assignment
         WHERE t.id = ?1 AND t.status IN ('completed','failed') AND a.state = 'accepted'
           AND NOT EXISTS(SELECT 1 FROM task_controls c WHERE c.assignment_id = t.current_assignment
                            AND c.state = 'pending' AND json_extract(c.action, '$.kind') = 'stop')",
            [task],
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
    let Some((previous_runner, owner, shared_workspace, has_guidance_pin)) =
        prior.filter(|_| runner.shared_reviews)
    else {
        return decline_rereview(
            db,
            operation,
            author,
            "The original Review Task has not stopped or is not eligible to re-review.",
        );
    };
    let WorkAction::RequestReview {
        candidate, scope, ..
    } = &operation.action
    else {
        unreachable!("re-review is a review request")
    };
    bind(
        db,
        &operation.operation_id,
        &author.issue_id,
        &author.task_id,
        issue,
        task,
        candidate,
        scope,
        &author.workspace_path(),
    )?;
    let reuse = previous_runner == runner.runner_id
        && shared_workspace
        && ((runner.repo_guidance && has_guidance_pin)
            || !super::repo_guidance::required(db, task, &work.repo_ids, false)?);
    if reuse {
        db.execute("UPDATE tasks SET status = 'waiting' WHERE id = ?1", [task])?;
    } else {
        // Preserve the named owner. Allocation to another Runner waits for
        // evidence from the exact predecessor assignment, even if the author
        // has already resumed and that proof is still in flight.
        db.execute(
            "UPDATE tasks SET status = 'awaiting_assignment', current_assignment = NULL, handoff = NULL,
                pinned_runner_id = ?2, pinned_agent_id = ?3 WHERE id = ?1",
            params![task, runner.runner_id, owner],
        )?;
    }
    let review = round(db, task, Some(&operation.operation_id))?.expect("round just bound");
    coordination::enqueue(
        db,
        task,
        IssueInput {
            input_id: operation.operation_id.clone(),
            child_issue_id: review.author_issue_id.clone(),
            child_task_id: review.author_task_id.clone(),
            cause: IssueInputCause::ReviewRequested {
                review,
                base_refs: work.base_refs.clone(),
            },
            summary: format!(
                "Explicit new candidate requested on the original Review Issue {issue}."
            ),
        },
    )?;
    if !reuse {
        super::runner::assign_task(db, task)?;
    }
    Ok(())
}

/// Settle the accepted operation without putting a non-round at the head
/// of the Review Task. The operation ID is also the no-run input ID, so the
/// Runner can release its wait without using it as candidate history.
pub(super) fn decline_rereview(
    db: &Connection,
    operation: &WorkOperation,
    author: &TaskAssignment,
    summary: &str,
) -> Result<()> {
    let WorkAction::RequestReview {
        issue_id,
        task_id,
        candidate,
        scope,
        ..
    } = &operation.action
    else {
        unreachable!("re-review is a review request")
    };
    let id = &operation.operation_id;
    coordination::enqueue(
        db,
        &author.task_id,
        IssueInput {
            input_id: id.clone(),
            child_issue_id: issue_id.clone(),
            child_task_id: task_id.clone(),
            cause: IssueInputCause::ReviewFinished {
                review: TendReview {
                    request_id: id.clone(),
                    author_issue_id: author.issue_id.clone(),
                    author_task_id: author.task_id.clone(),
                    candidate: candidate.clone(),
                    scope: scope.clone(),
                    author_workspace: Some(author.workspace_path()),
                },
                source_id: id.clone(),
                result: None,
                run_id: None,
            },
            summary: summary.to_owned(),
        },
    )
}

pub(super) fn not_run(
    db: &Connection,
    task: &str,
    operation: &WorkOperation,
    summary: &str,
) -> Result<()> {
    finish(
        db,
        task,
        Some(&operation.operation_id),
        &operation.operation_id,
        None,
        None,
        summary,
    )
}

/// Keep the first result or terminal no-result receipt with the exact source
/// Task. A finished or cancelled author is not replaced or reopened here.
pub(super) fn finish(
    db: &Connection,
    review_task: &str,
    request: Option<&str>,
    source: &str,
    run_id: Option<&str>,
    result: Option<&TendReviewConclusion>,
    summary: &str,
) -> Result<()> {
    let Some(review) = round(db, review_task, request)? else {
        return Ok(());
    };
    let issue = db.query_row(
        "SELECT review_issue_id FROM tend_reviews WHERE request_id = ?1 AND result_input_id IS NULL",
        [&review.request_id], |row| row.get::<_, String>(0),
    ).optional()?;
    let Some(review_issue) = issue else {
        return Ok(());
    };
    let id = protocol::new_id();
    let request_id = review.request_id.clone();
    let author = review.author_task_id.clone();
    coordination::enqueue(
        db,
        &author,
        IssueInput {
            input_id: id.clone(),
            child_issue_id: review_issue,
            child_task_id: review_task.to_owned(),
            cause: IssueInputCause::ReviewFinished {
                review,
                result: result.cloned(),
                run_id: run_id.map(str::to_owned),
                source_id: source.to_owned(),
            },
            summary: summary.to_owned(),
        },
    )?;
    db.execute(
        "UPDATE tend_reviews SET result_input_id = ?2 WHERE request_id = ?1",
        params![request_id, id],
    )?;
    Ok(())
}

#[cfg(test)]
#[test]
fn followup_review_uses_same_issue_and_workspace_and_only_settled_rounds() -> Result<()> {
    use crate::store::Store;
    use serde_json::json;
    use std::path::Path;

    let mut store = Store::test_fixture(Path::new(":memory:"))?;
    let db = store.fixture_db();
    db.execute_batch(
        "INSERT INTO chat_messages(id,chat_id,text) VALUES('source','main','Fixture');
         INSERT INTO issues(id,source_seq,title,objective) VALUES('author',1,'Author',''),('review',1,'Review','');
         INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities) VALUES
            ('t1','author','implementation','completed','[]','[]'),
            ('t2','author','implementation','running','[]','[]'),
            ('r','review','review','completed','[]','[]');
         INSERT INTO runners(id,host_id,profile,last_seen) VALUES('runner','host','{}',0);
         INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at) VALUES
            ('a1','t1','runner','{}','accepted',0), ('a2','t2','runner','{}','accepted',0);
         UPDATE tasks SET current_assignment='a2' WHERE id='t2';
         INSERT INTO task_runs VALUES
            ('consumed','a1','t1','{}'), ('submitted','a2','t2','{}'), ('late','a1','t1','{}');
         INSERT INTO runner_operations VALUES('round1','runner','{}'), ('round2','runner','{}');",
    )?;
    let mut author: TaskAssignment = serde_json::from_value(json!({
        "placement":{"assignment_id":"a2","runner_id":"runner","host_id":"host",
            "agent":{"id":"owner","category":"implementation","revision":"one"}},
        "task_id":"t2","issue_id":"author","chat_id":"main","source_message_id":"source",
        "workspace_key":"shared","work":{"title":"Follow-up","objective":"Revise the candidate"}
    }))?;
    let path = author.workspace_path();
    db.execute(
        "UPDATE runner_assignments SET contract=? WHERE id='a2'",
        [serde_json::to_string(&author)?],
    )?;
    bind(
        db, "round1", "author", "t1", "review", "r", "old", "scope", &path,
    )?;
    finish(
        db,
        "r",
        Some("round1"),
        "round1",
        None,
        None,
        "First result",
    )?;

    let eligible = |assignment: &TaskAssignment| -> Result<bool> {
        Ok(can_request_again(db, "r", "review", assignment, "new", "submitted")? == Some(true))
    };
    assert!(eligible(&author)?);
    assert_eq!(history(db, "t2", false)?[0].summary, "First result");
    db.execute("UPDATE tasks SET status='waiting' WHERE id='t1'", [])?;
    assert!(!eligible(&author)?);
    assert!(history(db, "t2", false)?.is_empty());
    db.execute("UPDATE issue_inputs SET run_id='late'", [])?;
    assert!(!eligible(&author)?);
    db.execute("UPDATE issue_inputs SET run_id='consumed'", [])?;
    assert!(eligible(&author)?);
    assert_eq!(history(db, "t2", false)?[0].summary, "First result");
    assert_eq!(
        can_request_again(db, "r", "other", &author, "new", "submitted")?,
        None
    );
    assert_eq!(
        can_request_again(db, "r", "review", &author, "old", "submitted")?,
        Some(false)
    );
    author.issue_id = "other".into();
    assert!(!eligible(&author)?);
    author.issue_id = "author".into();
    author.workspace_key = Some("isolated".into());
    assert!(!eligible(&author)?);
    author.workspace_key = Some("shared".into());
    db.execute("UPDATE tasks SET status='running' WHERE id='r'", [])?;
    assert!(!eligible(&author)?);
    db.execute("UPDATE tasks SET status='completed' WHERE id='r'", [])?;
    bind(
        db, "round2", "author", "t1", "review", "r", "later", "scope", &path,
    )?;
    assert!(
        !eligible(&author)?,
        "an older settled round must not hide the active round"
    );
    finish(
        db,
        "r",
        Some("round2"),
        "round2",
        None,
        None,
        "Second result",
    )?;
    db.execute("UPDATE tasks SET status='completed' WHERE id='t1'", [])?;
    assert!(eligible(&author)?);
    assert_eq!(history(db, "t2", false)?.len(), 2);
    db.execute(
        "UPDATE tend_reviews SET result_input_id=NULL WHERE request_id='round1'",
        [],
    )?;
    assert!(
        !eligible(&author)?,
        "an earlier unresolved round still blocks a new request"
    );

    let op: WorkOperation = serde_json::from_value(json!({
        "operation_id":"stale", "run_id":"submitted", "assignment_id":"a2",
        "action":{"kind":"request_review", "rereview":true, "issue_id":"review", "task_id":"r",
                  "candidate":"later", "scope":"Fixture", "work":{"title":"Review", "objective":"Review the candidate"}}
    }))?;
    let later: WorkOperation = serde_json::from_value(json!({
        "operation_id":"after-stale", "run_id":"submitted", "assignment_id":"a2",
        "action":{"kind":"close_issue", "summary":"Continue syncing subsequent work."}
    }))?;
    let sync = |store: &mut Store, records| {
        store.sync_runner(serde_json::from_value(json!({
        "protocol":2, "profile":{"runner_id":"runner", "host_id":"host", "repos":[], "agents":[],
              "slot_limit":1, "running_slots":1, "available_for_assignment":0, "shared_reviews":true},
        "receipts":[], "records": records,
    }))?, None, None)
    };
    use protocol::RunnerRecord::Operation;
    let records = serde_json::to_value(vec![Operation(op), Operation(later)])?;
    for _ in 0..2 {
        let reply = sync(&mut store, &records)?.expect("stale business state must not abort sync");
        assert_eq!(reply.confirmed_operations, ["stale", "after-stale"]);
    }
    let db = store.fixture_db();
    assert_eq!(binding(db, "r")?.unwrap().request_id, "round2");
    let no_run: String = db.query_row(
        "SELECT payload FROM issue_inputs WHERE id='stale' AND task_id='t2'",
        [],
        |r| r.get(0),
    )?;
    let no_run: IssueInput = serde_json::from_str(&no_run)?;
    assert!(
        matches!(no_run.cause, IssueInputCause::ReviewFinished { review, result: None, run_id: None, .. }
                     if review.request_id == "stale")
    );
    Ok(())
}
