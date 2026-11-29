//! Read time slices of the durable, identity-fenced per-request cache.
//! The all-time path keeps the existing rollups. Only requests after a
//! pinned cutoff need to be subtracted from those rollups.
use super::{RequestMeter, Tally, compatible_agent, model_with_agent};
use anyhow::Result;
use chrono::{DateTime, Datelike};
use chrono_tz::{GapInfo, Tz};
use protocol::{RequestOccurrence, TokenRange};
use rusqlite::{Connection, params};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Copy, Serialize)]
pub(crate) struct Window {
    range: TokenRange,
    time_zone: &'static str,
    as_of: i64,
    starts_at: Option<i64>,
}

/// Half-open epoch-millisecond interval.
pub(super) struct Slice {
    pub start: i64,
    pub end: i64,
    pub sign: i64,
}

impl Slice {
    fn contains(&self, time: Option<RequestOccurrence>) -> bool {
        time.is_some_and(|time| (self.start..self.end).contains(&time.millis))
    }
}

impl Window {
    pub(crate) fn new(range: TokenRange, zone: Tz, as_of: i64) -> Option<Self> {
        let date = DateTime::from_timestamp_millis(as_of)?
            .with_timezone(&zone)
            .date_naive();
        let day = 86_400_000;
        let starts_at = match range {
            TokenRange::All => None,
            TokenRange::Last24Hours => Some(as_of.checked_sub(day)?),
            TokenRange::Last7Days => Some(as_of.checked_sub(7 * day)?),
            TokenRange::Last30Days => Some(as_of.checked_sub(30 * day)?),
            TokenRange::Today | TokenRange::ThisWeek | TokenRange::ThisMonth => {
                let start_date = match range {
                    TokenRange::Today => date,
                    TokenRange::ThisWeek => date.checked_sub_days(chrono::Days::new(
                        date.weekday().num_days_from_monday().into(),
                    ))?,
                    _ => date.with_day(1)?,
                };
                let midnight = start_date.and_hms_opt(0, 0, 0)?;
                // Earlier occurrence if midnight is repeated. If midnight
                // does not exist, use the first instant after the civil gap.
                let local = midnight
                    .and_local_timezone(zone)
                    .earliest()
                    .or_else(|| GapInfo::new(&midnight, &zone)?.end)?;
                Some(local.timestamp_millis())
            }
        };
        Some(Self {
            range,
            time_zone: zone.name(),
            as_of,
            starts_at,
        })
    }

    pub(super) fn all(&self) -> bool {
        self.starts_at.is_none()
    }

    pub(super) fn slice(&self) -> Slice {
        match self.starts_at {
            Some(start) => Slice {
                start,
                end: self.as_of,
                sign: 1,
            },
            None => Slice {
                start: self.as_of,
                end: i64::MAX,
                sign: -1,
            },
        }
    }
}

pub(in crate::store) fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE INDEX IF NOT EXISTS token_requests_occurrence
         ON token_requests(json_extract(last, '$.occurrence.millis'))
         WHERE conflict IS NULL AND json_extract(last, '$.occurrence.millis') IS NOT NULL;
         CREATE INDEX IF NOT EXISTS token_requests_run_occurrence
         ON token_requests(run_id, json_extract(last, '$.occurrence.millis'))
         WHERE conflict IS NULL AND json_extract(last, '$.occurrence.millis') IS NOT NULL;
         CREATE INDEX IF NOT EXISTS token_runs_by_issue ON token_runs(issue_id, run_id);
         CREATE INDEX IF NOT EXISTS token_agent_requests_occurrence
         ON token_agent_requests(json_extract(meter, '$.occurrence.millis'))
         WHERE json_extract(meter, '$.occurrence.millis') IS NOT NULL;
         CREATE INDEX IF NOT EXISTS token_agent_shared_occurrence
         ON token_agent_requests(json_extract(meter, '$.occurrence.millis'))
         WHERE shadowed = 1 AND conflict IS NULL
           AND json_extract(meter, '$.occurrence.millis') IS NOT NULL;",
    )?;
    Ok(())
}

pub(in crate::store) fn migrate_branch_occurrence(db: &Connection) -> Result<()> {
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('token_requests')
         WHERE name = 'agent_occurrence_ms')",
        [],
        |row| row.get(0),
    )?;
    if !exists {
        db.execute_batch("ALTER TABLE token_requests ADD COLUMN agent_occurrence_ms INTEGER")?;
    }
    // Seed only dated, clean Server observations with an exact Issue key.
    // This is a cache migration. Neither ledger's evidence is replaced.
    db.execute_batch(
        "UPDATE token_requests AS q
         SET agent_occurrence_ms = json_extract(a.meter, '$.occurrence.millis')
         FROM token_agent_requests a INDEXED BY token_agent_requests_occurrence
         WHERE (q.thread_id, q.turn_id, q.response_id) = (a.thread, a.turn, a.response)
           AND a.conflict IS NULL AND json_extract(a.meter, '$.occurrence.millis') IS NOT NULL
           AND q.agent_occurrence_ms IS NOT json_extract(a.meter, '$.occurrence.millis');",
    )?;
    db.execute_batch(include_str!("branch_occurrence.sql"))?;
    Ok(())
}

