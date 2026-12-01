use super::{Incoming, Store};
use anyhow::Result;
use protocol::PullRef;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(crate) fn migrate(db: &Connection) -> Result<()> {
    for (table, column, ty) in [
        (
            "issue_group_bindings",
            "review_url",
            "TEXT REFERENCES pulls(url)",
        ),
        ("issue_group_bindings", "creation_key", "TEXT"),
        ("issue_group_outbox", "reply_id", "TEXT"),
        ("issue_group_inbox", "sender_kind", "TEXT"),
        ("issue_group_inbox", "root_id", "TEXT"),
    ] {
        if !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name=?2)",
            [table, column],
            |r| r.get::<_, bool>(0),
        )? {
            db.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {ty}"))?;
        }
    }
    db.execute_batch(include_str!("review_groups.sql"))?;
    Ok(())
}

pub(super) fn status(db: &Connection, issue: &str) -> Result<Value> {
    let mut stmt = db.prepare("SELECT w.url,b.chat_id,b.state,coalesce(b.last_error,w.error),b.id
        FROM review_group_watches w LEFT JOIN issue_group_bindings b
        ON b.issue_id=w.issue_id AND b.review_url=w.url WHERE w.issue_id=? ORDER BY w.url,b.chat_id")?;
    let rows = stmt
        .query_map([issue], |r| {
            Ok(json!({
                "mr_url":r.get::<_,String>(0)?, "chat_id":r.get::<_,Option<String>>(1)?,
                "state":r.get::<_,Option<String>>(2)?, "last_error":r.get::<_,Option<String>>(3)?,
                "binding_id":r.get::<_,Option<String>>(4)?
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!(rows))
}

impl Store {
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
                 WHERE p.provider='codebase' AND p.repository GLOB 'lynx/*' AND i.state='open'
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
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR IGNORE INTO review_group_watches(issue_id,url)
            SELECT l.issue_id,l.url FROM issue_pulls l JOIN issues i ON i.id=l.issue_id
            WHERE l.url=? AND i.state='open'",
            [url],
        )?;
        if let Ok(groups) = groups {
            for chat in groups {
                tx.execute("INSERT OR IGNORE INTO issue_group_bindings(id,issue_id,review_url,chat_id,state)
                    SELECT lower(hex(randomblob(16))),w.issue_id,w.url,?2,'pending'
                    FROM review_group_watches w JOIN issues i ON i.id=w.issue_id
                    WHERE w.url=?1 AND i.state='open'",params![url,chat])?;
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
    let mut candidates = bindings.into_iter().filter(|(b, _, _)| {
        (parents.is_empty() || (parents.len() == 1 && parents.contains(&b.id)))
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
        let found=db.execute("INSERT OR IGNORE INTO issue_review_routes(source,local_id)
            SELECT ?1,r.local_id FROM issue_review_routes r LEFT JOIN issue_group_inbox f ON f.local_id=r.local_id
            LEFT JOIN issue_group_bindings b ON b.id=f.binding
            WHERE r.source=?2 AND (r.local_id IS NULL OR b.issue_id=?3)",params![source,reference,issue])?;
        if found != 0 {
            return Ok(());
        }
        if review_only {
            db.execute(
                "INSERT OR IGNORE INTO issue_review_routes VALUES(?,NULL)",
                [source],
            )?;
            return Ok(());
        }
    }
    // Mixed threads or ordinary and review inputs have no implicit addressee.
    db.execute("INSERT OR IGNORE INTO issue_review_routes(source,local_id)
        SELECT ?1,CASE WHEN count(*)=count(f.local_id) AND count(DISTINCT json_array(f.binding,coalesce(f.thread_id,f.provider_id)))=1
            THEN min(f.local_id) END
        FROM task_runs run JOIN json_each(run.observation,'$.input_ids') ids
        JOIN issue_inputs i ON i.id=ids.value AND i.run_id=run.id LEFT JOIN issue_review_routes r ON r.source=coalesce(i.payload->'message'->>'id',i.id)
        LEFT JOIN issue_group_inbox f ON f.local_id=r.local_id
        WHERE run.id=?2 HAVING count(r.source)>0", params![source,run])?;
    Ok(())
}
