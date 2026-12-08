use super::{Incoming, review::Recipient};
use crate::store::coordination::CONSUMED_INPUTS;
use anyhow::Result;
use protocol::{ControlAction, RunObservation, RunOutcome, RunPhase};
use rusqlite::{Connection, OptionalExtension, Transaction, named_params, params};

pub(in crate::store) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(include_str!("collaborative.sql"))?;
    let unstarted = {
        let mut stmt = tx.prepare(
            "SELECT DISTINCT t.id FROM tasks t JOIN issue_inputs p ON p.task_id=t.id
             WHERE p.withheld AND t.previous_task_id IS NOT NULL AND t.status IN ('awaiting_assignment','awaiting_receipt','accepted','waiting')
               AND NOT EXISTS(SELECT 1 FROM task_runs WHERE task_id=t.id)
               AND NOT EXISTS(SELECT 1 FROM issue_inputs keep WHERE keep.task_id=t.id AND NOT keep.withheld)",
        )?;
        stmt.query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for task in unstarted {
        super::super::control::submit(tx, &protocol::new_id(), &task, None, &ControlAction::Stop)?;
    }
    Ok(())
}

/// Group membership is distinct from authorization to start collecting
/// discussion. Both activation and the activating input commit together.
pub(super) enum Admission {
    Admitted,
    BeforeActivation,
    Dormant,
}

