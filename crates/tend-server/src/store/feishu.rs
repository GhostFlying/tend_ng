use super::{Store, timing};
use anyhow::Result;
use protocol::{FeishuEvidence, FeishuIgnoredChat};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

mod assessment;
mod board_actions;
pub(crate) mod board_recovery;
pub(crate) mod name_rules;
pub(in crate::store) use board_actions::board_action_links;
pub(crate) mod board_scan;
pub(crate) use assessment::AssessmentRecoveryProof;

#[derive(Debug)]
pub(crate) enum BoardActionConflict {
    IssueCancelled { short_number: i64 },
    HandoffRetired,
}

impl std::fmt::Display for BoardActionConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::IssueCancelled { short_number } => write!(
                f,
                "Issue #{short_number} is cancelled. Reopen it before sending the new revision."
            ),
            Self::HandoffRetired => {
                f.write_str("This legacy Discussion handoff was retired and cannot be retried.")
            }
        }
    }
}

impl std::error::Error for BoardActionConflict {}

pub const RETENTION: i64 = 7 * 24 * 60 * 60;

pub fn source_since(message: &FeishuEvidence, from_ms: Option<i64>) -> bool {
    from_ms.is_none_or(|from| {
        message
            .source
            .created_millis
            .unwrap_or(message.created_at.saturating_mul(1000))
            >= from
    })
}

#[derive(Clone, Copy, Default)]
pub struct ChatRule {
    pub blocked: bool,
    pub explicitly_blocked: bool,
    pub observe_from_ms: Option<i64>,
    pub resumed_at_ms: Option<i64>,
}

impl ChatRule {
    pub fn accepts(self, message: &FeishuEvidence) -> bool {
        !self.blocked && source_since(message, self.observe_from_ms)
    }
}

pub(super) fn chat_rule(db: &Connection, owner: &str, chat: &str) -> Result<ChatRule> {
    Ok(db
        .prepare_cached(
            "SELECT blocked,observe_from_ms,resumed_at_ms,explicitly_blocked FROM feishu_board_rules WHERE owner=?1 AND chat_id=?2",
        )?
        .query_row(params![owner, chat], |r| {
            Ok(ChatRule {
                blocked:r.get(0)?, explicitly_blocked:r.get(3)?,
                observe_from_ms:r.get(1)?,
                resumed_at_ms:r.get(2)?,
            })
        })
        .optional()?
        .unwrap_or_default())
}

#[derive(Clone)]
pub struct FeishuMessage {
    pub chat_id: String,
    pub chat_name: String,
    pub thread_id: Option<String>,
    pub direct_mention: bool,
    pub evidence: FeishuEvidence,
}

impl Store {
    pub fn feishu_chat_rule(&self, owner: &str, chat: &str) -> Result<ChatRule> {
        chat_rule(&self.db, owner, chat)
    }

