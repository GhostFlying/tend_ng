use super::*;

pub(super) fn occur(
    db: &Connection,
    schedule: i64,
    planned: i64,
    manual: bool,
    recurring: bool,
) -> Result<()> {
    let overlaps = recurring
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM schedule_occurrences
        WHERE schedule=? AND state IN ('queued','admitted'))",
            [schedule],
            |r| r.get::<_, bool>(0),
        )?;
    let task = (!overlaps).then(protocol::new_id);
    let inserted = db.execute("INSERT INTO schedule_occurrences(schedule,planned_ms,manual,task_id,objective,state,notify)
        SELECT seq,?2,?3,?4,objective,?5,notify FROM issue_schedules WHERE seq=?1
        ON CONFLICT(schedule,planned_ms) WHERE manual=0 DO NOTHING",
        params![schedule,planned,manual,task,if overlaps {"overlap"} else {"queued"}])?;
    if inserted != 0
        && let Some(task) = task
    {
        let issue: String = db.query_row(
            "SELECT issue_id FROM issue_schedules WHERE seq=?",
            [schedule],
            |r| r.get(0),
        )?;
        queue_task(db, &task, &issue)?;
    }
    Ok(())
}

// Only the head of each Issue queue can take over after its current Task settles.
const READY: &str = "FROM schedule_occurrences o JOIN issue_schedules s ON s.seq=o.schedule
    WHERE o.state='queued' AND NOT EXISTS(SELECT 1 FROM issue_parks p WHERE p.issue_id=s.issue_id)
    AND NOT EXISTS(SELECT 1 FROM tasks t WHERE t.issue_id=s.issue_id
        AND t.status NOT IN ('schedule_queued','completed','failed','cancelled'))
    AND NOT EXISTS(SELECT 1 FROM tasks t JOIN task_controls c ON c.task_id=t.id
        WHERE t.issue_id=s.issue_id AND c.state='pending')
    AND NOT EXISTS(SELECT 1 FROM schedule_occurrences earlier JOIN issue_schedules es ON es.seq=earlier.schedule
        WHERE earlier.state='queued' AND es.issue_id=s.issue_id AND earlier.seq<o.seq)";

impl Store {
    pub fn release_due_schedules(&mut self) -> Result<()> {
        let now = clock(&self.db)?;
        self.release_schedules_at(now)
    }
    pub(super) fn release_schedules_at(&mut self, now: i64) -> Result<()> {
        if !self.db.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM issue_schedules WHERE state='active' AND next_ms<=?)
            OR EXISTS(SELECT 1 {READY})"
            ),
            [now],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(());
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let due=tx.prepare("SELECT seq,rule,timezone,next_ms FROM issue_schedules WHERE state='active' AND next_ms<=?
            ORDER BY next_ms,seq LIMIT 64")?.query_map([now],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,i64>(3)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut due = due
            .into_iter()
            .map(|(seq, rule, tz, cursor)| -> Result<_> {
                let calendar = Calendar::parse(&rule, &tz)?;
                let latest = calendar.latest(now)?.max(cursor);
                Ok((latest, seq, calendar))
            })
            .collect::<Result<Vec<_>>>()?;
        due.sort_by_key(|(planned, seq, _)| (*planned, *seq));
        for (planned, seq, calendar) in due {
            let recurring = matches!(calendar, Calendar::Cron(..));
            occur(&tx, seq, planned, false, recurring)?;
            let next = recurring.then(|| calendar.next(now)).transpose()?;
            tx.execute("UPDATE issue_schedules SET last_ms=?2,next_ms=?3,state=CASE WHEN ?3 IS NULL THEN 'finished' ELSE 'active' END WHERE seq=?1",params![seq,planned,next])?;
        }
        let ready = tx
            .prepare(&format!(
                "SELECT o.task_id,s.issue_id {READY} ORDER BY o.seq LIMIT 64"
            ))?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (task, issue) in ready {
            admit(&tx, &task, &issue)?
        }
        board::commit(tx)
    }
}

fn queue_task(db: &Connection, task: &str, issue: &str) -> Result<()> {
    if let Some(previous) = super::super::coordination::latest_task(db, issue)? {
        db.execute(
            "INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities,workspace_key,base_refs,requested_agent)
             SELECT ?1,issue_id,category,'schedule_queued',repo_ids,required_capabilities,workspace_key,base_refs,requested_agent
             FROM tasks WHERE id=?2",
            params![task,previous],
        )?;
    } else {
        let raw: String = db.query_row(
            "SELECT request FROM router_dispatches WHERE issue_id=?",
            [issue],
            |r| r.get(0),
        )?;
        let dispatch = work::DispatchRequest::parse(serde_json::from_str(&raw)?)?;
        work::insert_first_task(db, issue, &dispatch, task, true)?;
    }
    Ok(())
}

fn admit(db: &Connection, task: &str, issue: &str) -> Result<()> {
    let previous = super::super::coordination::latest_task(db, issue)?;
    if let Some(previous) = previous {
        db.execute(
            "UPDATE tasks SET (category,repo_ids,required_capabilities,pinned_runner_id,pinned_agent_id,
                previous_task_id,workspace_key,base_refs,requested_agent) = (
              SELECT prior.category,prior.repo_ids,prior.required_capabilities,
                coalesce(a.runner_id,prior.pinned_runner_id),coalesce(a.contract->>'$.placement.agent.id',prior.pinned_agent_id),
                prior.id,prior.workspace_key,prior.base_refs,prior.requested_agent FROM tasks prior
              LEFT JOIN runner_assignments a ON a.id=(SELECT a2.id FROM tasks t2 JOIN runner_assignments a2 ON a2.task_id=t2.id
                    WHERE t2.issue_id=prior.issue_id AND a2.state='accepted' ORDER BY t2.rowid DESC,a2.rowid DESC LIMIT 1)
              WHERE prior.id=?2) WHERE id=?1", params![task,previous],
        )?;
        super::super::coordination::move_pending(db, &previous, task)?;
    } else {
        // A recorded Issue has no admitted Owner yet. Its first start follows
        // the same live category check as an explicit start from Backlog.
        let category: String =
            db.query_row("SELECT category FROM tasks WHERE id=?", [task], |r| {
                r.get(0)
            })?;
        let catalogue = super::super::categories::read(db)?;
        if let Err(reason) = protocol::check_agent_category(&catalogue, &category, Some(true)) {
            db.execute(
                "UPDATE schedule_occurrences SET reason=? WHERE task_id=?",
                params![reason, task],
            )?;
            db.execute("UPDATE tasks SET status='failed' WHERE id=?", [task])?;
            return Ok(());
        }
        db.execute(
            "UPDATE router_dispatches SET task_id=? WHERE issue_id=? AND task_id IS NULL",
            params![task, issue],
        )?;
    }
    // Existing Owner routing orders Tasks by their insertion rowid. Join that order
    // at admission; all durable relationships, controls and receipts use the stable text ID.
    db.execute(
        "UPDATE tasks SET status='awaiting_assignment',rowid=(SELECT max(rowid)+1 FROM tasks)
         WHERE id=? AND status='schedule_queued'",
        [task],
    )?;
    db.execute(
        "UPDATE schedule_occurrences SET state='admitted',admitted=1 WHERE task_id=?",
        [task],
    )?;
    super::super::feishu_groups::deliver_unassigned(db, task)?;
    super::super::runner::freeze_task_agents(db, task)?;
    super::super::runner::assign_task(db, task)
}
