use super::{Store, runner::FRESH_SECONDS};
use anyhow::{Context, Result, ensure};
use protocol::{
    RETENTION_DAY, RETENTION_DEFAULT_DAYS, RETENTION_STAT_DAYS, RetentionAction, RetentionGrant,
    RetentionObservation, RetentionPage, RetentionRecovery, RetentionRequest, RetentionWorkspace,
    valid_id, valid_workspace_path,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::path::{Component, Path};

pub fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(include_str!("retention/schema.sql"))?;
    Ok(())
}

#[derive(Copy, Clone)]
pub struct Policy(i64);

impl Policy {
    pub fn from_env() -> Result<Self> {
        let days = match std::env::var("TEND_WORKSPACE_RETENTION_DAYS") {
            Ok(value) => value
                .parse::<u32>()
                .context("invalid TEND_WORKSPACE_RETENTION_DAYS")?,
            Err(std::env::VarError::NotPresent) => RETENTION_DEFAULT_DAYS,
            Err(error) => return Err(error.into()),
        };
        ensure!(days > 0, "TEND_WORKSPACE_RETENTION_DAYS must be positive");
        Ok(Self(i64::from(days)))
    }

    fn cleanup_due(self, since: i64, now: i64) -> bool {
        since <= now - self.0 * RETENTION_DAY
    }
}

const LINEAGE: &str = "WITH RECURSIVE lineage(id) AS (
    VALUES(?1) UNION SELECT r.predecessor FROM runner_replacements r
    JOIN lineage l ON l.id=r.successor WHERE r.drained_at IS NOT NULL
)";

struct Workspace {
    id: i64,
    host: String,
    path: String,
    observed_at: Option<i64>,
    observation: Option<String>,
    measured_generation: Option<String>,
    size_observed_at: Option<i64>,
    allocated_bytes: Option<i64>,
    size_unavailable: Option<String>,
}

impl Workspace {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            host: row.get(1)?,
            path: row.get(2)?,
            observed_at: row.get(3)?,
            observation: row.get(4)?,
            measured_generation: row.get(5)?,
            size_observed_at: row.get(6)?,
            allocated_bytes: row.get(7)?,
            size_unavailable: row.get(8)?,
        })
    }

    fn get(db: &Connection, id: i64) -> Result<Option<Self>> {
        Ok(db
            .query_row(
                "SELECT * FROM retention_workspaces WHERE id=?1",
                [id],
                Self::read,
            )
            .optional()?)
    }

    fn candidate(&self, idle: &Idle, policy: Policy, now: i64) -> RetentionWorkspace {
        RetentionWorkspace {
            id: self.id,
            path: self.path.clone(),
            generation: idle.generation.clone(),
            cleanup_due: policy.cleanup_due(idle.since, now),
            measure: idle.since <= now - RETENTION_STAT_DAYS * RETENTION_DAY
                && (self.measured_generation.as_ref() != Some(&idle.generation)
                    || self
                        .size_observed_at
                        .is_none_or(|at| at <= now - 30 * RETENTION_DAY)),
        }
    }
}

struct Idle {
    since: i64,
    generation: String,
    issues: Vec<String>,
}