    pub fn feishu_ignored_chats(&self, owner: &str) -> Result<Vec<FeishuIgnoredChat>> {
        Ok(self
            .db
            .prepare_cached(
                "SELECT chat_id,chat_name,ignored_at_ms FROM feishu_chat_rules
              WHERE owner=?1 AND ignored_at_ms IS NOT NULL ORDER BY ignored_at_ms DESC,chat_id",
            )?
            .query_map([owner], |r| {
                Ok(FeishuIgnoredChat {
                    chat_id: r.get(0)?,
                    chat_name: r.get(1)?,
                    ignored_at_ms: r.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_feishu_chat_ignored(
        &mut self,
        owner: &str,
        chat: &str,
        ignored: bool,
    ) -> Result<()> {
        let (tx, clock) = timing::begin(&mut self.db, "feishu_chat_rule")?;
        let at: i64 = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis()
            .try_into()?;
        if ignored {
            tx.execute(
                "INSERT INTO feishu_chat_rules(owner,chat_id,chat_name,ignored_at_ms,version)
                 VALUES(?1,?2,(SELECT NULLIF(chat_name,'') FROM feishu_boards WHERE owner_identity=?1 AND chat_id=?2),?3,1)
                 ON CONFLICT(owner,chat_id) DO UPDATE SET
                    ignored_at_ms=excluded.ignored_at_ms,chat_name=COALESCE(excluded.chat_name,feishu_chat_rules.chat_name),
                    version=feishu_chat_rules.version+1 WHERE feishu_chat_rules.ignored_at_ms IS NULL",
                params![owner, chat, at],
            )?;
            tx.execute("UPDATE feishu_board_inputs SET state='ignored' WHERE owner_identity=?1 AND chat_id=?2
                AND state IN ('queued','running')",params![owner,chat])?;
            tx.execute("UPDATE feishu_board_runs SET state='ignored',finished_at=unixepoch() WHERE owner_identity=?1 AND chat_id=?2 AND state='running'",params![owner,chat])?;
            tx.execute(
                "UPDATE feishu_boards SET session=NULL,session_home=NULL,last_error=NULL,retry_at=0
                WHERE owner_identity=?1 AND chat_id=?2",
                params![owner, chat],
            )?;
        } else {
            tx.execute(
                "UPDATE feishu_chat_rules SET ignored_at_ms=NULL,resumed_at_ms=?3,version=version+1
                 WHERE owner=?1 AND chat_id=?2 AND ignored_at_ms IS NOT NULL",
                params![owner, chat, at],
            )?;
        }
        timing::commit(tx, clock)?;
        Ok(())
    }

    pub fn board_mute(
        &mut self,
        owner: &str,
        chat: &str,
        until_ms: Option<i64>,
    ) -> Result<super::Change<()>> {
        use super::Change;
        let (tx, clock) = timing::begin(&mut self.db, "board_mute")?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM feishu_boards WHERE owner_identity=?1 AND chat_id=?2)",
            params![owner, chat],
            |r| r.get(0),
        )?;
        if !exists {
            return Ok(Change::Missing);
        }
        let now: i64 = tx.query_row(
            "SELECT CAST(unixepoch('subsec')*1000 AS INTEGER)",
            [],
            |r| r.get(0),
        )?;
        if let Some(until) = until_ms {
            if until != -1 && until <= now {
                return Ok(Change::Conflict);
            }
            tx.execute("INSERT INTO feishu_chat_rules(owner,chat_id,version,mute_until_ms) VALUES(?1,?2,1,?3)
                ON CONFLICT(owner,chat_id) DO UPDATE SET mute_until_ms=?3,version=version+1
                WHERE mute_until_ms IS NOT ?3",params![owner,chat,until])?;
            tx.execute("UPDATE feishu_board_inputs SET state='muted' WHERE owner_identity=?1 AND chat_id=?2
                AND state IN ('queued','running')",params![owner,chat])?;
            tx.execute("UPDATE feishu_board_runs SET state='muted',finished_at=unixepoch() WHERE owner_identity=?1 AND chat_id=?2 AND state='running'",params![owner,chat])?;
            tx.execute("UPDATE feishu_boards SET last_error=NULL,retry_at=0,session=NULL,session_home=NULL WHERE owner_identity=?1 AND chat_id=?2",params![owner,chat])?;
        } else {
            tx.execute("UPDATE feishu_chat_rules SET mute_until_ms=?3,version=version+1 WHERE owner=?1 AND chat_id=?2 AND (mute_until_ms=-1 OR mute_until_ms>?3)",params![owner,chat,now])?;
        }
        timing::commit(tx, clock)?;
        Ok(Change::Ok(()))
    }

    pub fn feishu_epoch(&self, value: &str) -> Result<Option<i64>> {
        Ok(self
            .db
            .query_row("SELECT unixepoch(?1)", [value], |r| r.get(0))?)
    }

    pub fn feishu_iso(&self, epoch: i64) -> Result<String> {
        Ok(self.db.query_row(
            "SELECT strftime('%Y-%m-%dT%H:%M:%S+00:00',?1,'unixepoch')",
            [epoch],
            |r| r.get(0),
        )?)
    }

    pub fn feishu_checkpoint(&self, owner: &str) -> Result<Option<i64>> {
        Ok(self
            .db
            .query_row(
                "SELECT checkpoint_at FROM feishu_scan WHERE owner=?1",
                [owner],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    pub fn interrupt_feishu_scan(&self, owner: &str) -> Result<()> {
        self.db.execute(
            "UPDATE feishu_scan SET phase='interrupted'
             WHERE owner=?1 AND phase IN ('running','resuming','catching_up')",
            [owner],
        )?;
        Ok(())
    }

    // A running retry is not a new diagnostic outcome. Keep the last confirmed
    // gap while the phase changes, until a new failure or a full window commits.
    // A resumed scan keeps the public interruption hint in its phase, not gap.
    pub fn feishu_scan_phase(&self, owner: &str, phase: &str, failure: Option<&str>) -> Result<()> {
        self.db.execute(
            "INSERT INTO feishu_scan(owner,phase,gap) VALUES(?1,?2,?3)
             ON CONFLICT(owner) DO UPDATE SET
                phase=CASE WHEN excluded.phase='running' AND feishu_scan.phase IN ('interrupted','resuming')
                    THEN 'resuming' ELSE excluded.phase END,
                gap=COALESCE(excluded.gap,feishu_scan.gap)",
            params![owner,phase,failure],
        )?;
        Ok(())
    }

    pub fn prune_feishu(&mut self, now: i64) -> Result<()> {
        // Retain only incremental identity for ordinary chatter. Completed runs
        // keep the trigger ids and selected citations independently of this dedup index.
        self.db.execute("DELETE FROM feishu_board_inputs WHERE seq IN (
            SELECT p.seq FROM feishu_board_inputs p JOIN feishu_boards b USING(owner_identity,chat_id)
            LEFT JOIN feishu_peer_dm_scan d ON d.owner=p.owner_identity
            WHERE p.state IN ('done','ignored','muted','untracked','name_excluded') AND p.source_at<?1 AND
                 ((p.cause='ordinary' AND p.source_at<b.scanned_at-?2) OR
                  (p.cause='peer_dm' AND p.source_at<d.checkpoint_at-?2))
            ORDER BY p.source_at LIMIT 4096)",params![now-RETENTION,RETENTION])?;
        Ok(())
    }

    pub fn feishu_status(&self, owner: Option<&str>) -> Result<Value> {
        let Some(owner) = owner else {
            return Ok(json!({"phase":"disabled"}));
        };
        let mut status = self.db.query_row(
            "SELECT CASE WHEN phase IN ('catching_up','resuming') THEN 'running' ELSE phase END,
                checkpoint_at,last_success_at,
                CASE WHEN phase='catching_up' THEN 'catching_up'
                    WHEN phase IN ('interrupted','resuming') THEN 'interrupted' ELSE gap END
             FROM feishu_scan WHERE owner=?1", [owner], |r| Ok(json!({
                "phase":r.get::<_,String>(0)?,"checkpoint_at":r.get::<_,Option<i64>>(1)?,
                "last_success_at":r.get::<_,Option<i64>>(2)?,"gap":r.get::<_,Option<String>>(3)?,
            })),
        ).optional()?.unwrap_or_else(|| json!({"phase":"starting"}));
        if let Some(peer_dm) = self.db.query_row(
            "SELECT s.start_at,s.checkpoint_at,p.gap FROM feishu_peer_dm_scan s
             LEFT JOIN feishu_board_scan_pages p ON p.owner=s.owner AND p.scope=?2 WHERE s.owner=?1",
            params![owner, board_scan::PEER_DM_SCOPE],
            |r| Ok(json!({
                "start_at":r.get::<_,i64>(0)?, "checkpoint_at":r.get::<_,Option<i64>>(1)?,
                "gap":r.get::<_,Option<String>>(2)?,
            })),
        ).optional()? {
            status["peer_dm"] = peer_dm;
        }
        Ok(status)
    }
}
