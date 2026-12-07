use super::{OptionalExtension, Result, Store, params};

// Internal scope. A provider chat ID always starts with oc_.
pub(crate) const PEER_DM_SCOPE: &str = "peer_dm";

pub(in crate::store) fn migrate_peer_dm(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE feishu_peer_dm_scan (
            owner TEXT PRIMARY KEY, start_at INTEGER NOT NULL, checkpoint_at INTEGER
         ) WITHOUT ROWID;
         ALTER TABLE feishu_boards ADD COLUMN is_peer_dm INTEGER NOT NULL DEFAULT 0;",
    )?;
    Ok(())
}

pub(crate) struct ScanPage {
    pub start: i64,
    pub through: i64,
    pub stage: String,
    pub token: String,
    pub retry_at: i64,
}

impl Store {
    pub(crate) fn init_peer_dm_scan(&self, owner: &str, now: i64) -> Result<()> {
        self.db.execute(
            "INSERT INTO feishu_peer_dm_scan(owner,start_at) VALUES(?1,?2) ON CONFLICT DO NOTHING",
            params![owner, now],
        )?;
        Ok(())
    }

    pub(crate) fn peer_dm_scan_position(&self, owner: &str) -> Result<(i64, i64)> {
        Ok(self.db.query_row(
            "SELECT start_at,coalesce(checkpoint_at,start_at) FROM feishu_peer_dm_scan WHERE owner=?1",
            [owner],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    pub(crate) fn board_scan_page(
        &self,
        owner: &str,
        scope: &str,
        floor: i64,
        start: i64,
        through: i64,
    ) -> Result<ScanPage> {
        // A group may have gone dormant or been ignored while a page was
        // in flight. Its earlier discovery window cannot cover a new watch.
        self.db.execute(
            "DELETE FROM feishu_board_scan_pages WHERE owner=?1 AND scope=?2 AND start_at<?3",
            params![owner, scope, floor],
        )?;
        self.db.execute(
            "INSERT INTO feishu_board_scan_pages(owner,scope,start_at,through_at,stage,token)
             VALUES(?1,?2,?3,?4,?5,'') ON CONFLICT DO NOTHING",
            params![owner, scope, start, through, first_stage(scope)],
        )?;
        Ok(self.db.query_row(
            "SELECT start_at,through_at,stage,token,retry_at FROM feishu_board_scan_pages WHERE owner=?1 AND scope=?2",
            params![owner,scope], |r| Ok(ScanPage { start:r.get(0)?, through:r.get(1)?, stage:r.get(2)?, token:r.get(3)?, retry_at:r.get(4)? }),
        )?)
    }

    pub(crate) fn board_scan_next_page(
        &mut self,
        owner: &str,
        scope: &str,
        stage: &str,
        token: &str,
    ) -> Result<()> {
        let tx = self.db.transaction()?;
        let added = tx.execute(
            "INSERT OR IGNORE INTO feishu_board_scan_tokens(owner,scope,stage,token) VALUES(?1,?2,?3,?4)",
            params![owner,scope,stage,token],
        )?;
        anyhow::ensure!(added == 1, "repeated Feishu scan token");
        tx.execute("UPDATE feishu_board_scan_pages SET stage=?3,token=?4,failures=0,retry_at=0,gap=NULL WHERE owner=?1 AND scope=?2",params![owner,scope,stage,token])?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn board_scan_failure(
        &mut self,
        owner: &str,
        scope: &str,
        reason: &str,
        now: i64,
    ) -> Result<()> {
        // Providers can expire page tokens while the process is offline. Re-read the same
        // fixed time window after repeated failure. Observations are version-idempotent.
        let tx = self.db.transaction()?;
        tx.execute(
            "UPDATE feishu_board_scan_pages SET failures=MIN(failures+1,6),
            retry_at=?4+MIN(1800,30*(1 << failures)),gap=?3 WHERE owner=?1 AND scope=?2",
            params![owner, scope, reason, now],
        )?;
        let restart = tx.execute(
            "UPDATE feishu_board_scan_pages SET stage=?3,token=''
             WHERE owner=?1 AND scope=?2 AND token<>'' AND failures>=3",
            params![owner, scope, first_stage(scope)],
        )?;
        if restart != 0 {
            tx.execute(
                "DELETE FROM feishu_board_scan_tokens WHERE owner=?1 AND scope=?2",
                params![owner, scope],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn board_scan_finish(
        &mut self,
        owner: &str,
        scope: &str,
        through: i64,
        now: i64,
        finished: bool,
    ) -> Result<()> {
        if !scope.is_empty() && scope != PEER_DM_SCOPE {
            self.board_scanned(owner, scope, through)?;
        }
        let tx = self.db.transaction()?;
        if scope.is_empty() {
            let previous = tx
                .query_row(
                    "SELECT checkpoint_at,last_success_at FROM feishu_scan WHERE owner=?1",
                    [owner],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
                .unwrap_or_default();
            tx.execute(
                "INSERT INTO feishu_scan(owner,checkpoint_at,last_success_at,phase,gap) VALUES(?1,?2,?3,?4,NULL)
                 ON CONFLICT(owner) DO UPDATE SET checkpoint_at=MAX(COALESCE(feishu_scan.checkpoint_at,0),excluded.checkpoint_at),
                    last_success_at=excluded.last_success_at,phase=excluded.phase,gap=NULL",
                params![owner,through,now,if finished { "idle" } else { "catching_up" }],
            )?;
            crate::store::maintenance::scan_committed(
                &tx, owner, previous, through, now, finished,
            )?;
        } else if scope == PEER_DM_SCOPE {
            tx.execute(
                "UPDATE feishu_peer_dm_scan SET checkpoint_at=max(coalesce(checkpoint_at,start_at),?2) WHERE owner=?1",
                params![owner, through],
            )?;
        }
        tx.execute(
            "DELETE FROM feishu_board_scan_pages WHERE owner=?1 AND scope=?2",
            params![owner, scope],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn board_evidence_page(
        &self,
        owner: &str,
        after_chat: &str,
        after_id: &str,
        limit: i64,
    ) -> Result<Vec<(String, String)>> {
        let mut query = self.db.prepare_cached(
            "SELECT s.chat_id,s.message_id FROM feishu_board_sources s
             LEFT JOIN feishu_board_rules r ON r.owner=s.owner_identity AND r.chat_id=s.chat_id
             WHERE s.owner_identity=?1 AND (s.chat_id,s.message_id)>(?2,?3)
               AND NOT coalesce(r.blocked,0)
               AND (EXISTS(SELECT 1 FROM feishu_small_groups g WHERE g.owner_identity=s.owner_identity AND g.chat_id=s.chat_id)
                 OR EXISTS(SELECT 1 FROM feishu_boards b WHERE b.owner_identity=s.owner_identity AND b.chat_id=s.chat_id AND b.is_peer_dm))
               AND EXISTS(SELECT 1 FROM feishu_personal_todos t WHERE t.owner_identity=s.owner_identity AND t.chat_id=s.chat_id)
               AND (
                 r.observe_from_ms IS NULL OR
                 COALESCE(json_extract(s.body,'$.source.created_millis'),1000*json_extract(s.body,'$.created_at')) >= r.observe_from_ms)
             ORDER BY s.chat_id,s.message_id LIMIT ?4",
        )?;
        Ok(query
            .query_map(params![owner, after_chat, after_id, limit], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn board_evidence_scan_result(
        &mut self,
        owner: &str,
        chat: &str,
        ids: &[&str],
        observed: &std::collections::HashSet<&str>,
        failure: Option<&str>,
    ) -> Result<()> {
        let tx = self.db.transaction()?;
        for id in ids {
            if observed.contains(id) {
                tx.execute("DELETE FROM feishu_board_evidence_gaps WHERE owner=?1 AND chat_id=?2 AND message_id=?3",params![owner,chat,id])?;
            } else if let Some(reason) = failure {
                tx.execute(
                    "INSERT INTO feishu_board_evidence_gaps VALUES(?1,?2,?3,?4)
                  ON CONFLICT(owner,chat_id,message_id) DO UPDATE SET gap=excluded.gap",
                    params![owner, chat, id, reason],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn evidence_scan_cursor(&self, owner: &str) -> Result<(String, String)> {
        Ok(self
            .db
            .query_row(
                "SELECT chat_id,message_id FROM feishu_board_evidence_cursor WHERE owner=?1",
                [owner],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .unwrap_or_default())
    }

    pub(crate) fn set_evidence_scan_cursor(&self, owner: &str, chat: &str, id: &str) -> Result<()> {
        self.db.execute("INSERT INTO feishu_board_evidence_cursor(owner,chat_id,message_id) VALUES(?1,?2,?3)
            ON CONFLICT(owner) DO UPDATE SET chat_id=excluded.chat_id,message_id=excluded.message_id",params![owner,chat,id])?;
        Ok(())
    }
}

fn first_stage(scope: &str) -> &'static str {
    if scope.is_empty() || scope == PEER_DM_SCOPE {
        "search"
    } else {
        "history"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_dm_expired_cursor_restarts_fixed_window_without_advancing_watermark() -> Result<()> {
        let mut store = Store::test_fixture(std::path::Path::new(":memory:"))?;
        let owner = "ou_fixture";
        let peer = PEER_DM_SCOPE;
        store.init_peer_dm_scan(owner, 100)?;
        store.board_scan_page(owner, peer, 100, 100, 200)?;
        store.board_scan_next_page(owner, peer, "search", "page-2")?;
        store.board_scan_failure(owner, peer, "provider_unavailable", 201)?;
        let retry = store.board_scan_page(owner, peer, 100, 100, 300)?;
        assert_eq!(
            (
                retry.start,
                retry.through,
                retry.token.as_str(),
                retry.retry_at
            ),
            (100, 200, "page-2", 231)
        );
        store.board_scan_failure(owner, peer, "incomplete_search", 231)?;
        store.board_scan_failure(owner, peer, "incomplete_search", 291)?;
        store.init_peer_dm_scan(owner, 300)?;
        let restarted = store.board_scan_page(owner, peer, 100, 100, 300)?;
        assert_eq!(
            (
                restarted.start,
                restarted.through,
                restarted.stage.as_str(),
                restarted.token.as_str()
            ),
            (100, 200, "search", "")
        );
        assert_eq!(store.peer_dm_scan_position(owner)?, (100, 100));
        store.board_scan_next_page(owner, peer, "search", "page-2")?;
        store.board_scan_finish(owner, peer, 200, 400, true)?;
        assert_eq!(store.peer_dm_scan_position(owner)?, (100, 200));
        assert_eq!(store.feishu_checkpoint(owner)?, None);
        Ok(())
    }
}
