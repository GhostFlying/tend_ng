use super::Store;
use anyhow::Result;
use protocol::{HandoffContext, HandoffPhase, HandoffProof, NativeThreadBinding};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

pub fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE local_drain (singleton INTEGER PRIMARY KEY CHECK(singleton = 1), successor TEXT NOT NULL);
         CREATE VIEW local_task_intents AS
           SELECT id, assignment_id, operation, rowid FROM local_work_operations
           UNION ALL
           SELECT json_extract(item.value, '$.operation_id'), a.id, item.value, item.key - 1000000000
             FROM received_assignments a, json_each(a.contract, '$.handoff.operations') item;"
    )?;
    db.pragma_update(None, "user_version", 4)?;
    Ok(())
}

pub fn accept_drain(db: &Connection, target: &str) -> Result<()> {
    db.execute(
        "INSERT INTO local_drain VALUES (1, ?1) ON CONFLICT DO NOTHING",
        [target],
    )?;
    Ok(())
}

impl Store {
    pub fn drain_active_slots(&self) -> Result<Option<u32>> {
        Ok(self.0.query_row(
            "SELECT CASE WHEN EXISTS(SELECT 1 FROM local_drain) THEN (
                 SELECT count(*) FROM local_runs WHERE state IN ('prepared', 'running')
             ) END",
            [],
            |row| row.get(0),
        )?)
    }

    pub fn drain_finished(&self, expect_token_usage_ack: bool) -> Result<bool> {
        Ok(self.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM local_drain)
               AND NOT EXISTS(SELECT 1 FROM received_assignments WHERE execution_state NOT IN ('handed_off','rejected') OR acknowledged = 0)
               AND NOT EXISTS(SELECT 1 FROM run_outbox WHERE acknowledged = 0)
               AND (NOT ?1 OR NOT EXISTS(SELECT 1 FROM local_token_usage WHERE acknowledged = 0))
               AND (NOT EXISTS(SELECT 1 FROM local_server_features WHERE name='run_commentary')
                    OR NOT EXISTS(SELECT 1 FROM local_run_commentary WHERE confirmed=0 AND text<>''))
               AND (NOT EXISTS(SELECT 1 FROM local_server_features WHERE name='workspace_preparation')
                    OR NOT EXISTS(SELECT 1 FROM local_workspace_preparations WHERE acknowledged=0))
               AND NOT EXISTS(SELECT 1 FROM local_workspace_reclaims WHERE acknowledged = 0)",
            [expect_token_usage_ack], |row| row.get(0),
        )?)
    }

    pub fn prepare_handoffs(&mut self) -> Result<()> {
        let Some(successor) = self
            .0
            .query_row("SELECT successor FROM local_drain", [], |row| {
                row.get::<_, String>(0)
            })
            .optional()?
        else {
            return Ok(());
        };
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let candidates = {
            let mut query = tx.prepare(
                "WITH scope AS MATERIALIZED (
                    SELECT id, task_id, acknowledged, execution_state,
                        coalesce(json_extract(contract, '$.root_issue_id'), json_extract(contract, '$.parent_issue_id'), json_extract(contract, '$.issue_id')) AS root
                     FROM received_assignments
                 )
                 SELECT a.id, a.task_id, a.execution_state FROM scope a
                 WHERE a.execution_state IN ('queued','waiting','waiting_external','finished','cancelled')
                 AND NOT EXISTS(SELECT 1 FROM scope b WHERE b.root = a.root AND (
                     b.execution_state = 'active' OR b.acknowledged = 0
                       OR EXISTS(SELECT 1 FROM run_outbox o WHERE o.assignment_id = b.id AND o.acknowledged = 0)
                 )) ORDER BY a.execution_state != 'waiting_external', a.id",
            )?;
            query
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (id, task_id, state) in candidates {
            let phase = match state.as_str() {
                "queued" => HandoffPhase::Queued,
                "waiting" => HandoffPhase::Waiting,
                "waiting_external" => HandoffPhase::WaitingExternal,
                _ => HandoffPhase::Finished,
            };
            let stamp: Option<String> = tx.query_row(
                "SELECT coalesce((SELECT workspace_stamp FROM local_runs WHERE assignment_id = a.id AND turn_id IS NOT NULL
                   ORDER BY rowid DESC LIMIT 1), json_extract(a.contract, '$.handoff.workspace_stamp'))
                   FROM received_assignments a WHERE a.id = ?1", [&id], |row| row.get(0),
            )?;
            let native_thread = stopped_thread(&tx, &id)?;
            let operations = if phase == HandoffPhase::Finished {
                Vec::new()
            } else {
                let mut query = tx.prepare(&format!(
                    "SELECT o.operation FROM local_task_intents o
                     WHERE o.assignment_id = ?1 AND (
                       json_extract(o.operation, '$.action.kind') = 'delegate'
                       OR (json_extract(o.operation, '$.action.kind') = 'submit_artifact'
                         AND EXISTS (SELECT 1 FROM received_assignments a WHERE a.id = ?1
                            AND coalesce(a.contract->>'agent_role', a.contract->>'$.placement.agent.category') != 'review'))
                       OR (json_extract(o.operation, '$.action.kind') = 'request_review'
                         AND NOT EXISTS(SELECT 1 FROM local_work_operations c WHERE c.assignment_id = ?1
                           AND c.rowid > o.rowid AND c.operation->'action'->>'kind' = 'close_issue')
                         AND NOT EXISTS(SELECT 1 FROM local_issue_inputs i WHERE i.assignment_id = ?1
                           AND i.run_id IS NOT NULL AND json_extract(i.payload, '$.kind') = 'review_finished'
                           AND json_extract(i.payload, '$.review.request_id') = o.id))
                       OR ({open_attention_wait})
                       OR ({open_external_wait})
                     ) ORDER BY o.rowid",
                    open_attention_wait = super::coordination::OPEN_ATTENTION_WAIT,
                    open_external_wait = super::coordination::OPEN_EXTERNAL_WAIT,
                ))?;
                query
                    .query_map([&id], |row| row.get::<_, String>(0))?
                    .map(|raw| {
                        let mut operation: protocol::WorkOperation = serde_json::from_str(&raw?)?;
                        // Only the original wait obligation is handed to a successor.
                        // The Server owns the already accepted report dependency,
                        // just as it owns an already accepted structured proposal.
                        match &mut operation.action {
                            protocol::WorkAction::AskStageAttention { request, .. } => {
                                operation.action = protocol::WorkAction::AskAttention {
                                    request: request.clone(),
                                    proposal: None,
                                };
                            }
                            protocol::WorkAction::AskAttention { proposal, .. } => *proposal = None,
                            _ => {}
                        }
                        Ok(operation)
                    })
                    .collect::<Result<Vec<_>>>()?
            };
            let phase = if phase == HandoffPhase::Queued
                && operations
                    .iter()
                    .any(|op| matches!(op.action, protocol::WorkAction::WaitUntil { .. }))
            {
                HandoffPhase::WaitingExternal
            } else {
                phase
            };
            let proof = HandoffProof {
                id: protocol::new_id(),
                assignment_id: id.clone(),
                task_id,
                successor: successor.clone(),
                context: HandoffContext {
                    phase,
                    operations,
                    workspace_stamp: stamp.as_deref().map(serde_json::from_str).transpose()?,
                    native_thread,
                },
            };
            tx.execute("UPDATE received_assignments SET execution_state = 'handed_off', retains_workspace = 0 WHERE id = ?1", [&id])?;
            tx.execute(
                "INSERT INTO run_outbox(id, assignment_id, observation, record_kind) VALUES (?1, ?2, ?3, 'handoff')",
                params![proof.id, proof.assignment_id, serde_json::to_string(&proof)?],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

fn stopped_thread(db: &Connection, assignment: &str) -> Result<Option<NativeThreadBinding>> {
    let latest = db
        .query_row(
            &format!(
                "SELECT id, thread_id, turn_id, native_execution,
                {} AND native_terminal = 1
           FROM local_runs r WHERE assignment_id = ?1 ORDER BY rowid DESC LIMIT 1",
                super::run::COMPLETED_NATIVE_TURN
            ),
            [assignment],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, bool>(4)?,
                ))
            },
        )
        .optional()?;
    match latest {
        Some((run_id, Some(thread_id), Some(turn_id), Some(execution), true)) => {
            Ok(Some(NativeThreadBinding {
                run_id,
                thread_id,
                turn_id,
                execution: serde_json::from_str(&execution)?,
            }))
        }
        Some(_) => Ok(None),
        None => {
            let inherited: Option<String> = db.query_row(
                "SELECT json_extract(contract, '$.handoff.native_thread')
                   FROM received_assignments WHERE id = ?1",
                [assignment],
                |row| row.get(0),
            )?;
            inherited
                .as_deref()
                .map(serde_json::from_str)
                .transpose()
                .map_err(Into::into)
        }
    }
}
