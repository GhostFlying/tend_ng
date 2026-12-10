use anyhow::Result;
use protocol::{
    IssueActivityGap, IssueActivityPrompt, IssueDeliveryEntry, IssueDeliveryEvidence,
    IssueDeliveryEvidencePage, IssueDeliveryEvidenceState as State, IssueDeliveryIssue,
    IssueDeliveryOriginal,
};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::{Value, json};
use std::collections::HashMap;

const TREE: &str = super::issue_chat::TREE;
const PREVIEW: usize = 3;
const DETAILS: usize = 30;
const MAX_BRIDGE: usize = 150;
const ANCHOR_CONTEXT: usize = 3;

pub(super) fn initialize(db: &Connection) -> Result<()> {
    db.execute_batch(include_str!("issue_deliveries/keys.sql"))?;
    db.execute_batch(include_str!("issue_deliveries/track.sql"))?;
    Ok(())
}

// The external matcher is still free to reroute to Router. Only after an
// Issue input exists can its actual release cohort be attached.
pub(super) fn record_external_window(
    db: &Connection,
    input: &str,
    cohort: &str,
    due_at: i64,
) -> Result<()> {
    db.execute(
        "UPDATE issue_delivery_inputs SET batch_key=?2,due_ms=?3
         WHERE input_id=?1 AND batch_key IS NULL",
        params![input, cohort, due_at.saturating_mul(1000)],
    )?;
    Ok(())
}

// The provider message was already stored as an ordinary timeline original.
// Keep its explicit application to the decision, without a second copy of text.
pub(super) fn attach_feishu_decision(db: &Connection, input: &str, source: &str) -> Result<()> {
    let Some((seq, old, new, from, to)) = db
        .query_row(
            "SELECT x.seq,x.entry_seq,m.entry_seq,x.source_issue,x.target_issue
         FROM issue_delivery_inputs x CROSS JOIN issue_delivery_messages m
         ON m.message_id=?2 WHERE x.input_id=?1 AND x.entry_seq!=m.entry_seq",
            [input, source],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            },
        )
        .optional()?
    else {
        return Ok(());
    };
    db.execute(
        "DELETE FROM issue_delivery_input_scope WHERE entry_seq=?1 AND input_seq=?2 AND issue_id IN (?3,?4)",
        params![old, seq, from, to],
    )?;
    db.execute(
        "UPDATE issue_delivery_inputs SET entry_seq=?2,attention_source_message=?3 WHERE seq=?1",
        params![seq, new, source],
    )?;
    for issue in [from, to] {
        db.execute(
            "INSERT OR IGNORE INTO issue_delivery_input_scope VALUES (?1,?2,?3)",
            params![issue, new, seq],
        )?;
        db.execute(
            "INSERT OR IGNORE INTO issue_delivery_scope VALUES (?1,?2)",
            params![issue, new],
        )?;
    }
    // This was a dedicated Attention answer row. Keep its ID reserved so the
    // immutable sequence can never be reused, but stop including it in pages.
    db.execute("DELETE FROM issue_delivery_scope WHERE entry_seq=?1", [old])?;
    Ok(())
}

fn entry_query() -> String {
    // A union of per-Issue top N sets contains the tree's top N distinct
    // entries. Bound the reads by the tree and page size, not old history.
    format!(
        "{TREE}, candidates AS (
             SELECT DISTINCT local.value AS seq FROM tree
             CROSS JOIN json_each((SELECT json_group_array(seq) FROM (
                 SELECT entry_seq AS seq FROM issue_delivery_scope s
                 WHERE s.issue_id=tree.id AND s.entry_seq < ?2
                 ORDER BY s.entry_seq DESC LIMIT ?3
             ))) local
             ORDER BY seq DESC LIMIT ?3
         )
         SELECT e.seq,e.kind,e.source_key,e.recorded_ms,
                EXISTS(SELECT 1 FROM issue_delivery_reviews v WHERE v.entry_seq=e.seq),NULL,e.seq,e.seq,NULL,0
         FROM candidates c CROSS JOIN issue_delivery_entries e ON e.seq=c.seq
         ORDER BY c.seq DESC"
    )
}

struct PageKey {
    cursor: i64,
    run_clock: Option<String>,
    entry: i64,
    kind: String,
    source_key: String,
    recorded_ms: Option<i64>,
    review: bool,
    sort_ms: Option<i64>,
    delivery: i64,
    dialogue: bool,
}

