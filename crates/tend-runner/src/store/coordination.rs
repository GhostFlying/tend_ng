use super::{Store, run::LocalRun};
use anyhow::{Result, ensure};
use codex_app::{AsyncUserMessage, ToolCall};
use protocol::{
    AgentRole, IssueDelivery, IssueInput, IssueInputCause, OwnerHistorySnapshot,
    OwnerMessageHistory, WorkAction, WorkOperation,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};

const BACKGROUND_COUNT: i64 = 32;
const BACKGROUND_BYTES: usize = 64 * 1024;

/// Background appendices carry some recent context, not the full records.
/// Callers pass newest first and do not use this on inputs for the actual Run.
pub(crate) fn bounded_background<T: serde::Serialize>(
    records: impl IntoIterator<Item = Result<T>>,
) -> Result<Vec<T>> {
    let mut remaining = BACKGROUND_BYTES - 2;
    let mut kept = Vec::new();
    for record in records.into_iter().take(BACKGROUND_COUNT as usize) {
        let record = record?;
        let bytes = serde_json::to_vec(&record)?.len() + 1;
        if bytes <= remaining {
            remaining -= bytes;
            kept.push(record);
        }
    }
    Ok(kept)
}

pub(super) fn create_tables(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE local_work_operations (
            id TEXT PRIMARY KEY,
            assignment_id TEXT NOT NULL REFERENCES received_assignments(id),
            run_id TEXT NOT NULL REFERENCES local_runs(id),
            call_id TEXT NOT NULL,
            request TEXT NOT NULL,
            operation TEXT NOT NULL,
            UNIQUE(run_id, call_id)
         );
         CREATE INDEX work_operations_by_assignment ON local_work_operations(assignment_id);
         CREATE TABLE local_issue_inputs (
            id TEXT PRIMARY KEY,
            assignment_id TEXT NOT NULL REFERENCES received_assignments(id),
            child_issue_id TEXT NOT NULL,
            payload TEXT NOT NULL,
            run_id TEXT REFERENCES local_runs(id)
         );
         CREATE INDEX local_pending_issue_inputs ON local_issue_inputs(assignment_id) WHERE run_id IS NULL;
         CREATE INDEX local_inputs_by_run ON local_issue_inputs(run_id);
         CREATE INDEX local_child_facts ON local_issue_inputs(assignment_id, child_issue_id);",
    )?;
    Ok(())
}

pub(super) fn migrate_input_order(db: &Connection) -> Result<()> {
    db.execute_batch(
        "ALTER TABLE local_issue_inputs ADD COLUMN order_seq INTEGER;
         PRAGMA user_version = 12;",
    )?;
    Ok(())
}

impl Store {
    pub(crate) fn owner_history_context(
        &self,
        run: &LocalRun,
        verified: Option<&OwnerHistorySnapshot>,
    ) -> Result<(
        Vec<OwnerMessageHistory>,
        Vec<crate::owner_input::UnverifiedHistoryReference>,
    )> {
        // A concurrent sync can fill a previously unknown source. Use one
        // snapshot so it cannot disappear from both the known and unknown set.
        let tx = self.0.unchecked_transaction()?;
        let history = self.owner_message_history(run, verified)?;
        let gaps = self.unverified_owner_tail(run, verified)?;
        tx.commit()?;
        Ok((history, gaps))
    }

