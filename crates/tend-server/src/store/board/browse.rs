use super::{CARD_FIELDS, CARD_JOINS, Store, attach_ci_waits, enrich_cards, order, read_card};
use anyhow::Result;
use protocol::{IssueBoard, IssueBoardCursor, parse_issue_number};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

const STAGES: [&str; 6] = [
    "backlog",
    "todo",
    "in_progress",
    "waiting",
    "done",
    "cancelled",
];

const REPOS: &str = "COALESCE(
    (SELECT t.repo_ids FROM tasks t WHERE t.issue_id = i.id ORDER BY t.rowid DESC LIMIT 1),
    (SELECT json_extract(d.request, '$.repo_ids') FROM issue_admissions d WHERE d.issue_id = i.id),
    '[]')";

// Use the same effective stage as the board projection, including a timed
// Waiting -> Todo transition that has not needed a subsequent business write.
// Open rows are materialized by migration and the board's write tracking.
// Only historical terminal rows can still have no projection.
const BASE_STAGE: &str = "COALESCE(i.board_stage, CASE i.state
    WHEN 'closed' THEN 'done' WHEN 'cancelled' THEN 'cancelled' END)";
const STAGE: &str = "CASE WHEN i.board_ready_at <= ?1 THEN 'todo' ELSE base_stage END";

// Walk up from live, published questions once per filtered query. A child's
// question applies to its ancestors, not to siblings. No traversal occurs
// when the filter is off. UNION also deduplicates shared ancestors.
const DECISIONS: &str = "WITH RECURSIVE decisions(id) AS (
    SELECT a.issue_id FROM attentions a
    WHERE ?3 AND a.question_seq IS NOT NULL AND a.answer_input_id IS NULL
      AND a.withdrawal_operation_id IS NULL AND a.cleared_by_message_id IS NULL AND a.closed_by_user_id IS NULL
    UNION
    SELECT i.parent_issue_id FROM decisions d JOIN issues i ON i.id = d.id
    WHERE i.parent_issue_id IS NOT NULL
)";
fn filters() -> String {
    format!(
        "(?2 IS NULL OR EXISTS (SELECT 1 FROM json_each({REPOS}) r WHERE r.value = ?2))
         AND (NOT ?3 OR (i.state != 'cancelled' AND i.id IN (SELECT id FROM decisions)))"
    )
}

#[derive(Default)]
struct Scope {
    repo: Option<String>,
    decision: bool,
    stage: Option<String>,
}

enum View {
    Repositories,
    Counts(Scope),
    Column {
        scope: Scope,
        limit: i64,
        before: Option<IssueBoardCursor>,
    },
    Search {
        scope: Scope,
        limit: i64,
        before: Option<i64>,
        query: String,
    },
}

impl View {
    fn parse(query: &str) -> Option<Self> {
        let mut pairs = std::collections::HashMap::new();
        for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
            if pairs.insert(key, value.into_owned()).is_some() {
                return None;
            }
        }
        let view = pairs.remove("view")?;
        let scope = Scope {
            repo: pairs.remove("repo").filter(|v| !v.is_empty()),
            decision: match pairs.remove("decision").as_deref() {
                None => false,
                Some("1") => true,
                _ => return None,
            },
            stage: match pairs.remove("stage") {
                None => None,
                Some(stage) if STAGES.contains(&stage.as_str()) => Some(stage),
                _ => return None,
            },
        };
        let parsed = match view.as_str() {
            "repositories" if scope.repo.is_none() && !scope.decision && scope.stage.is_none() => {
                Self::Repositories
            }
            "counts" => Self::Counts(scope),
            "column" | "search" => {
                let limit = match pairs.remove("limit").as_deref() {
                    None | Some("50") => 50,
                    Some("100") => 100,
                    Some("200") => 200,
                    Some("all") => -1,
                    _ => return None,
                };
                let before = pairs.remove("before");
                if limit == -1 && before.is_some() {
                    return None;
                }
                if view == "column" {
                    scope.stage.as_ref()?;
                    let before = match before {
                        Some(value) => Some(IssueBoardCursor::decode(&value)?),
                        None => None,
                    };
                    Self::Column {
                        scope,
                        limit,
                        before,
                    }
                } else {
                    let query = pairs.remove("q")?.trim().to_owned();
                    if query.is_empty() {
                        return None;
                    }
                    let before = match before {
                        Some(value) => Some(parse_issue_number(&value)?),
                        None => None,
                    };
                    Self::Search {
                        scope,
                        limit,
                        before,
                        query,
                    }
                }
            }
            _ => return None,
        };
        pairs.is_empty().then_some(parsed)
    }
}