pub(super) fn page(
    db: &Connection,
    issue: &str,
    before: i64,
    limit: usize,
) -> Result<(Vec<IssueDeliveryEntry>, Option<i64>)> {
    let (entries, next, _) = read_page(db, issue, before, limit, None, false, false, None)?;
    Ok((entries, next))
}

fn page_keys(
    db: &Connection,
    query: &str,
    issue: &str,
    before: i64,
    limit: usize,
    version: Option<i64>,
    after: Option<i64>,
) -> Result<Vec<PageKey>> {
    let mut args = vec![
        rusqlite::types::Value::from(issue.to_owned()),
        before.into(),
        (limit as i64).into(),
    ];
    if let Some(version) = version {
        args.push(version.into());
    }
    if let Some(after) = after {
        args.push(after.into());
    }
    Ok(db
        .prepare_cached(query)?
        .query_map(rusqlite::params_from_iter(args), |r| {
            Ok(PageKey {
                entry: r.get(0)?,
                kind: r.get(1)?,
                source_key: r.get(2)?,
                recorded_ms: r.get(3)?,
                review: r.get(4)?,
                sort_ms: r.get(5)?,
                delivery: r.get(6)?,
                cursor: r.get(7)?,
                run_clock: r.get(8)?,
                dialogue: r.get(9)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

fn truncate_page(entries: &mut Vec<PageKey>, limit: usize) -> Option<i64> {
    if entries.len() > limit {
        entries.pop();
        entries.last().map(|entry| entry.cursor)
    } else {
        None
    }
}

pub(super) fn read_page(
    db: &Connection,
    issue: &str,
    before: i64,
    limit: usize,
    version: Option<i64>,
    delta: bool,
    dialogue: bool,
    after: Option<i64>,
) -> Result<(
    Vec<IssueDeliveryEntry>,
    Option<i64>,
    Option<IssueActivityGap>,
)> {
    let activity = version.is_some();
    let query = if after.is_some() {
        super::activity::gap_query()
    } else if activity {
        super::activity::entry_query(delta)
    } else {
        entry_query()
    };
    let mut entries = page_keys(db, &query, issue, before, limit + 1, version, after)?;
    let mut next_before = truncate_page(&mut entries, limit);
    let mut gap_before = None;
    let latest_count = entries.len();
    if dialogue
        && !delta
        && before == i64::MAX
        && !entries.iter().any(|key| key.dialogue)
        && let Some(tail) = next_before
        && let Some(anchor) = page_keys(
            db,
            &super::activity::dialogue_query(),
            issue,
            tail,
            1,
            version,
            None,
        )?
        .pop()
    {
        let mut bridge = page_keys(db, &query, issue, tail, MAX_BRIDGE + 1, version, None)?;
        let anchor_cursor =
            if let Some(offset) = bridge.iter().position(|key| key.entry == anchor.entry) {
                let cursor = bridge[offset].cursor;
                bridge.truncate(offset + 1);
                entries.extend(bridge);
                cursor
            } else {
                gap_before = Some(tail);
                let cursor = anchor.cursor;
                entries.push(anchor);
                cursor
            };
        let mut context = page_keys(
            db,
            &query,
            issue,
            anchor_cursor,
            ANCHOR_CONTEXT + 1,
            version,
            None,
        )?;
        next_before = truncate_page(&mut context, ANCHOR_CONTEXT);
        entries.extend(context);
    }
    let now = super::coordination::input_cutoff(db)?;
    let selected = serde_json::to_string(&entries.iter().map(|e| e.delivery).collect::<Vec<_>>())?;
    let mut message_index = messages(db, issue, &selected)?;
    let mut previews = previews(db, issue, &selected, now)?;
    let mut result = Vec::with_capacity(entries.len());
    let mut older_count = 0;
    for (
        index,
        PageKey {
            entry: original_seq,
            cursor,
            run_clock,
            kind,
            source_key: key,
            mut recorded_ms,
            review,
            sort_ms,
            delivery: seq,
            dialogue: _,
        },
    ) in entries.into_iter().enumerate().rev()
    {
        let mut message_ids = message_index.remove(&seq).unwrap_or_default().into_iter();
        let (message_id, message_in_scope) = match message_ids.next() {
            Some(message) => (Some(message.id), message.in_scope),
            None => (None, true),
        };
        let aliases = message_ids.map(|m| m.id).collect();
        let mut receipt_rows = previews.remove(&seq).unwrap_or_default();
        let next_after = if receipt_rows.len() > PREVIEW {
            receipt_rows.pop();
            receipt_rows.last().map(|(seq, _)| *seq)
        } else {
            None
        };
        let mut receipts = IssueDeliveryEvidencePage {
            receipts: receipt_rows
                .into_iter()
                .map(|(_, receipt)| receipt)
                .collect(),
            next_after,
        };
        if kind == "steer" {
            receipts.receipts.insert(0, steer(db, seq, &key)?);
        } else if review && let Some(receipt) = initial_review(db, seq)? {
            receipts.receipts.insert(0, receipt);
        }
        let mut event = if activity && review && message_id.is_some() {
            super::activity::original(db, issue, original_seq)?.map(|(event, _)| event)
        } else {
            None
        };
        let approval = if let Some(answer) = receipts
            .receipts
            .iter()
            .find(|r| r.kind == "attention_answered")
        {
            super::proposals::issue_event_for_input(db, &answer.id)?
        } else {
            None
        };
        if message_id.is_none() {
            let scoped = if activity {
                super::activity::original(db, issue, original_seq)?
            } else {
                None
            };
            let has_richer_delivery = receipts.receipts.first().is_some_and(|r| {
                matches!(
                    r.kind.as_str(),
                    "artifact_available"
                        | "attention_requested"
                        | "review_requested"
                        | "issue_closed"
                )
            });
            let original = if let Some((original, at)) = scoped.filter(|_| !has_richer_delivery) {
                recorded_ms = at;
                Some(original)
            } else if kind == "steer" {
                let text: String = db.query_row(
                    "SELECT action->>'text' FROM task_controls WHERE id=?1",
                    [&key],
                    |r| r.get(0),
                )?;
                Some(IssueDeliveryOriginal {
                    kind: "steer".into(),
                    source_issue: receipts.receipts[0].source_issue.clone(),
                    source_task: None,
                    source_run: None,
                    fact: json!({ "text": text }),
                })
            } else if let Some(first) = receipts.receipts.first() {
                let raw: String = db.query_row(
                    "SELECT payload FROM issue_inputs WHERE id=?1",
                    [&first.id],
                    |r| r.get(0),
                )?;
                let mut fact: Value = serde_json::from_str(&raw)?;
                let cause = fact["kind"].as_str().unwrap_or_default().to_owned();
                if activity && let Some(review) = fact["review"].as_object_mut() {
                    review.remove("author_workspace");
                }
                if activity
                    && (cause == "task_stopped"
                        || (cause == "review_finished" && fact["result"].is_null()))
                {
                    // A child's old failure summary could contain native stderr.
                    fact["summary"] = json!("Runner 已记录停止结果");
                }
                if cause == "attention_answered" {
                    // Read-only attribution and original user words use the same
                    // verified source projection as the Runner input.
                    let mut input = serde_json::from_value(fact)?;
                    super::attention::project_owner_answer(db, &mut input)?;
                    fact = serde_json::to_value(input)?;
                }
                if cause == "artifact_available"
                    && let Some(id) = fact["artifact"]["id"].as_str()
                {
                    let available = db
                        .query_row("SELECT available FROM artifacts WHERE id=?1", [id], |r| {
                            r.get::<_, bool>(0)
                        })
                        .optional()?
                        .unwrap_or_default();
                    fact["artifact"]["available"] = json!(available);
                }
                Some(IssueDeliveryOriginal {
                    kind: cause,
                    source_issue: first.source_issue.clone(),
                    source_task: first.source_task.clone(),
                    source_run: first.source_run.clone(),
                    fact,
                })
            } else {
                None
            };
            // A late explicit reply may hide its duplicated standalone native
            // message, while its already-issued cursor remains valid.
            if original.is_none() {
                continue;
            }
            event = original;
        }
        let prompt = if activity && approval.is_none() {
            event
                .as_ref()
                .map(|event| activity_prompt(db, event))
                .transpose()?
                .flatten()
        } else {
            None
        };
        if gap_before.is_some() && index >= latest_count {
            older_count += 1;
        }
        result.push(IssueDeliveryEntry {
            position_cursor: (activity && !delta).then_some(cursor),
            prompt,
            seq,
            run_clock: run_clock.map(|s| serde_json::from_str(&s)).transpose()?,
            activity_seq: (seq != original_seq).then_some(original_seq),
            sort_ms,
            recorded_ms,
            message_id,
            message_in_scope,
            aliases,
            approval,
            event,
            receipts,
        });
    }
    Ok((
        result,
        next_before,
        gap_before.map(|before| IssueActivityGap {
            older_count,
            before,
        }),
    ))
}

fn activity_prompt(
    db: &Connection,
    event: &IssueDeliveryOriginal,
) -> Result<Option<IssueActivityPrompt>> {
    // A forwarded question shares its originating activity row. Only the
    // original published question supplies an action, never a routing receipt.
    let id = match event.kind.as_str() {
        "activity" if event.fact["type"] == "attention" => event.fact["attention"].as_str(),
        "attention_requested" => event.fact["attention_id"].as_str(),
        _ => None,
    };
    let Some(id) = id else { return Ok(None) };
    Ok(db
        .prepare_cached(
            "SELECT a.id,q.id,coalesce(v.question,q.text),v.version
         FROM attentions a JOIN chat_messages q ON q.seq=a.question_seq
         LEFT JOIN proposal_versions v ON v.attention_id=a.id
         WHERE a.id=?1 AND a.answer_input_id IS NULL AND a.withdrawal_operation_id IS NULL AND a.cleared_by_message_id IS NULL AND a.closed_by_user_id IS NULL
         ORDER BY v.version DESC LIMIT 1",
        )?
        .query_row([id], |r| {
            Ok(IssueActivityPrompt {
                attention_id: r.get(0)?,
                question_id: r.get(1)?,
                question: r.get(2)?,
                proposal_version: r.get(3)?,
            })
        })
        .optional()?)
}

struct OriginalMessage {
    id: String,
    in_scope: bool,
}

fn messages(
    db: &Connection,
    issue: &str,
    selected: &str,
) -> Result<HashMap<i64, Vec<OriginalMessage>>> {
    // Fetch a small ordered prefix per Issue using its own index. Never sort
    // every alias of a high-fanout event. All other alias IDs are resolvable
    // by primary key in the scoped anchor endpoint.
    let mut statement = db.prepare_cached(&format!(
        "{TREE}, ids(entry) AS MATERIALIZED (SELECT value FROM json_each(?2)),
         local_messages AS (
            SELECT ids.entry,local.value AS msg_seq FROM ids CROSS JOIN tree
            CROSS JOIN json_each((SELECT json_group_array(message_seq) FROM (
                SELECT l.message_seq FROM issue_delivery_messages l
                WHERE l.issue_id=tree.id AND l.entry_seq=ids.entry
                  AND NOT EXISTS(SELECT 1 FROM issue_native_replies f
                      WHERE f.message_id=l.message_id AND f.explicit_message_id IS NOT NULL)
                ORDER BY l.message_seq LIMIT ?3
            ))) local
         ), candidates AS (
            SELECT entry,msg_seq,1 AS in_scope FROM local_messages
            UNION ALL
            SELECT ids.entry,l.message_seq,0 FROM ids
            JOIN issue_delivery_reviews v ON v.entry_seq=ids.entry
            JOIN issue_delivery_messages l ON l.message_id=v.request_id
            WHERE v.author_issue IN (SELECT id FROM tree) AND l.issue_id NOT IN (SELECT id FROM tree)
         ), ranked AS (
            SELECT entry,msg_seq,in_scope,row_number() OVER(PARTITION BY entry ORDER BY in_scope DESC,msg_seq) AS n
            FROM candidates
         )
         SELECT ranked.entry,m.id,ranked.in_scope FROM ranked
         CROSS JOIN issue_messages m ON m.seq=ranked.msg_seq
         WHERE ranked.n<=?3 ORDER BY ranked.entry,ranked.n"
    ))?;
    let mut rows = statement.query(params![issue, selected, PREVIEW + 1])?;
    let mut result = HashMap::<i64, Vec<OriginalMessage>>::new();
    while let Some(r) = rows.next()? {
        result.entry(r.get(0)?).or_default().push(OriginalMessage {
            id: r.get(1)?,
            in_scope: r.get(2)?,
        });
    }
    Ok(result)
}

fn read_issue(r: &Row<'_>, n: usize) -> rusqlite::Result<IssueDeliveryIssue> {
    Ok(IssueDeliveryIssue {
        id: r.get(n)?,
        number: r.get(n + 1)?,
        title: r.get(n + 2)?,
    })
}

// State is a read of the original input, never a state machine of its own.
// A prepare/start failure can bind an input ID with no confirmed native turn.
const RECEIPT_COLUMNS: &str = "
    p.id,coalesce(p.payload->'message'->>'id',x.attention_source_message),
    CASE WHEN s.receipt_id IS NOT NULL THEN 'steer' ELSE p.payload->>'mode' END,p.payload->>'watch_id',
    source.id,sn.number,source.title,p.payload->>'child_task_id',
    CASE WHEN p.payload->'message'->>'forwarded_from' IS NOT NULL THEN x.forward_run
        ELSE coalesce(p.payload->>'run_id',p.payload->'message'->>'run_id',op.operation->>'run_id') END,
    target.id,tn.number,target.title,p.task_id,x.enqueued_task,a.id,
    a.contract->'placement'->'agent'->>'id',p.run_id,x.enqueued_ms,
    coalesce(s.received_ms,native.at_ms,received.recorded_ms,rm.created_at*1000),coalesce(x.due_ms,p.message_due_at),x.batch_key IS NOT NULL,
    CASE WHEN s.receipt_id IS NOT NULL AND s.run_id=p.run_id THEN 'received'
         WHEN r.task_id=p.task_id AND r.observation->>'thread_id' IS NOT NULL
            AND r.observation->>'turn_id' IS NOT NULL AND EXISTS (
                SELECT 1 FROM json_each(r.observation,'$.input_ids') ids WHERE ids.value=p.id
         ) THEN 'received'
         WHEN p.run_id IS NOT NULL OR target.state='cancelled' THEN 'unconfirmed'
         WHEN p.wake_at > ?4 AND NOT EXISTS (
                SELECT 1 FROM issue_parks WHERE issue_id=target.id
         ) THEN 'delayed'
         WHEN t.status IN ('cancelled','completed','failed') THEN 'unconfirmed'
         ELSE 'queued' END,
    x.entry_seq,p.payload->>'kind',x.flush_id IS NOT NULL,
    coalesce((SELECT issue_id FROM issue_delivery_messages WHERE message_id=x.attention_source_message),x.original_issue),
    p.payload->'message'->>'forwarded_from' IS NULL OR x.forward_run IS NOT NULL";
const RECEIPT_JOINS: &str = "
    CROSS JOIN issue_inputs p ON p.id=x.input_id
    LEFT JOIN issue_input_steers s ON s.input_id=p.id
    CROSS JOIN tasks t ON t.id=p.task_id
    CROSS JOIN issues target ON target.id=t.issue_id
    CROSS JOIN issue_short_numbers tn ON tn.issue_id=target.id
    CROSS JOIN issues source ON source.id=x.source_issue
    CROSS JOIN issue_short_numbers sn ON sn.issue_id=source.id
    LEFT JOIN task_runs r ON r.id=p.run_id AND r.task_id=p.task_id
    LEFT JOIN issue_delivery_entries receipt_entry ON receipt_entry.kind='activity'
        AND receipt_entry.source_key=json_array('received',p.id,p.run_id)
    LEFT JOIN activity_originals native ON native.entry=receipt_entry.seq AND native.issue_id=t.issue_id
    LEFT JOIN issue_messages rm ON rm.id=r.id AND rm.run_id=r.id AND rm.kind='run'
    LEFT JOIN issue_delivery_messages r_index ON r_index.message_id=rm.id
    LEFT JOIN issue_delivery_entries received ON received.seq=r_index.entry_seq
    LEFT JOIN runner_assignments a ON a.id=coalesce(r.assignment_id,
        CASE WHEN t.id=x.enqueued_task AND t.current_assignment=x.enqueued_assignment THEN x.enqueued_assignment END)
    LEFT JOIN runner_operations op ON op.id=CASE p.payload->>'kind'
        WHEN 'child_report' THEN p.id
        WHEN 'review_requested' THEN p.id
        WHEN 'review_finished' THEN p.payload->>'source_id'
        WHEN 'attention_requested' THEN p.id
        WHEN 'attention_answered' THEN p.id
        WHEN 'issue_closed' THEN p.id
        ELSE p.payload->'message'->>'id' END";
const SCOPED_INPUT: &str = "(x.source_issue IN (SELECT id FROM tree)
    OR x.target_issue IN (SELECT id FROM tree) OR x.original_issue IN (SELECT id FROM tree))";

type ReceiptRows = Vec<(i64, IssueDeliveryEvidence)>;

fn previews(
    db: &Connection,
    issue: &str,
    selected: &str,
    now: i64,
) -> Result<HashMap<i64, ReceiptRows>> {
    // Only a handful of evidence rows per entry and Issue are read. Rank the
    // resulting bounded union rather than windowing over the delivery history.
    let mut stmt = db.prepare_cached(&format!(
        "{TREE}, entries AS MATERIALIZED (SELECT value AS entry FROM json_each(?2)),
         local_top AS (
            SELECT DISTINCT e.entry,local.value AS seq FROM entries e CROSS JOIN tree
            CROSS JOIN json_each((SELECT json_group_array(seq) FROM (
                SELECT input_seq AS seq FROM issue_delivery_input_scope s
                WHERE s.issue_id=tree.id AND s.entry_seq=e.entry
                ORDER BY s.input_seq LIMIT ?5
            ))) local
         ), ranked AS (
            SELECT entry,seq,row_number() OVER (PARTITION BY entry ORDER BY seq) AS n FROM local_top
         )
         SELECT x.seq,{RECEIPT_COLUMNS} FROM ranked
         CROSS JOIN issue_delivery_inputs x ON x.seq=ranked.seq
         {RECEIPT_JOINS} WHERE ranked.n<=?5 ORDER BY ranked.entry,x.seq"
    ))?;
    let mut rows = stmt.query(params![issue, selected, 0, now, PREVIEW + 1])?;
    let mut result = HashMap::<i64, ReceiptRows>::new();
    while let Some(r) = rows.next()? {
        let item = read_receipt(r)?;
        result
            .entry(item.entry_seq)
            .or_default()
            .push((r.get(0)?, item));
    }
    Ok(result)
}

fn evidence(
    db: &Connection,
    issue: &str,
    entry: i64,
    after: i64,
    limit: usize,
    now: i64,
) -> Result<IssueDeliveryEvidencePage> {
    let sql = format!(
        "{TREE}, candidates AS (
            SELECT DISTINCT local.value AS seq FROM tree
            CROSS JOIN json_each((SELECT json_group_array(seq) FROM (
                SELECT input_seq AS seq FROM issue_delivery_input_scope s
                WHERE s.issue_id=tree.id AND s.entry_seq=?2 AND s.input_seq>?3
                ORDER BY s.input_seq LIMIT ?5
            ))) local
            ORDER BY seq LIMIT ?5
         )
         SELECT x.seq,{RECEIPT_COLUMNS} FROM candidates
         CROSS JOIN issue_delivery_inputs x ON x.seq=candidates.seq
         {RECEIPT_JOINS} ORDER BY x.seq"
    );
    read_receipts(db, &sql, issue, entry, after, now, limit)
}

fn read_receipts(
    db: &Connection,
    sql: &str,
    issue: &str,
    key: impl rusqlite::ToSql,
    after: i64,
    now: i64,
    limit: usize,
) -> Result<IssueDeliveryEvidencePage> {
    let mut rows = db
        .prepare_cached(sql)?
        .query_map(params![issue, key, after, now, limit + 1], |r| {
            Ok((r.get::<_, i64>(0)?, read_receipt(r)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let next_after = if rows.len() > limit {
        rows.pop();
        rows.last().map(|(seq, _)| *seq)
    } else {
        None
    };
    Ok(IssueDeliveryEvidencePage {
        receipts: rows.into_iter().map(|(_, receipt)| receipt).collect(),
        next_after,
    })
}

fn read_receipt(r: &Row<'_>) -> rusqlite::Result<IssueDeliveryEvidence> {
    let state = match r.get_ref(22)?.as_str()? {
        "received" => State::Received,
        "unconfirmed" => State::Unconfirmed,
        "delayed" => State::Delayed,
        _ => State::Queued,
    };
    Ok(IssueDeliveryEvidence {
        id: r.get(1)?,
        entry_seq: r.get(23)?,
        kind: r.get(24)?,
        flush: r.get(25)?,
        original_issue_id: r.get(26)?,
        source_verified: r.get(27)?,
        message_id: r.get(2)?,
        mode: r.get(3)?,
        watch_id: r.get(4)?,
        source_issue: read_issue(r, 5)?,
        source_task: r.get(8)?,
        source_run: r.get(9)?,
        target_issue: read_issue(r, 10)?,
        task_id: r.get(13)?,
        enqueued_task: r.get(14)?,
        assignment_id: r.get(15)?,
        agent_name: r.get(16)?,
        run_id: r.get(17)?,
        enqueued_ms: r.get(18)?,
        received_ms: if matches!(state, State::Received) {
            r.get(19)?
        } else {
            None
        },
        due_ms: r.get(20)?,
        batch: r.get(21)?,
        state,
    })
}

fn steer(db: &Connection, seq: i64, id: &str) -> Result<IssueDeliveryEvidence> {
    Ok(db.query_row(
        "SELECT i.id,n.number,i.title,c.task_id,c.assignment_id,c.run_id,
                a.contract->'placement'->'agent'->>'id',c.state,e.recorded_ms
         FROM task_controls c JOIN tasks t ON t.id=c.task_id JOIN issues i ON i.id=t.issue_id
         JOIN issue_short_numbers n ON n.issue_id=i.id
         JOIN issue_delivery_entries e ON e.kind='steer' AND e.source_key=c.id
         LEFT JOIN runner_assignments a ON a.id=c.assignment_id
         WHERE c.id=?1",
        [id],
        |r| {
            let task: String = r.get(3)?;
            let state = match r.get_ref(7)?.as_str()? {
                "delivered" => State::Received,
                "undelivered" => State::Undelivered,
                "queued" => State::Requeued,
                "pending" => State::Queued,
                _ => State::Unconfirmed,
            };
            Ok(IssueDeliveryEvidence {
                id: id.into(),
                entry_seq: seq,
                kind: "steer".into(),
                message_id: None,
                mode: Some("steer".into()),
                watch_id: None,
                source_issue: read_issue(r, 0)?,
                source_verified: true,
                source_task: None,
                source_run: None,
                target_issue: read_issue(r, 0)?,
                task_id: task.clone(),
                enqueued_task: Some(task),
                assignment_id: r.get(4)?,
                run_id: r.get(5)?,
                agent_name: r.get(6)?,
                enqueued_ms: r.get(8)?,
                received_ms: None,
                due_ms: None,
                batch: false,
                flush: false,
                original_issue_id: r.get(0)?,
                state,
            })
        },
    )?)
}

fn initial_review(db: &Connection, seq: i64) -> Result<Option<IssueDeliveryEvidence>> {
    Ok(db
        .prepare_cached(
            "SELECT v.request_id, source.id,sn.number,source.title,v.author_task_id,
                    op.operation->>'run_id',target.id,tn.number,target.title,v.review_task_id,
                    a.id,a.contract->'placement'->'agent'->>'id',native.id,re.created_at*1000,
                    e.recorded_ms,t.status,r.id IS NOT NULL
             FROM issue_delivery_reviews x
             CROSS JOIN tend_reviews v ON v.request_id=x.request_id
             JOIN issues source ON source.id=v.author_issue_id
             JOIN issue_short_numbers sn ON sn.issue_id=source.id
             JOIN issues target ON target.id=v.review_issue_id
             JOIN issue_short_numbers tn ON tn.issue_id=target.id
             JOIN tasks t ON t.id=v.review_task_id
             JOIN runner_operations op ON op.id=v.request_id
             JOIN issue_delivery_entries e ON e.seq=x.entry_seq
             LEFT JOIN task_runs r ON r.id=(SELECT first.id FROM task_runs first
                 WHERE first.task_id=t.id ORDER BY first.rowid LIMIT 1)
             LEFT JOIN task_runs native ON native.id=r.id
                 AND r.observation->>'thread_id' IS NOT NULL AND r.observation->>'turn_id' IS NOT NULL
                 AND NOT EXISTS(SELECT 1 FROM json_each(r.observation,'$.input_ids') ids
                     JOIN issue_inputs p ON p.id=ids.value WHERE p.payload->>'kind'='review_requested')
             LEFT JOIN issue_messages re ON re.id=native.id AND re.run_id=native.id
             LEFT JOIN runner_assignments a ON a.id=coalesce(r.assignment_id,(
                 SELECT taken.id FROM runner_assignments taken
                 WHERE taken.task_id=t.id AND taken.state='accepted' ORDER BY taken.rowid LIMIT 1))
             WHERE x.entry_seq=?1",
        )?
        .query_row([seq], |r| {
            let id: String = r.get(0)?;
            let task: String = r.get(9)?;
            let native: Option<String> = r.get(12)?;
            let status: String = r.get(15)?;
            let state = if native.is_some() {
                State::Received
            } else if r.get::<_, bool>(16)? || matches!(status.as_str(), "cancelled" | "completed" | "failed") {
                State::Unconfirmed
            } else {
                State::Queued
            };
            Ok(IssueDeliveryEvidence {
                id: id.clone(),
                entry_seq: seq,
                kind: "review_requested".into(),
                message_id: Some(id),
                mode: Some("review_assignment".into()),
                watch_id: None,
                source_issue: read_issue(r, 1)?,
                source_verified: true,
                source_task: r.get(4)?,
                source_run: r.get(5)?,
                target_issue: read_issue(r, 6)?,
                task_id: task.clone(),
                enqueued_task: Some(task),
                assignment_id: r.get(10)?,
                agent_name: r.get(11)?,
                run_id: native,
                enqueued_ms: r.get(14)?,
                received_ms: r.get(13)?,
                due_ms: None,
                batch: false,
                flush: false,
                original_issue_id: r.get(6)?,
                state,
            })
        }).optional()?)
}

impl super::Store {
    pub fn issue_delivery_evidence(
        &self,
        issue: &str,
        entry: i64,
        after: i64,
    ) -> Result<Option<IssueDeliveryEvidencePage>> {
        let db = self.db.unchecked_transaction()?;
        let kind = db
            .query_row(
                &format!(
                    "{TREE} SELECT kind,source_key FROM issue_delivery_entries e WHERE e.seq=?2
                     AND EXISTS(SELECT 1 FROM tree CROSS JOIN issue_delivery_scope s
                         ON s.issue_id=tree.id AND s.entry_seq=e.seq)"
                ),
                params![issue, entry],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        let Some((kind, key)) = kind else {
            return Ok(None);
        };
        let now = super::coordination::input_cutoff(&db)?;
        let mut page = evidence(&db, issue, entry, after, DETAILS, now)?;
        if after == 0 {
            if kind == "steer" {
                page.receipts.insert(0, steer(&db, entry, &key)?);
            } else if let Some(receipt) = initial_review(&db, entry)? {
                page.receipts.insert(0, receipt);
            }
        }
        Ok(Some(page))
    }

    pub fn issue_delivery_anchor(&self, issue: &str, message: &str) -> Result<Option<String>> {
        let db = self.db.unchecked_transaction()?;
        let entry: Option<i64> = db
            .query_row(
                &format!(
                    "{TREE}
                SELECT l.entry_seq FROM issue_delivery_messages l WHERE l.message_id=?2
                AND (l.issue_id IN (SELECT id FROM tree)
                    OR EXISTS(SELECT 1 FROM issue_delivery_reviews v WHERE v.request_id=l.message_id
                              AND v.author_issue IN (SELECT id FROM tree)))"
                ),
                params![issue, message],
                |r| r.get(0),
            )
            .optional()?;
        let Some(entry) = entry else {
            return Ok(None);
        };
        if let Some(id) = db.query_row(
            "SELECT explicit_message_id FROM issue_native_replies WHERE message_id=?1 AND explicit_message_id IS NOT NULL",
            [message], |r|r.get::<_,String>(0),
        ).optional()? {
            return Ok(Some(id));
        }
        let mut rows = messages(&db, issue, &serde_json::to_string(&[entry])?)?;
        Ok(rows
            .remove(&entry)
            .and_then(|rows| rows.into_iter().next())
            .map(|m| m.id))
    }

    pub fn issue_delivery_batch(
        &self,
        issue: &str,
        input: &str,
        after: i64,
        flush: bool,
    ) -> Result<Option<IssueDeliveryEvidencePage>> {
        let db = self.db.unchecked_transaction()?;
        let seed = db.query_row(
            &format!("{TREE} SELECT x.seq FROM issue_delivery_inputs x
                 WHERE x.input_id=?2 AND {SCOPED_INPUT}
                 AND CASE WHEN ?3 THEN x.flush_id IS NOT NULL ELSE x.batch_key IS NOT NULL OR x.wake_ms IS NOT NULL END"),
            params![issue,input,flush], |r|r.get::<_,i64>(0),
        ).optional()?;
        let Some(seed) = seed else {
            return Ok(None);
        };
        let keys = db
            .prepare_cached(
                "SELECT cohort FROM issue_delivery_cohorts WHERE seq=?1
             AND (cohort->>0='flush')=?2",
            )?
            .query_map(params![seed, flush], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let now = super::coordination::input_cutoff(&db)?;
        let sql = cohort_query();
        Ok(Some(read_receipts(
            &db,
            &sql,
            issue,
            serde_json::to_string(&keys)?,
            after,
            now,
            DETAILS,
        )?))
    }
}

fn cohort_query() -> String {
    format!(
        "{TREE}, cohorts(key) AS (SELECT value FROM json_each(?2)),
        selected AS (
            SELECT DISTINCT local.value AS seq FROM tree CROSS JOIN cohorts
            CROSS JOIN json_each((SELECT json_group_array(seq) FROM (
                SELECT input_seq AS seq FROM issue_delivery_batch_scope s
                WHERE s.issue_id=tree.id AND s.cohort=cohorts.key AND s.input_seq>?3
                ORDER BY s.input_seq LIMIT ?5
            ))) local
            ORDER BY seq LIMIT ?5
        )
        SELECT x.seq,{RECEIPT_COLUMNS} FROM selected
        CROSS JOIN issue_delivery_inputs x ON x.seq=selected.seq
        {RECEIPT_JOINS} ORDER BY x.seq"
    )
}

#[cfg(test)]
mod tests;