    fn unverified_owner_tail(
        &self,
        run: &LocalRun,
        verified: Option<&OwnerHistorySnapshot>,
    ) -> Result<Vec<crate::owner_input::UnverifiedHistoryReference>> {
        let mut query = self.0.prepare_cached(
            "SELECT i.id, i.payload->'message'->>'id', r.id
             FROM local_runs r JOIN local_issue_inputs i ON i.run_id=r.id
             WHERE r.assignment_id=?1 AND r.id!=?2 AND r.turn_id IS NOT NULL
               AND r.rowid > coalesce((SELECT rowid FROM local_runs WHERE id=?4 AND assignment_id=?1), 0)
               AND i.child_issue_id=?3 AND i.payload->>'kind'='issue_message'
               AND i.payload->'message'->>'owner_source' IS NULL
               AND (i.payload->'message'->>'kind'='relay'
                    OR (i.payload->'message'->>'kind'='user' AND i.payload->'message'->>'author'!='user'))
             ORDER BY i.rowid DESC LIMIT 8",
        )?;
        let mut refs = query
            .query_map(
                params![
                    run.assignment.placement.assignment_id,
                    run.id,
                    run.assignment.issue_id,
                    verified.and_then(|snapshot| snapshot.frontier_run_id.as_deref()),
                ],
                |row| {
                    Ok(crate::owner_input::UnverifiedHistoryReference {
                        input_id: row.get(0)?,
                        issue_message_id: row.get(1)?,
                        run_id: row.get(2)?,
                    })
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        refs.reverse();
        Ok(refs)
    }

    fn owner_message_history(
        &self,
        run: &LocalRun,
        verified: Option<&OwnerHistorySnapshot>,
    ) -> Result<Vec<OwnerMessageHistory>> {
        let exclude = run
            .inputs
            .iter()
            .filter_map(OwnerMessageHistory::from_input)
            .map(|item| item.source)
            .collect::<Vec<_>>();
        let mut query = self.0.prepare_cached(
            "SELECT i.payload FROM local_runs r JOIN local_issue_inputs i ON i.run_id = r.id
             WHERE r.assignment_id = ?1 AND r.id != ?2 AND r.turn_id IS NOT NULL
               AND r.rowid > coalesce((SELECT rowid FROM local_runs WHERE id=?4 AND assignment_id=?1), 0)
               AND i.child_issue_id = ?3 AND ((i.payload->>'kind' = 'issue_message'
               AND (i.payload->'message'->'owner_source'->>'origin' IN ('issue_user','chat_user','feishu_owner')
                    OR (i.payload->'message'->'owner_source' IS NULL
                        AND i.payload->'message'->>'kind' = 'user' AND i.payload->'message'->>'author' = 'user')))
                    OR (i.payload->>'kind'='codebase_review_comment' AND i.payload->'review_message'->'owner_source'->>'origin'='feishu_owner'))
             ORDER BY i.rowid DESC",
        )?;
        let local = query.query_map(
            params![
                run.assignment.placement.assignment_id,
                run.id,
                run.assignment.issue_id,
                verified.and_then(|snapshot| snapshot.frontier_run_id.as_deref()),
            ],
            |row| row.get::<_, String>(0),
        )?;
        let local = local.filter_map(|raw| {
            (|| -> Result<_> {
                let input = serde_json::from_str(&raw?)?;
                Ok(OwnerMessageHistory::from_input(&input))
            })()
            .transpose()
        });
        let snapshot = verified
            .map_or(&run.assignment.owner_message_history, |snapshot| {
                &snapshot.messages
            })
            .iter()
            .rev()
            .cloned()
            .map(Ok);
        protocol::owner_message_history(local.chain(snapshot), &exclude)
    }

    pub(crate) fn owner_original(
        &self,
        run: &LocalRun,
        selected: &OwnerMessageHistory,
    ) -> Result<Option<OwnerMessageHistory>> {
        let payload: Option<String> = self
            .0
            .query_row(
                "SELECT i.payload FROM local_issue_inputs i JOIN local_runs r ON r.id=i.run_id
             JOIN received_assignments a ON a.id=r.assignment_id
             WHERE i.id=?1 AND r.id!=?2 AND r.turn_id IS NOT NULL AND i.child_issue_id=?3
               AND a.contract->>'issue_id'=?3",
                params![selected.input_id, run.id, run.assignment.issue_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(payload) = payload else {
            return Ok(None);
        };
        let input = serde_json::from_str(&payload)?;
        Ok(OwnerMessageHistory::from_input(&input).filter(|original| {
            original.issue_message_id == selected.issue_message_id
                && original.source == selected.source
        }))
    }

    pub fn coordination_context(
        &self,
        run: &LocalRun,
        resumed: bool,
        review_artifact: Option<&std::path::Path>,
        history: &crate::owner_input::History,
    ) -> Result<Option<String>> {
        let owner = run.assignment.uses_owner_input();
        let review = run.assignment.role() == Some(AgentRole::Review);
        let followup = run.assignment.followup.as_ref();
        let external_group = if !run.inputs.is_empty() {
            run.inputs
                .iter()
                .any(IssueInput::has_external_feishu_source)
                || history.external_handoff
        } else if followup.is_some() {
            history
                .messages
                .last()
                .is_some_and(|m| m.external_feishu_group)
        } else {
            run.assignment.feishu_group_source
        };
        let delegations = if resumed {
            Vec::new()
        } else {
            let mut statement = self.0.prepare(
                "SELECT operation FROM local_task_intents
             WHERE (assignment_id = ?1 OR assignment_id IN (
                SELECT id FROM received_assignments WHERE task_id = ?2
             )) AND json_extract(operation, '$.action.kind') IN ('delegate', 'request_review')
             ORDER BY rowid DESC LIMIT ?3",
            )?;
            let previous = followup.map(|followup| followup.previous_task_id.as_str());
            let delegations = statement
                .query_map(
                    params![
                        run.assignment.placement.assignment_id,
                        previous,
                        if owner { BACKGROUND_COUNT } else { -1 },
                    ],
                    |row| row.get::<_, String>(0),
                )?
                .map(|value| Ok(serde_json::from_str::<WorkOperation>(&value?)?));
            let mut delegations = if owner {
                bounded_background(delegations)?
            } else {
                delegations.collect::<Result<Vec<_>>>()?
            };
            delegations.reverse();
            delegations
        };
        // A replacement session also needs the previous inputs and accepted
        // operations, without repeating large histories on native reuse.
        let recovery = if !resumed {
            let mut query = self.0.prepare(
                "SELECT payload FROM local_issue_inputs
                 WHERE assignment_id = ?1 AND run_id IS NOT NULL AND run_id != ?2
                   AND (NOT ?3 OR NOT coalesce(payload->>'kind' = 'issue_message' AND
                        (payload->'message'->'owner_source'->>'origin' IN ('issue_user','chat_user','feishu_owner')
                         OR (payload->'message'->'owner_source' IS NULL
                             AND payload->'message'->>'kind' = 'user' AND payload->'message'->>'author' = 'user')), 0))
                 ORDER BY rowid DESC LIMIT 32",
            )?;
            let prior = query
                .query_map(
                    params![run.assignment.placement.assignment_id, run.id, owner],
                    |row| row.get::<_, String>(0),
                )?
                .filter_map(|raw| {
                    (|| -> Result<_> {
                        let input: IssueInput = serde_json::from_str(&raw?)?;
                        Ok((!history
                            .messages
                            .iter()
                            .any(|item| item.input_id == input.input_id)
                            && !history
                                .unverified
                                .iter()
                                .any(|item| item.input_id == input.input_id))
                        .then_some(input))
                    })()
                    .transpose()
                });
            let prior = if owner {
                bounded_background(prior)?
            } else {
                prior.collect::<Result<Vec<_>>>()?
            };
            let mut query = self.0.prepare(
                "SELECT operation FROM local_task_intents WHERE assignment_id = ?1 AND
                 json_extract(operation, '$.action.kind') != 'observe_subagent'
                 ORDER BY rowid DESC LIMIT 32",
            )?;
            let receipts = query
                .query_map([&run.assignment.placement.assignment_id], |row| {
                    row.get::<_, String>(0)
                })?
                .map(|raw| Ok(serde_json::from_str::<WorkOperation>(&raw?)?));
            let receipts = if owner {
                bounded_background(receipts)?
            } else {
                receipts.collect::<Result<Vec<_>>>()?
            };
            // A tool catalogue change starts a replacement native thread.
            // A still-unanswered question can be older than the recovery
            // receipt window, so carry its stable ID separately.
            let mut query = self.0.prepare(&format!(
                "SELECT o.id, substr(o.operation->>'$.action.request.question', 1, 512), o.rowid < 0,
                        o.operation->>'$.action.report_id', json_extract(local.request, '$[1].report_review')
                 FROM local_task_intents o LEFT JOIN local_work_operations local ON local.id=o.id
                 WHERE o.assignment_id = ?1 AND ({OPEN_ATTENTION_WAIT})
                   AND json_extract(o.operation, '$.action.proposal') IS NULL
                 ORDER BY o.rowid DESC LIMIT ?2",
            ))?;
            let mut pending = query
                .query_map(
                    params![
                        run.assignment.placement.assignment_id,
                        if owner { BACKGROUND_COUNT } else { -1 }
                    ],
                    |row| {
                        let mut question = serde_json::json!({
                            "attention_id": row.get::<_, String>(0)?,
                            "question": row.get::<_, String>(1)?,
                            // Older handoff proofs carry only the wait and omit
                            // proposal details. Do not claim the kind is known.
                            "kind": if row.get::<_, bool>(2)? { "unverified" } else { "ordinary" },
                        });
                        if let Some(report) = row.get::<_, Option<String>>(3)? {
                            question["after_report_id"] = report.into();
                            if row.get::<_, Option<bool>>(4)? == Some(true) {
                                question["report_review"] = true.into();
                            }
                        }
                        Ok(question)
                    },
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            pending.reverse();
            let pending = if owner {
                bounded_background(pending.into_iter().map(Ok))?
            } else {
                pending
            };
            (!prior.is_empty() || !receipts.is_empty() || !pending.is_empty()).then(|| {
                serde_json::json!({
                    "prior_inputs_recent_first": prior,
                    "prior_receipts_recent_first": receipts,
                    "pending_owned_attentions": pending,
                })
            })
        } else {
            None
        };
        if !review
            && run.assignment.scheduled.is_none()
            && !external_group
            && run.inputs.is_empty()
            && followup.is_none()
            && recovery.is_none()
            && review_artifact.is_none()
            && history.messages.is_empty()
            && history.unverified.is_empty()
            && history.coverage != Some("local_only")
        {
            return Ok(None);
        }
        let mut snapshot = serde_json::json!({
            "previous_delegations": delegations,
            "followup": followup.map(|followup| serde_json::json!({
                "previous_task_id": followup.previous_task_id,
                "issue_state_before_assignment": followup.issue_state,
            })),
            "latest_issue_report": if owner {
                bounded_background(followup.filter(|_| !resumed).and_then(|f| f.latest_report.as_ref()).map(Ok))?.pop()
            } else {
                followup.filter(|_| !resumed).and_then(|f| f.latest_report.as_ref())
            },
            "recovery": recovery,
            "bound_review_artifact": review_artifact,
        });
        if !resumed
            && !review
            && let Some(followup) = followup
            && !followup.native_candidates.is_empty()
        {
            let candidates: Vec<_> = followup.native_candidates.iter().take(BACKGROUND_COUNT as usize)
                .map(|candidate| serde_json::json!({"run_id":candidate.run_id, "thread_id":candidate.thread_id, "turn_id":candidate.turn_id}))
                .collect();
            snapshot["followup"]["native_candidates"] = serde_json::json!(candidates);
        }
        if resumed {
            let fields = snapshot.as_object_mut().expect("coordination records");
            fields.remove("previous_delegations");
            fields.remove("followup");
            fields.retain(|_, value| !value.is_null());
        }
        let records = if owner {
            // Serialization order matters to the reader, not just the JSON
            // keys: history precedes all inputs for the actual new Run.
            #[derive(serde::Serialize)]
            struct OwnerContext<'a> {
                #[serde(flatten)]
                background: serde_json::Value,
                #[serde(skip_serializing_if = "Option::is_none")]
                owner_history_coverage: Option<&'static str>,
                #[serde(skip_serializing_if = "Option::is_none")]
                original_owner_message: Option<serde_json::Value>,
                #[serde(skip_serializing_if = "<[OwnerMessageHistory]>::is_empty")]
                prior_owner_messages: &'a [OwnerMessageHistory],
                #[serde(skip_serializing_if = "<[_]>::is_empty")]
                unverified_local_history: &'a [crate::owner_input::UnverifiedHistoryReference],
                current_inputs: &'a [IssueInput],
            }
            serde_json::to_string(&OwnerContext {
                background: snapshot,
                owner_history_coverage: history.coverage,
                original_owner_message: history.original_reference(),
                prior_owner_messages: &history.messages,
                unverified_local_history: &history.unverified,
                current_inputs: &run.inputs,
            })?
        } else {
            let mut snapshot = snapshot;
            snapshot["child_inputs"] = serde_json::to_value(&run.inputs)?;
            snapshot.to_string()
        };
        let mut directions = vec!["Read these durable coordination records."];
        if run.assignment.scheduled.is_some() {
            directions.push("For scheduled_occurrence, work.objective is the fixed authorized instruction for this occurrence. Complete it once and keep the long-lived Issue open for future occurrences; time passing grants no further authority.");
        }
        if external_group {
            directions.push(include_str!("../../../../docs/roles/owner-turn-input.md").trim());
        }
        if !resumed
            && !review
            && run.assignment.scheduled.is_none()
            && followup.is_some_and(|f| f.issue_state != "open")
        {
            directions.push(include_str!("../../../../docs/roles/owner-followup.md").trim());
        }
        directions.extend(history.guidance().into_iter().flatten());
        Ok(Some(format!("{}\n{records}", directions.join(" "))))
    }

    fn settled_predecessor_review(
        &self,
        run: &LocalRun,
        task: &str,
    ) -> Result<Option<(String, protocol::TendReview)>> {
        // An assignment can be issued before the old review stops, even
        // though this Run cannot start in the directory until it has stopped.
        // Resolve that exact local round without treating it as a new input.
        let stopped: Option<String> = self.0.query_row(
            "SELECT r.id FROM received_assignments a JOIN local_runs r ON r.assignment_id=a.id
             WHERE a.id=(SELECT id FROM received_assignments WHERE task_id=?1 AND execution_state!='rejected'
                         ORDER BY rowid DESC LIMIT 1)
               AND a.execution_state='finished' AND r.state='stopped'
             ORDER BY r.rowid DESC LIMIT 1",
            [task], |row| row.get(0),
        ).optional()?;
        let Some(stopped) = stopped else {
            return Ok(None);
        };
        let assignment = self.load_run(&stopped)?.assignment;
        let Some(review) = assignment.review else {
            return Ok(None);
        };
        let workspace = run.assignment.workspace_path();
        if review.author_task_id == run.assignment.task_id
            || review.author_issue_id != run.assignment.issue_id
            || review.author_workspace.as_deref() != Some(workspace.as_str())
        {
            return Ok(None);
        }
        let latest: Option<String> = self.0.query_row(
            "SELECT o.id FROM local_task_intents o JOIN received_assignments a ON a.id=o.assignment_id
             JOIN local_workspace_paths path ON path.id=a.id
             WHERE a.contract->>'issue_id'=?1 AND path.own_path=?3 AND a.task_id!=?4
                AND o.operation->'action'->>'kind'='request_review'
                AND o.operation->'action'->>'task_id'=?2
                AND NOT EXISTS(SELECT 1 FROM local_issue_inputs i WHERE i.id=o.id
                               AND i.payload->>'kind'='review_finished')
             ORDER BY a.rowid DESC, o.rowid DESC LIMIT 1",
            params![run.assignment.issue_id, task, workspace, run.assignment.task_id], |row| row.get(0),
        ).optional()?;
        if latest.is_some_and(|id| id != review.request_id) {
            return Ok(None);
        }
        Ok(Some((assignment.issue_id, review)))
    }

    pub fn accept_operation(
        &mut self,
        run: &LocalRun,
        call: &ToolCall,
        config: &crate::config::Config,
        build: impl FnOnce(&str) -> Result<WorkAction>,
    ) -> Result<Option<WorkOperation>> {
        let request = serde_json::to_string(&(&call.tool, &call.arguments))?;
        let prior = self.0.query_row(
            "SELECT request, operation FROM local_work_operations WHERE run_id = ?1 AND call_id = ?2
             UNION ALL
             SELECT r.request, o.operation FROM local_report_review_replays r
             JOIN local_work_operations o ON o.id=r.operation_id WHERE r.run_id=?1 AND r.call_id=?2",
            params![run.id, call.call_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        ).optional()?;
        if let Some((saved, operation)) = prior {
            return if saved == request {
                Ok(Some(serde_json::from_str(&operation)?))
            } else {
                Ok(None)
            };
        }

        let operation_id = protocol::new_id();
        let mut action = build(&operation_id)?;
        if run.assignment.parent_issue_id.is_some()
            && matches!(
                action,
                WorkAction::Delegate { .. }
                    | WorkAction::ReportIssue { .. }
                    | WorkAction::ForwardIssueMessage { .. }
                    | WorkAction::EscalateAttention { .. }
                    | WorkAction::AnswerChildAttention { .. }
            )
        {
            ensure!(
                self.server_feature("recursive_issue_trees")?,
                "Server has not advertised recursive Issue trees"
            );
        }
        let assignment_id = &run.assignment.placement.assignment_id;
        if let WorkAction::RequestReview {
            issue_id,
            task_id,
            candidate,
            rereview: true,
            ..
        } = &mut action
        {
            let prior: Option<String> = self.0.query_row(
                "SELECT payload FROM local_issue_inputs WHERE assignment_id = ?1 AND run_id IS NOT NULL
                  AND json_extract(payload, '$.kind') = 'review_finished' AND json_extract(payload, '$.child_task_id') = ?2
                  AND id != payload->'review'->>'request_id'
                 ORDER BY rowid DESC LIMIT 1",
                params![assignment_id, task_id.as_str()], |row| row.get(0),
            ).optional()?;
            let local: Option<IssueInput> =
                prior.as_deref().map(serde_json::from_str).transpose()?;
            let history = || {
                run.assignment.review_history.iter().filter_map(|input| {
                    if input.child_task_id == *task_id
                        && let protocol::IssueInputCause::ReviewFinished { review, .. } =
                            &input.cause
                    {
                        Some((&input.child_issue_id, review))
                    } else {
                        None
                    }
                })
            };
            let reference = if let Some(IssueInput {
                child_issue_id,
                cause: protocol::IssueInputCause::ReviewFinished { review, .. },
                ..
            }) = local
            {
                Some((child_issue_id, review))
            } else {
                // A stopped local round not yet present in the immutable
                // assignment history supersedes that earlier snapshot.
                self.settled_predecessor_review(run, task_id)?
                    .filter(|(_, local)| {
                        !history().any(|(_, saved)| saved.request_id == local.request_id)
                    })
                    .or_else(|| {
                        history()
                            .next()
                            .map(|(issue, review)| (issue.clone(), review.clone()))
                    })
            };
            let Some((target, review)) = reference else {
                anyhow::bail!("Use the Review Task ID from a completed review of this Issue");
            };
            ensure!(
                review.author_issue_id == run.assignment.issue_id
                    && review.author_workspace.as_deref()
                        == Some(run.assignment.workspace_path().as_str())
                    && review.candidate != *candidate,
                "Submit a new candidate for a review of this Issue in the same workspace"
            );
            *issue_id = target;
            let requests = self.0.prepare(
                "SELECT operation FROM local_work_operations WHERE run_id = ?1 AND json_extract(operation, '$.action.kind') = 'request_review'
                     AND json_extract(operation, '$.action.task_id') = ?2",
            )?.query_map(params![run.id, task_id.as_str()], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if let Some(original) = requests.first() {
                let original: WorkOperation = serde_json::from_str(original)?;
                ensure!(
                    original.action == action,
                    "This Run already requested a round on that Review Task"
                );
                return Ok(Some(original));
            }
        }
        if let WorkAction::DeliverReview {
            request_id: Some(request),
            result,
        } = &action
        {
            let prior: Option<String> = self
                .0
                .query_row(
                    "SELECT operation FROM local_work_operations WHERE assignment_id = ?1
                  AND json_extract(operation, '$.action.kind') = 'deliver_review'
                  AND json_extract(operation, '$.action.request_id') = ?2 ORDER BY rowid LIMIT 1",
                    params![assignment_id, request],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(prior) = prior {
                let prior: WorkOperation = serde_json::from_str(&prior)?;
                ensure!(
                    matches!(&prior.action, WorkAction::DeliverReview { result: original, .. } if original == result),
                    "The original round already has a different recorded conclusion"
                );
                return Ok(Some(prior));
            }
        }
        if let WorkAction::RequestReview { candidate, .. } = &action
            && let Some(id) = candidate.strip_prefix("artifact:")
        {
            ensure!(protocol::valid_id(id) && self.0.query_row(
                "SELECT EXISTS(SELECT 1 FROM local_task_intents o JOIN received_assignments a ON a.id = o.assignment_id
                   WHERE o.id = ?1 AND a.task_id = ?2 AND json_extract(o.operation, '$.action.kind') = 'submit_artifact')",
                params![id, run.assignment.task_id], |row| row.get::<_, bool>(0),
            )?, "Select an immutable artifact submitted by this Task");
        }
        if let WorkAction::WatchExternal {
            condition,
            mode: protocol::WatchMode::Wait,
        } = &action
            && !condition.requires_fresh_wait()
            && (condition.head_sha.is_some()
                || condition.event == protocol::ExternalKind::Pull && condition.state == "merged")
        {
            let mut saved = self.0.prepare(
                "SELECT payload FROM local_issue_inputs WHERE assignment_id = ?1
                 AND json_extract(payload, '$.kind') = 'external_fact' ORDER BY rowid DESC",
            )?;
            let observations = saved
                .query_map([&run.assignment.placement.assignment_id], |row| {
                    row.get::<_, String>(0)
                })?;
            for observed in observations {
                let input: IssueInput = serde_json::from_str(&observed?)?;
                if let protocol::IssueInputCause::ExternalFact {
                    fact_id,
                    fact,
                    error: None,
                    ..
                } = input.cause
                    && condition.matches(&fact)
                {
                    action = WorkAction::ConfirmExternal { fact_id, fact };
                    break;
                }
            }
        }
        if let WorkAction::RecordReview { review } = &action {
            let confirmed = self.0.query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM local_work_operations o JOIN received_assignments a ON a.id = o.assignment_id
                     WHERE json_extract(a.contract, '$.issue_id') = ?1
                       AND json_extract(o.operation, '$.action.kind') = 'observe_subagent'
                       AND EXISTS(SELECT 1 FROM json_each(o.operation, '$.action.observation.receiverThreadIds') child
                                  WHERE child.value = ?2))",
                params![run.assignment.issue_id, review.child_thread_id], |row| row.get::<_, bool>(0),
            )?;
            ensure!(confirmed, "Reference a child thread observed in this Issue");
        }
        let inherited = run.assignment.inherited_owner_refs.as_ref();
        if let WorkAction::ForwardIssueMessage {
            child_issue_id,
            message_id,
        } = &action
        {
            let known = self.0.query_row(
                "SELECT (EXISTS(
                   SELECT 1 FROM local_issue_inputs i JOIN received_assignments a ON a.id = i.assignment_id
                   WHERE json_extract(i.payload, '$.message.id') = ?1
                     AND json_extract(i.payload, '$.message.issue_id') = ?3
                     AND json_extract(i.payload, '$.message.kind') IN ('user', 'relay')
                     AND json_extract(a.contract, '$.issue_id') = ?3
                ) OR ?4) AND (EXISTS(
                   SELECT 1 FROM local_task_intents o JOIN received_assignments a ON a.id = o.assignment_id
                   WHERE json_extract(o.operation, '$.action.kind') IN ('delegate','request_review')
                     AND json_extract(o.operation, '$.action.issue_id') = ?2
                     AND json_extract(a.contract, '$.issue_id') = ?3
                ) OR ?5)",
                params![message_id, child_issue_id, run.assignment.issue_id,
                    inherited.is_some_and(|refs|refs.messages.contains(message_id)),
                    inherited.is_some_and(|refs|refs.children.contains(child_issue_id))],
                |row| row.get::<_, bool>(0),
            )?;
            ensure!(
                known,
                "Forward a user message received by this Issue to one of its work children"
            );
        }
        if matches!(
            action,
            WorkAction::PostIssueMessage {
                independent: true,
                ..
            }
        ) {
            ensure!(
                run.assignment.owns_root() && self.server_feature("independent_group_posts")?,
                "Independent work-group posts require a top-level Owner and Server support"
            );
        }
        if let WorkAction::PostIssueMessage {
            reply_to: Some(reply),
            ..
        } = &mut action
        {
            // Normalize the optional Chat alias to one real input. A single
            // user message can answer several Attentions, so never guess one.
            let attention_input =
                if run.assignment.owns_root() && self.server_feature("inline_investigations")? {
                    let mut stmt = self.0.prepare(
                        "SELECT i.id FROM local_issue_inputs i
                    JOIN received_assignments a ON a.id=i.assignment_id
                    WHERE a.contract->>'issue_id'=?1 AND i.payload->>'kind'='attention_answered'
                      AND (i.id=?2 OR i.payload->>'user_message_id'=?2)
                    ORDER BY i.id=?2 DESC LIMIT 2",
                    )?;
                    let inputs = stmt
                        .query_map(params![run.assignment.issue_id, reply.as_str()], |r| {
                            r.get::<_, String>(0)
                        })?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    ensure!(
                        inputs.len() < 2 || inputs[0] == *reply,
                        "Use the specific answered Attention input_id"
                    );
                    inputs.into_iter().next()
                } else {
                    None
                };
            if let Some(input) = attention_input {
                *reply = input;
            } else {
                let known: bool = self.0.query_row(
                    "SELECT EXISTS(
                       SELECT 1 FROM local_issue_inputs i JOIN received_assignments a ON a.id = i.assignment_id
                       WHERE (i.payload->'message'->>'id'=?1 OR i.payload->'review_message'->>'id'=?1
                            OR (i.id=?1 AND i.payload->'comment'->'feishu_source' IS NOT NULL AND ?3))
                          AND json_extract(a.contract, '$.issue_id') = ?2
                       UNION ALL
                       SELECT 1 FROM local_task_intents o JOIN received_assignments a ON a.id = o.assignment_id
                       WHERE o.id = ?1 AND json_extract(o.operation, '$.action.kind') IN ('post_issue_message','publish_investigation')
                         AND json_extract(a.contract, '$.issue_id') = ?2
                    )", params![reply.as_str(), run.assignment.issue_id,self.server_feature("review_group_replies")?], |row| row.get(0),
                )?;
                ensure!(known, "Reply to a message received or posted by this Issue");
            }
        }
        let review_reply = match &action {
            WorkAction::ReportIssue { reply_to, .. } => reply_to.as_ref(),
            WorkAction::AskAttention { request, .. }
            | WorkAction::AskStageAttention { request, .. } => request.reply_to.as_ref(),
            _ => None,
        };
        if let Some(id) = review_reply {
            ensure!(
                self.server_feature("review_group_replies")?,
                "Server has not advertised review group replies"
            );
            let known=self.0.query_row("SELECT EXISTS(SELECT 1 FROM local_issue_inputs i JOIN received_assignments a ON a.id=i.assignment_id
                WHERE a.contract->>'issue_id'=?2 AND (
                    (coalesce(i.payload->'message',i.payload->'review_message')->>'id'=?1
                     AND coalesce(i.payload->'message',i.payload->'review_message')->>'issue_id'=?2
                     AND coalesce(i.payload->'message',i.payload->'review_message')->'feishu_review_source' IS NOT NULL)
                    OR (i.id=?1 AND i.payload->>'child_issue_id'=?2 AND i.payload->'comment'->'feishu_source' IS NOT NULL)))",params![id,run.assignment.issue_id],|r|r.get::<_,bool>(0))?;
            ensure!(
                known,
                "Use the original review message received by this Issue"
            );
        }
        if let WorkAction::EscalateAttention { attention_id }
        | WorkAction::AnswerChildAttention { attention_id, .. } = &action
        {
            let known = self.0.query_row(
                "SELECT EXISTS(SELECT 1 FROM local_issue_inputs i JOIN received_assignments a ON a.id = i.assignment_id
                    WHERE i.payload->>'attention_id' = ?1 AND i.payload->>'kind' = 'attention_requested'
                    AND json_extract(a.contract, '$.issue_id') = ?2)",
                params![attention_id, run.assignment.issue_id], |row| row.get::<_, bool>(0),
            )?;
            ensure!(
                known || inherited.is_some_and(|refs| refs.attentions.contains(attention_id)),
                "Question {attention_id} has not been received by this Issue"
            );
        }
        if let WorkAction::ReportIssue { artifact_ids, .. }
        | WorkAction::PublishInvestigation { artifact_ids, .. } = &action
        {
            let mut known = self.0.prepare(
                "SELECT EXISTS(SELECT 1 FROM local_issue_inputs i JOIN received_assignments a ON a.id = i.assignment_id
                 WHERE a.contract->>'issue_id' = ?2 AND ((i.id=?1 AND i.payload->>'kind'='artifact_available')
                    OR (i.payload->>'kind'='child_report' AND EXISTS(
                        SELECT 1 FROM json_each(i.payload,'$.artifacts') f WHERE f.value->>'id'=?1)))
                 UNION ALL
                 SELECT 1 FROM local_task_intents o JOIN received_assignments a ON a.id = o.assignment_id
                 WHERE o.id = ?1 AND json_extract(o.operation, '$.action.kind') = 'submit_artifact'
                 AND json_extract(a.contract, '$.issue_id') = ?2)",
            )?;
            for id in artifact_ids {
                ensure!(
                    inherited.is_some_and(|refs| refs.artifacts.contains(id))
                        || known.query_row(params![id, run.assignment.issue_id], |row| row
                            .get::<_, bool>(0))?,
                    "Delivery {id} was neither submitted nor received by this Issue"
                );
            }
        }
        if let WorkAction::AskStageAttention {
            report_id,
            investigation_review,
            ..
        } = &mut action
        {
            let report_id = report_id.as_str();
            let inherited = run
                .assignment
                .investigation
                .as_ref()
                .filter(|c| c.message_id == report_id);
            let inline: bool = self.0.query_row("SELECT EXISTS(SELECT 1 FROM local_work_operations o
                JOIN received_assignments a ON a.id=o.assignment_id WHERE o.id=? AND a.contract->>'issue_id'=?
                AND o.operation->'action'->>'kind'='publish_investigation')", params![report_id, run.assignment.issue_id],
                |r| r.get(0))?;
            *investigation_review =
                (inline || inherited.is_some()) && call.arguments["report_review"] == true;
            if *investigation_review
                && let Some(id) = inherited.and_then(|c| c.review_attention_id.as_ref())
            {
                anyhow::bail!(
                    "The saved investigation already has review Attention {id}. Use that original receipt."
                );
            }
            let known = self.0.query_row(
                "SELECT EXISTS(SELECT 1 FROM local_work_operations o JOIN received_assignments a ON a.id = o.assignment_id
                 WHERE o.id = ?1 AND a.task_id = ?2 AND json_extract(o.operation, '$.action.kind') IN ('report_issue','publish_investigation'))",
                params![report_id, run.assignment.task_id],
                |row| row.get::<_, bool>(0),
            )?;
            ensure!(
                known || inline || inherited.is_some(),
                "Reference the report operation returned by this Task"
            );
        }
        if let WorkAction::AskAttention {
            proposal: Some(proposal),
            ..
        } = &action
        {
            let known = self.0.query_row(
                "SELECT EXISTS(SELECT 1 FROM local_work_operations o JOIN received_assignments a ON a.id = o.assignment_id
                 WHERE o.id = ?1 AND a.task_id = ?2 AND json_extract(o.operation, '$.action.kind') = 'report_issue'
                 AND EXISTS (SELECT 1 FROM json_each(o.operation, '$.action.artifact_ids') WHERE value = ?3))",
                params![proposal.report_id, run.assignment.task_id, proposal.artifact_id],
                |row| row.get::<_, bool>(0),
            )?;
            ensure!(
                known,
                "Select the Markdown attachment of a report returned by this Task"
            );
        }
        if let WorkAction::Delegate {
            category,
            additional_work_reason: Some(reason),
            ..
        } = &action
        {
            ensure!(
                self.server_feature("additional_work_delegation")?
                    && run.assignment.can_delegate()
                    && run.assignment.role() == Some(protocol::AgentRole::Work)
                    && protocol::valid_additional_work_reason(reason),
                "Additional-work delegation requires a supported implementation Owner, a new implementation objective, and a reason describing its separate acceptance"
            );
            ensure!(
                self.agent_categories()?
                    .iter()
                    .any(|entry| entry.id == *category && entry.role == protocol::AgentRole::Work),
                "Additional work must be delegated to a Work category"
            );
        }
        // Repository availability can require running git. Sample it before taking
        // the SQLite writer, then select against this snapshot only after saving intent.
        let admission_context = match &action {
            WorkAction::Delegate { .. }
            | WorkAction::RequestReview {
                rereview: false, ..
            } => {
                let directory = self.capabilities()?;
                let profile = config.registered_profile(0, &directory)?;
                Some((
                    self.saved_agent_categories()?,
                    self.server_feature("task_model_requirements")?,
                    profile,
                    directory,
                ))
            }
            _ => None,
        };
        let mut operation = WorkOperation {
            admission: None,
            operation_id,
            assignment_id: run.assignment.placement.assignment_id.clone(),
            run_id: run.id.clone(),
            action,
        };
        let mut serialized = serde_json::to_string(&operation)?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // A replacement native turn can rephrase the review or supply a new call ID.
        // Keep this identity local to admission: the Server already reconciles the
        // returned operation ID and publishes it after the referenced report.
        if let WorkAction::PublishInvestigation { corrects, .. } = &operation.action {
            ensure!(
                run.assignment.owns_root() && super::server_feature(&tx, "inline_investigations")?,
                "Publishing an inline investigation requires a top-level Owner and Server support"
            );
            let inherited = run.assignment.investigation.as_ref();
            if let Some(receipt) = inherited
                && corrects.is_none()
            {
                anyhow::bail!(
                    "The Issue already has saved investigation {}. Reuse it or explicitly correct it.",
                    receipt.message_id
                );
            }
            if let Some(previous) = corrects {
                ensure!(inherited.is_some_and(|c| c.message_id == *previous) || tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM local_work_operations o JOIN received_assignments a ON a.id=o.assignment_id
                     WHERE a.task_id=? AND o.id=? AND o.operation->'action'->>'kind'='publish_investigation')",
                    params![run.assignment.task_id, previous], |r| r.get::<_,bool>(0))?,
                    "Correct a saved investigation conclusion of this Task");
            }
            let prior: Option<String> = tx.query_row(
                "SELECT o.operation FROM local_work_operations o JOIN received_assignments a ON a.id=o.assignment_id
                 WHERE a.task_id=?1 AND o.operation->'action'->>'kind'='publish_investigation'
                    AND o.operation->'action'->>'corrects' IS ?2 LIMIT 1",
                params![run.assignment.task_id, corrects], |r| r.get(0)).optional()?;
            if let Some(prior) = prior {
                let original: WorkOperation = serde_json::from_str(&prior)?;
                ensure!(
                    original.action == operation.action,
                    "A conclusion already exists here ({}). Reuse it or explicitly correct it.",
                    original.operation_id
                );
                tx.execute("INSERT INTO local_report_review_replays(run_id,call_id,request,operation_id) VALUES (?,?,?,?)",
                    params![run.id, call.call_id, request, original.operation_id])?;
                tx.commit()?;
                return Ok(Some(original));
            }
        }
        if let WorkAction::AskStageAttention { report_id, .. } = &operation.action
            && call.arguments["report_review"] == true
            && let Some(original) = tx
                .query_row(
                    "SELECT o.operation FROM local_work_operations o
                 JOIN received_assignments a ON a.id=o.assignment_id
                 WHERE a.task_id=?1 AND o.operation->>'$.action.kind'='ask_stage_attention'
                   AND o.operation->>'$.action.report_id'=?2
                   AND json_extract(o.request, '$[1].report_review')=1
                 ORDER BY o.rowid LIMIT 1",
                    params![run.assignment.task_id, report_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
        {
            let original: WorkOperation = serde_json::from_str(&original)?;
            tx.execute(
                "INSERT INTO local_report_review_replays(run_id,call_id,request,operation_id)
                 VALUES (?1,?2,?3,?4)",
                params![run.id, call.call_id, request, original.operation_id],
            )?;
            tx.commit()?;
            return Ok(Some(original));
        }
        let owner_feature = match &operation.action {
            WorkAction::WaitUntil { .. } => {
                ensure!(
                    can_schedule_timer(
                        &tx,
                        assignment_id,
                        &run.id,
                        run.assignment.issue_cancelled_at_assignment
                    )?,
                    "Reopen the closed or cancelled Issue before scheduling a check"
                );
                Some(("timer_waits", &run.assignment.issue_id))
            }
            WorkAction::WatchExternal { condition, .. } if condition.run_attempt.is_some() => {
                Some(("github_attempts", &run.assignment.issue_id))
            }
            WorkAction::WatchExternal { condition, .. }
                if condition.event == protocol::ExternalKind::Cq =>
            {
                Some(("cq_watches", &run.assignment.issue_id))
            }
            WorkAction::WatchExternal { condition, .. }
                if condition.event == protocol::ExternalKind::Review =>
            {
                Some(("review_watches", &run.assignment.issue_id))
            }
            WorkAction::ManageSchedule { .. } => {
                Some(("issue_schedules", &run.assignment.issue_id))
            }
            WorkAction::AssignChildIssue { .. } => {
                Some(("issue_reassignment", &run.assignment.issue_id))
            }
            WorkAction::RenameIssue { issue_id, .. } => Some(("issue_rename", issue_id)),
            WorkAction::ManageFeishuGroup { .. } => {
                Some(("issue_feishu_group", &run.assignment.issue_id))
            }
            WorkAction::WithdrawAttention { request } => {
                ensure!(
                    !tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM local_task_intents o
                      JOIN received_assignments a ON a.id = o.assignment_id
                      WHERE o.id = ?1 AND (a.contract->>'$.issue_id' != ?2
                        OR o.operation->'$.action.proposal' IS NOT NULL))
                     OR EXISTS(SELECT 1 FROM local_issue_inputs i
                      WHERE i.payload->>'kind' = 'attention_answered'
                        AND i.payload->>'attention_id' = ?1)",
                        params![request.attention_id, run.assignment.issue_id],
                        |row| row.get::<_, bool>(0),
                    )?,
                    "Only an unanswered ordinary Attention owned by this Issue can be withdrawn"
                );
                Some(("attention_withdrawal", &run.assignment.issue_id))
            }
            _ => None,
        };
        if let Some((feature, issue_id)) = owner_feature {
            ensure!(
                super::server_feature(&tx, feature)?,
                "Server has not advertised {feature}"
            );
            ensure!(
                tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM local_runs r
                 JOIN received_assignments a ON a.id = r.assignment_id
                 WHERE r.id = ?1 AND a.id = ?2 AND a.task_id = ?3 AND r.state = 'running'
                   AND r.thread_id = ?4 AND r.turn_id = ?5
                   AND json_extract(a.decision, '$.status') = 'accepted'
                   AND json_extract(a.contract, '$.issue_id') = ?6)",
                    params![
                        run.id,
                        assignment_id,
                        run.assignment.task_id,
                        call.thread_id,
                        call.turn_id,
                        issue_id
                    ],
                    |row| row.get::<_, bool>(0),
                )?,
                "This operation requires the current native Run of a claimed Issue"
            );
        }
        tx.execute(
            "INSERT INTO local_work_operations VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                operation.operation_id,
                operation.assignment_id,
                operation.run_id,
                call.call_id,
                request,
                serialized
            ],
        )?;
        // The intent and its original tool arguments already exist in the ledger.
        // Resolve the version and enqueue the final receipt in this same transaction.
        let target = match &operation.action {
            WorkAction::Delegate { category, work, .. } => Some((category.as_str(), work)),
            WorkAction::RequestReview {
                rereview: false,
                work,
                ..
            } => Some(("review", work)),
            _ => None,
        };
        if let (Some((id, work)), Some((catalog, supports_requirements, profile, directory))) =
            (target, admission_context)
        {
            ensure!(
                !work.requirements.requested() || supports_requirements,
                "The Server must support Task model and reasoning effort requirements"
            );
            let catalogue = match &catalog {
                Some(raw) => serde_json::from_str(raw)?,
                None => protocol::default_agent_categories(),
            };
            if matches!(operation.action, WorkAction::Delegate { .. }) {
                let selected = protocol::check_agent_category(&catalogue, id, Some(false))
                    .map_err(anyhow::Error::msg)?;
                ensure!(
                    selected.role == AgentRole::Work,
                    "New child Issues require a Work category"
                );
            }
            let agent = protocol::admit_child_agent(&profile, &catalogue, &directory, id, work)?;
            if catalog.is_some() {
                let mut agent = agent.clone();
                if !supports_requirements {
                    // Keep the N-1 Server's durable operation identical on replay.
                    agent.native_model = None;
                }
                operation.admission = Some(protocol::ChildTaskAdmission { agent: Some(agent) });
                serialized = serde_json::to_string(&operation)?;
                tx.execute(
                    "UPDATE local_work_operations SET operation=?2 WHERE id=?1",
                    params![operation.operation_id, serialized],
                )?;
            }
        }
        if matches!(
            operation.action,
            WorkAction::ClearExternalWaits | WorkAction::CloseIssue { .. }
        ) || matches!(&operation.action, WorkAction::SetIssueState { state,.. } if state == "cancelled")
        {
            tx.execute(
                "DELETE FROM local_issue_inputs WHERE assignment_id=?1 AND run_id IS NULL AND payload->>'kind'='timer_due'",
                [assignment_id],
            )?;
        }
        enqueue_operation(&tx, &operation, &serialized)?;
        tx.commit()?;
        self.wake_sync();
        Ok(Some(operation))
    }

    pub fn persist_async_user_message(
        &mut self,
        run: &LocalRun,
        thread: &str,
        turn: &str,
        message: AsyncUserMessage<'_>,
    ) -> Result<()> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let active = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM local_runs
             WHERE id=?1 AND thread_id=?2 AND turn_id=?3 AND state='running')",
            params![run.id, thread, turn],
            |row| row.get::<_, bool>(0),
        )?;
        let inserted = active && stage_async_user_messages(&tx, run, turn, [message])?;
        tx.commit()?;
        if inserted {
            self.wake_sync();
        }
        Ok(())
    }
}