// Uses indexed binding identities, not the Issue tree. A Task may have more
// than one assignment; claims on the same physical scope count only once.
fn idle(db: &Connection, workspace: &Workspace) -> Result<std::result::Result<Idle, &'static str>> {
    if !valid_workspace_path(&workspace.path) {
        return Ok(Err("unknown_workspace_binding"));
    }
    let mut query = db.prepare_cached(
        "SELECT DISTINCT i.id,i.state,c.terminal_at,c.activity_at,c.revision
         FROM retention_bindings b JOIN runner_assignments a ON a.id=b.assignment_id
         JOIN issues i ON i.id=b.issue_id LEFT JOIN retention_issue_clock c ON c.issue_id=i.id
         WHERE b.workspace_id=?1 AND a.state='accepted' ORDER BY i.id",
    )?;
    let mut since = 0;
    let mut marks = Vec::new();
    let mut issues = Vec::new();
    for row in query.query_map([workspace.id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<i64>>(2)?,
            row.get::<_, Option<i64>>(3)?,
            row.get::<_, Option<i64>>(4)?,
        ))
    })? {
        let (issue, state, terminal_at, activity_at, revision) = row?;
        if !matches!(state.as_str(), "closed" | "cancelled") {
            return Ok(Err("associated_issue_open"));
        }
        let (Some(terminal_at), Some(activity_at), Some(revision)) =
            (terminal_at, activity_at, revision)
        else {
            return Ok(Err("unknown_issue_clock"));
        };
        since = since.max(terminal_at).max(activity_at);
        marks.push((issue.clone(), terminal_at, activity_at, revision));
        issues.push(issue);
    }
    if issues.is_empty() {
        return Ok(Err("no_accepted_workspace_binding"));
    }
    let uncertain = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM retention_bindings b JOIN runner_assignments a ON a.id=b.assignment_id
           WHERE b.workspace_id=?1 AND b.legacy_review AND a.state IN ('accepted','issued','reserved'))",
        [workspace.id], |row| row.get::<_, bool>(0),
    )?;
    if uncertain {
        return Ok(Err("legacy_review_workspace_binding"));
    }
    let busy = db.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM retention_bindings b JOIN runner_assignments a ON a.id=b.assignment_id
            JOIN tasks t ON t.id=b.task_id WHERE b.workspace_id=?1 AND (
               a.state IN ('issued','reserved') OR (a.state='accepted' AND (
               t.status NOT IN ('completed','failed','cancelled') OR EXISTS(
                  SELECT 1 FROM task_runs r WHERE r.task_id=t.id AND r.assignment_id=a.id
                  AND r.observation->'phase'->>'state'='started')))))
         OR EXISTS(
            SELECT 1 FROM retention_bindings b JOIN tasks t ON t.issue_id=b.issue_id
            JOIN issues i ON i.id=t.issue_id WHERE b.workspace_id=?1 AND t.current_assignment IS NULL
              AND t.status NOT IN ('completed','failed','cancelled')
              AND coalesce('workspaces/'||coalesce(t.workspace_key,i.parent_issue_id),'tasks/'||t.id)=?2)
         OR EXISTS(
            SELECT 1 FROM retention_bindings b JOIN issues i ON i.id=b.issue_id
            JOIN workspace_reclaims w ON w.issue_id=coalesce(i.parent_issue_id,i.id)
            WHERE b.workspace_id=?1 AND w.receipt IS NULL)",
        params![workspace.id, workspace.path], |row| row.get::<_, bool>(0),
    )?;
    if busy {
        return Ok(Err("task_or_reclaim_occupies_workspace"));
    }
    Ok(Ok(Idle {
        since,
        generation: serde_json::to_string(&marks)?,
        issues,
    }))
}

pub(super) fn blocks_path(db: &Connection, host: &str, path: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM retention_workspaces w
         JOIN retention_operations o ON o.workspace_id=w.id AND o.receipt IS NULL
         WHERE (w.host,w.path)=(?1,?2))",
        params![host, path],
        |row| row.get(0),
    )?)
}

pub(super) fn blocks_manual(db: &Connection, root_issue: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM retention_operations o
          JOIN retention_bindings b ON b.workspace_id=o.workspace_id JOIN issues i ON i.id=b.issue_id
          WHERE o.receipt IS NULL AND (i.id=?1 OR i.parent_issue_id=?1))",
        [root_issue], |row| row.get(0),
    )?)
}

fn current(db: &Connection, runner: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM runners r WHERE id=?1
           AND NOT EXISTS(SELECT 1 FROM runner_replacements p WHERE p.predecessor=r.id)
           AND (coalesce(r.profile->>'standby',0)=0 OR
                EXISTS(SELECT 1 FROM runner_replacements p WHERE p.successor=r.id))
           AND NOT EXISTS(SELECT 1 FROM runner_replacements p
                          WHERE p.successor=r.id AND p.drained_at IS NULL))",
        [runner],
        |row| row.get(0),
    )?)
}

