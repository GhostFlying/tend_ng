use anyhow::Result;
use protocol::{
    IssueMessage, IssueMessageKind, IssueReceivedReviewComment, IssueReviewCommentReceipt,
};
use rusqlite::Connection;
use std::collections::{HashMap, HashSet};

pub(super) fn migrate(db: &Connection) -> Result<()> {
    for (table, column) in [
        ("codebase_comment_batches", "receipt_batch_key"),
        ("issue_inputs", "review_comment_batch_key"),
    ] {
        let present = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name=?2)",
            (table, column),
            |row| row.get::<_, bool>(0),
        )?;
        if !present {
            db.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} TEXT"))?;
        }
    }
    Ok(())
}

// Each legacy input keeps its own evidence before a later barrier can clear
// the old wake or stamp a shared flush on inputs that were already available.
const BATCH_KEY: &str = "coalesce(i.review_comment_batch_key, 'window:' || i.wake_at,
    'flush:' || (SELECT flush_id FROM issue_input_flushes WHERE input_id=i.id), 'input:' || i.id)";

pub(super) fn release_window(db: &Connection, task: &str) -> Result<()> {
    db.execute(
        &format!(
            "UPDATE issue_inputs AS i
             SET review_comment_batch_key = CASE WHEN i.payload->>'kind'='codebase_review_comment'
                 THEN {BATCH_KEY}
                 ELSE i.review_comment_batch_key END,
                 wake_at = NULL
             WHERE i.task_id=?1 AND i.run_id IS NULL AND (i.wake_at IS NOT NULL OR
                 (i.review_comment_batch_key IS NULL AND i.payload->>'kind'='codebase_review_comment'))"
        ),
        [task],
    )?;
    Ok(())
}

pub(super) fn enrich_page(db: &Connection, page: &mut [(i64, IssueMessage)]) -> Result<()> {
    let runs: HashMap<_, _> = page
        .iter()
        .enumerate()
        .filter(|(_, (_, message))| message.kind == IssueMessageKind::Run)
        .map(|(index, (_, message))| (message.id.clone(), index))
        .collect();
    if runs.is_empty() {
        return Ok(());
    }

    // The page and the Run receipt bound the work. Lookup each consumed input by
    // primary key, including on historical pages. Never read the polling history.
    let mut query = db.prepare_cached(&format!(
        "SELECT r.id, t.issue_id, i.id, {BATCH_KEY},
                i.payload->'comment'->>'number', i.payload->'comment'->>'url',
                i.payload->'comment'->>'body',
                nullif(i.payload->'comment'->>'username', ''),
                nullif(i.payload->'comment'->>'display_name', ''),
                nullif(i.payload->'comment'->>'created_at', ''),
                nullif(i.payload->'comment'->>'comment_url', '')
         FROM json_each(?1) page
         CROSS JOIN task_runs r ON r.id=page.value
         CROSS JOIN tasks t ON t.id=r.task_id
         CROSS JOIN json_each(r.observation, '$.input_ids') consumed
         CROSS JOIN issue_inputs i ON i.id=consumed.value
         WHERE i.run_id=r.id AND i.task_id=r.task_id
           AND r.observation->>'turn_id' IS NOT NULL
           AND i.payload->>'child_issue_id'=t.issue_id
           AND i.payload->>'kind'='codebase_review_comment'
           AND i.payload->>'mode'='required'
         ORDER BY page.key, consumed.key"
    ))?;
    let mut rows = query.query([serde_json::to_string(&runs.keys().collect::<Vec<_>>())?])?;
    let mut batches = HashMap::new();
    let mut seen = HashSet::new();
    while let Some(row) = rows.next()? {
        let run: String = row.get(0)?;
        let issue: String = row.get(1)?;
        let anchor = &mut page[runs[&run]].1;
        if anchor.issue_id != issue {
            continue;
        }
        let input_id: String = row.get(2)?;
        if !seen.insert(input_id.clone()) {
            continue;
        }
        let batch: String = row.get(3)?;
        let mr_number = row.get(4)?;
        let mr_url: String = row.get(5)?;
        let receipts = &mut anchor.review_comment_receipts;
        let index = *batches
            .entry((run, batch, mr_url.clone()))
            .or_insert_with(|| {
                let index = receipts.len();
                receipts.push(IssueReviewCommentReceipt {
                    mr_number,
                    mr_url,
                    comments: Vec::new(),
                });
                index
            });
        receipts[index].comments.push(IssueReceivedReviewComment {
            input_id,
            body: row.get(6)?,
            username: row.get(7)?,
            display_name: row.get(8)?,
            created_at: row.get(9)?,
            comment_url: row.get(10)?,
        });
    }
    Ok(())
}
