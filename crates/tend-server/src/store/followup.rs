use anyhow::Result;
use protocol::{CoordinationFollowup, FollowupNativeTurn, FollowupReport, HandoffProof, Placement};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashSet;

pub(super) fn context(
    db: &Connection,
    issue: &str,
    task: &str,
    previous_task_id: String,
    issue_state: String,
    placement: &Placement,
) -> Result<CoordinationFollowup> {
    let mut candidates = db.prepare_cached(
        "SELECT r.id, r.observation, a.id, a.runner_id, a.contract,
                t.rowid < (SELECT rowid FROM tasks WHERE id = ?2)
                AND a.state = 'accepted' AND a.contract->'$.placement'->>'host_id' IS ?3
                AND a.contract->'$.placement.agent'->>'id' IS ?4
                AND NOT EXISTS (SELECT 1 FROM parked_tasks WHERE task_id IN (t.id, ?5))
         FROM tasks t JOIN task_runs r ON r.task_id = t.id
         JOIN runner_assignments a ON a.id = r.assignment_id AND a.task_id = t.id
         WHERE t.issue_id = ?1
         ORDER BY r.rowid DESC",
    )?;
    let mut rows = candidates.query(params![
        issue,
        task,
        placement.host_id,
        placement.agent.id,
        previous_task_id,
    ])?;
    let mut threads = HashSet::new();
    let mut native_candidates = Vec::new();
    while let Some(row) = rows.next()? {
        let run_id: String = row.get(0)?;
        let observation: protocol::RunObservation =
            serde_json::from_str(row.get_ref(1)?.as_str()?)?;
        let Some(thread_id) = observation.thread_id.filter(|id| !id.is_empty()) else {
            continue;
        };
        // A newer observation fences its thread even if the Task or assignment
        // cannot supply a resume binding (for example a superseded idle wait).
        if !threads.insert(thread_id.clone())
            || !row.get::<_, bool>(5)?
            || !matches!(
                observation.phase,
                protocol::RunPhase::Stopped {
                    outcome: protocol::RunOutcome::Completed,
                    ..
                }
            )
        {
            continue;
        }
        let Some(turn_id) = observation.turn_id.filter(|id| !id.is_empty()) else {
            continue;
        };
        let mut execution = observation.stopped_execution;
        if execution.is_none() {
            // The same-Task handoff protocol already preserved proofs across
            // retirement, including for terminal assignments.
            let proof: Option<String> = db
                .query_row(
                    "SELECT proof FROM runner_handoff_proofs
                 WHERE predecessor = ?1 AND json_extract(proof, '$.assignment_id') = ?2
                   AND json_extract(proof, '$.context.native_thread.run_id') = ?3",
                    params![row.get_ref(3)?.as_str()?, row.get_ref(2)?.as_str()?, run_id],
                    |proof| proof.get(0),
                )
                .optional()?;
            if let Some(proof) = proof {
                let proof: HandoffProof = serde_json::from_str(&proof)?;
                if super::handoff::verified_native_thread(db, &proof, row.get_ref(4)?.as_str()?)? {
                    execution = proof.context.native_thread.map(|native| native.execution);
                }
            }
        }
        if execution
            .as_ref()
            .is_some_and(|stamp| stamp.host_id != placement.host_id)
        {
            continue;
        }
        native_candidates.push(FollowupNativeTurn {
            run_id,
            thread_id,
            turn_id,
            execution,
        });
    }
    let latest_report = db
        .query_row(
            "SELECT r.id, r.summary, (SELECT json_group_array(artifact_id ORDER BY rowid)
                                FROM report_artifacts WHERE report_id = r.id)
         FROM issue_reports r WHERE r.issue_id = ?1 ORDER BY r.rowid DESC LIMIT 1",
            [issue],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?
        .map(|(report_id, summary, artifacts)| -> Result<_> {
            Ok(FollowupReport {
                report_id,
                summary,
                artifact_ids: serde_json::from_str(&artifacts)?,
            })
        })
        .transpose()?;
    Ok(CoordinationFollowup {
        previous_task_id,
        issue_state,
        native_candidates,
        latest_report,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn ineligible_frontier_cannot_nominate_an_earlier_turn() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE tasks(id TEXT,issue_id TEXT);
             CREATE TABLE task_runs(id TEXT,task_id TEXT,assignment_id TEXT,observation TEXT);
             CREATE TABLE runner_assignments(id TEXT,task_id TEXT,runner_id TEXT,contract TEXT,state TEXT);
             CREATE TABLE parked_tasks(task_id TEXT);
             CREATE TABLE runner_handoff_proofs(predecessor TEXT,proof TEXT);
             CREATE TABLE issue_reports(id TEXT,issue_id TEXT,summary TEXT);
             CREATE TABLE report_artifacts(report_id TEXT,artifact_id TEXT);
             INSERT INTO tasks VALUES ('first','issue'),('frontier','issue'),('next','issue');",
        )?;
        let placement: Placement = serde_json::from_value(json!({
            "assignment_id":"assignment", "runner_id":"runner", "host_id":"host",
            "agent":{"id":"agent", "category":"implementation", "revision":"one"}
        }))?;
        let contract = json!({"placement":placement}).to_string();
        let run = |task: &str, phase: Value| -> Result<()> {
            let observation = json!({"event_id":task,"assignment_id":task,"task_id":task,
                "run_id":task,"thread_id":"thread","turn_id":task,"phase":phase});
            db.execute(
                "INSERT INTO runner_assignments VALUES (?1,?1,'runner',?2,'accepted')",
                params![task, contract],
            )?;
            db.execute(
                "INSERT INTO task_runs VALUES (?1,?1,?1,?2)",
                params![task, observation.to_string()],
            )?;
            Ok(())
        };
        let candidates = |previous: &str| -> Result<Vec<FollowupNativeTurn>> {
            Ok(context(
                &db,
                "issue",
                "next",
                previous.into(),
                "open".into(),
                &placement,
            )?
            .native_candidates)
        };
        run("first", json!({"state":"stopped", "outcome":"completed"}))?;
        assert_eq!(candidates("first")?[0].turn_id, "first");
        run("frontier", json!({"state":"stopped", "outcome":"failed"}))?;
        assert!(candidates("frontier")?.is_empty());
        db.execute(
            "UPDATE runner_assignments SET state='revoked' WHERE id='frontier'",
            [],
        )?;
        assert!(candidates("frontier")?.is_empty());
        db.execute("UPDATE task_runs SET observation=json_set(observation,'$.phase.outcome','completed') WHERE id='frontier'", [])?;
        assert!(
            candidates("frontier")?.is_empty(),
            "even a completed but ineligible tail forbids reusing its predecessor"
        );
        db.execute(
            "UPDATE runner_assignments SET state='accepted' WHERE id='frontier'",
            [],
        )?;
        assert_eq!(candidates("frontier")?[0].turn_id, "frontier");
        db.execute("INSERT INTO parked_tasks VALUES ('frontier')", [])?;
        // Even when backlog did not park the immediate predecessor, the
        // parked tail cannot supply a candidate or uncover the earlier turn.
        assert!(candidates("first")?.is_empty());
        Ok(())
    }
}