fn owns(db: &Connection, runner: &str, root: &str, workspace: i64) -> Result<bool> {
    // Only one same-host lineage may authorize a physical path. Ambiguous
    // historical runners remain visible but cannot authorize deletion.
    Ok(db.query_row(&format!(
        "{LINEAGE}
         SELECT EXISTS(SELECT 1 FROM retention_bindings b JOIN runner_assignments a ON a.id=b.assignment_id
                       WHERE b.workspace_id=?2 AND a.state='accepted')
            AND NOT EXISTS(
            SELECT 1 FROM retention_bindings b JOIN runner_assignments a ON a.id=b.assignment_id
            JOIN runners r ON r.id=a.runner_id LEFT JOIN retention_runner_roots p ON p.runner=r.id
            WHERE b.workspace_id=?2 AND a.state='accepted'
              AND (a.runner_id NOT IN (SELECT id FROM lineage)
                   OR coalesce(p.path,r.profile->>'workspace_root',?3)<>?3))
            AND NOT EXISTS(
               SELECT 1 FROM retention_workspaces w
               JOIN runners r ON r.host_id=w.host
               LEFT JOIN retention_runner_roots p ON p.runner=r.id
               JOIN runner_assignments a ON a.runner_id=r.id
               JOIN tasks t ON t.id=a.task_id
               WHERE w.id=?2 AND r.id NOT IN (SELECT id FROM lineage)
                 AND coalesce(p.path,r.profile->>'workspace_root',?3)=?3
                 AND NOT EXISTS(SELECT 1 FROM runner_replacements x
                                WHERE x.predecessor=r.id AND x.drained_at IS NOT NULL)
                 AND (a.state IN ('issued','reserved') OR
                      (a.state='accepted' AND t.status NOT IN ('completed','failed','cancelled'))))"),
        params![runner, workspace, root], |row| row.get(0),
    )?)
}

fn physical_alias(
    db: &Connection,
    workspace: &Workspace,
    stamp: &protocol::WorkspaceStamp,
) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM task_runs r
            JOIN retention_bindings b ON b.assignment_id=r.assignment_id
            JOIN retention_workspaces w ON w.id=b.workspace_id
            WHERE w.host=?1 AND w.id!=?2
              AND r.observation->'stopped_execution'->'workspace' IS NOT NULL
              AND (r.observation->'stopped_execution'->'workspace'->>'device')=?3
              AND (r.observation->'stopped_execution'->'workspace'->>'inode')=?4
        )",
        params![workspace.host, workspace.id, stamp.device, stamp.inode],
        |row| row.get(0),
    )?)
}

fn can_settle(
    db: &Connection,
    runner: &str,
    origin: &str,
    root: &str,
    given_root: &str,
) -> Result<bool> {
    if root != given_root {
        return Ok(false);
    }
    if runner == origin {
        return Ok(db.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM runner_replacements WHERE predecessor=?1 AND drained_at IS NOT NULL)",
            [runner], |row| row.get(0),
        )?);
    }
    Ok(current(db, runner)?
        && db.query_row(
            &format!("{LINEAGE} SELECT EXISTS(SELECT 1 FROM lineage WHERE id=?2)"),
            params![runner, origin],
            |row| row.get::<_, bool>(0),
        )?)
}

pub(super) fn can_drain(db: &Connection, runner: &str) -> Result<bool> {
    // An older successor cannot settle a Host journal. Let the original
    // worker settle it before allowing that upgrade to finish draining.
    Ok(db.query_row(
        "SELECT NOT EXISTS(
           SELECT 1 FROM retention_operations o
           WHERE o.origin_runner=?1 AND o.receipt IS NULL AND NOT EXISTS(
              SELECT 1 FROM runner_replacements r JOIN retention_runner_roots p ON p.runner=r.successor
              WHERE r.predecessor=?1 AND p.path=o.workspace_root))",
        [runner], |row| row.get(0),
    )?)
}

fn timestamp(db: &Connection) -> Result<i64> {
    Ok(db.query_row("SELECT unixepoch()", [], |row| row.get(0))?)
}

