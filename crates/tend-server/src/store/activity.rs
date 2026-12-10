//! Project durable changes in the same transaction as their source.
use anyhow::Result;
use rusqlite::Connection;

pub(super) fn migrate_dialogue(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    // Replace the v102 trigger before extending its target table.
    tx.execute_batch("DROP TRIGGER activity_cover_lifetime;")?;
    tx.execute_batch(include_str!("activity/snapshot_cover.sql"))?;
    tx.execute_batch(include_str!("activity/dialogue.sql"))?;
    Ok(())
}

pub(super) fn initialize(db: &Connection) -> Result<()> {
    db.execute_batch(include_str!("activity/intake.sql"))?;
    db.execute_batch(include_str!("activity/track.sql"))?;
    install_sources(db, include_str!("activity/sources.sql"))?;
    let enqueue = include_str!("activity/enqueued.sql").replace("$row", "s.seq=NEW.seq");
    db.execute_batch(&format!("CREATE TEMP TRIGGER activity_message_enqueued AFTER INSERT ON main.issue_delivery_inputs BEGIN INSERT INTO activity_intake {enqueue} END;"))?;
    Ok(())
}

pub(super) fn initialize_preparation(db: &Connection) -> Result<()> {
    install_sources(db, include_str!("activity/preparation.sql"))
}

pub(super) fn initialize_user_close(db: &Connection) -> Result<()> {
    install_sources(db, include_str!("activity/user_close.sql"))
}

fn install_sources(db: &Connection, sources: &str) -> Result<()> {
    for source in sources.split("-- source ").skip(1) {
        let (header, query) = source.trim().split_once('\n').unwrap();
        let mut fields = header.split_whitespace();
        let table = fields.next().unwrap();
        let name = fields.next().unwrap();
        let update = fields.next();
        let insert = format!("INSERT INTO activity_intake {query}");
        // Only fixed, compiled-in SQL participates. 's' is the source row;
        // bounded rowid lookup also works for composite business identities.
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
    Ok(())
}

pub(super) fn entry_query(delta: bool) -> String {
    position_query(delta, false, false)
}

pub(super) fn dialogue_query() -> String {
    position_query(false, true, false)
}

pub(super) fn gap_query() -> String {
    position_query(false, false, true)
}

const SNAPSHOT_BLOCKS: &str = "path(level,node) AS (
    SELECT 0,?4 WHERE ?4>0 UNION ALL SELECT level+1,node>>1 FROM path WHERE node>1
), blocks(level,block) AS (
    SELECT level,node FROM path UNION ALL SELECT level,0 FROM path
)";

fn position_query(delta: bool, dialogue: bool, bounded: bool) -> String {
    let tree = super::issue_chat::TREE;
    // Each matching snapshot block supplies at most one page per subtree member.
    // History positions survive moves; published positive cursors from v97 still resolve.
    let candidates = if delta {
        "WITH touched(entry) AS MATERIALIZED (
            SELECT DISTINCT k.value FROM tree CROSS JOIN json_each((
                SELECT json_group_array(entry) FROM activity_positions
                WHERE issue=tree.id AND version>?2 AND version<=?4)) k
        ) SELECT p.version,0 AS dialogue FROM touched CROSS JOIN tree CROSS JOIN activity_positions p
          WHERE p.version=(SELECT version FROM activity_positions
            WHERE issue=tree.id AND entry=touched.entry AND version<=?4 ORDER BY version DESC LIMIT 1)
          AND p.visible"
        .to_owned()
    } else {
        let filter = if dialogue { "AND dialogue" } else { "" };
        let (floor_join, floor_bound) = if bounded {
            (
                "CROSS JOIN activity_positions floor ON floor.version=-?5",
                "AND (pinned,at_ms,received,entry)>(floor.pinned,floor.at_ms,floor.received,floor.entry)",
            )
        } else {
            ("", "")
        };
        // Restrict inside each index seek, not after taking a raw page.
        format!(
            "SELECT key.value->>0 AS version,key.value->>1 AS dialogue
            FROM tree CROSS JOIN boundary b CROSS JOIN blocks {floor_join} CROSS JOIN json_each((
            SELECT json_group_array(json_array(version,dialogue)) FROM (
                SELECT version,dialogue FROM activity_snapshot_blocks WHERE issue=tree.id
                AND level=blocks.level AND block=blocks.block {filter}
                AND (pinned,at_ms,received,entry)<(b.pin,b.ms,b.received,b.id) {floor_bound}
                ORDER BY pinned DESC,at_ms DESC,received DESC,entry DESC LIMIT ?3))) key"
        )
    };
    format!("{tree}, {SNAPSHOT_BLOCKS}, boundary(pin,ms,received,id) AS (
        SELECT pinned,at_ms,received,entry FROM activity_positions WHERE version=-?2
        UNION ALL SELECT 0,sort_ms,0,entry FROM activity_clock WHERE entry=?2
        UNION ALL SELECT 2,0,0,0 WHERE ?2=9223372036854775807
    ), candidates AS MATERIALIZED ({candidates}), positions AS (
        SELECT p.entry,p.pinned,p.at_ms,p.received,p.run_clock,max(p.version) AS version,
               sum(k.dialogue)>0 AS dialogue FROM candidates k
        CROSS JOIN activity_positions p ON p.version=k.version GROUP BY p.entry
    )
    SELECT e.seq,e.kind,e.source_key,e.recorded_ms,
        EXISTS(SELECT 1 FROM issue_delivery_reviews r WHERE r.entry_seq=e.seq),
        p.at_ms,coalesce(d.seq,e.seq),-p.version,p.run_clock,p.dialogue
    FROM positions p JOIN issue_delivery_entries e ON e.seq=p.entry
    LEFT JOIN issue_delivery_entries d ON e.kind='activity_input' AND d.kind='input' AND d.source_key=e.source_key
    ORDER BY p.pinned DESC,p.at_ms DESC,p.received DESC,e.seq DESC LIMIT ?3")
}

