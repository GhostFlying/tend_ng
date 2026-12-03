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
pub(crate) use assessment::{AssessmentRecoveryProof, migrate_assessment_sessions};
pub(crate) use board_scan::migrate_board_scan;

pub const RETENTION: i64 = 7 * 24 * 60 * 60;

pub fn migrate_chat_rules(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS feishu_chat_rules (
            owner TEXT NOT NULL, chat_id TEXT NOT NULL, chat_name TEXT,
            ignored_at_ms INTEGER, resumed_at_ms INTEGER, version INTEGER NOT NULL,
            PRIMARY KEY (owner, chat_id)
         ) WITHOUT ROWID;
         CREATE INDEX IF NOT EXISTS feishu_chat_rules_ignored
           ON feishu_chat_rules(owner, ignored_at_ms DESC, chat_id) WHERE ignored_at_ms IS NOT NULL;",
    )?;
    Ok(())
}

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

pub fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS feishu_scan (
            owner TEXT PRIMARY KEY, checkpoint_at INTEGER, last_success_at INTEGER,
            phase TEXT NOT NULL, gap TEXT
         );
         CREATE TABLE IF NOT EXISTS feishu_suggestions (
            id TEXT PRIMARY KEY, owner TEXT NOT NULL, chat_id TEXT NOT NULL, topic TEXT,
            first_at INTEGER NOT NULL, last_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
            checked_at INTEGER NOT NULL DEFAULT 0, assessed_at INTEGER NOT NULL DEFAULT 0,
            ignored_material_revision INTEGER, material_revision INTEGER NOT NULL DEFAULT 1,
            context_cursor TEXT, evidence TEXT NOT NULL, assessment_state TEXT NOT NULL DEFAULT 'pending'
         );
         CREATE INDEX IF NOT EXISTS feishu_suggestions_topic ON feishu_suggestions(owner,chat_id,topic,last_at);
         CREATE INDEX IF NOT EXISTS feishu_suggestions_recent ON feishu_suggestions(owner,updated_at DESC,id DESC);
         CREATE INDEX IF NOT EXISTS feishu_suggestions_context ON feishu_suggestions(owner,checked_at);
         CREATE INDEX IF NOT EXISTS feishu_suggestions_expiry ON feishu_suggestions(first_at);
         CREATE INDEX IF NOT EXISTS feishu_suggestions_assessment ON feishu_suggestions(owner,assessment_state,assessed_at);
         CREATE TABLE IF NOT EXISTS feishu_mentions (
            owner TEXT NOT NULL, message_id TEXT NOT NULL, suggestion_id TEXT NOT NULL REFERENCES feishu_suggestions(id) ON DELETE CASCADE,
            created_at INTEGER NOT NULL, PRIMARY KEY(owner,message_id)
         );
         CREATE INDEX IF NOT EXISTS feishu_mentions_by_suggestion ON feishu_mentions(suggestion_id);
         CREATE INDEX IF NOT EXISTS feishu_mentions_expiry ON feishu_mentions(created_at);
         CREATE TABLE IF NOT EXISTS feishu_discussion_snapshots (
            chat_id TEXT NOT NULL REFERENCES discussions(chat_id), suggestion_id TEXT NOT NULL,
            revision INTEGER NOT NULL, evidence TEXT NOT NULL,
            PRIMARY KEY(chat_id,suggestion_id,revision)
         );
         CREATE TABLE IF NOT EXISTS feishu_discussion_links (
            owner TEXT NOT NULL, suggestion_id TEXT NOT NULL, chat_id TEXT NOT NULL REFERENCES discussions(chat_id),
            revision INTEGER NOT NULL, is_default INTEGER NOT NULL,
            PRIMARY KEY(owner,suggestion_id,chat_id)
         );
         CREATE UNIQUE INDEX IF NOT EXISTS feishu_discussion_new ON feishu_discussion_links(owner,suggestion_id) WHERE is_default=1;
         CREATE TABLE IF NOT EXISTS feishu_suggestion_aliases (
            owner TEXT NOT NULL, former_id TEXT NOT NULL,
            suggestion_id TEXT NOT NULL REFERENCES feishu_suggestions(id) ON DELETE CASCADE,
            PRIMARY KEY(owner,former_id)
         );
         CREATE INDEX IF NOT EXISTS feishu_suggestion_aliases_target ON feishu_suggestion_aliases(suggestion_id);
         CREATE TABLE IF NOT EXISTS feishu_handoff_bridges (
            owner TEXT NOT NULL, suggestion_id TEXT NOT NULL, revision INTEGER NOT NULL,
            chat_id TEXT NOT NULL UNIQUE REFERENCES discussions(chat_id),
            PRIMARY KEY(owner,suggestion_id,revision)
         );",
    )?;
    Ok(())
}