fn enqueue_operation(db: &Connection, operation: &WorkOperation, serialized: &str) -> Result<()> {
    db.execute(
        "INSERT INTO run_outbox (id, assignment_id, observation, record_kind)
         VALUES (?1, ?2, ?3, 'operation')",
        params![operation.operation_id, operation.assignment_id, serialized],
    )?;
    Ok(())
}

pub(super) fn stage_async_user_messages<'a>(
    db: &Connection,
    run: &LocalRun,
    turn: &str,
    messages: impl IntoIterator<Item = AsyncUserMessage<'a>>,
) -> Result<bool> {
    let mut messages = messages.into_iter().peekable();
    if run.assignment.review.is_some() || messages.peek().is_none() {
        return Ok(false);
    }
    let independent =
        run.assignment.owns_root() && super::server_feature(db, "independent_group_posts")?;
    let mut inserted = false;
    for AsyncUserMessage { item_id, text } in messages {
        let digest = Sha256::digest(format!(
            "tend-async-user-message\0{}\0{turn}\0{item_id}",
            run.id
        ));
        let operation = WorkOperation {
            operation_id: format!("async-msg-{digest:x}"),
            run_id: run.id.clone(),
            assignment_id: run.assignment.placement.assignment_id.clone(),
            action: WorkAction::PostIssueMessage {
                text: text.to_owned(),
                reply_to: None,
                independent,
            },
            admission: None,
        };
        let serialized = serde_json::to_string(&operation)?;
        let request =
            serde_json::to_string(&serde_json::json!({"turnId": turn, "itemId": item_id}))?;
        if db.execute(
            "INSERT INTO local_work_operations VALUES (?1, ?2, ?3, ?1, ?4, ?5)
             ON CONFLICT(id) DO NOTHING",
            params![
                operation.operation_id,
                operation.assignment_id,
                operation.run_id,
                request,
                serialized
            ],
        )? == 1
        {
            enqueue_operation(db, &operation, &serialized)?;
            inserted = true;
        }
    }
    Ok(inserted)
}