pub(super) fn changes(
    db: &Connection,
    issue: &str,
    since: i64,
    limit: usize,
) -> Result<(i64, Vec<i64>, bool)> {
    let tree = super::issue_chat::TREE;
    let mut statement=db.prepare_cached(&format!("{tree} SELECT p.version,p.entry FROM tree
        CROSS JOIN json_each((SELECT json_group_array(version) FROM (
            SELECT version FROM activity_positions WHERE issue=tree.id AND version>?2 ORDER BY version LIMIT ?3))) k
        CROSS JOIN activity_positions p ON p.version=k.value ORDER BY p.version LIMIT ?3"))?;
    let mut rows = statement
        .query_map(rusqlite::params![issue, since, limit + 1], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let more = rows.len() > limit;
    rows.truncate(limit);
    let version = if more {
        rows.last().unwrap().0
    } else {
        db.query_row(
            "SELECT coalesce(max(version),0) FROM activity_positions",
            [],
            |r| r.get(0),
        )?
    };
    // Several versions or subtree scopes may concern the same entry in this batch.
    let mut entries: Vec<_> = rows.into_iter().map(|r| r.1).collect();
    entries.sort_unstable();
    entries.dedup();
    Ok((version, entries, more))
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
        if let Some((anchor,source,has_message))=db.prepare_cached("SELECT coalesce(
            (SELECT 'approval-'||input_id FROM proposal_decisions WHERE input_id=x.input_id),
            m.id,'delivery-'||x.entry_seq),coalesce(m.issue_id,x.original_issue),m.id IS NOT NULL
            FROM issue_delivery_inputs x JOIN issue_inputs p ON p.id=x.input_id
            LEFT JOIN issue_messages m ON m.id=coalesce(p.payload->'message'->>'id',x.attention_source_message)
            WHERE x.input_id=?1")?
            .query_row([input],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,bool>(2)?))).optional()? {
            fact["original_anchor"] = anchor.into();
            fact["original_issue"] = source.into();
            fact["original_message"] = has_message.into();
        }
    }
    if fact["type"] == "group_delivery"
        && matches!(fact["action"].as_str(), Some("message" | "message_post"))
        && let Some(original) = fact["record"].as_str()
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM issue_messages WHERE issue_id=?1 AND id=?2)",
            params![source_issue.id, original],
            |r| r.get::<_, bool>(0),
        )?
    {
        fact["original_anchor"] = original.to_owned().into();
        fact["original_message"] = true.into();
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
            fact["fact"] = if fact["event"] == "review" {
                let stored: String = db
                    .prepare_cached("SELECT fact FROM external_facts WHERE id=?1")?
                    .query_row([fact["fact_id"].as_str()], |r| r.get(0))?;
                serde_json::from_str(&stored)?
            } else {
                serde_json::json!({"url":fact["url"],"event":fact["event"],"state":fact["state"],
                    "head_sha":fact["sha"],"check":fact["check"],"run_id":fact["build"],"cq_node":fact["cq_node"]})
            };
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
    pub fn activity_anchor_cursor(
        &self,
        issue: &str,
        id: &str,
        snapshot: Option<i64>,
    ) -> Result<Option<i64>> {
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
        let Some(snapshot) = snapshot else {
            return Ok(db
            .prepare_cached(&format!(
                "{tree}, target AS (
            SELECT p.pinned,p.at_ms,p.received,p.entry FROM tree JOIN activity_positions p ON p.issue=tree.id
            WHERE p.entry=?2 AND p.until_version IS NULL AND p.visible LIMIT 1
        ), neighbors AS MATERIALIZED (
            SELECT (SELECT version FROM activity_positions WHERE issue=tree.id AND until_version IS NULL AND visible
                AND (pinned,at_ms,received,entry)>(target.pinned,target.at_ms,target.received,target.entry)
                ORDER BY pinned,at_ms,received,entry LIMIT 1) AS version FROM tree CROSS JOIN target
        ) SELECT -p.version FROM neighbors JOIN activity_positions p USING(version)
        ORDER BY p.pinned,p.at_ms,p.received,p.entry LIMIT 1"
            ))?
            .query_row(params![issue, entry], |r| r.get(0))
            .optional()?);
        };
        // Seek the next row within the selected historical snapshot. Both
        // bookmarked Runs and their neighbors can move after that snapshot.
        Ok(db.prepare_cached(&format!("{tree}, {SNAPSHOT_BLOCKS}, target AS (
            SELECT p.pinned,p.at_ms,p.received,p.entry FROM tree
            CROSS JOIN activity_positions p ON p.version=(
                SELECT version FROM activity_positions
                WHERE issue=tree.id AND entry=?2 AND version<=?4 ORDER BY version DESC LIMIT 1)
            WHERE p.visible ORDER BY p.version DESC LIMIT 1
        ), neighbors AS MATERIALIZED (
            SELECT (SELECT version FROM activity_snapshot_blocks
                WHERE issue=tree.id AND level=blocks.level AND block=blocks.block
                AND (pinned,at_ms,received,entry)>(target.pinned,target.at_ms,target.received,target.entry)
                ORDER BY pinned,at_ms,received,entry LIMIT 1) AS version
            FROM tree CROSS JOIN target CROSS JOIN blocks
        ) SELECT -p.version FROM neighbors JOIN activity_positions p USING(version)
        ORDER BY p.pinned,p.at_ms,p.received,p.entry LIMIT 1"))?
            .query_row(params![issue, entry, rusqlite::types::Null, snapshot], |r| r.get(0))
            .optional()?)
    }
}
