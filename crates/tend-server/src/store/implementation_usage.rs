use super::Store;
use anyhow::Result;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

mod additional;
pub(super) use additional::{migrate_additional_work, record_additional_claim};

// Only these two dispatch paths supply provenance. An Issue's inherited
// source chat and its current Owner are not evidence of who dispatched it.
pub(super) fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS implementation_selections (
            seq INTEGER PRIMARY KEY,
            issue_id TEXT NOT NULL UNIQUE REFERENCES issues(id),
            source TEXT NOT NULL CHECK(source IN ('router','owner')),
            category TEXT NOT NULL,
            dispatched_at INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS implementation_selections_time
           ON implementation_selections(dispatched_at, source, category, seq);
         CREATE INDEX IF NOT EXISTS implementation_selections_cell
           ON implementation_selections(source, category, dispatched_at, seq);",
    )?;
    db.execute_batch(&format!(
        "{INSERT_CONFIRMED}
         WHERE EXISTS (SELECT 1 FROM tasks claimed JOIN runner_assignments a ON a.task_id = claimed.id
                       WHERE claimed.issue_id = origin.issue_id AND {WORK_CLAIM})
         ORDER BY origin.dispatched_at, origin.issue_id
         ON CONFLICT(issue_id) DO NOTHING;"
    ))?;
    Ok(())
}

const INSERT_CONFIRMED: &str = "WITH implementation_dispatch_origins AS (
           SELECT d.issue_id, 'router' AS source, t.category, m.created_at AS dispatched_at
             FROM router_dispatches d
             JOIN tasks t ON t.id = d.task_id AND t.issue_id = d.issue_id
             JOIN issues i ON i.id = d.issue_id
             JOIN router_attempts a ON a.id = d.attempt_id
             JOIN router_inputs r ON r.seq = a.seq
             JOIN issue_messages m ON m.id = d.operation_id AND m.issue_id = i.id
            WHERE i.parent_issue_id IS NULL AND r.chat_id = 'main' AND d.recorded = 0
              AND t.previous_task_id IS NULL AND m.kind = 'dispatch'
              AND m.created_at IS NOT NULL AND t.category = json_extract(d.request, '$.category')
              AND (t.category = 'implementation' OR t.category GLOB 'implementation-?*')
           UNION ALL
           SELECT i.id, 'owner', t.category, m.created_at
             FROM child_dispatches d
             JOIN runner_operations o ON o.id = d.operation_id
             JOIN tasks t ON t.id = d.task_id
             JOIN issues i ON i.id = t.issue_id
             JOIN issue_messages m ON m.id = d.operation_id AND m.issue_id = i.id
            WHERE i.parent_issue_id IS NOT NULL AND t.previous_task_id IS NULL
              AND m.kind = 'dispatch' AND m.created_at IS NOT NULL
              AND json_extract(o.operation, '$.action.kind') = 'delegate'
              AND json_extract(o.operation, '$.action.issue_id') = i.id
              AND json_extract(o.operation, '$.action.task_id') = t.id
              AND json_extract(o.operation, '$.action.category') = t.category
              AND (t.category = 'implementation' OR t.category GLOB 'implementation-?*')
     )
     INSERT INTO implementation_selections(issue_id, source, category, dispatched_at)
     SELECT origin.issue_id, origin.source, origin.category, origin.dispatched_at
       FROM implementation_dispatch_origins origin";

const WORK_CLAIM: &str =
    "a.state = 'accepted' AND json_extract(a.contract, '$.placement.agent.category') = origin.category
     AND coalesce(json_extract(a.contract, '$.agent_role'),
                   CASE WHEN origin.category IN ('implementation','implementation-economy') THEN 'work' END) = 'work'";

pub(super) fn record_claim(db: &Connection, task: &str, assignment: &str) -> Result<()> {
    // Narrow to the receipt being applied. Later claims for the same Issue
    // leave the first fact intact, including its original source and date.
    db.execute(
        &format!(
            "{INSERT_CONFIRMED}
             WHERE origin.issue_id = (SELECT issue_id FROM tasks WHERE id = ?1)
               AND EXISTS (SELECT 1 FROM runner_assignments a WHERE a.id = ?2 AND a.task_id = ?1 AND {WORK_CLAIM})
             ON CONFLICT(issue_id) DO NOTHING"
        ),
        params![task, assignment],
    )?;
    Ok(())
}

pub(crate) const TIME_ZONE: &str = "Asia/Shanghai";
const SEVEN_DAYS: i64 = 7 * 86_400;
const PAGE_SIZE: usize = 30;

#[derive(Clone, Copy, Deserialize, Serialize)]
pub(crate) enum Range {
    #[serde(rename = "last_7_days")]
    Last7Days,
    #[serde(rename = "all")]
    All,
}

#[derive(Clone, Copy, Serialize)]
pub(crate) struct Window {
    range: Range,
    time_zone: &'static str,
    as_of: i64,
    starts_at: Option<i64>,
    through: i64,
}

#[derive(Default, Serialize)]
struct Cell {
    count: u64,
    share: Option<f64>,
}

#[derive(Default, Serialize)]
struct Counts {
    router: Cell,
    owner: Cell,
}

#[derive(Serialize)]
struct Tier {
    category: String,
    display_name: String,
    enabled: bool,
    router: Cell,
    owner: Cell,
}

#[derive(Serialize)]
pub(crate) struct Overview {
    window: Window,
    tiers: Vec<Tier>,
    totals: Counts,
    additional_delegations: additional::AdditionalDelegations,
}