pub(super) fn accept_input(db: &Connection, delivery: &IssueDelivery) -> Result<()> {
    let IssueDelivery {
        assignment_id,
        input,
        steer_run_id,
        order_seq,
        closed_review_waits,
    } = delivery;
    let received_order: Option<i64> = db
        .query_row(
            "SELECT rowid FROM received_assignments WHERE id = ?1 AND execution_state != 'rejected'",
            [assignment_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(received_order) = received_order else {
        return Ok(());
    };
    for closed in closed_review_waits {
        db.execute(
            "INSERT INTO local_attention_withdrawals(attention_id, operation_id)
             SELECT id,?3 FROM local_task_intents WHERE assignment_id=?1 AND id=?2
             ON CONFLICT(attention_id) DO NOTHING",
            params![assignment_id, closed.attention_id, closed.closure_id],
        )?;
    }
    if let IssueInputCause::TimerDue { watch_id, .. } = &input.cause
        && !db.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM local_task_intents o WHERE o.assignment_id=?1 AND o.id=?2 AND {OPEN_EXTERNAL_WAIT})"),
            params![assignment_id, watch_id], |row| row.get::<_,bool>(0),
        )?
    {
        return Ok(());
    }
    let payload = serde_json::to_string(input)?;
    let inserted = db.execute(
        "INSERT INTO local_issue_inputs (id, assignment_id, child_issue_id, payload, order_seq)
         VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT(id) DO NOTHING",
        params![
            input.input_id,
            assignment_id,
            input.child_issue_id,
            payload,
            order_seq
        ],
    )?;
    if inserted != 0
        && let Some(run) = steer_run_id
        && matches!(&input.cause, IssueInputCause::IssueMessage { message } if message.id == input.input_id)
    {
        db.execute(
            "INSERT INTO local_issue_steers(input_id,run_id,state)
             SELECT ?1,id,'pending' FROM local_runs WHERE id=?2 AND assignment_id=?3
               AND state='running' AND turn_id IS NOT NULL",
            params![input.input_id, run, assignment_id],
        )?;
    }
    if inserted == 0 {
        let (original, prior_order, run_id): (String, i64, Option<String>) = db.query_row(
            "SELECT i.payload, a.rowid, i.run_id
             FROM local_issue_inputs i JOIN received_assignments a ON a.id = i.assignment_id
             WHERE i.id = ?1",
            [&input.input_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        let mut original: IssueInput = serde_json::from_str(&original)?;
        let mut restored_clears = false;
        // Mixed versions can omit a read-side projection. The actual
        // message/decision and any provenance known to both must still match.
        let (fill_projection, missing_projection) = match (&mut original.cause, &input.cause) {
            (
                IssueInputCause::IssueMessage { message: saved },
                IssueInputCause::IssueMessage { message: supplied },
            ) => {
                // An older Runner could save this exact input after dropping the
                // unknown field. The unchanged Server note identifies that case.
                // Once present, the structured list must match every replay.
                if saved.cleared_attentions.is_empty()
                    && !supplied.cleared_attentions.is_empty()
                    && original
                        .summary
                        .ends_with(protocol::OWNER_MESSAGE_CLEAR_NOTE)
                {
                    saved
                        .cleared_attentions
                        .clone_from(&supplied.cleared_attentions);
                    restored_clears = true;
                }
                let source = compare_projection(&mut saved.owner_source, &supplied.owner_source);
                let quote = compare_projection(
                    &mut saved.feishu_report_quote,
                    &supplied.feishu_report_quote,
                );
                let review = compare_projection(
                    &mut saved.feishu_review_source,
                    &supplied.feishu_review_source,
                );
                let group = compare_projection(
                    &mut saved.external_feishu_group,
                    &supplied.external_feishu_group,
                );
                (
                    source.0 || quote.0 || review.0 || group.0,
                    source.1 || quote.1 || review.1 || group.1,
                )
            }
            (
                IssueInputCause::AttentionAnswered {
                    user_source: original_user,
                    approval: original_approval,
                    ..
                },
                IssueInputCause::AttentionAnswered {
                    user_source,
                    approval,
                    ..
                },
            ) => {
                let user = compare_projection(original_user, user_source);
                let decision = compare_projection(original_approval, approval);
                (user.0 || decision.0, user.1 || decision.1)
            }
            (
                IssueInputCause::CodebaseReviewComment {
                    review_message: saved,
                    comment: saved_comment,
                    ..
                },
                IssueInputCause::CodebaseReviewComment {
                    review_message: supplied,
                    comment: supplied_comment,
                    ..
                },
            ) => {
                let review = compare_projection(saved, supplied);
                let locator = compare_projection(
                    &mut saved_comment.feishu_source,
                    &supplied_comment.feishu_source,
                );
                (review.0 || locator.0, review.1 || locator.1)
            }
            _ => (false, false),
        };
        ensure!(*input == original, "parent input changes its original fact");
        if (fill_projection || restored_clears) && !missing_projection {
            db.execute(
                "UPDATE local_issue_inputs SET payload = ?2 WHERE id = ?1",
                params![input.input_id, payload],
            )?;
        } else if restored_clears {
            db.execute(
                "UPDATE local_issue_inputs SET payload=json_set(payload,'$.message.cleared_attentions',
                     json(?2)->'$.message.cleared_attentions') WHERE id=?1",
                params![input.input_id, payload],
            )?;
        }
        // A newer Server can fill a missing sequence without moving the input.
        // Preserve the ordering of a Run that already claimed it.
        if run_id.is_none()
            && let Some(order_seq) = order_seq
        {
            db.execute(
                "UPDATE local_issue_inputs SET order_seq = ?2 WHERE id = ?1 AND order_seq IS NULL",
                params![input.input_id, order_seq],
            )?;
        }
        // Only the ordered Runner-wide stream issues assignments. A Task-scoped
        // reply can arrive after that stream has received a successor and moved
        // this input. Use assignment receipt order, not delivery arrival order.
        if received_order <= prior_order || run_id.is_some() {
            if restored_clears {
                record_owner_message_clears(db, input)?;
            }
            return Ok(());
        }
        db.execute(
            "UPDATE local_issue_inputs SET assignment_id = ?2 WHERE id = ?1",
            params![input.input_id, assignment_id],
        )?;
    }
    record_owner_message_clears(db, input)?;
    db.execute(
        "UPDATE received_assignments SET execution_state = 'queued'
         WHERE id = ?1 AND (
            execution_state = 'waiting_external'
            OR (execution_state = 'waiting' AND NOT EXISTS(
                SELECT 1 FROM local_attention_stop_fences WHERE assignment_id = ?1
            ))
            OR (?2 AND execution_state = 'finished'))",
        params![
            assignment_id,
            matches!(
                input.cause,
                protocol::IssueInputCause::ReviewRequested { .. }
            )
        ],
    )?;
    Ok(())
}

fn record_owner_message_clears(db: &Connection, input: &IssueInput) -> Result<()> {
    let IssueInputCause::IssueMessage { message } = &input.cause else {
        return Ok(());
    };
    let mut fenced = std::collections::BTreeSet::new();
    for cleared in &message.cleared_attentions {
        let attention = &cleared.attention_id;
        db.execute(
            "INSERT INTO local_attention_withdrawals VALUES (?1, ?2) ON CONFLICT(attention_id) DO NOTHING",
            params![attention, format!("owner-msg:{}:{attention}", message.id)],
        )?;
        if let Some(assignment) = db
            .query_row(
                "SELECT f.assignment_id FROM local_task_intents o
                 JOIN local_attention_stop_fences f ON f.assignment_id = o.assignment_id
                 WHERE o.id = ?1",
                [attention],
                |row| row.get::<_, String>(0),
            )
            .optional()?
        {
            fenced.insert(assignment);
        }
    }
    for assignment in fenced {
        settle_withdrawal_fence(db, &assignment)?;
    }
    Ok(())
}

fn compare_projection<T: Clone>(saved: &mut Option<T>, supplied: &Option<T>) -> (bool, bool) {
    match (saved.is_some(), supplied.is_some()) {
        (false, true) => {
            saved.clone_from(supplied);
            (true, false)
        }
        (true, false) => {
            *saved = None;
            (false, true)
        }
        _ => (false, false),
    }
}

pub(super) fn run_inputs(db: &Connection, run: &str) -> Result<Vec<IssueInput>> {
    let mut statement =
        db.prepare("SELECT payload FROM local_issue_inputs i WHERE run_id = ?1
            AND NOT EXISTS(SELECT 1 FROM local_issue_steers s WHERE s.input_id=i.id AND s.state='delivered')
            ORDER BY coalesce(i.order_seq, 0), i.rowid")?;
    statement
        .query_map([run], |row| row.get::<_, String>(0))?
        .map(|row| Ok(serde_json::from_str(&row?)?))
        .collect()
}

pub(super) fn has_unread_input(db: &Connection, assignment: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM local_issue_inputs WHERE assignment_id = ?1 AND run_id IS NULL)",
        [assignment], |row| row.get(0),
    )?)
}

