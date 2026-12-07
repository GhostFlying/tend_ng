use super::{Store, feishu, timing};
use anyhow::{Context, Result, ensure};
use protocol::FeishuEvidence;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

mod queries;
mod tracking;

#[derive(Debug)]
pub struct BoardRun {
    pub id: String,
    pub owner: String,
    pub chat_id: String,
    pub task_id: String,
    pub from: i64,
    pub through: i64,
    pub triggers: Vec<String>,
    pub causes: Vec<String>,
    pub previous_error: Option<String>,
    pub previous_checkpoint: Option<String>,
    pub session: Option<String>,
    pub session_home: Option<String>,
    pub resumed_at_ms: Option<i64>,
}

#[derive(Clone, Copy)]
pub enum Observation {
    Mention,
    Tracked,
    PeerDm,
}

pub struct BoardWatch {
    pub chat_id: String,
    pub scanned_at: i64,
    pub observe_from: i64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BoardItemChange {
    pub id: String,
    pub expected_revision: i64,
    pub title: String,
    pub background: String,
    pub progress: String,
    pub state: String,
    pub todos: Vec<BoardTodo>,
    pub evidence_ids: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BoardTodo {
    pub id: String,
    pub text: String,
    pub assignee: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_next_step: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment_source: Option<String>,
    pub status: String,
}

fn version_key(message: &FeishuEvidence) -> String {
    // Tool projections (chat history vs search) can differ in author/link/position.
    let version = json!([
        message
            .source
            .content_key
            .as_deref()
            .unwrap_or(&message.text),
        message.source.withdrawn,
        message
            .source
            .edited_millis
            .unwrap_or(message.updated_at * 1000)
    ]);
    format!("{:x}", Sha256::digest(version.to_string().as_bytes()))
}

fn current(db: &Connection, run: &BoardRun) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM feishu_board_runs r LEFT JOIN feishu_board_rules g
         ON g.owner=r.owner_identity AND g.chat_id=r.chat_id WHERE r.id=?1 AND r.owner_identity=?2
         AND r.chat_id=?3 AND r.state='running' AND NOT coalesce(g.blocked,0) AND r.rule_version=COALESCE(g.version,0))",
        params![run.id,run.owner,run.chat_id], |r| r.get(0))?)
}

// Session-level failures keep their place until the group can actually run
// again. Two consecutive failed assessments can be isolated per input.
fn repeated_assessment_failure(db: &Connection, run_id: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM feishu_board_runs r JOIN feishu_board_runs prev ON prev.id=r.previous_run
         WHERE r.id=?1 AND r.state='failed' AND prev.state='failed' AND r.session IS NOT NULL AND prev.session IS NOT NULL)",
        [run_id], |row| row.get(0),
    )?)
}

// All writers that can remove the last personal action retire ordinary inputs in
// their transaction. Mention inputs keep their independent discovery right.
fn retire_untracked(db: &Connection, owner: &str, chat: &str) -> Result<()> {
    let watching: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM feishu_personal_todos WHERE owner_identity=?1 AND chat_id=?2)",
        params![owner, chat],
        |r| r.get(0),
    )?;
    if watching {
        return Ok(());
    }
    retire_ordinary(db, owner, chat)
}

fn retire_ordinary(db: &Connection, owner: &str, chat: &str) -> Result<()> {
    db.execute("UPDATE feishu_board_inputs SET state='untracked' WHERE owner_identity=?1 AND chat_id=?2 AND cause NOT IN ('mention','peer_dm') AND state IN ('queued','running')",params![owner,chat])?;
    db.execute("UPDATE feishu_board_runs SET state='untracked',finished_at=unixepoch() WHERE owner_identity=?1 AND chat_id=?2
        AND state='running' AND NOT EXISTS(SELECT 1 FROM feishu_board_inputs WHERE run_id=feishu_board_runs.id AND state='running')",params![owner,chat])?;
    db.execute("UPDATE feishu_boards SET retry_at=0,last_error=NULL WHERE owner_identity=?1 AND chat_id=?2
        AND last_error IS NOT NULL AND NOT EXISTS(SELECT 1 FROM feishu_board_inputs WHERE owner_identity=?1
        AND chat_id=?2 AND state='queued' AND run_id IS NOT NULL)",params![owner,chat])?;
    Ok(())
}

fn small_group(db: &Connection, owner: &str, chat: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM feishu_small_groups WHERE owner_identity=?1 AND chat_id=?2)",
        params![owner, chat],
        |r| r.get(0),
    )?)
}

