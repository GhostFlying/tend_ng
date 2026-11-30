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
        "SELECT r.id, r.observation, a.id, a.runner_id, a.contract FROM tasks earlier
         JOIN task_runs r ON r.task_id = earlier.id
         JOIN runner_assignments a ON a.id = r.assignment_id AND a.task_id = earlier.id
         WHERE earlier.issue_id = ?1 AND earlier.rowid < (SELECT rowid FROM tasks WHERE id = ?2)
           AND a.state = 'accepted' AND json_extract(a.contract, '$.placement.host_id') = ?3
           AND json_extract(a.contract, '$.placement.agent.id') = ?4
           AND NOT EXISTS (SELECT 1 FROM parked_tasks WHERE task_id = ?5)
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
        // Only the newest frontier of a thread can be a candidate, even
        // when that frontier is unverified or from an incompatible launch.
        if !threads.insert(thread_id.clone())
            || !matches!(observation.phase, protocol::RunPhase::Stopped { .. })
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