impl Store {
    pub(crate) fn received_issue_attachment(
        &self,
        run: &LocalRun,
        message_id: &str,
        artifact_id: &str,
    ) -> Result<Option<protocol::Artifact>> {
        if !run.assignment.uses_owner_input()
            || !protocol::valid_id(message_id)
            || !protocol::valid_issue_attachment_id(artifact_id)
        {
            return Ok(None);
        }
        // Use a receipt from the current assignment, not a caller-provided
        // path, filename or Issue. An in-flight Steer is scoped to this Run.
        let payload: Option<String> = self
            .0
            .query_row(
                "SELECT i.payload FROM local_issue_inputs i WHERE i.id=?1 AND i.assignment_id=?2
             AND (i.run_id IS NOT NULL OR EXISTS(
                 SELECT 1 FROM local_issue_steers s WHERE s.input_id=i.id
                   AND s.run_id=?3 AND s.state='sending'))",
                params![message_id, run.assignment.placement.assignment_id, run.id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(payload) = payload else {
            return Ok(None);
        };
        let input: IssueInput = serde_json::from_str(&payload)?;
        let IssueInputCause::IssueMessage { message } = input.cause else {
            return Ok(None);
        };
        if message.id != message_id
            || message.issue_id != run.assignment.issue_id
            || message.kind != protocol::IssueMessageKind::User
        {
            return Ok(None);
        }
        Ok(message.artifacts.into_iter().find(|file| {
            file.id == artifact_id
                && file.available
                && file.bytes <= protocol::ISSUE_ATTACHMENT_MAX_BYTES
        }))
    }
}

pub(super) const OPEN_ATTENTION_WAIT: &str =
    "json_extract(o.operation, '$.action.kind') IN ('ask_attention', 'ask_stage_attention')
     AND json_extract(o.operation, '$.action.proposal.replaces') IS NULL
     AND NOT EXISTS(SELECT 1 FROM local_attention_withdrawals w WHERE w.attention_id = o.id)
     AND NOT EXISTS(SELECT 1 FROM local_issue_inputs i
          WHERE i.assignment_id = o.assignment_id AND i.run_id IS NOT NULL
            AND json_extract(i.payload, '$.kind') = 'attention_answered'
            AND json_extract(i.payload, '$.attention_id') = o.id)";

pub(super) fn waiting_for_attention(db: &Connection, assignment: &str) -> Result<bool> {
    Ok(db.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM local_task_intents o
                   WHERE o.assignment_id = ?1 AND ({OPEN_ATTENTION_WAIT}))"
        ),
        [assignment],
        |row| row.get(0),
    )?)
}

// True only when the apparent wait depends entirely on unsettled withdrawals.
// An unrelated request (or a pending request about some other question) cannot fence it.
pub(super) fn attention_wait_covered_by_withdrawals(
    db: &Connection,
    assignment: &str,
) -> Result<bool> {
    Ok(db.query_row(
        &format!(
            "WITH open_waits(id) AS MATERIALIZED (
                SELECT o.id FROM local_task_intents o WHERE o.assignment_id = ?1 AND ({OPEN_ATTENTION_WAIT})
             ), pending(target) AS MATERIALIZED (
                SELECT w.operation->>'$.action.request.attention_id'
                FROM local_work_operations w JOIN run_outbox b ON b.id = w.id
                WHERE w.assignment_id = ?1 AND w.operation->>'$.action.kind' = 'withdraw_attention'
                  AND b.acknowledged = 0
             )
             SELECT EXISTS(SELECT 1 FROM open_waits) AND NOT EXISTS(
                SELECT 1 FROM open_waits o WHERE NOT EXISTS(SELECT 1 FROM pending p WHERE p.target = o.id)
             )",
        ),
        [assignment],
        |row| row.get(0),
    )?)
}

pub(super) fn record_withdrawal(db: &Connection, operation: &str) -> Result<()> {
    let attention: String = db.query_row(
        "SELECT operation->>'$.action.request.attention_id'
         FROM local_work_operations WHERE id = ?1 AND operation->>'$.action.kind' = 'withdraw_attention'",
        [operation],
        |row| row.get(0),
    )?;
    db.execute(
        "INSERT INTO local_attention_withdrawals VALUES (?1, ?2) ON CONFLICT(attention_id) DO NOTHING",
        params![attention, operation],
    )?;
    Ok(())
}

pub(super) fn settle_withdrawal_fences(db: &Connection, confirmed: &[String]) -> Result<()> {
    if confirmed.is_empty() {
        return Ok(());
    }
    let mut query = db.prepare(
        "SELECT DISTINCT f.assignment_id
         FROM json_each(?1) ack JOIN local_work_operations w ON w.id = ack.value
         JOIN local_attention_stop_fences f ON f.assignment_id = w.assignment_id
         WHERE w.operation->>'$.action.kind' = 'withdraw_attention'",
    )?;
    let assignments = query
        .query_map([serde_json::to_string(confirmed)?], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for assignment in assignments {
        settle_withdrawal_fence(db, &assignment)?;
    }
    Ok(())
}

fn settle_withdrawal_fence(db: &Connection, assignment: &str) -> Result<()> {
    if attention_wait_covered_by_withdrawals(db, assignment)? {
        return Ok(());
    }
    db.execute(
        "DELETE FROM local_attention_stop_fences WHERE assignment_id = ?1",
        [assignment],
    )?;
    let state = if !waiting_for_attention(db, assignment)? {
        // A stopped assignment whose last wait was removed can finish.
        // Preserve unread inputs for normal successor delivery.
        "finished"
    } else if has_unread_input(db, assignment)? {
        // A remaining wait can still have an input received while fenced.
        "queued"
    } else {
        "waiting"
    };
    db.execute(
        "UPDATE received_assignments SET execution_state = ?2 WHERE id = ?1 AND execution_state = 'waiting'",
        params![assignment, state],
    )?;
    Ok(())
}

pub(super) fn has_followup(db: &Connection, assignment: &str) -> Result<bool> {
    let closed: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM local_work_operations
         WHERE assignment_id = ?1 AND json_extract(operation, '$.action.kind') = 'close_issue')",
        [assignment],
        |row| row.get(0),
    )?;
    if closed {
        return Ok(false);
    }
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM local_task_intents o
         WHERE o.assignment_id = ?1 AND json_extract(o.operation, '$.action.kind') = 'delegate'
           AND NOT EXISTS(SELECT 1 FROM local_issue_inputs i WHERE i.assignment_id = o.assignment_id
               AND i.child_issue_id = json_extract(o.operation, '$.action.issue_id')
               AND json_extract(i.payload, '$.kind') IN ('issue_closed', 'task_stopped', 'task_cancelled')))",
        [assignment],
        |row| row.get(0),
    )?)
}

pub(super) fn waiting_for_review(db: &Connection, assignment: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM local_task_intents o
         WHERE o.assignment_id = ?1 AND json_extract(o.operation, '$.action.kind') = 'request_review'
           AND NOT EXISTS(SELECT 1 FROM local_work_operations c WHERE c.assignment_id = ?1
                 AND c.rowid > o.rowid AND json_extract(c.operation, '$.action.kind') = 'close_issue')
           AND NOT EXISTS(SELECT 1 FROM local_issue_inputs i WHERE i.assignment_id = ?1
                 AND i.run_id IS NOT NULL AND json_extract(i.payload, '$.kind') = 'review_finished'
                 AND json_extract(i.payload, '$.review.request_id') = o.id))",
        [assignment], |row| row.get(0),
    )?)
}