pub(in crate::store) fn is_peer_dm(db: &Connection, owner: &str, chat: &str) -> Result<bool> {
    Ok(db
        .prepare_cached(
            "SELECT is_peer_dm FROM feishu_boards WHERE owner_identity=?1 AND chat_id=?2",
        )?
        .query_row(params![owner, chat], |r| r.get(0))
        .optional()?
        .unwrap_or(false))
}

impl Store {
    pub fn board_scannable(&self, owner: &str, chat: &str) -> Result<bool> {
        Ok(!is_peer_dm(&self.db, owner, chat)?
            && small_group(&self.db, owner, chat)?
            && !feishu::chat_rule(&self.db, owner, chat)?.blocked)
    }

    pub fn board_name_ready(&self, owner: &str, chat: &str) -> Result<bool> {
        feishu::name_rules::queued_names_ready(&self.db, owner, chat)
    }

    pub fn board_retry_metadata(&self, owner: &str, chat: &str, now: i64) -> Result<()> {
        // An unresolved name must not keep every other group's due batch behind it.
        self.db.execute("UPDATE feishu_boards SET retry_at=max(retry_at,?3) WHERE owner_identity=?1 AND chat_id=?2",params![owner,chat,now+30])?;
        Ok(())
    }

    pub fn board_cutover(&self) -> Result<i64> {
        Ok(self.db.query_row(
            "SELECT cutover FROM feishu_board_epoch WHERE singleton=1",
            [],
            |r| r.get(0),
        )?)
    }

    #[cfg(test)]
    pub fn board_observe(
        &mut self,
        owner: &str,
        chat: &str,
        name: &str,
        message: &FeishuEvidence,
        mention: bool,
        now: i64,
    ) -> Result<()> {
        let sample = self.name_sample()?;
        let observation = if mention {
            Observation::Mention
        } else {
            Observation::Tracked
        };
        self.board_observe_message(owner, chat, name, message, observation, now, sample)
    }

