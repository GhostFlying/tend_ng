//! Project durable changes in the same transaction as their source. Each SELECT
//! is shared between the one-time historical replay and the keyed live trigger.
use anyhow::Result;
use rusqlite::Connection;

pub(super) fn initialize(db: &Connection, migrate: bool) -> Result<()> {
    if migrate {
        db.execute_batch(include_str!("activity/schema.sql"))?;
        db.execute_batch(
            "INSERT OR IGNORE INTO activity_external_objects SELECT url,issue_id FROM issue_pulls
            UNION SELECT url,issue_id FROM external_watches;",
        )?;
    }
    db.execute_batch(include_str!("activity/track.sql"))?;
    let sources = include_str!("activity/sources.sql");
    for source in sources.split("-- source ").skip(1) {
        let (header, query) = source.trim().split_once('\n').unwrap();
        let mut fields = header.split_whitespace();
        let table = fields.next().unwrap();
        let name = fields.next().unwrap();
        let update = fields.next();
        let insert = format!("INSERT INTO activity_intake {query}");
        // Only fixed, compiled-in SQL participates. 's' is the source row;
        // bounded rowid lookup also works for composite business identities.
        if migrate {
            db.execute_batch(&insert.replace("$row", "1").replace("$now", "NULL"))?;
        }
        if update == Some("history") {
            continue;
        }
        let live = insert
            .replace("$row", "s.rowid=NEW.rowid")
            .replace("$now", "CAST(unixepoch('subsec')*1000 AS INTEGER)");
        db.execute_batch(&format!(
            "CREATE TEMP TRIGGER activity_{name} AFTER INSERT ON main.{table}
            BEGIN {live} END;"
        ))?;
        if table == "external_facts" {
            let prior = insert
                .replace("$row", "s.url=NEW.url AND links.issue_id=NEW.issue_id")
                .replace("$now", "NULL");
            db.execute_batch(&format!("CREATE TEMP TRIGGER activity_external_history AFTER INSERT ON main.activity_external_objects
                BEGIN {prior} END;"))?;
        }
        if let Some(column) = update {
            db.execute_batch(&format!(
                "CREATE TEMP TRIGGER activity_update_{name}
                AFTER UPDATE OF {column} ON main.{table} WHEN NEW.{column} IS NOT OLD.{column}
                BEGIN {live} END;"
            ))?;
        }
    }
    if migrate {
        db.execute_batch(
            "INSERT INTO activity_clock SELECT delivery,coalesce(message_ms,recorded_ms,0)
            FROM activity_delivery_keys WHERE true ON CONFLICT DO NOTHING;
            INSERT INTO activity_scope SELECT s.issue_id,k.original,c.sort_ms
            FROM issue_delivery_scope s JOIN activity_delivery_keys k ON k.delivery=s.entry_seq JOIN activity_clock c ON c.entry=k.original
            WHERE true ON CONFLICT DO NOTHING;",
        )?;
    }
    Ok(())
}

pub(super) fn entry_query() -> String {
    let tree = super::issue_chat::TREE;
    format!(
        "{tree}, boundary(ms,id) AS (
        SELECT coalesce((SELECT sort_ms FROM activity_clock WHERE entry=?2),9223372036854775807),?2
    ), candidates AS (
        SELECT DISTINCT local.value AS seq FROM tree CROSS JOIN boundary
        CROSS JOIN json_each((SELECT json_group_array(entry) FROM (
            SELECT entry FROM activity_scope WHERE issue_id=tree.id
            AND (sort_ms,entry)<(boundary.ms,boundary.id)
            ORDER BY sort_ms DESC,entry DESC LIMIT ?3
        ))) local
    )
    SELECT e.seq,e.kind,e.source_key,e.recorded_ms,
        EXISTS(SELECT 1 FROM issue_delivery_reviews r WHERE r.entry_seq=e.seq),c.sort_ms,coalesce(d.seq,e.seq)
    FROM candidates k CROSS JOIN issue_delivery_entries e ON e.seq=k.seq
    CROSS JOIN activity_clock c ON c.entry=e.seq
    LEFT JOIN issue_delivery_entries d ON e.kind='activity_input' AND d.kind='input' AND d.source_key=e.source_key
    ORDER BY c.sort_ms DESC,e.seq DESC LIMIT ?3"
    )
}

pub(super) fn original(
    db: &Connection,
    issue: &str,
    entry: i64,
) -> Result<Option<(protocol::IssueDeliveryOriginal, Option<i64>)>> {
    use rusqlite::{OptionalExtension, params};
    let tree = super::issue_chat::TREE;
    let row = db.prepare_cached(&format!("{tree}
        SELECT i.id,n.number,i.title,o.source,o.at_ms,o.server_clock,o.detail FROM activity_originals o
        JOIN issues i ON i.id=o.issue_id JOIN issue_short_numbers n ON n.issue_id=i.id
        WHERE o.entry=?2 AND (o.issue_id IN (SELECT id FROM tree)
            OR (o.source='tend_reviews' AND o.detail->>'target' IN (SELECT id FROM tree)))
        ORDER BY (i.id=?1) DESC,n.number LIMIT 1"))?
        .query_row(params![issue,entry], |r| Ok((
            protocol::IssueDeliveryIssue { id:r.get(0)?,number:r.get(1)?,title:r.get(2)? },
            r.get::<_,String>(3)?,r.get(4)?,r.get::<_,bool>(5)?,r.get::<_,String>(6)?
        ))).optional()?;
    let Some((source_issue, source, at, server_clock, detail)) = row else {
        return Ok(None);
    };
    let mut fact: serde_json::Value = serde_json::from_str(&detail)?;
    if fact["type"] == "transition" && fact["previous"] == "closed" && fact["state"] == "open" {
        let run: Option<String> = db
            .prepare_cached("SELECT run_id FROM issue_run_reopens WHERE activity_seq=?1")?
            .query_row([fact["record"].as_i64()], |r| r.get(0))
            .optional()?;
        if let Some(run) = run {
            fact["run"] = run.into();
            fact["reason"] = "Run 已确认启动".into();
        }
    }
    if fact["type"] != "watch"
        && fact["type"] != "timer"
        && let Some(watch) = fact["watch"].as_str()
    {
        let seq: Option<i64> = db
            .prepare_cached(
                "SELECT seq FROM issue_delivery_entries
            WHERE kind='activity' AND source_key IN (json_array('watch',?1),json_array('timer',?1))",
            )?
            .query_row([watch], |r| r.get(0))
            .optional()?;
        if let Some(seq) = seq {
            fact["watch_anchor"] = format!("delivery-{seq}").into();
        }
    }
    if let Some(input) = fact["input"].as_str() {
        let anchor:Option<String>=db.prepare_cached("SELECT coalesce(
            (SELECT 'approval-'||input_id FROM proposal_decisions WHERE input_id=x.input_id),
            p.payload->'message'->>'id',x.attention_source_message,'delivery-'||x.entry_seq)
            FROM issue_delivery_inputs x JOIN issue_inputs p ON p.id=x.input_id WHERE x.input_id=?1")?
            .query_row([input],|r|r.get(0)).optional()?;
        fact["original_anchor"] = anchor.into();
    }
    fact["source"] = source.into();
    fact["server_clock"] = server_clock.into();
    let kind = match fact["type"].as_str() {
        Some("comment") => {
            let stored: String = db
                .prepare_cached(
                    "SELECT fact FROM codebase_comment_facts WHERE url=?1 AND comment_key=?2",
                )?
                .query_row(
                    params![fact["url"].as_str(), fact["comment_key"].as_str()],
                    |r| r.get(0),
                )?;
            fact["comment"] = serde_json::from_str(&stored)?;
            "codebase_review_comment"
        }
        Some("external") => {
            fact["fact_id"] = fact["fact"].take();
            fact["error"] = fact["reason"].take();
            fact["fact"] = serde_json::json!({"url":fact["url"],"event":fact["event"],"state":fact["state"],
                "head_sha":fact["sha"],"check":fact["check"],"run_id":fact["build"],"cq_node":fact["cq_node"]});
            "external_fact"
        }
        Some("rename") => {
            let seq = fact["sequence"].as_i64().unwrap_or_default();
            fact["change"] = serde_json::to_value(super::issue_title::one(db, seq)?)?;
            "activity"
        }
        _ => "activity",
    };
    Ok(Some((
        protocol::IssueDeliveryOriginal {
            kind: kind.into(),
            source_issue,
            source_task: fact["task"].as_str().map(str::to_owned),
            source_run: fact["run"].as_str().map(str::to_owned),
            fact,
        },
        at,
    )))
}

impl super::Store {
    /// Exclusive upper cursor for the page ending at a bookmarked row.
    pub fn activity_anchor_cursor(&self, issue: &str, id: &str) -> Result<Option<i64>> {
        use rusqlite::{OptionalExtension, params};
        let db = &self.db;
        let entry: Option<i64> = if let Some(n) = id
            .strip_prefix("delivery-")
            .and_then(|n| n.parse::<i64>().ok())
        {
            db.query_row(
                "SELECT original FROM activity_delivery_keys WHERE delivery=?1",
                [n],
                |r| r.get(0),
            )
            .optional()?
        } else if let Some(input) = id.strip_prefix("approval-") {
            db.query_row(
                "SELECT entry_seq FROM issue_delivery_inputs WHERE input_id=?1",
                [input],
                |r| r.get(0),
            )
            .optional()?
        } else if let Some((actor, op)) = id
            .strip_prefix("title-change-")
            .and_then(|v| v.split_once(':'))
        {
            db.query_row("SELECT e.seq FROM issue_title_changes t JOIN issue_delivery_entries e
                ON e.kind='activity' AND e.source_key=json_array('rename',t.seq)
                WHERE t.operation_id=?1 AND (CASE WHEN t.agent_id IS NULL THEN 'user' ELSE 'owner' END)=?2",
                [op,actor],|r|r.get(0)).optional()?
        } else {
            db.query_row(
                "SELECT entry_seq FROM issue_delivery_messages WHERE message_id=?1",
                [id],
                |r| r.get(0),
            )
            .optional()?
        };
        let Some(entry) = entry else { return Ok(None) };
        let tree = super::issue_chat::TREE;
        Ok(db
            .prepare_cached(&format!(
                "{tree}, target AS (
            SELECT c.sort_ms,c.entry FROM activity_clock c WHERE entry=?2 AND EXISTS(
                SELECT 1 FROM tree JOIN activity_scope s ON s.issue_id=tree.id AND s.entry=c.entry)
        ), neighbors AS MATERIALIZED (
            SELECT (SELECT entry FROM activity_scope WHERE issue_id=tree.id
                AND (sort_ms,entry)>(target.sort_ms,target.entry)
                ORDER BY sort_ms,entry LIMIT 1) AS seq FROM tree CROSS JOIN target
        ) SELECT c.entry FROM neighbors JOIN activity_clock c ON c.entry=neighbors.seq
        ORDER BY c.sort_ms,c.entry LIMIT 1"
            ))?
            .query_row(params![issue, entry], |r| r.get(0))
            .optional()?)
    }
}