// The effective time must be one of the two input times. Seek both indexes
// and exclude a key from the second arm when its Issue timestamp is already
// in the first. The Rust projection then tests the winning time.
const ROOT_REQUESTS: &str = "SELECT r.issue_id, q.last, a.meter, t.source
     FROM token_requests q INDEXED BY token_requests_occurrence
     CROSS JOIN token_runs r ON r.run_id = q.run_id
     LEFT JOIN token_agent_requests a ON (a.thread, a.turn, a.response) =
         (q.thread_id, q.turn_id, q.response_id) AND a.conflict IS NULL
     LEFT JOIN token_agent_turns t ON (t.thread, t.turn) = (a.thread, a.turn) AND a.shadowed = 1
     WHERE q.conflict IS NULL AND json_extract(q.last, '$.occurrence.millis') >= ?1
         AND json_extract(q.last, '$.occurrence.millis') < ?2
     UNION ALL
     SELECT r.issue_id, q.last, a.meter, t.source
     FROM token_agent_requests a INDEXED BY token_agent_shared_occurrence
     CROSS JOIN token_requests q ON (q.thread_id, q.turn_id, q.response_id) = (a.thread, a.turn, a.response)
     CROSS JOIN token_runs r ON r.run_id = q.run_id
     CROSS JOIN token_agent_turns t ON (t.thread, t.turn) = (a.thread, a.turn)
     WHERE a.shadowed = 1 AND a.conflict IS NULL AND q.conflict IS NULL
         AND json_extract(a.meter, '$.occurrence.millis') >= ?1
         AND json_extract(a.meter, '$.occurrence.millis') < ?2
         AND (json_extract(q.last, '$.occurrence.millis') >= ?1
              AND json_extract(q.last, '$.occurrence.millis') < ?2) IS NOT TRUE";

const PAGE_REQUESTS: &str = "SELECT tree.ancestor, tree.descendant, q.last, a.meter
     FROM json_each(?3) ids
     CROSS JOIN token_issue_tree tree ON tree.ancestor = ids.value
     CROSS JOIN token_runs r INDEXED BY token_runs_by_issue ON r.issue_id = tree.descendant
     CROSS JOIN token_requests q INDEXED BY token_requests_run_occurrence ON q.run_id = r.run_id
     LEFT JOIN token_agent_requests a ON (a.thread, a.turn, a.response) =
         (q.thread_id, q.turn_id, q.response_id) AND a.conflict IS NULL
     WHERE q.conflict IS NULL AND json_extract(q.last, '$.occurrence.millis') >= ?1
         AND json_extract(q.last, '$.occurrence.millis') < ?2
     UNION ALL
     SELECT tree.ancestor, tree.descendant, q.last, a.meter
     FROM json_each(?3) ids
     CROSS JOIN token_issue_tree tree ON tree.ancestor = ids.value
     CROSS JOIN token_runs r INDEXED BY token_runs_by_issue ON r.issue_id = tree.descendant
     CROSS JOIN token_requests q INDEXED BY token_requests_run_agent_occurrence ON q.run_id = r.run_id
     CROSS JOIN token_agent_requests a ON (a.thread, a.turn, a.response) =
         (q.thread_id, q.turn_id, q.response_id)
     WHERE a.shadowed = 1 AND a.conflict IS NULL AND q.conflict IS NULL
         AND q.agent_occurrence_ms >= ?1 AND q.agent_occurrence_ms < ?2
         AND (json_extract(q.last, '$.occurrence.millis') >= ?1
              AND json_extract(q.last, '$.occurrence.millis') < ?2) IS NOT TRUE";

#[derive(Default)]
pub(super) struct IssueTallies {
    pub direct: Tally,
    pub subtree: Tally,
}

#[derive(Default)]
pub(super) struct IssueSlice {
    pub roots: BTreeMap<String, IssueTallies>,
    pub total: Tally,
    pub shared: BTreeMap<String, i64>,
}