pub(super) fn admit(
    db: &Connection,
    binding: &Recipient,
    m: &Incoming<'_>,
    identity: Option<(&str, &str, &str)>,
) -> Result<Admission> {
    if binding.dedicated {
        return Ok(Admission::Admitted);
    }
    let (activation, floor): (Option<i64>, Option<i64>) = db.query_row(
        "SELECT activated_at_ms,activation_floor_ms FROM issue_group_bindings WHERE id=?",
        [&binding.id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if floor.is_some_and(|ms| m.created_ms < ms) {
        return Ok(Admission::BeforeActivation);
    }
    if activation.is_none() && binding.review_url.is_some() {
        let Some((app, owner, bot)) = identity else {
            return Ok(Admission::Dormant);
        };
        if !(m.human && m.owner && m.author_id == owner && m.immediate) {
            return Ok(Admission::Dormant);
        }
        db.execute(
            "UPDATE issue_group_bindings
             SET activated_at_ms=?2,activated_by_message_id=?3,since_time=?2/1000,
                 cursor=max(cursor,?2/1000),source_app=?4,source_owner=?5,source_bot=?6
             WHERE id=?1 AND activated_at_ms IS NULL",
            params![binding.id, m.created_ms, m.id, app, owner, bot],
        )?;
    } else if activation.is_some_and(|ms| m.created_ms < ms) {
        return Ok(Admission::BeforeActivation);
    } else if let Some((app, owner, bot)) = identity {
        db.execute(
            "UPDATE issue_group_bindings SET source_app=?2,source_owner=?3,source_bot=?4
             WHERE id=?1 AND source_app IS NULL",
            params![binding.id, app, owner, bot],
        )?;
    }
    Ok(Admission::Admitted)
}

#[derive(Clone)]
struct Destination {
    binding: String,
    local: String,
    owner: bool,
}

#[derive(Default)]
struct Scope {
    group: Option<Destination>,
    unscoped: bool,
    continuation_binding: Option<String>,
    foreign_continuation: bool,
}

impl Scope {
    fn mixed(&self) -> bool {
        self.unscoped
            || self.foreign_continuation
            || self
                .group
                .as_ref()
                .zip(self.continuation_binding.as_deref())
                .is_some_and(|(group, binding)| group.binding != binding)
    }
}

const INPUT_WORK: &str = "
    SELECT input.id,
           CASE WHEN timer.id IS NOT NULL THEN 'timer'
                WHEN watch.id IS NOT NULL THEN 'watch'
                WHEN rev.request_id IS NOT NULL THEN 'review'
                WHEN child.id IS NOT NULL THEN 'child' END AS kind,
           coalesce(timer.id,watch.id,rev.request_id,child.id) AS source_id
    FROM issue_inputs input JOIN tasks t ON t.id=input.task_id
    LEFT JOIN owner_timers timer ON input.payload->>'kind'='timer_due'
        AND timer.id=input.id AND timer.task_id=t.id
    LEFT JOIN external_deliveries delivery ON input.payload->>'kind'='external_fact' AND delivery.id=input.id
    LEFT JOIN external_watches watch ON watch.id=delivery.watch_id AND watch.task_id=t.id AND watch.mode='wait'
    LEFT JOIN tend_reviews rev ON input.payload->>'kind'='review_finished'
        AND rev.result_input_id=input.id AND rev.author_task_id=t.id
    LEFT JOIN issues child ON input.payload->>'kind' IN ('issue_closed','task_stopped','task_cancelled','artifact_available','child_report')
        AND child.id=input.payload->>'child_issue_id' AND child.parent_issue_id=t.issue_id
    WHERE input.task_id=:task AND NOT input.withheld";

pub(in crate::store) fn pending_handoff_inputs(
    db: &Connection,
    task: &str,
) -> Result<std::collections::BTreeSet<String>> {
    let mut stmt = db.prepare_cached(&format!(
        "WITH work AS ({INPUT_WORK} AND input.run_id IS NULL)
         SELECT w.id FROM issue_external_handoffs h CROSS JOIN work w
         WHERE h.task_id=:task AND EXISTS(SELECT 1 FROM issue_external_handoff_sources s
             WHERE s.task_id=h.task_id AND s.kind=w.kind AND s.source_id=w.source_id)"
    ))?;
    Ok(stmt
        .query_map(named_params! {":task": task}, |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

fn consumed_scope(
    db: &Connection,
    run: &str,
    task: &str,
    include_unrecorded_initial: bool,
) -> Result<Scope> {
    let mut stmt = db.prepare_cached(&format!(
        "WITH consumed AS ({CONSUMED_INPUTS}), work AS ({INPUT_WORK}), origins AS (
           SELECT f.binding,f.local_id,f.is_owner,ids.phase,ids.seq,f.chat,
                  work.kind IS NOT NULL AS continuation,
                  target.binding AS continuation_binding
           FROM consumed ids JOIN issue_inputs input ON input.id=ids.id AND input.run_id=:run
           LEFT JOIN issue_delivery_inputs d ON d.input_id=input.id
           LEFT JOIN issue_review_routes route ON route.source=input.id
           LEFT JOIN issue_group_inbox f ON NOT input.withheld
             AND input.payload->>'kind' IN ('issue_message','attention_answered','codebase_review_comment')
             AND f.local_id=coalesce(d.attention_source_message,input.payload->'message'->>'id',route.local_id)
           LEFT JOIN work ON work.id=input.id
           LEFT JOIN issue_external_handoff_sources handoff ON handoff.task_id=:task
             AND handoff.kind=work.kind AND handoff.source_id=work.source_id
           LEFT JOIN issue_external_handoffs target ON target.task_id=handoff.task_id
           UNION ALL
           SELECT f.binding,f.local_id,f.is_owner,-1,0,f.chat,0,NULL
           FROM tasks initial JOIN issues issue ON issue.id=initial.issue_id
           LEFT JOIN direct_issue_admissions a ON a.task_id=initial.id AND a.issue_id=initial.issue_id
           LEFT JOIN chat_messages source ON source.seq=a.source_seq
           LEFT JOIN issue_group_inbox f ON f.local_id=source.id
           WHERE initial.id=:task AND initial.previous_task_id IS NULL
             AND (:include_unrecorded_initial OR a.task_id IS NOT NULL OR EXISTS(
                 SELECT 1 FROM task_runs first_run JOIN runner_assignments assignment ON assignment.id=first_run.assignment_id
                 WHERE first_run.id=:run AND assignment.contract->>'source_message_id' IS NOT NULL))
             AND :run=(SELECT id FROM task_runs WHERE task_id=:task
             AND observation->>'turn_id' IS NOT NULL ORDER BY rowid LIMIT 1)
         )
         SELECT b.id,o.local_id,o.is_owner,o.continuation,o.continuation_binding FROM origins o
         JOIN tasks t ON t.id=:task
         LEFT JOIN issue_group_bindings b ON b.id=o.binding AND b.chat_id=o.chat AND t.issue_id=b.issue_id
           AND b.state='active' AND b.activated_at_ms IS NOT NULL
           AND (b.creation_key IS NULL OR b.review_url IS NOT NULL)
         ORDER BY o.phase,o.seq"
    ))?;
    let mut scope = Scope::default();
    let mut rows = stmt.query(named_params! {
        ":run":run,":task":task,":include_unrecorded_initial":include_unrecorded_initial
    })?;
    while let Some(row) = rows.next()? {
        if let Some(binding) = row.get::<_, Option<String>>(0)? {
            let next = Destination {
                binding,
                local: row.get(1)?,
                owner: row.get(2)?,
            };
            match &scope.group {
                Some(previous) if previous.binding != next.binding => scope.unscoped = true,
                Some(previous) if previous.owner && !next.owner => (),
                _ => scope.group = Some(next),
            }
        } else if row.get::<_, bool>(3)? {
            if let Some(binding) = row.get::<_, Option<String>>(4)? {
                scope.continuation_binding = Some(binding);
            } else {
                scope.foreign_continuation = true;
            }
        } else {
            scope.unscoped = true;
        }
    }
    Ok(scope)
}

fn outstanding_work(
    db: &Connection,
    run: &RunObservation,
    include_new: bool,
) -> Result<Vec<(String, String)>> {
    let mut stmt = db.prepare_cached(&format!(
        "WITH work AS ({INPUT_WORK}), unread(kind,source_id) AS (
             SELECT work.kind,work.source_id FROM work JOIN issue_inputs i ON i.id=work.id
             WHERE work.kind IS NOT NULL AND i.run_id IS NULL
         ), candidates(kind,source_id,run_id,active) AS (
             SELECT 'timer',timer.id,op.operation->>'run_id',timer.state='active'
             FROM owner_timers timer LEFT JOIN runner_operations op ON op.id=timer.id
             WHERE timer.task_id=:task AND timer.state IN ('active','fired')
             UNION ALL
             SELECT 'watch',w.id,op.operation->>'run_id',w.state='active'
               OR (w.state='matched' AND EXISTS(SELECT 1 FROM external_deliveries d
                   WHERE d.watch_id=w.id AND d.released_at IS NULL))
             FROM external_watches w LEFT JOIN runner_operations op ON op.id=w.id
             WHERE w.task_id=:task AND w.mode='wait' AND w.state IN ('active','matched')
             UNION ALL
             SELECT 'review',rev.request_id,op.operation->>'run_id',rev.result_input_id IS NULL
             FROM tend_reviews rev JOIN runner_operations op ON op.id=rev.request_id
             WHERE rev.author_task_id=:task
             UNION ALL
             SELECT 'child',child.id,parent.id,child.state='open' AND EXISTS(
                 SELECT 1 FROM tasks t WHERE t.issue_id=child.id AND t.status NOT IN ('completed','failed','cancelled'))
             FROM child_dispatches d JOIN tasks original ON original.id=d.task_id
             JOIN issues child ON child.id=original.issue_id
             JOIN runner_operations op ON op.id=d.operation_id
             JOIN task_runs parent ON parent.id=op.operation->>'run_id' AND parent.task_id=:task
         )
         SELECT DISTINCT c.kind,c.source_id FROM candidates c
         WHERE ((:new AND c.run_id=:run) OR EXISTS(
            SELECT 1 FROM issue_external_handoff_sources h WHERE h.task_id=:task AND h.kind=c.kind AND h.source_id=c.source_id))
         AND (c.active OR EXISTS(SELECT 1 FROM unread u WHERE u.kind=c.kind AND u.source_id=c.source_id))"
    ))?;
    Ok(stmt
        .query_map(
            named_params! {":task":run.task_id,":run":run.run_id,":new":include_new},
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

fn stage(db: &Connection, dest: &Destination, source: &str, kind: &str) -> Result<()> {
    db.execute(
        "INSERT OR IGNORE INTO issue_review_routes(source,local_id) VALUES(?,?)",
        params![source, dest.local],
    )?;
    db.execute(
        "INSERT OR IGNORE INTO issue_group_outbox(binding,kind,source) VALUES(?,?,?)",
        params![dest.binding, kind, source],
    )?;
    Ok(())
}

/// Only explicit routes can address an external binding independently of the
/// rest of the Run. The original Issue and the live activation both must match.
pub(in crate::store) fn stage_explicit(
    db: &Connection,
    issue: &str,
    source: &str,
    kind: &str,
) -> Result<()> {
    db.execute(
        "INSERT OR IGNORE INTO issue_group_outbox(binding,kind,source)
         SELECT b.id,?3,r.source FROM issue_review_routes r JOIN issue_group_inbox f ON f.local_id=r.local_id
         JOIN issue_group_bindings b ON b.id=f.binding AND b.chat_id=f.chat
         WHERE r.source=?1 AND b.issue_id=?2 AND b.state='active' AND b.activated_at_ms IS NOT NULL
           AND (b.creation_key IS NULL OR b.review_url IS NOT NULL)",
        params![source, issue, kind],
    )?;
    Ok(())
}

pub(in crate::store) fn stage_legacy_unquoted(
    db: &Connection,
    run: &str,
    task: &str,
    source: &str,
) -> Result<()> {
    // A legacy receipt can carry incomplete assignment metadata. Honor real
    // dispatch origins when present, but never infer permission from a
    // single routed input if any other consumed discussion was out of scope.
    let scope = consumed_scope(db, run, task, false)?;
    if !scope.mixed()
        && let Some(dest) = &scope.group
    {
        stage(db, dest, source, "message_post")?;
    }
    Ok(())
}

pub(in crate::store) fn settle(
    db: &Connection,
    run: &RunObservation,
    reply: Option<&str>,
) -> Result<()> {
    if !matches!(
        run.phase,
        RunPhase::Stopped {
            outcome: RunOutcome::Completed,
            ..
        }
    ) || run.turn_id.is_none()
    {
        return Ok(());
    }
    let (issue, state, live): (String,String,bool) = db.query_row(
        "SELECT i.id,i.state,NOT EXISTS(SELECT 1 FROM parked_tasks WHERE task_id=t.id)
          AND NOT EXISTS(SELECT 1 FROM issue_parks WHERE issue_id=i.id)
          AND NOT EXISTS(SELECT 1 FROM task_controls c WHERE c.task_id=t.id
            AND c.assignment_id=t.current_assignment AND c.state='pending' AND c.action->>'kind'='stop')
         FROM tasks t JOIN issues i ON i.id=t.issue_id WHERE t.id=?",
        [&run.task_id], |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
    )?;
    if !live || state == "cancelled" {
        return Ok(());
    }
    let mut scope = consumed_scope(db, &run.run_id, &run.task_id, true)?;
    let implicit = db
        .prepare_cached(
            "SELECT r.id
         FROM issue_reports r JOIN runner_operations op ON op.id=r.id
         WHERE r.issue_id=?1 AND op.operation->>'run_id'=?2
           AND op.operation->'action'->>'reply_to' IS NULL ORDER BY r.rowid",
        )?
        .query_map(params![issue, run.run_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let frontier: bool = db.query_row(
        "SELECT id=?2 FROM task_runs WHERE task_id=?1 ORDER BY rowid DESC LIMIT 1",
        params![run.task_id, run.run_id],
        |r| r.get(0),
    )?;
    let handoff = if frontier {
        db.query_row(
        "SELECT h.binding,h.local_id FROM issue_external_handoffs h
         JOIN issue_group_bindings b ON b.id=h.binding AND b.state='active' AND b.activated_at_ms IS NOT NULL
         WHERE h.task_id=?",
        [&run.task_id], |r| Ok(Destination{binding:r.get(0)?,local:r.get(1)?,owner:true}),
    ).optional()?
    } else {
        None
    };
    let mixed = scope.mixed();
    let external_author = !mixed && scope.group.as_ref().is_some_and(|g| g.owner);
    let continues = !mixed
        && handoff
            .as_ref()
            .is_some_and(|h| scope.continuation_binding.as_deref() == Some(h.binding.as_str()));
    if frontier
        && external_author
        && let (Some(group), Some(old)) = (&scope.group, &handoff)
        && group.binding != old.binding
    {
        db.execute(
            "DELETE FROM issue_external_handoffs WHERE task_id=?",
            [&run.task_id],
        )?;
    }
    let outstanding = if frontier && state == "open" && (external_author || handoff.is_some()) {
        outstanding_work(db, run, external_author || continues)?
    } else {
        Vec::new()
    };
    let pending = !outstanding.is_empty();
    if mixed {
        // A mixed turn cannot spend the public answer or replace an existing
        // destination. Abandon it only after consuming its last owned wake.
        if frontier && scope.continuation_binding.is_some() && !pending {
            db.execute(
                "DELETE FROM issue_external_handoffs WHERE task_id=?",
                [&run.task_id],
            )?;
        }
        return Ok(());
    }
    let addressed_handoff = if let Some(handoff) = &handoff {
        // Explicit reports were staged atomically when accepted. Only check
        // whether one already fulfills this handoff, never route it again.
        db.prepare_cached(
            "SELECT 1 FROM issue_group_outbox o JOIN runner_operations op ON op.id=o.source
             WHERE o.binding=?1 AND o.kind='report_parts' AND NOT o.skipped
               AND op.operation->>'run_id'=?2 AND op.operation->'action'->>'reply_to' IS NOT NULL",
        )?
        .exists(params![handoff.binding, run.run_id])?
    } else {
        false
    };
    if frontier
        && pending
        && (external_author || continues)
        && let Some(dest) = scope
            .group
            .as_ref()
            .filter(|g| g.owner)
            .or(handoff.as_ref())
    {
        db.execute(
            "INSERT INTO issue_external_handoffs(task_id,binding,local_id) VALUES(?,?,?)
             ON CONFLICT(task_id) DO UPDATE SET binding=excluded.binding,local_id=excluded.local_id",
            params![run.task_id,dest.binding,dest.local])?;
        db.execute(
            "DELETE FROM issue_external_handoff_sources WHERE task_id=?",
            [&run.task_id],
        )?;
        for (kind, id) in outstanding {
            db.execute(
                "INSERT INTO issue_external_handoff_sources VALUES(?,?,?)",
                params![run.task_id, kind, id],
            )?;
        }
    }
    if scope.group.is_none() && continues && !pending {
        scope.group = handoff;
    }
    if let Some(dest) = scope.group {
        for (source, kind) in implicit
            .iter()
            .map(|id| (id.as_str(), "report_parts"))
            .chain(reply.map(|id| (id, "message_post")))
        {
            stage(db, &dest, source, kind)?;
        }
    }
    if frontier
        && !pending
        && (external_author
            || (continues
                && (reply.is_some()
                    || !implicit.is_empty()
                    || addressed_handoff
                    || state == "closed")))
    {
        db.execute(
            "DELETE FROM issue_external_handoffs WHERE task_id=?",
            [&run.task_id],
        )?;
    }
    Ok(())
}