#[derive(Serialize)]
struct Issue {
    issue_id: String,
    short_number: u64,
    title: String,
    dispatched_at: i64,
}

#[derive(Serialize)]
pub(crate) struct Issues {
    window: Window,
    issues: Vec<Issue>,
    next_before: Option<String>,
}

impl Store {
    fn implementation_window(
        &self,
        range: Range,
        as_of: i64,
        through: Option<i64>,
    ) -> Result<Window> {
        let through = match through {
            Some(value) => value,
            None => self.db.query_row(
                "SELECT coalesce(max(seq), 0) FROM implementation_selections",
                [],
                |row| row.get(0),
            )?,
        };
        Ok(Window {
            range,
            time_zone: TIME_ZONE,
            as_of,
            starts_at: match range {
                Range::Last7Days => Some(as_of - SEVEN_DAYS),
                Range::All => None,
            },
            through,
        })
    }

    pub(crate) fn implementation_overview(&self, range: Range, as_of: i64) -> Result<Overview> {
        let window = self.implementation_window(range, as_of, None)?;
        let mut rows = BTreeMap::<String, Tier>::new();
        let catalogue = super::categories::read(&self.db)?;
        for category in catalogue.iter().filter(|entry| {
            entry.enabled && entry.role == protocol::AgentRole::Work && implementation_id(&entry.id)
        }) {
            rows.insert(
                category.id.clone(),
                Tier {
                    category: category.id.clone(),
                    display_name: category.display_name.clone(),
                    enabled: true,
                    router: Cell::default(),
                    owner: Cell::default(),
                },
            );
        }
        // The catalogue supplies zero rows, not membership of historical facts.
        let mut tiers = self.db.prepare(
            "SELECT category, source, count(*) FROM implementation_selections
             WHERE dispatched_at BETWEEN ?1 AND ?2 AND seq <= ?3
             GROUP BY category, source",
        )?;
        let mut totals = Counts::default();
        for row in tiers.query_map(
            params![
                window.starts_at.unwrap_or(i64::MIN),
                window.as_of,
                window.through
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, u64>(2)?,
                ))
            },
        )? {
            let (category, source, count) = row?;
            let entry = rows.entry(category.clone()).or_insert_with(|| {
                let named = catalogue.iter().find(|entry| entry.id == category);
                Tier {
                    display_name: named
                        .map_or_else(|| category.clone(), |entry| entry.display_name.clone()),
                    category,
                    enabled: false,
                    router: Cell::default(),
                    owner: Cell::default(),
                }
            });
            if source == "router" {
                entry.router.count = count;
                totals.router.count += count;
            } else {
                entry.owner.count = count;
                totals.owner.count += count;
            }
        }
        let mut tiers: Vec<_> = rows.into_values().collect();
        tiers.sort_by_key(|tier| match tier.category.as_str() {
            "implementation" => 0,
            "implementation-economy" => 1,
            _ => 2,
        });
        for tier in &mut tiers {
            tier.router.share = share(tier.router.count, totals.router.count);
            tier.owner.share = share(tier.owner.count, totals.owner.count);
        }
        totals.router.share = share(totals.router.count, totals.router.count);
        totals.owner.share = share(totals.owner.count, totals.owner.count);
        Ok(Overview {
            window,
            tiers,
            totals,
            additional_delegations: self.additional_work_overview(range, as_of)?,
        })
    }

    pub(crate) fn implementation_issues(
        &self,
        range: Range,
        as_of: i64,
        through: Option<i64>,
        source: &str,
        category: &str,
        before: Option<(i64, i64)>,
    ) -> Result<Issues> {
        let window = self.implementation_window(range, as_of, through)?;
        let (before_time, before_seq) = before.unwrap_or((i64::MAX, i64::MAX));
        let mut statement = self.db.prepare(
            "SELECT s.seq, i.id, n.number, i.title, s.dispatched_at
             FROM implementation_selections s
             JOIN issues i ON i.id = s.issue_id
             JOIN issue_short_numbers n ON n.issue_id = i.id
             WHERE s.source = ?1 AND s.category = ?2 AND s.dispatched_at BETWEEN ?3 AND ?4
               AND s.seq <= ?5 AND (s.dispatched_at, s.seq) < (?6, ?7)
             ORDER BY s.dispatched_at DESC, s.seq DESC LIMIT ?8",
        )?;
        let mut read = statement.query(params![
            source,
            category,
            window.starts_at.unwrap_or(i64::MIN),
            window.as_of,
            window.through,
            before_time,
            before_seq,
            PAGE_SIZE + 1,
        ])?;
        let mut issues = Vec::new();
        let mut cursor = None;
        let mut next_before = None;
        while let Some(row) = read.next()? {
            if issues.len() == PAGE_SIZE {
                next_before = cursor;
                break;
            }
            let dispatched_at = row.get(4)?;
            cursor = Some(format!("{dispatched_at}.{}", row.get::<_, i64>(0)?));
            issues.push(Issue {
                issue_id: row.get(1)?,
                short_number: row.get(2)?,
                title: row.get(3)?,
                dispatched_at,
            });
        }
        Ok(Issues {
            window,
            issues,
            next_before,
        })
    }
}

fn implementation_id(id: &str) -> bool {
    id == "implementation"
        || id
            .strip_prefix("implementation-")
            .is_some_and(|tier| !tier.is_empty())
}

fn share(count: u64, total: u64) -> Option<f64> {
    (total != 0).then(|| count as f64 / total as f64)
}