pub(super) const OPEN_EXTERNAL_WAIT: &str = "o.rowid > coalesce((
             SELECT MAX(c.rowid) FROM local_task_intents c WHERE c.assignment_id = ?1
               AND json_extract(c.operation, '$.action.kind') IN ('clear_external_waits','close_issue')
          ), -2000000000) AND ((o.operation->'action'->>'kind' = 'wait_until' AND
            o.rowid > coalesce((SELECT MAX(c.rowid) FROM local_task_intents c WHERE c.assignment_id=?1
              AND c.operation->'action'->>'kind'='set_issue_state' AND c.operation->'action'->>'state'='cancelled'),
              -2000000000)) OR
            (o.operation->'action'->>'kind' = 'watch_external' AND o.operation->'action'->>'mode' = 'wait'))
            AND NOT EXISTS(SELECT 1 FROM local_issue_inputs i WHERE i.assignment_id = ?1
                AND i.run_id IS NOT NULL AND i.payload->>'kind' IN ('external_fact','timer_due')
                AND json_extract(i.payload, '$.watch_id') = o.id
                AND coalesce(i.payload->'fact'->>'state','') NOT IN ('node_failure','pr_association_unknown'))";

pub(super) fn waiting_for_external(db: &Connection, assignment: &str) -> Result<bool> {
    Ok(db.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM local_task_intents o WHERE o.assignment_id = ?1 AND {OPEN_EXTERNAL_WAIT})"),
        [assignment], |row| row.get(0),
    )?)
}

fn can_schedule_timer(
    db: &Connection,
    assignment: &str,
    run: &str,
    initially_cancelled: bool,
) -> Result<bool> {
    Ok(db.query_row(
        "SELECT coalesce((SELECT operation->'action'->>'state' IS 'open'
         FROM local_work_operations WHERE assignment_id=?1 AND
         (operation->'action'->>'kind'='set_issue_state' OR
          (run_id=?2 AND operation->'action'->>'kind'='close_issue'))
         ORDER BY rowid DESC LIMIT 1),NOT ?3)",
        params![assignment, run, initially_cancelled],
        |row| row.get(0),
    )?)
}

#[cfg(test)]
mod timer_tests {
    use super::*;

    #[test]
    fn next_run_reopens_a_close_but_not_a_cancellation() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE local_work_operations(assignment_id,run_id,operation)")?;
        let record = |run, kind, state| {
            db.execute(
            "INSERT INTO local_work_operations VALUES('claim',?1,json_object('action',json_object('kind',?2,'state',?3)))",
            params![run,kind,state],
        )
        };
        record("a", "close_issue", "")?;
        assert!(!can_schedule_timer(&db, "claim", "a", false)?);
        assert!(can_schedule_timer(&db, "claim", "b", false)?);
        record("b", "set_issue_state", "cancelled")?;
        assert!(!can_schedule_timer(&db, "claim", "c", false)?);
        record("c", "set_issue_state", "open")?;
        assert!(can_schedule_timer(&db, "claim", "c", true)?);
        assert!(!can_schedule_timer(&db, "successor", "d", true)?);
        Ok(())
    }
}

#[cfg(test)]
mod delivery_tests {
    use super::*;
    use crate::{config::Config, tools};
    use serde_json::json;
    use std::path::Path;