impl Store {
    pub fn issue_board_view(&self, query: &str) -> Result<Option<Value>> {
        let Some(view) = View::parse(query) else {
            return Ok(None);
        };
        let tx = self.db.unchecked_transaction()?;
        let now = order::snapshot_time(&tx)?;
        let result = match view {
            View::Repositories => json!({ "repositories": repositories(&tx)? }),
            View::Counts(scope) => json!({ "counts": counts(&tx, &scope, now)? }),
            View::Column {
                scope,
                limit,
                before,
            } => serde_json::to_value(column(&tx, &scope, now, limit, before.as_ref())?)?,
            View::Search {
                scope,
                limit,
                before,
                query,
            } => search(&tx, &scope, now, limit, before, &query)?,
        };
        tx.commit()?;
        Ok(Some(result))
    }
}

fn repositories(db: &Connection) -> Result<Vec<String>> {
    Ok(db
        .prepare_cached(&format!(
            "SELECT DISTINCT r.value FROM issues i, json_each({REPOS}) r
         WHERE r.type = 'text' AND r.value != '' ORDER BY r.value"
        ))?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

fn counts(
    db: &Connection,
    scope: &Scope,
    now: i64,
) -> Result<std::collections::BTreeMap<String, u64>> {
    let mut result = STAGES
        .into_iter()
        .map(|stage| (stage.to_owned(), 0))
        .collect::<std::collections::BTreeMap<_, _>>();
    let mut stmt = db.prepare_cached(&format!(
        "{DECISIONS}, roots AS NOT MATERIALIZED (
            SELECT {BASE_STAGE} AS base_stage, i.board_ready_at FROM issues i
            WHERE i.parent_issue_id IS NULL AND {}
         ), stages AS NOT MATERIALIZED (SELECT {STAGE} AS stage FROM roots i)
         SELECT stage, count(*) FROM stages WHERE ?4 IS NULL OR stage = ?4 GROUP BY stage",
        filters()
    ))?;
    let rows = stmt.query_map(
        params![now, scope.repo, scope.decision, scope.stage],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?)),
    )?;
    for row in rows {
        let (stage, count) = row?;
        result.insert(stage, count);
    }
    Ok(result)
}

