use super::{Incoming, Store};
use anyhow::Result;
use protocol::PullRef;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(crate) fn migrate_intake(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    tx.execute_batch(include_str!("review_intake.sql"))?;
    // Startup installs connection-local board tracking after migration.
    tx.execute_batch(
        "CREATE TEMP TABLE board_dirty(id TEXT PRIMARY KEY, created INTEGER DEFAULT 0)",
    )?;
    withhold_review_inputs(tx)?;
    tx.execute_batch("DROP TABLE temp.board_dirty")?;
    Ok(())
}

fn withhold_review_inputs(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    tx.execute_batch(include_str!("withhold_review_inputs.sql"))?;
    crate::store::board::refresh(tx)
}

impl Store {
    pub(crate) fn awaits_review_mention(
        &self,
        chat: &str,
        owner: &str,
        app: &str,
        sent_ms: i64,
    ) -> Result<bool> {
        Ok(self
            .db
            .prepare_cached(
                "SELECT 1 FROM review_group_intake WHERE chat=? AND owner=? AND app=?
            AND provider_id IS NULL AND observed_ms<?",
            )?
            .exists(params![chat, owner, app, sent_ms])?)
    }

    pub(crate) fn configure_review_profile(&mut self, profile: Option<(&str, &str)>) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let previous = tx
            .query_row("SELECT owner,app FROM review_group_profile", [], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .optional()?;
        if previous
            .as_ref()
            .map(|(owner, app)| (owner.as_str(), app.as_str()))
            == profile
        {
            return Ok(());
        }
        if let Some((owner, app)) = previous {
            withhold_review_inputs(&tx)?;
            tx.execute(
                "DELETE FROM review_group_intake WHERE owner=? AND app=? AND provider_id IS NULL",
                [owner, app],
            )?;
            tx.execute("DELETE FROM review_group_profile", [])?;
        }
        if let Some((owner, app)) = profile {
            tx.execute(
                "INSERT INTO review_group_profile VALUES(1,?,?)",
                [owner, app],
            )?;
            tx.execute("INSERT OR IGNORE INTO review_group_intake(owner,app,chat)
                SELECT ?1,?2,chat_id FROM issue_group_bindings WHERE review_url IS NOT NULL AND state!='stopped'", [owner, app])?;
        }
        tx.commit()?;
        Ok(())
    }
}

// Only call with the original structured mention bit, before adding urgency
// for a single-human room, an Attention reply, or a previously queued batch.
pub(super) fn observe_mention(
    db: &Connection,
    chat: &str,
    m: &Incoming<'_>,
    source: &str,
) -> Result<()> {
    if m.owner && m.human && m.immediate && m.parent.is_none() && m.root.is_none() {
        db.execute("UPDATE review_group_intake AS g SET provider_id=?1,sent_ms=?2,source=?3
            WHERE chat=?4 AND owner=?5 AND (owner,app) IN (SELECT owner,app FROM review_group_profile)
            AND provider_id IS NULL AND ?2>observed_ms
            AND NOT EXISTS(SELECT 1 FROM issue_group_inbox WHERE chat=?4 AND provider_id=?1)",
            params![m.id,m.created_ms,source,chat,m.author_id])?;
    }
    Ok(())
}

pub(super) fn admits(db: &Connection, chat: &str, m: &Incoming<'_>) -> Result<bool> {
    Ok(db
        .prepare_cached(
            "SELECT 1 FROM review_group_profile p JOIN review_group_intake g USING(owner,app)
        WHERE g.chat=?1 AND (g.provider_id=?2 OR g.sent_ms<?3)",
        )?
        .exists(params![chat, m.id, m.created_ms])?)
}

pub(super) fn status(db: &Connection, issue: &str) -> Result<Value> {
    let mut stmt = db.prepare("SELECT w.url,b.chat_id,b.state,coalesce(b.last_error,w.error),b.id
        FROM review_group_watches w LEFT JOIN issue_group_bindings b
        ON b.issue_id=w.issue_id AND b.review_url=w.url WHERE w.issue_id=? ORDER BY w.url,b.chat_id")?;
    let rows = stmt
        .query_map([issue], |r| {
            let chat = r.get::<_, Option<String>>(1)?;
            Ok(json!({
                "mr_url":r.get::<_,String>(0)?, "chat_id":chat,
                "group_url":chat.as_deref().map(super::group_url),
                "state":r.get::<_,Option<String>>(2)?, "last_error":r.get::<_,Option<String>>(3)?,
                "binding_id":r.get::<_,Option<String>>(4)?
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!(rows))
}

impl Store {
    #[cfg(test)]
    pub(crate) fn begin_group_create(&self, key: &str, owner: &str, app: &str) -> Result<bool> {
        Ok(self
            .begin_group_create_with_title(key, owner, app, None)?
            .is_some())
    }

    pub(crate) fn begin_group_create_with_title(
        &self,
        key: &str,
        owner: &str,
        app: &str,
        title: Option<&str>,
    ) -> Result<Option<Option<String>>> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO issue_group_creation_attempts(key,owner,app,started,initial_title)
             VALUES(?,?,?,unixepoch(),?)", params![key,owner,app,title])?;
        // The provider deduplicates for ten hours. Leave two minutes for identity verification,
        // avatar upload and creation.
        let attempt = tx
            .query_row(
                "SELECT initial_title FROM issue_group_creation_attempts WHERE key=?1
             AND owner IS ?2 AND app IS ?3 AND unixepoch()-started BETWEEN 0 AND 35879",
                [key, owner, app],
                |r| r.get(0),
            )
            .optional()?;
        tx.commit()?;
        Ok(attempt)
    }

    pub(crate) fn due_review_originals(
        &mut self,
        binding: &super::Binding,
        chat: &str,
    ) -> Result<Vec<String>> {
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let ids = {
            let mut stmt=tx.prepare("SELECT provider_id FROM (SELECT n.provider_id,coalesce(u.created_ms,0) AS created_ms FROM issue_review_native n LEFT JOIN issue_review_unresolved u ON u.chat=n.chat AND u.provider_id=n.provider_id
                WHERE n.issue_id=? AND n.url=? AND n.chat=? AND n.retry_at<=unixepoch()
                AND NOT EXISTS(SELECT 1 FROM issue_group_inbox f WHERE f.chat=n.chat AND f.provider_id=n.provider_id)
                UNION ALL SELECT u.provider_id,u.created_ms FROM issue_review_unresolved u
                WHERE u.chat=?3 AND u.retry_at<=unixepoch()
                AND NOT EXISTS(SELECT 1 FROM issue_review_unresolved prior WHERE prior.chat=u.chat
                    AND coalesce(prior.thread_id,prior.root_id,prior.parent_id)=coalesce(u.thread_id,u.root_id,u.parent_id)
                    AND (prior.created_ms,prior.provider_id)<(u.created_ms,u.provider_id) AND prior.holds_order AND prior.retry_at>unixepoch())
                AND EXISTS (
                    SELECT 1 FROM issue_group_inbox f JOIN issue_group_bindings b ON b.id=f.binding
                    WHERE f.chat=u.chat AND b.issue_id=?1 AND b.review_url=?2 AND
                        (f.provider_id IN (u.parent_id,u.root_id) OR f.thread_id=u.thread_id)))
                GROUP BY provider_id ORDER BY min(created_ms),provider_id LIMIT 32")?;
            stmt.query_map(params![binding.issue, binding.review_url, chat], |r| {
                r.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        for id in &ids {
            tx.execute("UPDATE issue_review_unresolved SET retry_at=unixepoch()+300 WHERE chat=? AND provider_id=?",[chat,id])?;
            tx.execute("UPDATE issue_review_native SET retry_at=unixepoch()+300 WHERE chat=? AND provider_id=?",[chat,id])?;
        }
        tx.commit()?;
        Ok(ids)
    }

    // A successful lookup can omit a deleted or inaccessible original. Keep its
    // locator for later reconciliation without preventing delivery of live replies.
    pub(crate) fn unavailable_review_original(&self, chat: &str, id: &str) -> Result<()> {
        self.db.execute(
            "UPDATE issue_review_unresolved SET holds_order=0 WHERE chat=? AND provider_id=?",
            [chat, id],
        )?;
        Ok(())
    }

    pub(crate) fn invitation_pending(&self, chat: &str, app: &str) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM review_group_invitations WHERE chat_id=? AND app_id=?)",
            [chat, app],
            |r| r.get(0),
        )?)
    }

    pub(crate) fn review_invitation(&self, chat: &str, app: &str, pending: bool) -> Result<()> {
        self.db.execute(
            if pending {
                "INSERT OR IGNORE INTO review_group_invitations VALUES(?,?)"
            } else {
                "DELETE FROM review_group_invitations WHERE chat_id=? AND app_id=?"
            },
            [chat, app],
        )?;
        Ok(())
    }

    pub(crate) fn due_review_group_watch(&self) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row(
                "SELECT l.url FROM pulls p JOIN issue_pulls l ON l.url=p.url JOIN issues i ON i.id=l.issue_id
                 LEFT JOIN review_group_watches w ON w.issue_id=l.issue_id AND w.url=l.url
                 WHERE p.provider='codebase' AND p.repository GLOB 'lynx/*'
                   AND (i.state='open' OR (i.state='closed' AND w.follow_closed=1))
                   AND coalesce(w.due_at,0)<=unixepoch() ORDER BY coalesce(w.due_at,0),l.url LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub(crate) fn observe_review_groups(
        &mut self,
        url: &str,
        groups: Result<&BTreeSet<String>, &str>,
    ) -> Result<()> {
        // CQ results arrive as a sorted set, so room fences are taken in a
        // stable order. Wait before opening the short publication transaction.
        let rooms: Vec<_> = groups
            .as_ref()
            .map(|chats| {
                chats
                    .iter()
                    .map(|chat| self.group_room_fence(chat))
                    .collect()
            })
            .unwrap_or_default();
        let _bindings: Vec<_> = rooms.iter().map(|room| room.lock().unwrap()).collect();
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR IGNORE INTO review_group_watches(issue_id,url,follow_closed)
            SELECT l.issue_id,l.url,1 FROM issue_pulls l JOIN issues i ON i.id=l.issue_id
            WHERE l.url=? AND i.state='open'",
            [url],
        )?;
        if let Ok(groups) = groups {
            for chat in groups {
                tx.execute("INSERT OR IGNORE INTO issue_group_bindings(id,issue_id,review_url,chat_id,state)
                    SELECT lower(hex(randomblob(16))),w.issue_id,w.url,?2,'pending'
                    FROM review_group_watches w JOIN issues i ON i.id=w.issue_id
                    WHERE w.url=?1 AND (i.state='open' OR (i.state='closed' AND w.follow_closed=1))",params![url,chat])?;
            }
        }
        tx.execute(
            "UPDATE review_group_watches SET due_at=unixepoch()+300,error=? WHERE url=?",
            params![groups.err(), url],
        )?;
        tx.commit()?;
        Ok(())
    }
}

pub(super) struct Recipient {
    pub(super) id: String,
    pub(super) issue: String,
    pub(super) review_url: Option<String>,
}

// Resolve once per provider message, independently of which live cursor read
// the window. This records a root before classifying its chronological replies
// even when that root belongs to a different binding of the same room.
pub(super) fn recipient(
    db: &Connection,
    chat: &str,
    m: &Incoming<'_>,
) -> Result<Option<Recipient>> {
    let mut stmt = db.prepare_cached(
        "SELECT id,issue_id,review_url,state='active',since_time FROM issue_group_bindings WHERE chat_id=? AND state!='stopped'",
    )?;
    let bindings = stmt
        .query_map([chat], |r| {
            Ok((
                Recipient {
                    id: r.get(0)?,
                    issue: r.get(1)?,
                    review_url: r.get(2)?,
                },
                r.get::<_, bool>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if bindings.iter().all(|(b, _, _)| b.review_url.is_none()) {
        return Ok(bindings
            .into_iter()
            .find(|(_, active, _)| *active)
            .map(|(b, _, _)| b));
    }
    let words = m
        .text
        .split(|c: char| c.is_whitespace() || "<>()[]，。,：；".contains(c))
        .map(|s| s.trim_end_matches(['.', ';']));
    let urls: BTreeSet<_> = words
        .clone()
        .filter_map(PullRef::parse)
        .map(|p| p.url())
        .collect();
    let numbers: BTreeSet<i64> = words
        .filter_map(|word| word.strip_prefix('!')?.parse().ok())
        .collect();
    let mut refs=db.prepare_cached("SELECT binding FROM issue_group_inbox WHERE chat=?1 AND (provider_id IN (?2,?4) OR thread_id=?3)
        UNION SELECT o.binding FROM issue_group_outbox o JOIN issue_group_bindings b ON b.id=o.binding
            WHERE b.chat_id=?1 AND o.provider_id IN (?2,?4)
        UNION SELECT o.binding FROM issue_group_report_parts p JOIN issue_group_outbox o ON o.seq=p.seq
            JOIN issue_group_bindings b ON b.id=o.binding WHERE b.chat_id=?1 AND p.provider_id IN (?2,?4)")?;
    let parents = refs
        .query_map(params![chat, m.parent, m.thread, m.root], |r| {
            r.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<BTreeSet<_>>>()?;
    let native = db
        .prepare_cached(
            "SELECT DISTINCT b.id FROM issue_review_native n JOIN issue_group_bindings b
        ON b.issue_id=n.issue_id AND b.review_url=n.url AND b.chat_id=n.chat
        WHERE n.chat=? AND n.provider_id=? AND b.state!='stopped'",
        )?
        .query_map([chat, m.id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<BTreeSet<_>>>()?;
    let mut candidates = bindings.into_iter().filter(|(b, _, _)| {
        (native.is_empty() || native.contains(&b.id))
            && (parents.is_empty() || (parents.len() == 1 && parents.contains(&b.id)))
            && (urls.is_empty()
                || (urls.len() == 1 && b.review_url.as_ref().is_some_and(|url| urls.contains(url))))
            && (numbers.is_empty()
                || (numbers.len() == 1
                    && b.review_url
                        .as_deref()
                        .and_then(PullRef::parse)
                        .is_some_and(|mr| numbers.contains(&mr.number))))
    });
    let Some((b, active, since)) = candidates.next() else {
        return Ok(None);
    };
    Ok((active && (m.time >= since) && candidates.next().is_none()).then_some(b))
}

/// Freeze the group destination before inserting the domain record that emits
/// its outbox row. Explicit origin IDs are resolved only inside their Issue.
pub(crate) fn capture(
    db: &Connection,
    issue: &str,
    source: &str,
    run: &str,
    explicit: Option<&str>,
    review_only: bool,
) -> Result<()> {
    if let Some(reference) = explicit {
        let found=db.execute("INSERT OR IGNORE INTO issue_review_routes(source,local_id,native_input)
            SELECT ?1,CASE WHEN b.issue_id=?3 THEN r.local_id END,CASE WHEN b.issue_id IS NULL OR b.issue_id=?3 THEN r.native_input END FROM issue_review_routes r LEFT JOIN issue_group_inbox f ON f.local_id=r.local_id
            LEFT JOIN issue_group_bindings b ON b.id=f.binding
            WHERE r.source=?2",params![source,reference,issue])?;
        if found == 0 && review_only {
            db.execute(
                "INSERT OR IGNORE INTO issue_review_routes(source) VALUES(?)",
                [source],
            )?;
        }
        // A specific ordinary reply, report or Attention has its own destination.
        return Ok(());
    }
    // Mixed threads or ordinary and review inputs have no implicit addressee.
    db.execute(&format!("WITH consumed AS ({}) INSERT OR IGNORE INTO issue_review_routes(source,local_id,native_input)
        SELECT :source,CASE WHEN count(*)=count(f.local_id) AND count(DISTINCT json_array(f.binding,coalesce(f.thread_id,f.provider_id)))=1
            THEN min(f.local_id) END,CASE WHEN count(r.native_input)=count(*) AND count(DISTINCT r.native_input)=1 THEN min(r.native_input) END
        FROM consumed ids JOIN issue_inputs i ON i.id=ids.id AND i.run_id=:run
        LEFT JOIN issue_review_routes r ON r.source=coalesce(i.payload->'message'->>'id',i.id)
        LEFT JOIN issue_group_inbox f ON f.local_id=r.local_id
        HAVING count(r.source)>0",crate::store::coordination::CONSUMED_INPUTS),
        rusqlite::named_params! {":source":source,":run":run})?;
    Ok(())
}

/// A live Run can emit commentary before the corresponding steer receipt
/// reaches us. Treat assigned review steers as possible inputs while it is
/// live, without changing which inputs count as consumed for a stopped Run.
pub(in crate::store) fn ordinary_progress(run: &str) -> String {
    let consumed = super::super::coordination::CONSUMED_INPUTS.replace(":run", run);
    format!(
        "NOT EXISTS(
            WITH candidates(id,pending) AS (
                SELECT id,0 FROM ({consumed})
                UNION ALL
                SELECT s.input_id,1 FROM issue_input_steers s JOIN task_runs live ON live.id=s.run_id
                WHERE s.run_id={run} AND s.receipt_id IS NULL
                  AND live.observation->'phase'->>'state'='started'
            )
            SELECT 1 FROM candidates c
            JOIN issue_inputs i ON i.id=c.id AND (i.run_id={run} OR (c.pending AND i.run_id IS NULL))
            JOIN issue_review_routes origin ON origin.source=coalesce(i.payload->'message'->>'id',i.id)
        )"
    )
}