pub fn migrate_source_expiry(db: &Connection) -> Result<()> {
    let installed: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('feishu_suggestions') WHERE name='aux_first_at')",
        [], |row| row.get(0),
    )?;
    if !installed {
        db.execute(
            "ALTER TABLE feishu_suggestions ADD COLUMN aux_first_at INTEGER",
            [],
        )?;
    }
    db.execute_batch(
        "CREATE INDEX IF NOT EXISTS feishu_suggestions_aux_expiry ON feishu_suggestions(aux_first_at)
            WHERE aux_first_at IS NOT NULL;",
    )?;
    Ok(())
}

pub fn migrate_source_order(db: &Connection) -> Result<()> {
    for (name, ddl) in [
        (
            "source_at",
            "ALTER TABLE feishu_suggestions ADD COLUMN source_at INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "source_order_until",
            "ALTER TABLE feishu_suggestions ADD COLUMN source_order_until INTEGER",
        ),
    ] {
        let installed: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('feishu_suggestions') WHERE name=?1)",
            [name],
            |row| row.get(0),
        )?;
        if !installed {
            db.execute(ddl, [])?;
        }
    }
    db.execute_batch(
        "CREATE INDEX IF NOT EXISTS feishu_suggestions_source_order
         ON feishu_suggestions(owner,source_at DESC,id DESC);
         CREATE INDEX IF NOT EXISTS feishu_suggestions_source_order_expiry
         ON feishu_suggestions(source_order_until)
         WHERE source_order_until IS NOT NULL;",
    )?;
    Ok(())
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
    ) -> Result<super::discussion::Change<()>> {
        use super::discussion::Change;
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
            WHERE p.cause='ordinary' AND p.state IN ('done','ignored','muted','untracked','name_excluded') AND p.source_at<min(?1,b.scanned_at-?2)
            ORDER BY p.source_at LIMIT 4096)",params![now-RETENTION,RETENTION])?;
        Ok(())
    }

    pub fn feishu_status(&self, owner: Option<&str>) -> Result<Value> {
        let Some(owner) = owner else {
            return Ok(json!({"phase":"disabled"}));
        };
        Ok(self.db.query_row(
            "SELECT CASE WHEN phase IN ('catching_up','resuming') THEN 'running' ELSE phase END,
                checkpoint_at,last_success_at,
                CASE WHEN phase='catching_up' THEN 'catching_up'
                    WHEN phase IN ('interrupted','resuming') THEN 'interrupted' ELSE gap END
             FROM feishu_scan WHERE owner=?1", [owner], |r| Ok(json!({
                "phase":r.get::<_,String>(0)?,"checkpoint_at":r.get::<_,Option<i64>>(1)?,
                "last_success_at":r.get::<_,Option<i64>>(2)?,"gap":r.get::<_,Option<String>>(3)?,
            })),
        ).optional()?.unwrap_or_else(|| json!({"phase":"starting"})))
    }

    pub fn feishu_discussion_snapshot(
        &self,
        chat: &str,
        id: &str,
        revision: i64,
    ) -> Result<Option<Value>> {
        self.db.query_row(
            "SELECT evidence FROM feishu_discussion_snapshots WHERE chat_id=?1 AND suggestion_id=?2 AND revision=?3",
            params![chat,id,revision], |r| r.get::<_,String>(0),
        ).optional()?.map(|raw| Ok(serde_json::from_str(&raw)?)).transpose()
    }
}
