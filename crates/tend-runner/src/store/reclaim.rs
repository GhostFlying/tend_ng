use super::Store;
use anyhow::Result;
use protocol::{WorkspaceReclaim, WorkspaceReclaimReceipt};
use rusqlite::{Connection, OptionalExtension, params};

pub fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE local_workspace_reclaims (
            id TEXT PRIMARY KEY, command TEXT NOT NULL, receipt TEXT, acknowledged INTEGER NOT NULL DEFAULT 0
         );",
    )?;
    db.pragma_update(None, "user_version", 5)?;
    Ok(())
}

pub fn accept(db: &Connection, command: &WorkspaceReclaim) -> Result<()> {
    db.execute(
        "INSERT INTO local_workspace_reclaims(id,command) VALUES (?1,?2) ON CONFLICT DO NOTHING",
        params![command.id, serde_json::to_string(command)?],
    )?;
    Ok(())
}

impl Store {
    pub fn next_reclaim(&self) -> Result<Option<WorkspaceReclaim>> {
        let raw: Option<String> = self.0.query_row(
            "SELECT c.command FROM local_workspace_reclaims c WHERE c.receipt IS NULL AND NOT EXISTS (
                SELECT 1 FROM local_workspace_claims a
                 WHERE (a.execution_state IN ('queued','active','waiting','waiting_external') OR a.retains_workspace = 1)
                   AND a.path IN (
                     SELECT 'workspaces/' || value FROM json_each(c.command, '$.keys')
                     UNION ALL
                     SELECT 'tasks/' || value FROM json_each(c.command, '$.task_keys')
                     UNION ALL
                     SELECT p.own_path FROM local_workspace_paths p
                     JOIN received_assignments original ON original.id = p.id
                     WHERE p.own_path GLOB 'tasks/*'
                       AND json_extract(original.contract, '$.issue_id') = json_extract(c.command, '$.issue_id')
                   )
            ) ORDER BY c.rowid LIMIT 1", [], |row| row.get(0),
        ).optional()?;
        raw.map(|raw| {
            let mut request: WorkspaceReclaim = serde_json::from_str(&raw)?;
            // An older Server does not send fallback keys. Recover any
            // matching Task bindings already held on this Runner.
            let local = self
                .0
                .prepare(
                    "SELECT DISTINCT p.task_id FROM local_workspace_paths p
                 JOIN received_assignments a ON a.id = p.id
                 WHERE p.own_path GLOB 'tasks/*' AND json_extract(a.contract, '$.issue_id') = ?1",
                )?
                .query_map([&request.issue_id], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            request.task_keys.extend(local);
            request.task_keys.sort_unstable();
            request.task_keys.dedup();
            Ok(request)
        })
        .transpose()
    }

    pub fn save_reclaim(&self, result: WorkspaceReclaimReceipt) -> Result<()> {
        self.0.execute(
            "UPDATE local_workspace_reclaims SET receipt = ?2 WHERE id = ?1",
            params![result.id, serde_json::to_string(&result)?],
        )?;
        Ok(())
    }

    pub fn reclaim_receipts(&self) -> Result<Vec<WorkspaceReclaimReceipt>> {
        let mut query = self.0.prepare(
            "SELECT receipt FROM local_workspace_reclaims WHERE acknowledged = 0
                                             AND receipt IS NOT NULL ORDER BY rowid LIMIT ?1",
        )?;
        query
            .query_map([protocol::RUNNER_SYNC_BATCH], |row| row.get::<_, String>(0))?
            .map(|raw| Ok(serde_json::from_str(&raw?)?))
            .collect()
    }
}