    pub fn board_observe_message(
        &mut self,
        owner: &str,
        chat: &str,
        name: &str,
        message: &FeishuEvidence,
        observation: Observation,
        now: i64,
        scan_sample: i64,
    ) -> Result<()> {
        ensure!(
            protocol::valid_feishu_chat_id(chat) && !message.id.is_empty(),
            "Invalid Feishu observation"
        );
        let (tx, clock) = timing::begin(&mut self.db, "feishu_board_observe")?;
        let source_ms = message
            .source
            .created_millis
            .unwrap_or(message.created_at.saturating_mul(1000));
        let mention = matches!(observation, Observation::Mention);
        let peer_dm = matches!(observation, Observation::PeerDm);
        if !peer_dm && !name.is_empty() {
            let changed=tx.execute("INSERT INTO feishu_name_samples(owner,chat_id,hint_ms) VALUES(?1,?2,?3)
                ON CONFLICT(owner,chat_id) DO UPDATE SET hint_ms=?3 WHERE sample<=?4 AND hint_ms<=?3",params![owner,chat,source_ms,scan_sample])?;
            if changed != 0 {
                feishu::name_rules::observe_name(&tx, owner, chat, name)?;
            }
        }
        let rule = feishu::chat_rule(&tx, owner, chat)?;
        if !peer_dm
            && rule.accepts(message)
            && !feishu::name_rules::name_ready(&tx, owner, chat, source_ms)?
        {
            if mention {
                tx.execute("INSERT INTO feishu_unresolved_mentions(owner,chat_id,message_id,retry_at) VALUES(?1,?2,?3,?4) ON CONFLICT DO NOTHING",params![owner,chat,message.id,now+180])?;
            }
            timing::commit(tx, clock)?;
            return Ok(());
        }
        tx.execute("DELETE FROM feishu_unresolved_mentions WHERE owner=?1 AND chat_id=?2 AND message_id=?3",params![owner,chat,message.id])?;
        let cutover: i64 =
            tx.query_row("SELECT cutover FROM feishu_board_epoch", [], |r| r.get(0))?;
        let version = version_key(message);
        let referenced: Option<String> = tx
            .query_row(
                "SELECT version_key FROM feishu_board_sources
            WHERE owner_identity=?1 AND chat_id=?2 AND message_id=?3",
                params![owner, chat, message.id],
                |r| r.get(0),
            )
            .optional()?;
        let changed_source = referenced.as_ref().is_some_and(|old| old != &version);
        if !rule.accepts(message) || (message.created_at < cutover && !changed_source) {
            timing::commit(tx, clock)?;
            return Ok(());
        }
        let direct = mention && !message.source.withdrawn;
        if peer_dm {
            // Classify the conversation even if this message was already seen
            // by the mention scan. Never turn an edit into another first delivery.
            tx.execute("INSERT INTO feishu_chat_rules(owner,chat_id,version) VALUES(?1,?2,0) ON CONFLICT DO NOTHING",params![owner,chat])?;
            tx.execute("INSERT INTO feishu_boards(owner_identity,chat_id,chat_name,task_id,observe_from,scanned_at,processed_at,source_at,is_peer_dm)
                VALUES(?1,?2,?3,?4,?5,?5,?6,?5,1)
                ON CONFLICT(owner_identity,chat_id) DO UPDATE SET is_peer_dm=1,
                    chat_name=CASE WHEN excluded.chat_name<>'' THEN excluded.chat_name ELSE feishu_boards.chat_name END,
                    scanned_at=max(feishu_boards.scanned_at,excluded.scanned_at)",
                params![owner,chat,name,protocol::new_id(),message.created_at,cutover])?;
            let known:bool = tx.query_row("SELECT EXISTS(
                SELECT 1 FROM feishu_board_inputs WHERE owner_identity=?1 AND chat_id=?2 AND message_id=?3)",
                params![owner,chat,message.id],|r|r.get(0))?;
            if known {
                timing::commit(tx, clock)?;
                return Ok(());
            }
        } else if direct {
            // Keep legacy or temporarily nameless boards reachable for rule reconciliation.
            tx.execute("INSERT INTO feishu_chat_rules(owner,chat_id,version) VALUES(?1,?2,0) ON CONFLICT DO NOTHING",params![owner,chat])?;
            tx.execute("INSERT INTO feishu_boards(owner_identity,chat_id,chat_name,task_id,observe_from,scanned_at,processed_at,source_at)
                VALUES(?1,?2,coalesce((SELECT chat_name FROM feishu_chat_rules WHERE owner=?1 AND chat_id=?2),?3),?4,?5,?5,?6,?5) ON CONFLICT DO NOTHING",
                params![owner,chat,name,protocol::new_id(),message.created_at,cutover])?;
            // Reopening a quiet group starts a fresh incremental watch at this mention.
            // Duplicate overlapping search hits cannot move the watch boundary.
            tx.execute("UPDATE feishu_boards SET observe_from=?3,scanned_at=?3 WHERE owner_identity=?1 AND chat_id=?2
                AND NOT EXISTS(SELECT 1 FROM feishu_personal_todos WHERE owner_identity=?1 AND chat_id=?2)
                AND NOT EXISTS(SELECT 1 FROM feishu_board_inputs WHERE owner_identity=?1 AND chat_id=?2
                    AND (state IN ('running','queued') OR (message_id=?4 AND version_key=?5)))",
                params![owner,chat,message.created_at,message.id,version])?;
        } else {
            let source_ms = if changed_source {
                message
                    .source
                    .edited_millis
                    .unwrap_or(message.updated_at.saturating_mul(1000))
            } else {
                message
                    .source
                    .created_millis
                    .unwrap_or(message.created_at.saturating_mul(1000))
            };
            // Private discovery is independent of tracking. The tracked path
            // for a DM is only for version changes to already cited evidence.
            let watching:bool=tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM feishu_boards b
                 WHERE b.owner_identity=?1 AND b.chat_id=?2
                 AND EXISTS(SELECT 1 FROM feishu_personal_todos t WHERE t.owner_identity=b.owner_identity AND t.chat_id=b.chat_id)
                 AND CASE WHEN b.is_peer_dm THEN ?4 ELSE EXISTS(
                     SELECT 1 FROM feishu_small_groups g JOIN feishu_board_members m USING(owner_identity,chat_id)
                     WHERE g.owner_identity=b.owner_identity AND g.chat_id=b.chat_id
                     AND ?3>=max(m.ordinary_from_ms,b.observe_from*1000)
                 ) END)",
                params![owner,chat,source_ms,changed_source],|r|r.get(0))?;
            if !watching || (!changed_source && referenced.is_some()) {
                timing::commit(tx, clock)?;
                return Ok(());
            }
        }
        let cause = if direct {
            "mention"
        } else if peer_dm {
            "peer_dm"
        } else if changed_source {
            "source_changed"
        } else {
            "ordinary"
        };
        let due_at = if direct {
            now
        } else {
            tx.query_row(
                "SELECT min(COALESCE(min(due_at),?3),?3) FROM feishu_board_inputs
                WHERE owner_identity=?1 AND chat_id=?2 AND state='queued' AND run_id IS NULL",
                params![owner, chat, now + 300],
                |row| row.get::<_, i64>(0),
            )?
        };
        let new_or_promoted=tx.execute("INSERT INTO feishu_board_inputs(owner_identity,chat_id,message_id,version_key,source_at,due_at,cause,source_created_ms)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT(owner_identity,chat_id,message_id,version_key)
            DO UPDATE SET due_at=min(due_at,excluded.due_at),cause='mention' WHERE state='queued' AND cause<>'mention' AND excluded.cause='mention'",
            params![owner,chat,message.id,version,message.updated_at.max(message.created_at),due_at,cause,source_ms])?;
        if direct && new_or_promoted != 0 {
            tx.execute("UPDATE feishu_board_inputs SET due_at=min(due_at,?3) WHERE owner_identity=?1 AND chat_id=?2
                AND state='queued' AND run_id IS NULL AND due_at>?3",params![owner,chat,now])?;
        }
        timing::commit(tx, clock)?;
        Ok(())
    }

    pub fn board_watches(&self, owner: &str) -> Result<Vec<BoardWatch>> {
        Ok(self.db.prepare_cached("SELECT b.chat_id,b.scanned_at,b.observe_from FROM feishu_boards b
            LEFT JOIN feishu_board_rules g ON g.owner=b.owner_identity AND g.chat_id=b.chat_id
            WHERE b.owner_identity=?1 AND NOT b.is_peer_dm AND NOT coalesce(g.explicitly_blocked,0) AND EXISTS(SELECT 1 FROM feishu_personal_todos i
            WHERE i.owner_identity=b.owner_identity AND i.chat_id=b.chat_id)
            ORDER BY b.scanned_at,b.chat_id")?.query_map([owner],|r|Ok(BoardWatch{chat_id:r.get(0)?,scanned_at:r.get(1)?,observe_from:r.get(2)?}))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn board_scanned(&self, owner: &str, chat: &str, through: i64) -> Result<()> {
        self.db.execute("UPDATE feishu_boards SET scanned_at=max(scanned_at,?3) WHERE owner_identity=?1 AND chat_id=?2",params![owner,chat,through])?;
        Ok(())
    }

    pub fn board_current(&self, run: &BoardRun) -> Result<bool> {
        current(&self.db, run)
    }

    #[cfg(test)]
    pub fn board_claim(&mut self, owner: &str, now: i64) -> Result<Option<BoardRun>> {
        let Some((chat, _, _)) = self.next_due_group(owner, now)? else {
            return Ok(None);
        };
        self.board_claim_group(owner, &chat, now)
    }
    pub fn board_claim_group(
        &mut self,
        owner: &str,
        chat: &str,
        now: i64,
    ) -> Result<Option<BoardRun>> {
        let (tx, clock) = timing::begin(&mut self.db, "feishu_board_claim")?;
        if !feishu::name_rules::queued_names_ready(&tx, owner, chat)? {
            return Ok(None);
        }
        // A confirmed DM no longer admits new group-ordinary inputs, but may
        // still have valid ones queued before classification. Let those drain
        // under the same DM eligibility so a group threshold cannot strand them.
        let group=tx.query_row("SELECT b.chat_id,b.task_id,b.processed_at,b.session,b.session_home,g.resumed_at_ms,COALESCE(g.version,0),p.run_id
            FROM feishu_board_inputs p JOIN feishu_boards b USING(owner_identity,chat_id)
            LEFT JOIN feishu_board_rules g ON g.owner=b.owner_identity AND g.chat_id=b.chat_id
            WHERE p.owner_identity=?1 AND p.chat_id=?3 AND p.state='queued' AND p.due_at<=?2 AND p.source_at<?2 AND b.retry_at<=?2 AND NOT coalesce(g.blocked,0)
            AND (p.cause IN ('mention','peer_dm') OR b.is_peer_dm OR EXISTS(SELECT 1 FROM feishu_small_groups s WHERE s.owner_identity=p.owner_identity AND s.chat_id=p.chat_id))
            AND NOT EXISTS(SELECT 1 FROM feishu_board_runs r WHERE r.owner_identity=b.owner_identity AND r.chat_id=b.chat_id AND r.state='running')
            ORDER BY COALESCE(b.last_assessed_at,0),p.due_at,p.seq LIMIT 1",params![owner,now,chat],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?,
                r.get::<_,Option<String>>(3)?,r.get::<_,Option<String>>(4)?,r.get::<_,Option<i64>>(5)?,r.get::<_,i64>(6)?,r.get::<_,Option<String>>(7)?))).optional()?;
        let Some((chat_id, task_id, from, session, session_home, resumed_at_ms, rule, previous)) =
            group
        else {
            return Ok(None);
        };
        let (previous_checkpoint, previous_error, split_batch) = if let Some(id) = &previous {
            let (checkpoint, error, multiple_triggers) = tx.query_row(
                "SELECT read_checkpoint,error,json_array_length(triggers)>1 FROM feishu_board_runs WHERE id=?1 AND rule_version=?2",
                params![id, rule], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, bool>(2)?)),
            ).optional()?.unwrap_or_default();
            if multiple_triggers && repeated_assessment_failure(&tx, id)? {
                // A cursor from the combined batch may describe a sibling's source.
                (None, error, true)
            } else {
                (checkpoint, error, false)
            }
        } else {
            (None, None, false)
        };
        let mut batch = tx
            .prepare_cached(
                "SELECT p.seq,p.message_id,p.cause FROM feishu_board_inputs p JOIN feishu_boards b USING(owner_identity,chat_id)
            WHERE p.owner_identity=?1 AND p.chat_id=?2 AND p.state='queued' AND p.source_at<?3 AND p.run_id IS ?4 AND p.due_at<=?3
            AND (p.cause IN ('mention','peer_dm') OR b.is_peer_dm
                OR EXISTS(SELECT 1 FROM feishu_small_groups WHERE owner_identity=?1 AND chat_id=?2))
            ORDER BY p.seq LIMIT 64",
            )?
            .query_map(params![owner, chat_id, now, previous], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if split_batch {
            // A native read is by message ID. Keep every accepted version of
            // the same trigger in this retry's atomic receipt.
            let first = batch
                .first()
                .context("missing queued board input")?
                .1
                .clone();
            batch.retain(|entry| entry.1 == first);
        }
        let id = protocol::new_id();
        let through = now;
        let mut seen = HashSet::new();
        let (triggers, causes): (Vec<_>, Vec<_>) = batch
            .iter()
            .filter(|entry| seen.insert(&entry.1))
            .map(|entry| (entry.1.clone(), entry.2.clone()))
            .unzip();
        tx.execute("INSERT INTO feishu_board_runs(id,owner_identity,chat_id,task_id,started_at,from_at,through_at,triggers,rule_version,state,previous_run)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,'running',?10)",params![id,owner,chat_id,task_id,now,from,through,serde_json::to_string(&triggers)?,rule,previous])?;
        for entry in &batch {
            tx.execute(
                "UPDATE feishu_board_inputs SET state='running',run_id=?1 WHERE seq=?2",
                params![id, entry.0],
            )?;
        }
        timing::commit(tx, clock)?;
        Ok(Some(BoardRun {
            id,
            owner: owner.to_owned(),
            chat_id,
            task_id,
            from,
            through,
            triggers,
            causes,
            previous_error,
            previous_checkpoint,
            session,
            session_home,
            resumed_at_ms,
        }))
    }

    pub fn board_session(
        &self,
        run: &BoardRun,
        thread: &str,
        turn: Option<&str>,
        home: &str,
    ) -> Result<()> {
        let tx = rusqlite::Transaction::new_unchecked(
            &self.db,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        ensure!(current(&tx, run)?, "Board run superseded");
        if let Some(turn) = turn {
            super::token_usage::system::bind(&tx, &run.id, turn)?;
        }
        tx.execute("UPDATE feishu_board_runs SET session=?2,turn=COALESCE(?3,turn),session_home=?4 WHERE id=?1",params![run.id,thread,turn,home])?;
        tx.execute("UPDATE feishu_boards SET session=?3,session_home=?4 WHERE owner_identity=?1 AND chat_id=?2",params![run.owner,run.chat_id,thread,home])?;
        tx.commit()?;
        Ok(())
    }

    pub fn board_observed_version(&self, run: &BoardRun, source: &FeishuEvidence) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM feishu_board_inputs WHERE owner_identity=?1 AND chat_id=?2
            AND run_id=?3 AND message_id=?4 AND version_key=?5 AND state='running')",
            params![
                run.owner,
                run.chat_id,
                run.id,
                source.id,
                version_key(source)
            ],
            |r| r.get(0),
        )?)
    }

    pub fn board_set_checkpoint(&self, run: &BoardRun, checkpoint: Option<&str>) -> Result<()> {
        ensure!(self.db.execute("UPDATE feishu_board_runs SET read_checkpoint=?4 WHERE id=?1 AND owner_identity=?2 AND chat_id=?3 AND state='running'",
            params![run.id,run.owner,run.chat_id,checkpoint])?==1,"Board run superseded");
        Ok(())
    }

    pub fn board_read_receipt(
        &self,
        run: &BoardRun,
        ids: &[String],
        gaps: &[String],
    ) -> Result<()> {
        let n = self.db.execute(
            "UPDATE feishu_board_runs SET read_ids=?4,read_gaps=?5
            WHERE owner_identity=?1 AND chat_id=?2 AND id=?3 AND state='running'",
            params![
                run.owner,
                run.chat_id,
                run.id,
                serde_json::to_string(ids)?,
                serde_json::to_string(gaps)?
            ],
        )?;
        ensure!(n == 1, "Board run superseded");
        Ok(())
    }

    pub fn board_fail(&mut self, run: &BoardRun, reason: &str, now: i64) -> Result<()> {
        let (tx, clock) = timing::begin(&mut self.db, "feishu_board_fail")?;
        if current(&tx, run)? {
            tx.execute(
                "UPDATE feishu_board_runs SET state='failed',error=?2,finished_at=?3 WHERE id=?1",
                params![run.id, reason, now],
            )?;
            // A failing batch can contain healthy older inputs. Split it
            // immediately, and only move a failing singleton behind its peers.
            let repeated = repeated_assessment_failure(&tx, &run.id)?;
            let retry_at = now + 300;
            tx.execute(
                "UPDATE feishu_board_inputs SET state='queued' WHERE run_id=?1 AND state='running'",
                [&run.id],
            )?;
            if repeated && run.triggers.len() == 1 {
                tx.execute(
                    "UPDATE feishu_board_inputs SET due_at=?2 WHERE run_id=?1 AND state='queued'",
                    params![run.id, retry_at],
                )?;
            }
            tx.execute("UPDATE feishu_boards SET retry_at=?3,last_error=?4 WHERE owner_identity=?1 AND chat_id=?2",
                params![run.owner,run.chat_id,if repeated { 0 } else { retry_at },reason])?;
        }
        timing::commit(tx, clock)?;
        Ok(())
    }

    pub fn board_recover(&mut self, owner: &str, now: i64) -> Result<()> {
        let (tx, clock) = timing::begin(&mut self.db, "feishu_board_recover")?;
        tx.execute("UPDATE feishu_board_inputs SET state='queued' WHERE owner_identity=?1 AND state='running'",[owner])?;
        tx.execute("UPDATE feishu_board_runs SET state='interrupted',error='Server restarted',finished_at=?2
                    WHERE owner_identity=?1 AND state='running'",params![owner,now])?;
        timing::commit(tx, clock)?;
        Ok(())
    }
}

