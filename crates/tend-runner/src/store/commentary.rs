use super::Store;
use anyhow::Result;
use protocol::{
    MAX_RUN_COMMENTARY_BYTES, RUN_COMMENTARY_BATCH, RUN_COMMENTARY_WINDOW, RunCommentary,
    valid_commentary_item_id,
};
use rusqlite::{Connection, params};

pub(super) fn create_tables(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS local_run_commentary (
            seq INTEGER PRIMARY KEY,
            run_id TEXT NOT NULL REFERENCES local_runs(id),
            turn_id TEXT NOT NULL,
            item_id TEXT NOT NULL,
            text TEXT NOT NULL,
            created_at_ms INTEGER NOT NULL,
            confirmed INTEGER NOT NULL DEFAULT 0,
            UNIQUE(run_id,turn_id,item_id)
        );
        CREATE INDEX IF NOT EXISTS pending_commentary_bodies ON local_run_commentary(seq)
            WHERE confirmed=0 AND text<>'';
        CREATE INDEX IF NOT EXISTS pending_commentary_by_run ON local_run_commentary(run_id,seq DESC)
            WHERE confirmed=0 AND text<>'';",
    )?;
    Ok(())
}

impl Store {
    pub fn persist_commentary(
        &self,
        run: &str,
        thread: &str,
        turn: &str,
        item: &str,
        text: &str,
    ) -> Result<()> {
        let text = text.trim();
        if text.is_empty() || !valid_commentary_item_id(item) {
            return Ok(());
        }
        let text = &text[..text.floor_char_boundary(MAX_RUN_COMMENTARY_BYTES)];
        let tx = self.0.unchecked_transaction()?;
        let inserted = tx.execute(
            "INSERT INTO local_run_commentary (run_id,turn_id,item_id,text,created_at_ms)
             SELECT id,turn_id,?4,?5,CAST(unixepoch('subsec')*1000 AS INTEGER) FROM local_runs
             WHERE id=?1 AND thread_id=?2 AND turn_id=?3 AND state='running'
             ON CONFLICT(run_id,turn_id,item_id) DO NOTHING",
            params![run, thread, turn, item, text],
        )? == 1;
        if inserted {
            // Retain the original identity and sequence even when an outage
            // exceeds the display budget. A duplicate callback cannot refill it.
            tx.execute(
                "UPDATE local_run_commentary SET text='' WHERE seq IN (
                    SELECT seq FROM local_run_commentary WHERE run_id=?1 AND confirmed=0 AND text<>''
                    ORDER BY seq DESC LIMIT -1 OFFSET ?2)",
                params![run, RUN_COMMENTARY_WINDOW],
            )?;
        }
        tx.commit()?;
        if inserted {
            self.wake_sync();
        }
        Ok(())
    }

    pub fn commentary_bound(&self) -> Result<i64> {
        Ok(self.0.query_row(
            "SELECT coalesce(max(seq),0) FROM local_run_commentary",
            [],
            |r| r.get(0),
        )?)
    }

    pub fn commentary(&self, task: Option<&str>, through: i64) -> Result<Vec<RunCommentary>> {
        Ok(self
            .0
            .prepare_cached(
                "SELECT c.run_id,c.turn_id,c.item_id,c.seq,c.text,c.created_at_ms
             FROM local_run_commentary c
             WHERE confirmed=0 AND text<>'' AND seq<=?2 AND (?1 IS NULL OR EXISTS (
                 SELECT 1 FROM local_runs r JOIN received_assignments a ON a.id=r.assignment_id
                 WHERE r.id=c.run_id AND a.task_id=?1))
             ORDER BY c.seq LIMIT ?3",
            )?
            .query_map(params![task, through, RUN_COMMENTARY_BATCH], |r| {
                Ok(RunCommentary {
                    run_id: r.get(0)?,
                    turn_id: r.get(1)?,
                    item_id: r.get(2)?,
                    seq: r.get(3)?,
                    text: r.get(4)?,
                    created_at_ms: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }
}

pub(super) fn confirm(db: &Connection, ids: &[String]) -> Result<()> {
    for id in ids {
        if let Ok([run, turn, item]) = serde_json::from_str::<[String; 3]>(id) {
            db.execute(
                "UPDATE local_run_commentary SET confirmed=1,text='' WHERE run_id=?1 AND turn_id=?2 AND item_id=?3",
                params![run, turn, item],
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{TryRecvError, sync_channel};

    fn fixture() -> Result<(Store, std::sync::mpsc::Receiver<()>)> {
        let (wake, receive) = sync_channel(1);
        let store = Store(Connection::open_in_memory()?, None).notifying(wake);
        store.0.execute_batch(
            "CREATE TABLE local_runs(id TEXT PRIMARY KEY, thread_id TEXT, turn_id TEXT, state TEXT, assignment_id TEXT);
             CREATE TABLE received_assignments(id TEXT PRIMARY KEY, task_id TEXT);
             INSERT INTO received_assignments VALUES('assignment','task');
             INSERT INTO local_runs VALUES('run','root','turn','running','assignment');",
        )?;
        create_tables(&store.0)?;
        Ok((store, receive))
    }

    #[test]
    fn confirmed_root_items_wake_after_write_and_replay_first_text() -> Result<()> {
        let (store, receive) = fixture()?;
        for (thread, turn, item, text) in [
            ("child", "turn", "valid", "wrong thread"),
            ("root", "other", "valid", "wrong turn"),
            ("root", "turn", "", "empty ID"),
            ("root", "turn", "valid", "   "),
        ] {
            store.persist_commentary("run", thread, turn, item, text)?;
        }
        assert_eq!(receive.try_recv(), Err(TryRecvError::Empty));
        let long = "界".repeat(MAX_RUN_COMMENTARY_BYTES);
        store.persist_commentary("run", "root", "turn", "opaque/页", &long)?;
        store.persist_commentary("run", "root", "turn", "next", "Next")?;
        assert_eq!(receive.try_recv(), Ok(()));
        assert_eq!(receive.try_recv(), Err(TryRecvError::Empty));
        store.persist_commentary("run", "root", "turn", "opaque/页", "Different")?;
        assert_eq!(receive.try_recv(), Err(TryRecvError::Empty));
        let pending = store.commentary(None, i64::MAX)?;
        let [first, second] = pending.as_slice() else {
            panic!("only original items");
        };
        assert_eq!(first.text, "界".repeat(MAX_RUN_COMMENTARY_BYTES / 3));
        assert_eq!(second.text, "Next");
        assert!(first.seq < second.seq);
        confirm(&store.0, &[first.receipt_id()])?;
        assert_eq!(store.commentary(None, i64::MAX)?, [second.clone()]);
        assert_eq!(store.commentary(Some("task"), i64::MAX)?, [second.clone()]);
        assert!(store.commentary(Some("other-task"), i64::MAX)?.is_empty());
        Ok(())
    }

    #[test]
    fn offline_window_and_reconcile_cutoff_do_not_revive_discarded_bodies() -> Result<()> {
        let (store, _) = fixture()?;
        for n in 0..16 {
            store.persist_commentary("run", "root", "turn", &format!("item/{n:02}"), "body")?;
        }
        let through = store.commentary_bound()?;
        store.persist_commentary("run", "root", "turn", "item/16", "new after snapshot")?;
        store.persist_commentary("run", "root", "turn", "item/00", "duplicate")?;
        let mut seen = Vec::new();
        loop {
            let page = store.commentary(Some("task"), through)?;
            if page.is_empty() {
                break;
            }
            seen.extend(page.iter().map(|item| item.item_id.clone()));
            confirm(
                &store.0,
                &page
                    .iter()
                    .map(RunCommentary::receipt_id)
                    .collect::<Vec<_>>(),
            )?;
        }
        assert_eq!(
            seen,
            (5..16).map(|n| format!("item/{n:02}")).collect::<Vec<_>>()
        );
        store.persist_commentary("run", "root", "turn", "item/05", "acknowledged duplicate")?;
        let pending = store.commentary(Some("task"), i64::MAX)?;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].item_id, "item/16");
        assert_eq!(
            store.0.query_row(
                "SELECT count(*) FROM local_run_commentary WHERE text<>''",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            1
        );
        Ok(())
    }
}