pub(super) fn root_issues(
    db: &Connection,
    page: Option<&[&str]>,
    slice: &Slice,
) -> Result<IssueSlice> {
    let mut result = IssueSlice::default();
    let mut direct = HashMap::<String, Tally>::new();
    let mut query = db.prepare_cached(ROOT_REQUESTS)?;
    let mut rows = query.query([slice.start, slice.end])?;
    while let Some(row) = rows.next()? {
        let issue = row.get_ref(0)?.as_str()?;
        let (meter, corroborated) = projected_meter(row, 1)?;
        if !slice.contains(meter.occurrence) {
            continue;
        }
        if corroborated && let Some(source) = row.get_ref(3)?.as_str_or_null()? {
            *result.shared.entry(source.to_owned()).or_default() += 1;
        }
        if let Some(tally) = direct.get_mut(issue) {
            tally.count(&meter, 1);
        } else {
            let mut tally = Tally::default();
            tally.count(&meter, 1);
            direct.insert(issue.to_owned(), tally);
        }
    }
    for tally in direct.values() {
        result.total.merge(tally, 1);
    }
    if direct.is_empty() || page.is_some_and(|ids| ids.is_empty()) {
        return Ok(result);
    }

    let (projection, ids) = if let Some(page) = page {
        // All-time pagination selects its metadata page first. Only
        // project its roots when subtracting requests after the cutoff.
        (
            "SELECT tree.ancestor, tree.descendant
             FROM json_each(?1) ids
             CROSS JOIN token_issue_tree tree ON tree.ancestor = ids.value",
            serde_json::to_string(page)?,
        )
    } else {
        // A finite root page already walks the indexed time slice for its
        // global total. Find the roots of matching requests via the reverse
        // closure; do not walk the metadata or Runs of empty trees.
        (
            "SELECT tree.ancestor, tree.descendant
             FROM json_each(?1) ids
             CROSS JOIN token_issue_tree tree INDEXED BY token_issue_ancestors
                 ON tree.descendant = ids.value
             CROSS JOIN issues i ON i.id = tree.ancestor
             WHERE i.parent_issue_id IS NULL",
            serde_json::to_string(&direct.keys().collect::<Vec<_>>())?,
        )
    };
    let mut query = db.prepare_cached(projection)?;
    let mut rows = query.query([ids])?;
    while let Some(row) = rows.next()? {
        let descendant = row.get_ref(1)?.as_str()?;
        if let Some(tally) = direct.get(descendant) {
            let ancestor: String = row.get(0)?;
            let is_direct = ancestor == descendant;
            let totals = result.roots.entry(ancestor).or_default();
            if is_direct {
                totals.direct.merge(tally, 1);
            }
            totals.subtree.merge(tally, 1);
        }
    }
    Ok(result)
}

pub(super) fn branch_issues(
    db: &Connection,
    page: &[&str],
    slice: &Slice,
) -> Result<BTreeMap<String, IssueTallies>> {
    let mut result = BTreeMap::<String, IssueTallies>::new();
    if !page.is_empty() && (slice.sign > 0 || has_requests_after(db, slice.start)?) {
        let mut query = db.prepare_cached(PAGE_REQUESTS)?;
        let mut rows = query.query(params![
            slice.start,
            slice.end,
            serde_json::to_string(page)?
        ])?;
        while let Some(row) = rows.next()? {
            let ancestor: String = row.get(0)?;
            let is_direct = ancestor == row.get_ref(1)?.as_str()?;
            let (meter, _) = projected_meter(row, 2)?;
            if !slice.contains(meter.occurrence) {
                continue;
            }
            let totals = result.entry(ancestor).or_default();
            if is_direct {
                totals.direct.count(&meter, 1);
            }
            totals.subtree.count(&meter, 1);
        }
    }
    Ok(result)
}

// On the all-time path, normally there is nothing to subtract. Avoid
// walking an expanded branch's Run index just to prove it has no future rows.
fn has_requests_after(db: &Connection, cutoff: i64) -> Result<bool> {
    Ok(db
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM token_requests
         WHERE conflict IS NULL AND json_extract(last, '$.occurrence.millis') >= ?1)
          OR EXISTS(SELECT 1 FROM token_agent_requests
         WHERE shadowed = 1 AND conflict IS NULL AND json_extract(meter, '$.occurrence.millis') >= ?1)",
        )?
        .query_row([cutoff], |row| row.get(0))?)
}

fn projected_meter(row: &rusqlite::Row<'_>, index: usize) -> Result<(RequestMeter, bool)> {
    let issue = serde_json::from_str(row.get_ref(index)?.as_str()?)?;
    let agent = row
        .get_ref(index + 1)?
        .as_str_or_null()?
        .map(serde_json::from_str::<RequestMeter>)
        .transpose()?;
    let mut meter = model_with_agent(&issue, agent.as_ref());
    let corroborating = agent.filter(|agent| compatible_agent(&issue, agent));
    if let Some(agent) = &corroborating {
        meter.occurrence = RequestOccurrence::merge(issue.occurrence, agent.occurrence);
    }
    Ok((meter, corroborating.is_some()))
}

#[cfg(test)]
mod tests;