impl Store {
    pub fn board_finish(
        &mut self,
        run: &BoardRun,
        changes: &[BoardItemChange],
        evidence: &[FeishuEvidence],
    ) -> Result<()> {
        let result_key = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(changes, evidence))?)
        );
        let (tx, clock) = timing::begin(&mut self.db, "feishu_board_finish")?;
        let committed: Option<String> = tx
            .query_row(
                "SELECT result_key FROM feishu_board_runs
            WHERE id=?1 AND owner_identity=?2 AND chat_id=?3 AND state='done'",
                params![run.id, run.owner, run.chat_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(key) = committed {
            ensure!(
                key == result_key,
                "Run already committed a different result"
            );
            return Ok(());
        }
        ensure!(current(&tx, run)?, "Board run superseded");
        let rule = feishu::chat_rule(&tx, &run.owner, &run.chat_id)?;
        let mut changed = HashSet::new();
        let mut relevant_at = 0;
        for change in changes {
            ensure!(
                protocol::valid_id(&change.id)
                    && changed.insert(&change.id)
                    && !change.title.trim().is_empty()
                    && matches!(
                        change.state.as_str(),
                        "mine" | "waiting" | "uncertain" | "done"
                    ),
                "Invalid board item"
            );
            let mut todo_ids = HashSet::new();
            for todo in &change.todos {
                ensure!(
                    protocol::valid_id(&todo.id)
                        && todo_ids.insert(&todo.id)
                        && !todo.text.trim().is_empty()
                        && matches!(todo.status.as_str(), "open" | "done" | "withdrawn")
                        && todo
                            .owner_next_step
                            .as_ref()
                            .is_none_or(|s| todo.assignee == "other" && !s.trim().is_empty())
                        && matches!(todo.assignee.as_str(), "me" | "other" | "unknown"),
                    "Invalid board todo"
                );
            }
            let mine = change
                .todos
                .iter()
                .any(|t| t.assignee == "me" && t.status == "open");
            ensure!(
                (change.state == "mine") == mine
                    && (change.state != "done" || change.todos.iter().all(|t| t.status != "open")),
                "Item state disagrees with its open todos"
            );
            let previous: Option<(i64, String)> = tx
                .query_row(
                    "SELECT revision,body FROM feishu_board_items
                WHERE owner_identity=?1 AND chat_id=?2 AND id=?3",
                    params![run.owner, run.chat_id, change.id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            ensure!(
                previous.as_ref().map_or(0, |p| p.0) == change.expected_revision,
                "Board item revision changed"
            );
            // Completed and withdrawn actions remain queryable by their original identity.
            let old: Option<Value> = previous
                .as_ref()
                .map(|(_, body)| serde_json::from_str(body))
                .transpose()?;
            if let Some(old) = &old {
                for id in old["todos"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|t| t["id"].as_str())
                {
                    ensure!(
                        todo_ids.iter().any(|next| next.as_str() == id),
                        "Settle the existing todo instead of deleting it"
                    );
                }
            }
            let mut sources = Vec::new();
            let mut ids = HashSet::new();
            for id in &change.evidence_ids {
                ensure!(ids.insert(id), "Repeated source");
                let source = evidence.iter().find(|e| &e.id == id).ok_or_else(|| {
                    anyhow::anyhow!("Item cites evidence that was not read in this group run")
                })?;
                ensure!(
                    !rule.blocked
                        && feishu::source_since(source, rule.resumed_at_ms)
                        && source.created_at <= run.through,
                    "Evidence outside group read boundary"
                );
                relevant_at =
                    relevant_at.max(source.created_at.max(source.updated_at).min(run.through));
                tx.execute("INSERT INTO feishu_board_sources VALUES(?1,?2,?3,?4,?5)
                    ON CONFLICT(owner_identity,chat_id,message_id) DO UPDATE SET version_key=excluded.version_key,body=excluded.body",
                    params![run.owner,run.chat_id,id,version_key(source),serde_json::to_string(source)?])?;
                sources.push(source);
            }
            ensure!(
                !sources.is_empty(),
                "Provide source evidence for the change"
            );
            let todos = tracking::assessed_todos(&tx, run, change, old.as_ref(), &sources)?;
            let revision = change.expected_revision + 1;
            let body=json!({"id":change.id,"revision":revision,"title":change.title,"background":change.background,
                "progress":change.progress,"state":change.state,"todos":todos,"evidence_ids":change.evidence_ids,"evidence":sources}).to_string();
            tx.execute("INSERT INTO feishu_board_items(owner_identity,chat_id,id,revision,body) VALUES(?1,?2,?3,?4,?5)
                ON CONFLICT(owner_identity,chat_id,id) DO UPDATE SET revision=excluded.revision,body=excluded.body",
                params![run.owner,run.chat_id,change.id,revision,body])?;
            tx.execute(
                "INSERT INTO feishu_board_versions VALUES(?1,?2,?3,?4,?5,?6)",
                params![run.owner, run.chat_id, change.id, revision, body, run.id],
            )?;
        }
        tx.execute(
            "UPDATE feishu_board_inputs SET state='done' WHERE run_id=?1 AND state='running'",
            [&run.id],
        )?;
        tx.execute("UPDATE feishu_board_runs SET state='done',result_key=?2,finished_at=unixepoch() WHERE id=?1",params![run.id,result_key])?;
        tx.execute("UPDATE feishu_boards SET last_assessed_at=unixepoch(),processed_at=max(processed_at,min(?3,scanned_at,
            COALESCE((SELECT min(source_at)-1 FROM feishu_board_inputs WHERE owner_identity=?1 AND chat_id=?2 AND state='queued'),?3))),source_at=max(source_at,?4),
            last_error=(SELECT r.error FROM feishu_board_inputs p JOIN feishu_board_runs r ON r.id=p.run_id
                WHERE p.owner_identity=?1 AND p.chat_id=?2 AND p.state='queued' AND r.state='failed'
                ORDER BY p.seq LIMIT 1),retry_at=0 WHERE owner_identity=?1 AND chat_id=?2",params![run.owner,run.chat_id,run.through,relevant_at])?;
        retire_untracked(&tx, &run.owner, &run.chat_id)?;
        timing::commit(tx, clock)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