const PAGE: i64 = 32;

fn poll(
    db: &Connection,
    runner: &str,
    host: &str,
    root: &str,
    after: Option<i64>,
    recover_after: i64,
    policy: Policy,
) -> Result<Value> {
    let scan_allowed = current(db, runner)?;
    // Recovery polling is frequent even on an idle Host. Drive it from
    // the partial pending-operation index, not the daily workspace index.
    let saved: Option<(i64, String)> = db.query_row(
        &format!("{LINEAGE}
         SELECT o.rowid,o.grant_body FROM retention_operations o INDEXED BY retention_inflight_origin
         CROSS JOIN retention_workspaces w ON w.id=o.workspace_id
         WHERE w.host=?2 AND o.workspace_root=?3 AND o.receipt IS NULL AND o.rowid>?5
           AND (o.origin_runner=?1 OR (?4 AND o.origin_runner IN (SELECT id FROM lineage)))
         ORDER BY o.rowid LIMIT 1"),
        params![runner,host,root,scan_allowed,recover_after], |row| Ok((row.get(0)?,row.get(1)?)),
    ).optional()?;
    let recovery = saved
        .map(|(seq, raw)| {
            Ok::<_, serde_json::Error>(RetentionRecovery {
                seq,
                grant: serde_json::from_str(&raw)?,
            })
        })
        .transpose()?;
    if after.is_none() || !scan_allowed {
        return Ok(serde_json::to_value(RetentionPage {
            scan_allowed,
            next: None,
            candidates: vec![],
            recovery,
        })?);
    }
    let now = timestamp(db)?;
    let mut q = db.prepare_cached(
        "SELECT * FROM retention_workspaces w WHERE w.host=?1 AND w.id>?2
          AND coalesce(w.observed_at,0)<=?3
          AND NOT EXISTS(SELECT 1 FROM retention_operations o WHERE o.workspace_id=w.id AND o.receipt IS NULL)
          ORDER BY w.id LIMIT ?4",
    )?;
    let scanned = q
        .query_map(
            params![host, after.unwrap(), now - RETENTION_DAY, PAGE],
            Workspace::read,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let next = (scanned.len() == PAGE as usize).then(|| scanned.last().unwrap().id);
    let mut candidates = Vec::new();
    for workspace in scanned {
        if let Ok(idle) = idle(db, &workspace)? {
            let candidate = workspace.candidate(&idle, policy, now);
            let scanned: Option<Value> = workspace
                .observation
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?;
            let unobserved = scanned
                .as_ref()
                .is_none_or(|value| value["generation"] != idle.generation);
            if (candidate.cleanup_due || candidate.measure || unobserved)
                && owns(db, runner, root, workspace.id)?
            {
                candidates.push(candidate);
            }
        }
    }
    Ok(serde_json::to_value(RetentionPage {
        scan_allowed,
        next,
        candidates,
        recovery,
    })?)
}

fn observe(
    db: &Connection,
    workspace: &Workspace,
    grant: &RetentionGrant,
    observation: &RetentionObservation,
    now: i64,
) -> Result<()> {
    db.execute(
        "UPDATE retention_workspaces SET observed_at=?2, observation=?3 WHERE id=?1",
        params![
            workspace.id,
            now,
            serde_json::to_string(&json!({
                "generation": grant.workspace.generation, "operation_id": grant.operation_id,
                "scan": observation,
            }))?
        ],
    )?;
    if grant.workspace.measure
        && (observation.allocated_bytes.is_some() || observation.size_unavailable.is_some())
    {
        db.execute(
            "UPDATE retention_workspaces SET measured_generation=?2,size_observed_at=?3,allocated_bytes=?4,size_unavailable=?5
             WHERE id=?1",
            params![workspace.id,grant.workspace.generation,now,observation.allocated_bytes,observation.size_unavailable],
        )?;
    }
    Ok(())
}

impl Store {
    // Same authenticated Runner route as sync; no path is accepted as deletion
    // authority from a user request. A registered Runner cannot move roots
    // across retries, and successors can only continue the stored root.
    pub fn retention_runner(
        &mut self,
        runner: &str,
        req: RetentionRequest,
        policy: Policy,
    ) -> Result<Option<Value>> {
        let root = req.workspace_root.as_str();
        let path = Path::new(root);
        if !path.is_absolute()
            || !path
                .components()
                .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
        {
            return Ok(None);
        }
        let profile = self.db.query_row(
            "SELECT r.host_id,r.profile->>'workspace_root',p.path FROM runners r
             LEFT JOIN retention_runner_roots p ON p.runner=r.id
             WHERE r.id=?1 AND r.last_seen>unixepoch()-?2
               AND NOT EXISTS(SELECT 1 FROM runner_replacements WHERE predecessor=r.id AND drained_at IS NOT NULL)",
            params![runner,FRESH_SECONDS], |row| Ok((row.get::<_,String>(0)?,row.get::<_,Option<String>>(1)?,row.get::<_,Option<String>>(2)?)),
        ).optional()?;
        let Some((host, configured, registered)) = profile else {
            return Ok(None);
        };
        if configured.as_deref().is_some_and(|path| path != root)
            || registered.as_deref().is_some_and(|path| path != root)
        {
            return Ok(None);
        }
        if registered.is_none() {
            self.db.execute(
                "INSERT OR IGNORE INTO retention_runner_roots(runner,path) VALUES (?1,?2)",
                params![runner, root],
            )?;
        }
        if let RetentionAction::Poll {
            after,
            recover_after,
        } = req.action
        {
            if after.is_some_and(|value| value < 0) || recover_after < 0 {
                return Ok(None);
            }
            let snapshot = self.db.unchecked_transaction()?;
            return Ok(Some(poll(
                &snapshot,
                runner,
                &host,
                root,
                after,
                recover_after,
                policy,
            )?));
        }
        let (grant, result) = match req.action {
            RetentionAction::Grant { grant } => (grant, None),
            RetentionAction::Finish { grant, observation } => (grant, Some(observation)),
            RetentionAction::Poll { .. } => unreachable!(),
        };
        if !valid_id(&grant.operation_id) || grant.workspace.id <= 0 {
            return Ok(None);
        }
        let raw = serde_json::to_string(&grant)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM retention_runner_roots p JOIN runners r ON r.id=p.runner
             WHERE p.runner=?1 AND p.path=?2 AND r.host_id=?3 AND
                 (r.profile->>'workspace_root' IS NULL OR r.profile->>'workspace_root'=?2))",
            params![runner, root, host],
            |row| row.get::<_, bool>(0),
        )? {
            return Ok(None);
        }
        let Some(workspace) = Workspace::get(&tx, grant.workspace.id)? else {
            return Ok(None);
        };
        if workspace.host != host || workspace.path != grant.workspace.path {
            return Ok(None);
        }
        let prior = tx.query_row(
            "SELECT origin_runner,workspace_root,grant_body,receipt,reader FROM retention_operations WHERE id=?1",
            [&grant.operation_id], |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,
                row.get::<_,String>(2)?,row.get::<_,Option<String>>(3)?,row.get::<_,Option<String>>(4)?)),
        ).optional()?;
        if let Some((origin, saved_root, old, receipt, reader)) = &prior {
            let same_reader = saved_root == root && reader.as_deref() == Some(runner);
            if old != &raw || !(same_reader || can_settle(&tx, runner, origin, saved_root, root)?) {
                return Ok(None);
            }
            if let Some(receipt) = receipt {
                return Ok(Some(if let Some(result) = &result {
                    json!({"recorded":serde_json::to_string(result)? == *receipt})
                } else {
                    json!({"authorized":false,"reason":"already_settled"})
                }));
            }
        }
        let now = timestamp(&tx)?;
        let eligible = if current(&tx, runner)? && owns(&tx, runner, root, workspace.id)? {
            idle(&tx, &workspace)?
        } else {
            Err("workspace_runner_not_current")
        };
        let generation_matches = eligible
            .as_ref()
            .is_ok_and(|state| state.generation == grant.workspace.generation);
        if let Some(result) = result {
            if prior.is_some() {
                tx.execute(
                    "UPDATE retention_operations SET receipt=?2,reader=?3 WHERE id=?1 AND receipt IS NULL",
                    params![grant.operation_id,serde_json::to_string(&result)?,runner],
                )?;
                // Even a newer generation can see the exact original result.
                observe(&tx, &workspace, &grant, &result, now)?;
            } else if generation_matches
                && !result.directories.iter().any(|entry| {
                    matches!(entry.state.as_str(), "removed" | "detached" | "retained")
                })
                && !blocks_path(&tx, &host, &workspace.path)?
            {
                observe(&tx, &workspace, &grant, &result, now)?;
            } else {
                return Ok(Some(json!({"recorded":false})));
            }
            tx.commit()?;
            return Ok(Some(json!({"recorded":true})));
        }
        let stamp = grant.workspace_stamp.as_ref();
        let expected = Path::new(root).join(&workspace.path);
        let proof_matches = stamp.is_some_and(|stamp| stamp.path == expected && stamp.inode > 0);
        let deny = if !generation_matches {
            Some(eligible.err().unwrap_or("workspace_activity_changed"))
        } else if !proof_matches {
            Some("missing_workspace_identity")
        } else if physical_alias(&tx, &workspace, stamp.expect("matched workspace proof"))? {
            Some("workspace_has_recorded_server_alias")
        } else if !grant.workspace.cleanup_due
            || !policy.cleanup_due(eligible.as_ref().unwrap().since, now)
        {
            Some("retention_period_not_elapsed")
        } else if prior.is_none() && blocks_path(&tx, &host, &workspace.path)? {
            Some("cleanup_already_in_progress")
        } else {
            None
        };
        if let Some(reason) = deny {
            return Ok(Some(json!({"authorized":false,"reason":reason})));
        }
        if prior.is_none() {
            tx.execute(
                "INSERT INTO retention_operations(id,workspace_id,origin_runner,workspace_root,grant_body)
                 VALUES (?1,?2,?3,?4,?5)",
                params![grant.operation_id,workspace.id,runner,root,raw],
            )?;
        }
        tx.commit()?;
        Ok(Some(json!({"authorized":true})))
    }

    pub fn retention_status(&self, issue: &str, policy: Policy) -> Result<Option<Value>> {
        let db = self.db.unchecked_transaction()?;
        if !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM issues WHERE id=?1)",
            [issue],
            |row| row.get::<_, bool>(0),
        )? {
            return Ok(None);
        }
        let now = timestamp(&db)?;
        let mut q = db.prepare_cached(
            "SELECT DISTINCT w.* FROM retention_bindings b JOIN retention_workspaces w ON w.id=b.workspace_id
             JOIN runner_assignments a ON a.id=b.assignment_id WHERE b.issue_id=?1 AND a.state='accepted'
             ORDER BY w.id",
        )?;
        let mut entries = Vec::new();
        for row in q.query_map([issue], Workspace::read)? {
            let workspace = row?;
            let idle = idle(&db, &workspace)?;
            let (since, issues, reason) = match &idle {
                Ok(idle) => (
                    Some(idle.since),
                    Some(&idle.issues),
                    (!policy.cleanup_due(idle.since, now))
                        .then_some("retention_period_not_elapsed"),
                ),
                Err(reason) => (None, None, Some(*reason)),
            };
            let last: Option<Value> = workspace
                .observation
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?;
            let in_progress = blocks_path(&db, &workspace.host, &workspace.path)?;
            entries.push(json!({"id":workspace.id,"host_id":workspace.host,"path":workspace.path,
                "idle_since":since,"associated_issues":issues,"skip_reason":reason,
                "cleanup_in_progress":in_progress,"last_observed_at":workspace.observed_at,"last_observation":last,
                "observation_current":idle.as_ref().is_ok_and(|idle| last.as_ref().is_some_and(|last| last["generation"]==idle.generation)),
                "allocated_bytes":workspace.allocated_bytes, "size_observed_at":workspace.size_observed_at,
                "size_unavailable":workspace.size_unavailable,
            }));
        }
        Ok(Some(
            json!({"issue_id":issue,"cleanup_days":policy.0,"workspaces":entries}),
        ))
    }

    pub fn retention_stats(&self) -> Result<Value> {
        let db = self.db.unchecked_transaction()?;
        let cutoff = timestamp(&db)? - RETENTION_STAT_DAYS * RETENTION_DAY;
        let mut q = db.prepare("SELECT * FROM retention_workspaces")?;
        let (mut candidates, mut measured, mut bytes) = (0, 0, 0i64);
        for row in q.query_map([], Workspace::read)? {
            let w = row?;
            if let Ok(idle) = idle(&db, &w)?
                && idle.since <= cutoff
            {
                // Exclude recorded paths already found missing. Unknown disk
                // sizes are never silently treated as zero.
                if w.measured_generation.as_ref() == Some(&idle.generation)
                    && w.size_unavailable.as_deref() == Some("workspace_missing")
                {
                    continue;
                }
                candidates += 1;
                if w.measured_generation.as_ref() == Some(&idle.generation)
                    && let Some(size) = w.allocated_bytes
                {
                    measured += 1;
                    bytes = bytes.saturating_add(size);
                }
            }
        }
        Ok(
            json!({"idle_days":RETENTION_STAT_DAYS,"candidates":candidates,"measured":measured,
                  "unknown_size":candidates-measured,"allocated_bytes":bytes}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_retention_migrates_known_terminal_history_and_floors_unknown_history() -> Result<()>
    {
        let store = Store::initialize(Path::new(":memory:"))?;
        let db = &store.db;
        db.execute_batch(
            "INSERT INTO chat_messages(id,chat_id,text,created_at) VALUES ('source','main','fixture',10);
             INSERT INTO issues(id,source_seq,title,objective) VALUES ('known',1,'known','fixture');
             UPDATE issues SET state='closed' WHERE id='known';
             UPDATE issue_activity SET changed_at=20 WHERE issue_id='known';
             INSERT INTO issue_messages(id,issue_id,kind,author,text,created_at)
                VALUES ('late','known','user','fixture','later',30);
             INSERT INTO issues(id,source_seq,title,objective,state)
                VALUES ('unknown',1,'unknown','fixture','cancelled');
             DELETE FROM retention_issue_clock;",
        )?;
        let clock = |issue| {
            db.query_row(
                "SELECT terminal_at,activity_at,revision FROM retention_issue_clock WHERE issue_id=?1",
                [issue],
                |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, i64>(1)?, r.get::<_,i64>(2)?)),
            )
        };
        let before = timestamp(db)?;
        migrate(db)?;
        assert_eq!(clock("known")?, (Some(20), 30, 0));
        assert!(clock("unknown")?.0.is_some_and(|time| time >= before));
        let unknown = clock("unknown")?;
        migrate(db)?;
        assert_eq!(clock("unknown")?, unknown, "first observation is stable");
        db.execute("UPDATE issues SET state='open' WHERE id='known'", [])?;
        assert_eq!(clock("known")?.0, None);
        db.execute("UPDATE issues SET state='cancelled' WHERE id='known'", [])?;
        let recancelled = clock("known")?;
        assert!(recancelled.0.is_some_and(|at| at >= before));
        assert_eq!(recancelled.2, 2);
        Ok(())
    }

    #[test]
    fn workspace_retention_separates_cleanup_and_statistics_thresholds() {
        let now = 1_900_000_000;
        let policy = Policy(i64::from(RETENTION_DEFAULT_DAYS));
        assert!(policy.cleanup_due(now - 30 * RETENTION_DAY, now));
        assert!(!policy.cleanup_due(now - 30 * RETENTION_DAY + 1, now));
        let policy = Policy(200);
        assert!(!policy.cleanup_due(now - 180 * RETENTION_DAY, now));
        assert!(policy.cleanup_due(now - 200 * RETENTION_DAY, now));
    }
}