    #[test]
    fn owner_message_clears_fenced_waits_and_replays_after_an_older_receipt() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE received_assignments(id TEXT PRIMARY KEY, execution_state TEXT, contract TEXT DEFAULT '{}');
             CREATE TABLE local_runs(id TEXT PRIMARY KEY);
             CREATE TABLE run_outbox(id TEXT, acknowledged INTEGER);
             CREATE TABLE local_attention_stop_fences(assignment_id TEXT);
             CREATE TABLE local_attention_withdrawals(attention_id TEXT PRIMARY KEY, operation_id TEXT UNIQUE);
             INSERT INTO local_runs VALUES('run');
             INSERT INTO received_assignments(id,execution_state) VALUES('old','waiting'),('next','waiting');
             INSERT INTO local_attention_stop_fences VALUES('old');",
        )?;
        create_tables(&db)?;
        super::super::issue_steer::create_tables(&db)?;
        super::super::handoff::migrate(&db)?;
        migrate_input_order(&db)?;
        for id in ["one", "two"] {
            db.execute(
                "INSERT INTO local_work_operations(id,assignment_id,run_id,call_id,request,operation)
                 VALUES(?1,'old','run',?1,'{}','{\"action\":{\"kind\":\"ask_attention\"}}')",
                [id],
            )?;
        }
        assert!(waiting_for_attention(&db, "old")?);
        let mut encoded = json!({
            "assignment_id":"next", "input_id":"feedback", "child_issue_id":"issue",
            "child_task_id":"task", "kind":"issue_message",
            "summary":format!("Next step{}", protocol::OWNER_MESSAGE_CLEAR_NOTE),
            "message":{"id":"feedback", "issue_id":"issue", "issue_title":"Fixture",
                       "kind":"user", "author":"user", "text":"Next step"}
        });
        // Old Runner knows the original text but drops the new structured field.
        accept_input(&db, &serde_json::from_value(encoded.clone())?)?;
        assert!(waiting_for_attention(&db, "old")?);
        encoded["message"]["cleared_attentions"] = json!([
            {"attention_id":"one","question":"One?"}, {"attention_id":"two","question":"Two?"}
        ]);
        let current = serde_json::from_value(encoded.clone())?;
        accept_input(&db, &current)?;
        accept_input(&db, &current)?;
        assert!(!waiting_for_attention(&db, "old")?);
        assert!(
            !db.prepare("SELECT 1 FROM local_attention_stop_fences")?
                .exists([])?
        );
        assert!(
            db.prepare(
                "SELECT 1 FROM received_assignments WHERE id='old' AND execution_state='finished'"
            )?
            .exists([])?
        );
        let saved: String = db.query_row(
            "SELECT payload FROM local_issue_inputs WHERE id='feedback'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(saved, serde_json::to_string(&current.input)?);
        encoded["message"]["cleared_attentions"][0]["question"] = json!("Different?");
        assert!(accept_input(&db, &serde_json::from_value(encoded)?).is_err());
        Ok(())
    }

    #[test]
    fn report_quote_projection_can_arrive_after_the_original_input_receipt() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            "PRAGMA foreign_keys=ON;
             CREATE TABLE received_assignments(id TEXT PRIMARY KEY, execution_state TEXT);
             CREATE TABLE local_runs(id TEXT PRIMARY KEY);
             CREATE TABLE local_attention_stop_fences(assignment_id TEXT);
             INSERT INTO received_assignments VALUES('assignment','waiting');
             INSERT INTO local_runs VALUES('run');",
        )?;
        create_tables(&db)?;
        super::super::issue_steer::create_tables(&db)?;
        migrate_input_order(&db)?;
        let original: IssueDelivery = serde_json::from_value(json!({
            "assignment_id":"assignment", "input_id":"feedback", "child_issue_id":"issue",
            "child_task_id":"task", "kind":"issue_message", "summary":"Original Feishu quote.",
            "message":{"id":"feedback", "issue_id":"issue", "issue_title":"Fixture",
                       "kind":"user", "author":"飞书 · Ada", "text":"feedback"}
        }))?;
        accept_input(&db, &original)?;
        db.execute_batch(
            "UPDATE local_issue_inputs SET run_id='run';
             UPDATE received_assignments SET execution_state='finished';",
        )?;
        let mut projection = serde_json::to_value(&original)?;
        projection["message"]["external_feishu_group"] = json!(true);
        projection["message"]["feishu_report_quote"] =
            json!({"report_id":"report", "part":2, "provider_message_id":"om_second"});
        let projected: IssueDelivery = serde_json::from_value(projection.clone())?;
        accept_input(&db, &projected)?;
        accept_input(&db, &original)?;
        assert_eq!(run_inputs(&db, "run")?, [projected.input]);
        assert_eq!(
            db.query_row(
                "SELECT execution_state FROM received_assignments",
                [],
                |r| r.get::<_, String>(0)
            )?,
            "finished"
        );
        projection["message"]["feishu_report_quote"]["report_id"] = json!("wrong_report");
        assert!(accept_input(&db, &serde_json::from_value(projection)?).is_err());
        let mut native = json!({"assignment_id":"assignment","input_id":"native","child_issue_id":"issue","child_task_id":"task","kind":"codebase_review_comment",
            "summary":"Codebase comment","mode":"required","comment":{"id":"1","source":"thread_comment","repository":"lynx/test","number":1,
                "url":"https://code.byted.org/lynx/test/merge_requests/1","created_at":"2026-11-30T08:00:00Z","body":"Reviewer comment"}});
        let legacy = serde_json::from_value(native.clone())?;
        accept_input(&db, &legacy)?;
        native["comment"]["feishu_source"] = json!({"chat_id":"oc_one","message_id":"om_one"});
        accept_input(&db, &serde_json::from_value(native.clone())?)?;
        accept_input(&db, &legacy)?;
        native["comment"]["feishu_source"]["chat_id"] = json!("oc_different");
        assert!(accept_input(&db, &serde_json::from_value(native)?).is_err());
        Ok(())
    }

    fn claimed_owner() -> Result<(std::path::PathBuf, Config, Store, LocalRun)> {
        let root = std::env::temp_dir().join(protocol::new_id());
        std::fs::create_dir(&root)?;
        let path = root.join("runner.json");
        std::fs::write(
            &path,
            json!({
                "host_id":"test-host", "runner_id":"test-runner", "slot_limit":1,
                "repos":[], "agents":[{"id":"Pine","category":"implementation","revision":"v1"}]
            })
            .to_string(),
        )?;
        let db_path = root.join("runner.sqlite");
        let launcher = crate::config::AppServer {
            program: "fixture-app-server".into(),
            args: vec![],
            codex_home: None,
        };
        let config = Config::load(&path, &db_path, launcher, None)?;
        let store = Store::open(&db_path, &config)?;
        let contract = json!({
            "placement":{"assignment_id":"assignment","host_id":"test-host","runner_id":"test-runner",
                "agent":{"id":"Pine","category":"implementation","revision":"v1"}},
            "task_id":"task","issue_id":"issue","source_message_id":"source","chat_id":"main",
            "work":{"title":"Investigate","objective":"Coordinate with the group"}
        });
        store.0.execute(
            "INSERT INTO received_assignments(id,task_id,contract,repositories,decision)
             VALUES ('assignment','task',?1,'[]','{\"status\":\"accepted\"}')",
            [contract.to_string()],
        )?;
        store.0.execute(
            "INSERT INTO local_runs(id,assignment_id,state,thread_id,turn_id)
             VALUES ('run','assignment','running','thread','turn')",
            [],
        )?;
        let run = store.load_run("run")?;
        Ok((root, config, store, run))
    }

    #[test]
    fn recovered_async_messages_follow_the_first_started_record_and_precede_stop() -> Result<()> {
        use protocol::{RunOutcome, RunPhase, RunnerRecord};
        let (root, _, mut store, run) = claimed_owner()?;
        store.0.execute_batch(
            "UPDATE local_runs SET state='prepared', turn_id=NULL;
             INSERT INTO local_server_features(name) VALUES ('independent_group_posts');",
        )?;
        let run = store.load_run(&run.id)?;
        let item = json!({"id":"native/item:1", "type":"agentMessage", "phase":"final_answer", "delivery":"async", "text":" Recovered update. "});
        let turn = serde_json::from_value(
            json!({"id":"discovered-turn", "status":"failed", "items":[item, item]}),
        )?;
        store.finish(
            &run,
            RunOutcome::Failed,
            None,
            Some("discovered-turn"),
            &[],
            Some(&turn),
        )?;
        let records = store.records()?;
        let [
            RunnerRecord::Run(started),
            RunnerRecord::Operation(message),
            RunnerRecord::Run(stopped),
        ] = records.as_slice()
        else {
            panic!("expected the ordinary Started → PostIssueMessage → Stopped sync order");
        };
        assert_eq!(started.run_id, message.run_id);
        assert_eq!(started.turn_id.as_deref(), Some("discovered-turn"));
        assert_eq!(started.phase, RunPhase::Started);
        assert!(protocol::valid_id(&message.operation_id));
        assert_eq!(
            message.action,
            WorkAction::PostIssueMessage {
                text: "Recovered update.".into(),
                reply_to: None,
                independent: true,
            }
        );
        assert!(matches!(
            stopped.phase,
            RunPhase::Stopped {
                outcome: RunOutcome::Failed,
                ..
            }
        ));
        assert!(stopped.final_reply.is_none());
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn live_async_messages_check_native_identity_and_replay_only_once() -> Result<()> {
        let (root, _, mut store, mut run) = claimed_owner()?;
        let item = |item_id| AsyncUserMessage {
            item_id,
            text: "Update.",
        };
        store.persist_async_user_message(&run, "wrong-thread", "turn", item("foreign"))?;
        store.persist_async_user_message(&run, "thread", "wrong-turn", item("foreign"))?;
        assert!(store.records()?.is_empty());
        // No feature acknowledgement yet, so use the legacy shape.
        store.persist_async_user_message(&run, "thread", "turn", item("legacy"))?;
        store.0.execute(
            "INSERT INTO local_server_features(name) VALUES ('independent_group_posts')",
            [],
        )?;
        store.persist_async_user_message(&run, "thread", "turn", item("owner"))?;
        store.persist_async_user_message(&run, "thread", "turn", item("legacy"))?;
        run.assignment.parent_issue_id = Some("parent".into());
        store.persist_async_user_message(&run, "thread", "turn", item("child"))?;
        run.assignment.review = Some(protocol::TendReview {
            request_id: "review-request".into(),
            author_issue_id: "parent".into(),
            author_task_id: "parent-task".into(),
            author_workspace: None,
            candidate: "fixture".into(),
            scope: "Review fixture".into(),
        });
        store.persist_async_user_message(&run, "thread", "turn", item("review"))?;
        let records = store.records()?;
        let independent = records
            .iter()
            .map(|record| match record {
                protocol::RunnerRecord::Operation(WorkOperation {
                    action: WorkAction::PostIssueMessage { independent, .. },
                    ..
                }) => *independent,
                _ => panic!("expected an Issue message"),
            })
            .collect::<Vec<_>>();
        assert_eq!(independent, [false, true, false]);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn cancelling_owner_finishes_with_an_outstanding_delegate() -> Result<()> {
        fn assert_stop(store: &Store, state: &str, waiting: bool, queued: bool) -> Result<()> {
            let stopped = store.0.query_row(
                "SELECT a.execution_state, coalesce(o.observation->'phase'->>'waiting_for_children',0),
                    coalesce(o.observation->'phase'->>'queued_input',0)
                 FROM run_outbox o JOIN received_assignments a ON a.id=o.assignment_id
                 WHERE o.record_kind='run' AND o.observation->'phase'->>'state'='stopped'",
                [], |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?, r.get::<_, bool>(2)?)),
            )?;
            assert_eq!(stopped, (state.to_owned(), waiting, queued));
            Ok(())
        }

        for (reopen, unread) in [(false, false), (true, false), (false, true)] {
            let (root, mut config, mut store, run) = claimed_owner()?;
            store.0.execute(
                "UPDATE received_assignments SET execution_state='active'",
                [],
            )?;
            let delegate = json!({"operation_id":"delegate","run_id":"run","assignment_id":"assignment",
                "action":{"kind":"delegate","issue_id":"child","task_id":"child-task","category":"implementation",
                "work":{"title":"Child","objective":"Deliver the child work"}}});
            store.0.execute("INSERT INTO local_work_operations VALUES ('delegate','assignment','run','delegate','{}',?)",
                [delegate.to_string()])?;
            let mut note = json!({
                "assignment_id":"assignment","input_id":"note","child_issue_id":"issue","child_task_id":"task",
                "kind":"issue_message","summary":"Finish the cancellation record.",
                "message":{"id":"note","issue_id":"issue","issue_title":"Fixture","kind":"user",
                           "author":"Owner","text":"Finish the cancellation record."}
            });
            if unread {
                accept_input(&store.0, &serde_json::from_value(note.clone())?)?;
            }
            for state in ["cancelled"].into_iter().chain(reopen.then_some("open")) {
                let call = ToolCall {
                    call_id: state.into(),
                    thread_id: "thread".into(),
                    turn_id: "turn".into(),
                    namespace: None,
                    tool: "tend_set_issue_state".into(),
                    arguments: json!({"state":state,"reason":"Change of plan"}),
                };
                assert!(
                    store
                        .accept_operation(&run, &call, &config, |op| tools::action(
                            &run, &call, &root, &root, op, true, true, false
                        ))?
                        .is_some()
                );
            }
            store.finish(&run, protocol::RunOutcome::Completed, None, None, &[], None)?;
            if unread {
                assert_stop(&store, "queued", false, true)?;
                config.runner_id = "replacement".into();
                let mut successor = Store::open(&root.join("replacement.sqlite"), &config)?;
                let mut assignment = serde_json::to_value(&run.assignment)?;
                assignment["placement"]["runner_id"] = json!(config.runner_id);
                assignment["placement"]["assignment_id"] = json!("new");
                assignment["issue_cancelled_at_assignment"] = json!(true);
                assignment["handoff"] = json!({"phase":"queued","operations":[delegate]});
                note["assignment_id"] = json!("new");
                let reply =
                    json!({"assignments":[assignment],"confirmed_receipts":[],"inputs":[note]});
                successor.apply_sync(&config, serde_json::from_value(reply)?, true)?;
                let continuation = successor.next_queued_run(1)?.expect("queued handoff");
                assert_eq!(continuation.inputs.len(), 1);
                assert_eq!(continuation.inputs[0].input_id, "note");
                assert!(has_followup(&successor.0, "new")?);
                successor.finish(
                    &continuation,
                    protocol::RunOutcome::Completed,
                    None,
                    None,
                    &[],
                    None,
                )?;
                assert_stop(&successor, "finished", false, false)?;
            } else {
                assert_stop(
                    &store,
                    if reopen { "waiting" } else { "finished" },
                    reopen,
                    false,
                )?;
            }
            std::fs::remove_dir_all(root)?;
        }
        Ok(())
    }

    #[test]
    fn replacement_owner_can_route_previously_received_facts_offline() -> Result<()> {
        let (root, config, mut store, mut run) = claimed_owner()?;
        run.assignment.inherited_owner_refs = Some(protocol::OwnerRoutingRefs {
            artifacts: vec!["file".into()],
            attentions: vec!["question".into()],
            children: vec!["child".into()],
            messages: vec!["supplement".into()],
        });
        let mut call = |tool: &str, args: serde_json::Value| {
            let call = ToolCall {
                call_id: protocol::new_id(),
                thread_id: "thread".into(),
                turn_id: "turn".into(),
                namespace: None,
                tool: tool.into(),
                arguments: args,
            };
            store.accept_operation(&run, &call, &config, |op| {
                tools::action(&run, &call, &root, &root, op, true, true, false)
            })
        };
        assert!(
            call(
                "tend_report_result",
                json!({"summary":"Deliver","artifact_ids":["unrelated"]})
            )
            .is_err()
        );
        assert!(
            call(
                "tend_report_result",
                json!({"summary":"Deliver","artifact_ids":["file"]})
            )?
            .is_some()
        );
        assert!(
            call(
                "tend_answer_child_attention",
                json!({"attention_id":"question","answer":"Continue"})
            )?
            .is_some()
        );
        assert!(
            call(
                "tend_forward_issue_message",
                json!({"message_id":"supplement","child_issue_id":"child"})
            )?
            .is_some()
        );
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn deepest_work_keeps_parent_tools_and_review_but_rejects_delegation_locally() -> Result<()> {
        let (root, _, _, mut run) = claimed_owner()?;
        run.assignment.parent_issue_id = Some("parent".into());
        run.assignment.root_issue_id = Some("tree".into());
        run.assignment.depth = Some(protocol::MAX_ISSUE_DEPTH);
        let (_, offered) = tools::catalogue(
            &run.assignment,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
        );
        let offered: std::collections::HashSet<_> = offered
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        for name in [
            "tend_answer_child_attention",
            "tend_escalate_attention",
            "tend_agent_candidates",
            "tend_request_review",
            "tend_forward_issue_message",
            "tend_report_result",
        ] {
            assert!(offered.contains(name), "{name}");
        }
        for name in [
            "tend_delegate_work",
            "tend_publish_investigation",
            "tend_propose_approval",
        ] {
            assert!(!offered.contains(name), "{name}");
        }
        let call = ToolCall {
            call_id: "too-deep".into(),
            thread_id: "thread".into(),
            turn_id: "turn".into(),
            namespace: None,
            tool: "tend_delegate_work".into(),
            arguments: json!({"title":"Extra","objective":"Extra","category":"implementation"}),
        };
        assert_eq!(
            tools::action(&run, &call, &root, &root, "op", true, true, false)
                .unwrap_err()
                .to_string(),
            protocol::DELEGATION_DEPTH_ERROR
        );
        assert_eq!(run.assignment.workspace_path(), "workspaces/tree");
        run.assignment.root_issue_id = None;
        assert_eq!(run.assignment.workspace_path(), "workspaces/parent");
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn reviewer_cannot_invoke_owner_actions_or_bind_a_report() -> Result<()> {
        let (root, _config, _store, mut run) = claimed_owner()?;
        run.assignment.placement.agent.category = "review".into();
        let action = |name: &str, arguments| {
            let call = ToolCall {
                thread_id: "thread".into(),
                turn_id: "turn".into(),
                call_id: "call".into(),
                tool: name.into(),
                namespace: None,
                arguments,
            };
            crate::tools::action(&run, &call, &root, &root, "op", true, true, false)
        };
        for name in [
            "tend_close_issue",
            "tend_set_issue_state",
            "tend_rename_issue",
            "tend_manage_feishu_group",
            "tend_link_pull_request",
            "tend_find_pull_request",
            "tend_waitfor",
            "tend_subscribe",
            "tend_clear_waits",
            "tend_stop_task",
            "tend_record_review",
            "tend_withdraw_attention",
        ] {
            assert!(
                action(name, json!({}))
                    .unwrap_err()
                    .to_string()
                    .contains("unavailable")
            );
        }
        for flag in ["after_report_id", "report_review"] {
            assert!(
                action(
                    "tend_request_attention",
                    json!({"question":"Review gate?", (flag):true})
                )
                .is_err()
            );
        }
        assert!(action("tend_request_attention", json!({"question":"Review gate?"})).is_ok());
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn coordination_guidance_follows_the_current_facts() -> Result<()> {
        let (root, _config, store, mut run) = claimed_owner()?;
        let mut history = crate::owner_input::History::default();
        assert!(
            store
                .coordination_context(&run, false, None, &history)?
                .is_none()
        );
        run.assignment.scheduled = Some(protocol::ScheduledOccurrence {
            schedule_id: "daily".into(),
            planned_ms: 1,
        });
        run.assignment.followup = Some(serde_json::from_value(json!({
            "previous_task_id":"old", "issue_state":"open"
        }))?);
        for prior_state in ["closed", "open"] {
            run.assignment.followup.as_mut().unwrap().issue_state = prior_state.into();
            let scheduled = store
                .coordination_context(&run, false, None, &history)?
                .unwrap();
            assert!(scheduled.contains("fixed authorized instruction"));
            assert!(!scheduled.contains("close again when settled"));
            assert!(!scheduled.contains("<silent/>"));
        }
        run.assignment.scheduled = None;
        let open = store
            .coordination_context(&run, false, None, &history)?
            .unwrap();
        assert!(!open.contains("close again when settled"));
        run.assignment.feishu_group_source = true;
        let followup = run.assignment.followup.take();
        let group = store
            .coordination_context(&run, false, None, &history)?
            .unwrap();
        assert!(group.contains("<silent/>"));
        assert!(!group.contains("scheduled_occurrence"));
        assert!(!group.contains("local_only"));
        run.assignment.followup = followup;
        history.messages.push(serde_json::from_value(json!({
            "input_id":"activation","issue_message_id":"review","text":"Review question",
            "external_feishu_group":true,
            "source":{"origin":"feishu_owner","conversation_id":"mr","message_id":"om_review","author":"Owner"}
        }))?);
        assert!(
            store
                .coordination_context(&run, false, None, &history)?
                .unwrap()
                .contains("<silent/>")
        );
        let dedicated = json!({
            "id":"local", "issue_id":"issue", "issue_title":"Fixture", "kind":"user", "author":"Owner",
            "text":"Dedicated question",
            "owner_source":{"origin":"feishu_owner","conversation_id":"dedicated","message_id":"om_owner","author":"Owner"}
        });
        run.inputs.push(serde_json::from_value(json!({
            "input_id":"feedback", "child_issue_id":"issue", "child_task_id":"task",
            "kind":"issue_message", "message":dedicated, "summary":"Dedicated question"
        }))?);
        for resumed in [false, true] {
            assert!(
                !store
                    .coordination_context(&run, resumed, None, &history)?
                    .unwrap()
                    .contains("<silent/>")
            );
        }
        history
            .messages
            .push(OwnerMessageHistory::from_input(&run.inputs[0]).unwrap());
        run.inputs.clear();
        assert!(
            !store
                .coordination_context(&run, false, None, &history)?
                .unwrap()
                .contains("<silent/>")
        );
        run.assignment.feishu_group_source = false;
        history.messages.clear();
        run.assignment.followup.as_mut().unwrap().issue_state = "closed".into();
        for resumed in [false, true] {
            let context = store
                .coordination_context(&run, resumed, None, &history)?
                .unwrap();
            assert_eq!(context.contains("close again when settled"), !resumed);
        }
        run.assignment.placement.agent.category = "review".into();
        let review = store
            .coordination_context(&run, false, None, &history)?
            .unwrap();
        assert!(!review.contains("close again when settled"));
        assert!(!review.contains("title_direction"));
        run.assignment.placement.agent.category = "implementation".into();
        for coverage in ["local_only", "unverified_local_tail"] {
            history.coverage = Some(coverage);
            let context = store
                .coordination_context(&run, false, None, &history)?
                .unwrap();
            let (guidance, _) = context.rsplit_once('\n').unwrap();
            assert!(guidance.contains(coverage));
        }
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn review_tool_needs_the_server_capability_even_if_called_directly() -> Result<()> {
        let (root, _, _, run) = claimed_owner()?;
        for tool in ["tend_waitfor", "tend_subscribe"] {
            let call = ToolCall {
                call_id: "call".into(),
                thread_id: "thread".into(),
                turn_id: "turn".into(),
                namespace: None,
                tool: tool.into(),
                arguments: json!({"url":"https://code.byted.org/example/guide/merge_requests/204",
                    "event":"review","state":"approved","head_sha":"A".repeat(40)}),
            };
            let invoke =
                |enabled| tools::action(&run, &call, &root, &root, "op", false, false, enabled);
            assert!(
                invoke(false)
                    .unwrap_err()
                    .to_string()
                    .contains("does not support")
            );
            assert!(
                matches!(invoke(true)?, WorkAction::WatchExternal { condition, .. }
                if condition.event == protocol::ExternalKind::Review
                    && condition.head_sha == Some("a".repeat(40)))
            );
        }
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn interleaved_sync_deliveries_follow_server_intake_order_on_continuation() -> Result<()> {
        let (root, config, store, first) = claimed_owner()?;
        store.0.execute_batch(
            "UPDATE received_assignments SET execution_state='active' WHERE id='assignment';
             DROP VIEW local_workspace_claims;
             DROP VIEW local_workspace_paths;
             ALTER TABLE local_issue_inputs DROP COLUMN order_seq;
             PRAGMA user_version=11;",
        )?;
        let legacy = |id: &str| {
            json!({"assignment_id":"assignment", "input_id":id, "kind":"issue_closed",
                   "child_issue_id":id, "child_task_id":id, "summary":"Child closed"})
        };
        // Populate a v11 store with legacy inputs already queued behind the live Run.
        for id in ["legacy-z", "legacy-a"] {
            let input: IssueDelivery = serde_json::from_value(legacy(id))?;
            store.0.execute(
                "INSERT INTO local_issue_inputs(id,assignment_id,child_issue_id,payload)
                 VALUES (?1,'assignment',?1,?2)",
                params![id, serde_json::to_string(&input.input)?],
            )?;
        }
        drop(store);
        let mut store = Store::open(&root.join("runner.sqlite"), &config)?;
        let sync = |store: &mut Store, inputs| {
            store.apply_sync(
                &config,
                serde_json::from_value(json!({
                    "assignments":[], "confirmed_receipts":[], "inputs":inputs
                }))?,
                true,
            )
        };
        let mut fact = json!({
            "assignment_id":"assignment", "input_id":"fact", "order_seq":30,
            "child_issue_id":"issue", "child_task_id":"task", "kind":"external_fact",
            "summary":"Matching CI fact", "watch_id":"watch", "fact_id":"ci", "mode":"wait",
            "fact":{"event":"ci", "state":"success", "url":"https://github.com/example/repo/pull/1"}
        });
        sync(&mut store, vec![fact.clone()])?;
        let mut early = legacy("child-first");
        early["order_seq"] = json!(10);
        let mut middle = legacy("child-second");
        middle["order_seq"] = json!(20);
        fact.as_object_mut().unwrap().remove("order_seq");
        sync(&mut store, vec![early, middle, fact])?;
        assert!(store.native_turn_active(&first.id)?);
        assert!(run_inputs(&store.0, &first.id)?.is_empty());
        assert!(store.next_queued_run(1)?.is_none());
        store.finish(
            &first,
            protocol::RunOutcome::Completed,
            None,
            None,
            &[],
            None,
        )?;

        let next = store.next_queued_run(1)?.expect("queued continuation");
        let expected = [
            "legacy-z",
            "legacy-a",
            "child-first",
            "child-second",
            "fact",
        ];
        assert_eq!(run_inputs(&store.0, &next.id)?, next.inputs);
        assert_eq!(
            next.inputs
                .iter()
                .map(|input| input.input_id.as_str())
                .collect::<Vec<_>>(),
            expected,
        );
        store.0.execute(
            "UPDATE local_runs SET thread_id='thread' WHERE id=?1",
            [&next.id],
        )?;
        store.mark_started(&next, "next-turn", &[])?;
        let observed = store
            .records()?
            .into_iter()
            .find_map(|record| match record {
                protocol::RunnerRecord::Run(run) if run.run_id == next.id => Some(run),
                _ => None,
            })
            .expect("continuation RunObservation");
        assert_eq!(observed.phase, protocol::RunPhase::Started);
        assert_eq!(observed.input_ids, expected);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn issue_attachment_read_follows_run_binding_and_live_steer() -> Result<()> {
        let (root, config, mut store, run) = claimed_owner()?;
        let id = format!("{}{}", protocol::ISSUE_UPLOAD_PREFIX, "1".repeat(64));
        let input = json!({
            "assignment_id":"assignment", "input_id":"message", "child_issue_id":"issue",
            "child_task_id":"task", "kind":"issue_message", "summary":"Example",
            "message":{"id":"message", "issue_id":"issue", "issue_title":"Fixture",
                       "kind":"user", "author":"user", "text":"Example",
                       "artifacts":[{"id":id,"name":"note.txt","bytes":4,"available":true}]},
            "order_seq":25, "steer_run_id":run.id
        });
        store.apply_sync(
            &config,
            serde_json::from_value(json!({
                "assignments":[], "confirmed_receipts":[], "inputs":[input]
            }))?,
            true,
        )?;
        assert!(
            store
                .received_issue_attachment(&run, "message", &id)?
                .is_none()
        );
        assert_eq!(
            store.begin_issue_steer(&run.id, "assignment")?.unwrap().0,
            "message"
        );
        assert!(
            store
                .received_issue_attachment(&run, "other", &id)?
                .is_none()
        );
        let file = store
            .received_issue_attachment(&run, "message", &id)?
            .unwrap();
        assert_eq!(file.name, "note.txt");
        store.observe_issue_steer(&run.id, "message")?;
        assert_eq!(
            store.received_issue_attachment(&run, "message", &id)?,
            Some(file)
        );
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn sequenced_steer_waits_behind_legacy_queue_input() -> Result<()> {
        let (root, config, mut store, first) = claimed_owner()?;
        store.0.execute(
            "UPDATE received_assignments SET execution_state='active' WHERE id='assignment'",
            [],
        )?;
        let queue = json!({
            "assignment_id":"assignment", "input_id":"A", "child_issue_id":"issue",
            "child_task_id":"task", "kind":"issue_message", "summary":"Older queued message",
            "message":{"id":"A", "issue_id":"issue", "issue_title":"Fixture",
                       "kind":"user", "author":"Ada", "text":"Older queued message"}
        });
        let steer = json!({
            "assignment_id":"assignment", "input_id":"B", "child_issue_id":"issue",
            "child_task_id":"task", "kind":"issue_message", "summary":"Newer direct message",
            "message":{"id":"B", "issue_id":"issue", "issue_title":"Fixture",
                       "kind":"user", "author":"Ada", "text":"Newer direct message"},
            "order_seq":25, "steer_run_id":first.id
        });
        for input in [queue, steer] {
            store.apply_sync(
                &config,
                serde_json::from_value(json!({
                    "assignments":[], "confirmed_receipts":[], "inputs":[input]
                }))?,
                true,
            )?;
        }
        assert!(store.native_turn_active(&first.id)?);
        let state: String = store.0.query_row(
            "SELECT state FROM local_issue_steers WHERE input_id='B'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(state, "pending");
        assert!(store.begin_issue_steer(&first.id, "assignment")?.is_none());

        store.finish(
            &first,
            protocol::RunOutcome::Completed,
            None,
            None,
            &[],
            None,
        )?;
        let next = store.next_queued_run(1)?.expect("queued continuation");
        assert_eq!(
            next.inputs
                .iter()
                .map(|input| input.input_id.as_str())
                .collect::<Vec<_>>(),
            ["A", "B"],
        );
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn replay_enriches_unclaimed_order_without_reversing_reassignment() -> Result<()> {
        let (root, _, store, _) = claimed_owner()?;
        store.0.execute_batch(
            "INSERT INTO received_assignments(id,task_id,contract,repositories,decision)
             SELECT 'successor',task_id,contract,repositories,decision
             FROM received_assignments WHERE id='assignment';",
        )?;
        let mut delivery: IssueDelivery = serde_json::from_value(json!({
            "assignment_id":"assignment", "input_id":"input", "kind":"issue_closed",
            "child_issue_id":"child", "child_task_id":"child-task", "summary":"Child closed"
        }))?;
        accept_input(&store.0, &delivery)?;
        delivery.order_seq = Some(17);
        accept_input(&store.0, &delivery)?;
        delivery.assignment_id = "successor".into();
        delivery.order_seq = None;
        accept_input(&store.0, &delivery)?;
        delivery.assignment_id = "assignment".into();
        accept_input(&store.0, &delivery)?;
        let saved: (String, Option<i64>) = store.0.query_row(
            "SELECT assignment_id, order_seq FROM local_issue_inputs WHERE id='input'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(saved, ("successor".into(), Some(17)));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn report_review_retry_inherits_the_original_reply_destination() -> Result<()> {
        let (root, config, mut store, run) = claimed_owner()?;
        let features = serde_json::from_value(json!({
            "assignments":[], "confirmed_receipts":[], "review_group_replies":true
        }))?;
        store.apply_sync(&config, features, true)?;
        let input =
            json!({"message":{"id":"comment","issue_id":"issue","feishu_review_source":{}}});
        store.0.execute(
            "INSERT INTO local_issue_inputs(id,assignment_id,child_issue_id,payload)
             VALUES ('input','assignment','issue',?1)",
            [input.to_string()],
        )?;
        let mut call = ToolCall {
            call_id: "report".into(),
            thread_id: "thread".into(),
            turn_id: "turn".into(),
            namespace: None,
            tool: "tend_report_result".into(),
            arguments: json!({"summary":"Investigation evidence", "reply_to":"comment"}),
        };
        let mut accept = |call: &ToolCall| -> Result<WorkOperation> {
            Ok(store
                .accept_operation(&run, call, &config, |id| {
                    tools::action(
                        &run,
                        call,
                        Path::new("."),
                        Path::new("."),
                        id,
                        false,
                        true,
                        false,
                    )
                })?
                .expect("expected an accepted operation"))
        };
        let report = accept(&call)?;
        call.call_id = "first".into();
        call.tool = "tend_request_attention".into();
        call.arguments = json!({"after_report_id":report.operation_id, "report_review":true,
                                "reply_to":"comment", "question":"Accept the report?"});
        let first = accept(&call)?;
        call.call_id = "retry".into();
        call.arguments.as_object_mut().unwrap().remove("reply_to");
        assert_eq!(accept(&call)?, first);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn claimed_turn_gates_and_replays_offline_group_operations() -> Result<()> {
        let (root, config, mut store, run) = claimed_owner()?;
        let mut call = ToolCall {
            call_id: "call".into(),
            thread_id: "thread".into(),
            turn_id: "turn".into(),
            namespace: None,
            tool: "tend_manage_feishu_group".into(),
            arguments: json!({"action":"create"}),
        };
        let accept = |store: &mut Store, call: &ToolCall| {
            store.accept_operation(&run, call, &config, |id| {
                tools::action(
                    &run,
                    call,
                    Path::new("."),
                    Path::new("."),
                    id,
                    false,
                    false,
                    false,
                )
            })
        };
        let advertised = |enabled| {
            tools::catalogue(
                &run.assignment,
                false,
                false,
                false,
                false,
                enabled,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
            )
            .1
            .iter()
            .any(|tool| tool["name"] == "tend_manage_feishu_group")
        };
        assert!(!advertised(false));
        assert!(accept(&mut store, &call).is_err());
        let reply = serde_json::from_value(json!({
            "assignments":[],"confirmed_receipts":[],"issue_feishu_group":true
        }))?;
        store.apply_sync(&config, reply, true)?;
        assert!(advertised(store.server_feature("issue_feishu_group")?));
        let saved = accept(&mut store, &call)?.unwrap();
        assert_eq!(saved, accept(&mut store, &call)?.unwrap());
        let outbox: String = store.0.query_row(
            "SELECT observation FROM run_outbox WHERE record_kind='operation'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(saved, serde_json::from_str::<WorkOperation>(&outbox)?);
        call.call_id = "stale".into();
        call.turn_id = "prior-turn".into();
        assert!(accept(&mut store, &call).is_err());
        let count: u64 =
            store
                .0
                .query_row("SELECT count(*) FROM local_work_operations", [], |r| {
                    r.get(0)
                })?;
        assert_eq!(count, 1);
        call.call_id = "progress".into();
        call.turn_id = "turn".into();
        call.tool = "tend_post_issue_message".into();
        call.arguments = json!({"text":"Still checking.", "independent":true});
        assert!(accept(&mut store, &call).is_err());
        let enabled = serde_json::from_value(json!({
            "assignments":[],"confirmed_receipts":[],"independent_group_posts":true
        }))?;
        store.apply_sync(&config, enabled, true)?;
        let progress = accept(&mut store, &call)?.unwrap();
        assert_eq!(progress, accept(&mut store, &call)?.unwrap());
        assert!(matches!(
            progress.action,
            WorkAction::PostIssueMessage {
                independent: true,
                ..
            }
        ));
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }
}
