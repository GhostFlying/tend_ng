use anyhow::Result;
use protocol::{
    MAX_RUN_COMMENTARY_BYTES, RUN_COMMENTARY_WINDOW, RunCommentary, valid_commentary_item_id,
};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use std::collections::BTreeSet;

pub(super) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE issue_run_commentary (
            issue_id TEXT NOT NULL REFERENCES issues(id),
            run_id TEXT NOT NULL REFERENCES task_runs(id),
            turn_id TEXT NOT NULL,
            item_id TEXT NOT NULL,
            seq INTEGER NOT NULL,
            text TEXT NOT NULL,
            created_at_ms INTEGER NOT NULL,
            PRIMARY KEY(run_id,turn_id,item_id)
        ) WITHOUT ROWID;
        CREATE INDEX run_commentary_order ON issue_run_commentary(run_id,seq DESC,item_id)
            WHERE text<>'';",
    )?;
    Ok(())
}

pub(super) fn apply(
    db: &Connection,
    runner: &str,
    task: Option<&str>,
    items: &[RunCommentary],
) -> Result<Vec<String>> {
    let mut confirmed = Vec::new();
    let mut touched = BTreeSet::new();
    let mut statement = db.prepare_cached(
        "INSERT INTO issue_run_commentary(issue_id,run_id,turn_id,item_id,seq,text,created_at_ms)
         SELECT t.issue_id,r.id,?2,?3,?4,?5,?6 FROM task_runs r
         JOIN runner_assignments a ON a.id=r.assignment_id
         JOIN tasks t ON t.id=r.task_id
         WHERE r.id=?1 AND r.observation->>'turn_id'=?2 AND a.runner_id=?7 AND (?8 IS NULL OR t.id=?8)
         ON CONFLICT(run_id,turn_id,item_id) DO UPDATE SET item_id=excluded.item_id
         RETURNING run_id",
    )?;
    for item in items {
        if item.text.len() > MAX_RUN_COMMENTARY_BYTES
            || item.text.trim().is_empty()
            || !valid_commentary_item_id(&item.item_id)
        {
            continue;
        }
        // A bounded request may send commentary before its matching Started
        // record. Leave it unconfirmed and pull it through on a later exchange.
        if statement.exists(params![
            item.run_id,
            item.turn_id,
            item.item_id,
            item.seq,
            item.text,
            item.created_at_ms,
            runner,
            task
        ])? {
            confirmed.push(item.receipt_id());
            touched.insert(&item.run_id);
        }
    }
    for run in touched {
        db.execute(
            "UPDATE issue_run_commentary SET text='' WHERE run_id=?1 AND (turn_id,item_id) IN (
                 SELECT turn_id,item_id FROM issue_run_commentary WHERE run_id=?1 AND text<>''
                 ORDER BY seq DESC,item_id LIMIT -1 OFFSET ?2)",
            params![run, RUN_COMMENTARY_WINDOW],
        )?;
    }
    Ok(confirmed)
}

pub(super) fn for_run(db: &Connection, run: &str) -> Result<Vec<RunCommentary>> {
    let mut result = db
        .prepare_cached(
            "SELECT run_id,turn_id,item_id,seq,text,created_at_ms FROM issue_run_commentary
         WHERE run_id=?1 AND text<>'' ORDER BY seq DESC,item_id LIMIT ?2",
        )?
        .query_map(params![run, RUN_COMMENTARY_WINDOW], read)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    result.reverse();
    Ok(result)
}

pub(super) fn active(db: &Connection, issue: &str) -> Result<Option<RunCommentary>> {
    Ok(db
        .prepare_cached(&format!(
            "{} SELECT c.run_id,c.turn_id,c.item_id,c.seq,c.text,c.created_at_ms FROM tree
         JOIN tasks t ON t.issue_id=tree.id AND t.status='running'
         JOIN task_runs r ON r.task_id=t.id AND r.assignment_id=t.current_assignment
         JOIN issue_run_commentary c ON c.run_id=r.id AND (c.turn_id,c.item_id)=(
             SELECT latest.turn_id,latest.item_id FROM issue_run_commentary latest
             WHERE latest.run_id=r.id AND latest.text<>'' ORDER BY latest.seq DESC,latest.item_id LIMIT 1)
         WHERE json_extract(r.observation, '$.phase.state')='started'
         ORDER BY c.created_at_ms DESC,c.seq DESC LIMIT 1",
            super::issue_chat::TREE,
        ))?
        .query_row([issue], read)
        .optional()?)
}

fn read(row: &Row<'_>) -> rusqlite::Result<RunCommentary> {
    Ok(RunCommentary {
        run_id: row.get(0)?,
        turn_id: row.get(1)?,
        item_id: row.get(2)?,
        seq: row.get(3)?,
        text: row.get(4)?,
        created_at_ms: row.get(5)?,
    })
}