fn column(
    db: &Connection,
    scope: &Scope,
    now: i64,
    limit: i64,
    before: Option<&IssueBoardCursor>,
) -> Result<IssueBoard> {
    let (entry, id) = before.map_or((i64::MAX, ""), |key| (key.entry_ms, key.issue_id.as_str()));
    let filters = filters();
    let mut stmt = db.prepare_cached(&format!(
        "{DECISIONS}, keys AS (
            SELECT i.id, i.board_entry_key AS entry_ms FROM issues i INDEXED BY board_entry_order
            WHERE (i.board_entry_key, i.id) < (?5, ?6)
              AND (i.board_ready_at IS NULL OR i.board_ready_at > ?1)
              AND i.parent_issue_id IS NULL AND {BASE_STAGE} = ?4 AND {filters}
            UNION ALL
            SELECT i.id, i.board_ready_at AS entry_ms FROM issues i INDEXED BY board_deadline_order
            WHERE ?4 = 'todo' AND i.board_ready_at <= ?1 AND (i.board_ready_at, i.id) < (?5, ?6)
              AND i.parent_issue_id IS NULL AND {filters}
         ), selected AS MATERIALIZED (
            SELECT id, entry_ms FROM keys ORDER BY entry_ms DESC, id DESC LIMIT ?7
         )
         SELECT {CARD_FIELDS}, selected.entry_ms
         {CARD_JOINS} JOIN selected ON selected.id = i.id
         ORDER BY selected.entry_ms DESC, selected.id DESC"
    ))?;
    let mut rows = stmt
        .query_map(
            params![
                now,
                scope.repo,
                scope.decision,
                scope.stage,
                entry,
                id,
                fetch_limit(limit)
            ],
            |row| Ok((read_card(row)?, row.get::<_, i64>(7)?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let next_before = trim_page(&mut rows, limit).map(|(card, entry_ms)| {
        IssueBoardCursor {
            entry_ms: *entry_ms,
            issue_id: card.id.clone(),
        }
        .encode()
    });
    let mut issues = rows.into_iter().map(|(card, _)| card).collect::<Vec<_>>();
    if !issues.is_empty() {
        let ids = serde_json::to_string(&issues.iter().map(|card| &card.id).collect::<Vec<_>>())?;
        enrich_cards(db, &ids, &mut issues, true, now)?;
        attach_ci_waits(db, &mut issues)?;
    }
    Ok(IssueBoard {
        issues,
        next_before,
    })
}

fn search(
    db: &Connection,
    scope: &Scope,
    now: i64,
    limit: i64,
    before: Option<i64>,
    query: &str,
) -> Result<Value> {
    // Match against titles literally, not LIKE patterns. Numbers are global
    // identities. Both paths order and seek using the immutable short number.
    let q_number = parse_issue_number(query);
    let match_text = if q_number.is_some() {
        "n.number = ?5"
    } else {
        "instr(lower(i.title), lower(?5)) > 0"
    };
    let query = q_number.map_or_else(
        || rusqlite::types::Value::from(query.to_owned()),
        rusqlite::types::Value::from,
    );
    let mut stmt = db.prepare_cached(&format!(
        "{DECISIONS}, candidates AS NOT MATERIALIZED (
            SELECT i.id, i.title, i.parent_issue_id, i.board_ready_at, {BASE_STAGE} AS base_stage,
                   {REPOS} AS repos, n.number
            FROM issue_short_numbers n CROSS JOIN issues i ON i.id = n.issue_id
            WHERE n.number <= ?6 AND {match_text} AND {}
         ), selected AS MATERIALIZED (
            SELECT *, {STAGE} AS stage FROM candidates i
            WHERE ?4 IS NULL OR stage = ?4
            ORDER BY number DESC LIMIT ?7
         )
         SELECT s.id, s.title, s.number, s.stage, s.repos, p.id, p.title, pn.number
         FROM selected s LEFT JOIN issues p ON p.id = s.parent_issue_id
         LEFT JOIN issue_short_numbers pn ON pn.issue_id = p.id
         ORDER BY s.number DESC",
        filters()
    ))?;
    let mut matched = stmt.query(params![
        now,
        scope.repo,
        scope.decision,
        scope.stage,
        query,
        before.map_or(i64::MAX, |number| number - 1),
        fetch_limit(limit)
    ])?;
    let mut rows = Vec::new();
    while let Some(row) = matched.next()? {
        let parent_id = row.get::<_, Option<String>>(5)?;
        let parent = parent_id.map(|id| -> rusqlite::Result<Value> {
            Ok(json!({ "id": id, "title": row.get::<_, String>(6)?, "short_number": row.get::<_, Option<i64>>(7)? }))
        }).transpose()?;
        let number = row.get::<_, i64>(2)?;
        rows.push((
            number,
            json!({
                "id": row.get::<_, String>(0)?,
                "title": row.get::<_, String>(1)?,
                "short_number": number,
                "stage": row.get::<_, String>(3)?,
                "repo_ids": super::read_list(row, 4)?,
                "parent": parent,
            }),
        ));
    }
    let next_before = trim_page(&mut rows, limit).map(|(number, _)| number.to_string());
    let ids = json!(rows.iter().map(|(_, v)| &v["id"]).collect::<Vec<_>>()).to_string();
    let mut schedules = super::super::schedules::summaries(db, &ids)?;
    for (_, item) in &mut rows {
        if let Some(summary) = item["id"].as_str().and_then(|id| schedules.remove(id)) {
            item["schedule"] = json!(summary)
        }
    }
    Ok(json!({
        "issues": rows.into_iter().map(|(_, issue)| issue).collect::<Vec<_>>(),
        "next_before": next_before,
    }))
}

fn fetch_limit(limit: i64) -> i64 {
    if limit < 0 { -1 } else { limit + 1 }
}

fn trim_page<T>(rows: &mut Vec<T>, limit: i64) -> Option<&T> {
    if limit >= 0 && rows.len() > limit as usize {
        rows.pop();
        rows.last()
    } else {
        None
    }
}
