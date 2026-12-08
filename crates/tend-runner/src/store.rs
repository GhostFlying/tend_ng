mod commentary;
mod control;
mod coordination;
pub(crate) use coordination::bounded_background;
mod handoff;
mod issue_steer;
pub(crate) mod preparation;
mod reclaim;
mod reconcile;
pub mod run;
mod token_usage;

use crate::config::Config;
use anyhow::{Result, ensure};
use protocol::{AgentCategory, ClaimDecision, ClaimReceipt, RUNNER_SYNC_BATCH, RunnerSyncReply};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::{path::Path, sync::mpsc::SyncSender, time::Duration};

pub struct Store(Connection, Option<SyncSender<()>>);

impl Store {
    pub fn notifying(mut self, wake: SyncSender<()>) -> Self {
        self.1 = Some(wake);
        self
    }

    fn wake_sync(&self) {
        if let Some(wake) = &self.1 {
            let _ = wake.try_send(());
        }
    }

    pub fn retention_conflict(
        &self,
        path: &str,
        stamp: &protocol::WorkspaceStamp,
    ) -> Result<Option<&'static str>> {
        let physical = stamp
            .path
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("non-UTF-8 workspace path"))?;
        if self.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM local_runs r JOIN local_workspace_claims a ON a.id=r.assignment_id
                 WHERE r.workspace_stamp IS NOT NULL AND a.path IS NOT ?1 AND (
                    r.workspace_stamp->>'path'=?2 OR
                    (r.workspace_stamp->>'device'=?3 AND r.workspace_stamp->>'inode'=?4)))",
            params![path,physical,stamp.device,stamp.inode], |row|row.get::<_,bool>(0),
        )? {
            return Ok(Some("workspace_has_recorded_local_alias"));
        }
        let busy: bool = self.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM local_workspace_claims a WHERE a.path=?1
               AND (a.execution_state IN ('queued','active','waiting','waiting_external') OR a.retains_workspace=1
                    OR EXISTS(SELECT 1 FROM local_runs r WHERE r.assignment_id=a.id AND r.state IN ('prepared','running'))))",
            [path], |row| row.get(0),
        )?;
        Ok(busy.then_some("local_workspace_claimed"))
    }

    pub fn open(path: &Path, config: &Config) -> Result<Self> {
        let mut database = Connection::open(path)?;
        database.busy_timeout(Duration::from_secs(5))?;
        database.pragma_update(None, "journal_mode", "WAL")?;
        database.pragma_update(None, "synchronous", "FULL")?;
        database.pragma_update(None, "foreign_keys", true)?;
        let tx = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS runner_instance (
                 singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
                 runner_id TEXT NOT NULL,
                 host_id TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS received_assignments (
                 id TEXT PRIMARY KEY,
                 task_id TEXT NOT NULL,
                 contract TEXT NOT NULL,
                 repositories TEXT NOT NULL,
                 decision TEXT NOT NULL,
                 acknowledged INTEGER NOT NULL DEFAULT 0
             );
             CREATE INDEX IF NOT EXISTS unsent_claims
                ON received_assignments(acknowledged) WHERE acknowledged = 0;
             CREATE INDEX IF NOT EXISTS local_assignments_by_task ON received_assignments(task_id);
             CREATE TABLE IF NOT EXISTS local_execution_limit (
                 singleton INTEGER PRIMARY KEY CHECK(singleton = 1), slots INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS local_task_defaults (
                 task_id TEXT PRIMARY KEY, reasoning_effort TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS local_server_features (name TEXT PRIMARY KEY);
             CREATE TABLE IF NOT EXISTS local_attention_withdrawals (
                 attention_id TEXT PRIMARY KEY,
                 operation_id TEXT NOT NULL UNIQUE
             );
             CREATE TABLE IF NOT EXISTS local_agent_capabilities (
                 singleton INTEGER PRIMARY KEY CHECK(singleton = 1), catalogue TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS local_agent_categories (
                 singleton INTEGER PRIMARY KEY CHECK(singleton = 1), catalogue TEXT NOT NULL
             );",
        )?;
        run::create_tables(&tx)?;
        commentary::create_tables(&tx)?;
        preparation::create_tables(&tx)?;
        token_usage::create_tables(&tx)?;
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS records_by_assignment ON run_outbox(assignment_id);
             CREATE INDEX IF NOT EXISTS local_runs_by_workspace_path ON local_runs((workspace_stamp->>'path'))
               WHERE workspace_stamp IS NOT NULL;
             CREATE INDEX IF NOT EXISTS local_runs_by_workspace_inode ON local_runs(
                 (workspace_stamp->>'device'),(workspace_stamp->>'inode'))
               WHERE workspace_stamp IS NOT NULL;
             CREATE TABLE IF NOT EXISTS local_fetch_retries (
                 run_id TEXT PRIMARY KEY REFERENCES local_runs(id),
                 repo_id TEXT NOT NULL,
                 result TEXT,
                 first_error TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS local_report_review_replays (
                 run_id TEXT NOT NULL REFERENCES local_runs(id),
                 call_id TEXT NOT NULL,
                 request TEXT NOT NULL,
                 operation_id TEXT NOT NULL REFERENCES local_work_operations(id),
                 PRIMARY KEY(run_id, call_id)
             );
             CREATE TABLE IF NOT EXISTS local_attention_stop_fences (
                 assignment_id TEXT PRIMARY KEY REFERENCES received_assignments(id),
                 run_id TEXT NOT NULL REFERENCES local_runs(id)
             );",
        )?;
        tx.execute(
            "INSERT INTO runner_instance VALUES (1, ?1, ?2) ON CONFLICT DO NOTHING",
            params![config.runner_id, config.host_id],
        )?;
        let same = tx.query_row(
            "SELECT runner_id = ?1 AND host_id = ?2 FROM runner_instance WHERE singleton = 1",
            params![config.runner_id, config.host_id],
            |row| row.get::<_, bool>(0),
        )?;
        ensure!(
            same,
            "Runner database belongs to a different Runner or Host"
        );
        tx.commit()?;
        Ok(Self(database, None))
    }

    pub fn unfinished(&self) -> Result<u32> {
        Ok(self.0.query_row(
            "SELECT COUNT(*) FROM local_workspace_claims a WHERE a.execution_state = 'active'
                OR (a.execution_state = 'queued' AND NOT a.awaiting_review_placement AND NOT EXISTS (
                    SELECT 1 FROM local_workspace_claims holder
                    WHERE holder.id != a.id AND holder.path = a.path AND (
                      (holder.retains_workspace = 1 AND holder.task_id IS NOT a.author_task)
                      OR (holder.pending_review AND holder.task_id IS NOT a.author_task)
                      OR (holder.execution_state = 'queued' AND holder.author_task = a.task_id AND a.pending_review))
                ))",
            [],
            |row| row.get(0),
        )?)
    }

    pub fn receipts(&self) -> Result<Vec<ClaimReceipt>> {
        let mut statement = self.0.prepare(
            "SELECT id, decision FROM received_assignments WHERE acknowledged = 0 ORDER BY rowid LIMIT ?1",
        )?;
        statement
            .query_map([RUNNER_SYNC_BATCH], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .map(|row| {
                let (assignment_id, decision) = row?;
                Ok(ClaimReceipt {
                    assignment_id,
                    decision: serde_json::from_str(&decision)?,
                })
            })
            .collect()
    }

    pub fn server_feature(&self, name: &str) -> Result<bool> {
        server_feature(&self.0, name)
    }

    pub fn selection_directory(&self) -> Result<(Vec<AgentCategory>, Vec<protocol::Capability>)> {
        let snapshot = self.0.unchecked_transaction()?;
        let directory = (self.agent_categories()?, self.capabilities()?);
        snapshot.commit()?;
        Ok(directory)
    }

    pub fn agent_categories(&self) -> Result<Vec<AgentCategory>> {
        let saved = self.saved_agent_categories()?;
        saved.map_or_else(
            || Ok(protocol::default_agent_categories()),
            |raw| Ok(serde_json::from_str(&raw)?),
        )
    }

    fn saved_capabilities(&self) -> Result<Option<String>> {
        Ok(self
            .0
            .query_row(
                "SELECT catalogue FROM local_agent_capabilities WHERE singleton=1",
                [],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub(crate) fn capabilities(&self) -> Result<Vec<protocol::Capability>> {
        self.saved_capabilities()?.map_or_else(
            || Ok(protocol::default_capabilities()),
            |raw| Ok(serde_json::from_str(&raw)?),
        )
    }

    fn saved_agent_categories(&self) -> Result<Option<String>> {
        Ok(self
            .0
            .query_row(
                "SELECT catalogue FROM local_agent_categories WHERE singleton = 1",
                [],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn apply_sync(
        &mut self,
        config: &Config,
        reply: RunnerSyncReply,
        ordered: bool,
    ) -> Result<()> {
        // Install immutable history before accepting an assignment that names
        // it. A lost reply can safely replay either commit.
        if let Some(delta) = reply.repo_guidance_delta {
            config.guidance().install(delta)?;
        }
        let category_snapshot = reply
            .agent_categories
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let categories_changed = ordered && self.saved_agent_categories()? != category_snapshot;
        let caps_snapshot = reply
            .agent_capabilities
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let caps_changed = ordered && self.saved_capabilities()? != caps_snapshot;
        let mut changed_features = Vec::new();
        if ordered {
            for (name, advertised) in [
                ("issue_rename", reply.issue_rename),
                ("run_commentary", reply.run_commentary),
                ("workspace_preparation", reply.workspace_preparation),
                ("issue_schedules", reply.issue_schedules),
                ("issue_reassignment", reply.issue_reassignment),
                ("attention_withdrawal", reply.attention_withdrawal),
                ("issue_feishu_group", reply.issue_feishu_group),
                ("review_group_replies", reply.review_group_replies),
                ("independent_group_posts", reply.independent_group_posts),
                ("task_model_requirements", reply.task_model_requirements),
                ("inline_investigations", reply.inline_investigations),
                ("recursive_issue_trees", reply.recursive_issue_trees),
                ("github_attempts", reply.github_attempts),
                ("cq_watches", reply.cq_watches),
                ("review_watches", reply.review_watches),
                ("timer_waits", reply.timer_waits),
                (
                    "additional_work_delegation",
                    reply.additional_work_delegation,
                ),
            ] {
                if self.server_feature(name)? != advertised {
                    changed_features.push((name, advertised));
                }
            }
        }
        let execution_limit = if let Some(slots) = reply.execution_slot_limit {
            let saved: Option<u32> = self
                .0
                .query_row("SELECT slots FROM local_execution_limit", [], |row| {
                    row.get(0)
                })
                .optional()?;
            (saved != Some(slots)).then_some(slots)
        } else {
            None
        };

        if reply.confirmed_token_usage.is_empty()
            && reply.confirmed_commentary.is_empty()
            && reply.assignments.is_empty()
            && reply.confirmed_receipts.is_empty()
            && reply.confirmed_runs.is_empty()
            && reply.confirmed_operations.is_empty()
            && reply.inputs.is_empty()
            && reply.controls.is_empty()
            && reply.drain_to.is_none()
            && reply.workspace_reclaims.is_empty()
            && reply.confirmed_reclaims.is_empty()
            && execution_limit.is_none()
            && changed_features.is_empty()
            && reply.applied_attention_withdrawals.is_empty()
            && !caps_changed
            && !categories_changed
        {
            return Ok(());
        }
        let mut profile = config.registered_profile(self.unfinished()?, &self.capabilities()?)?;
        // Claim using the same eligibility rules the issuing Server negotiated.
        profile.dynamic_categories = reply.agent_categories.is_some();
        let catalogue = reply
            .agent_categories
            .unwrap_or_else(protocol::default_agent_categories);
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if caps_changed {
            if let Some(raw) = caps_snapshot {
                tx.execute(
                    "INSERT OR REPLACE INTO local_agent_capabilities VALUES (1, ?)",
                    [raw],
                )?;
            } else {
                tx.execute("DELETE FROM local_agent_capabilities", [])?;
            }
        }
        if categories_changed {
            if let Some(raw) = category_snapshot {
                tx.execute(
                    "INSERT INTO local_agent_categories VALUES (1, ?1)
                     ON CONFLICT(singleton) DO UPDATE SET catalogue = excluded.catalogue",
                    [raw],
                )?;
            } else {
                tx.execute("DELETE FROM local_agent_categories", [])?;
            }
        }
        for (name, advertised) in changed_features {
            if advertised {
                tx.execute(
                    "INSERT OR IGNORE INTO local_server_features VALUES (?1)",
                    [name],
                )?;
            } else {
                tx.execute("DELETE FROM local_server_features WHERE name = ?1", [name])?;
            }
        }
        if let Some(target) = &reply.drain_to {
            handoff::accept_drain(&tx, target)?;
        }
        if let Some(slots) = execution_limit {
            tx.execute(
                "INSERT INTO local_execution_limit VALUES (1, ?1)
                 ON CONFLICT(singleton) DO UPDATE SET slots = excluded.slots",
                [slots],
            )?;
        }
        for id in reply.confirmed_reclaims {
            tx.execute(
                "UPDATE local_workspace_reclaims SET acknowledged = 1 WHERE id = ?1",
                [&id],
            )?;
        }
        for command in reply.workspace_reclaims {
            reclaim::accept(&tx, &command)?;
        }
        for acknowledged in reply.confirmed_receipts {
            tx.execute(
                "UPDATE received_assignments SET acknowledged = 1 WHERE id = ?1",
                [acknowledged],
            )?;
        }
        for event in reply
            .confirmed_runs
            .iter()
            .chain(&reply.confirmed_operations)
        {
            tx.execute(
                "UPDATE run_outbox SET acknowledged = 1 WHERE id = ?1",
                [event],
            )?;
        }
        commentary::confirm(&tx, &reply.confirmed_commentary)?;
        preparation::confirm(&tx, &reply.confirmed_preparations)?;
        for id in reply.confirmed_token_usage {
            tx.execute(
                "UPDATE local_token_usage SET acknowledged = 1 WHERE id = ?1 AND acknowledged = 0",
                [id],
            )?;
        }
        for assignment in reply.assignments {
            ensure!(
                assignment.placement.runner_id == config.runner_id
                    && assignment.placement.host_id == config.host_id,
                "assignment is addressed to a different Runner or Host",
            );
            let id = &assignment.placement.assignment_id;
            let contract = serde_json::to_string(&assignment)?;
            let prior = tx
                .query_row(
                    "SELECT contract FROM received_assignments WHERE id = ?1",
                    [id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            if let Some(prior) = prior {
                if contract == prior {
                    continue;
                }
                let mut original: protocol::TaskAssignment = serde_json::from_str(&prior)?;
                // A legacy Runner can have accepted this immutable contract
                // without retaining its optional presentation-only history.
                let fill_history = original.owner_message_history.is_empty();
                let mut supplied: protocol::TaskAssignment = serde_json::from_str(&contract)?;
                if fill_history || supplied.owner_message_history.is_empty() {
                    original.owner_message_history.clear();
                    supplied.owner_message_history.clear();
                }
                ensure!(
                    original == supplied,
                    "assignment changes its original contract"
                );
                if fill_history && !assignment.owner_message_history.is_empty() {
                    tx.execute(
                        "UPDATE received_assignments SET contract = ?2 WHERE id = ?1",
                        params![id, contract],
                    )?;
                }
                continue;
            }

            let agent = &assignment.placement.agent;
            let launch = config.versions().launcher(agent)?;
            let mut contract_profile;
            let claim_profile = if (profile.dynamic_categories
                || config.inventory().agents.contains(agent))
                && launch.is_some()
                && !profile.agents.contains(agent)
            {
                // This exact version was previously advertised on this Host.
                // Only this Task's binding may use it; never advertise it for new work.
                contract_profile = profile.clone();
                contract_profile
                    .agents
                    .retain(|current| current.id != agent.id);
                contract_profile.agents.push(agent.clone());
                &contract_profile
            } else {
                &profile
            };
            let decision = if launch.is_none() {
                ClaimDecision::Rejected {
                    reason: format!(
                        "Host has no saved launcher for Agent {} revision {}",
                        agent.id, agent.revision
                    ),
                }
            } else {
                Config::decide(&assignment, claim_profile, &catalogue)
            };
            let app_server = if decision == ClaimDecision::Accepted {
                launch.as_ref().map(serde_json::to_string).transpose()?
            } else {
                None
            };
            let (repositories, state) = if decision == ClaimDecision::Accepted {
                let state = match assignment.handoff.as_ref().map(|context| &context.phase) {
                    Some(protocol::HandoffPhase::Waiting) => "waiting",
                    Some(protocol::HandoffPhase::WaitingExternal) => "waiting_external",
                    _ => "queued",
                };
                (config.repositories_for(&assignment)?, state)
            } else {
                ("[]".to_owned(), "rejected")
            };
            tx.execute(
                "INSERT INTO received_assignments (id, task_id, contract, repositories, decision,
                                                   execution_state, retains_workspace, app_server)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    id,
                    assignment.task_id,
                    contract,
                    repositories,
                    serde_json::to_string(&decision)?,
                    state,
                    state == "waiting_external"
                        || state == "queued"
                            && assignment.handoff.as_ref().is_some_and(|handoff| {
                                handoff.operations.iter().any(|op| {
                                    matches!(
                                        op.action,
                                        protocol::WorkAction::WatchExternal {
                                            mode: protocol::WatchMode::Wait,
                                            ..
                                        } | protocol::WorkAction::WaitUntil { .. }
                                    )
                                })
                            }),
                    app_server
                ],
            )?;
        }
        for command in reply.controls {
            control::accept(&tx, &command)?;
        }
        for id in reply.applied_attention_withdrawals {
            coordination::record_withdrawal(&tx, &id)?;
        }
        coordination::settle_withdrawal_fences(&tx, &reply.confirmed_operations)?;
        for input in reply.inputs {
            coordination::accept_input(&tx, &input)?;
        }
        tx.commit()?;
        Ok(())
    }
}

fn server_feature(db: &Connection, name: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM local_server_features WHERE name = ?1)",
        [name],
        |row| row.get(0),
    )?)
}
