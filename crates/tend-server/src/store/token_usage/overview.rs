use super::{
    Breakdown, Summary,
    range::{self, IssueTallies, Slice, Window},
    system::SourceUsage,
};
use crate::store::Store;
use anyhow::{Result, ensure};
use protocol::TokenOverviewCursor;
use rusqlite::{Connection, params};
use serde::Serialize;

const PAGE_SIZE: usize = 30;
const PAGE_QUERY: &str = "WITH page AS MATERIALIZED (
    SELECT id, title, source_seq FROM issues
    WHERE parent_issue_id IS ?1 AND (source_seq, id) < (?2, ?3)
    ORDER BY source_seq DESC, id DESC LIMIT ?4
)
SELECT p.id, n.number, p.title, d.summary, s.summary, p.source_seq,
    EXISTS(SELECT 1 FROM issues c WHERE c.parent_issue_id = p.id)
FROM page p
JOIN issue_short_numbers n ON n.issue_id = p.id
LEFT JOIN token_issue_rollups d ON d.issue_id = p.id AND d.scope = 'direct'
LEFT JOIN token_issue_rollups s ON s.issue_id = p.id AND s.scope = 'subtree'
ORDER BY p.source_seq DESC, p.id DESC";

// Finite roots are selected from positive subtree tallies. This query
// does not visit empty roots to fill a page.
const MATCHING_ROOTS: &str = "SELECT i.id, n.number, i.title, i.source_seq
FROM json_each(?1) matched
CROSS JOIN issues i ON i.id = matched.value
CROSS JOIN issue_short_numbers n ON n.issue_id = i.id
WHERE (i.source_seq, i.id) < (?2, ?3)
ORDER BY i.source_seq DESC, i.id DESC LIMIT ?4";

const CHILD_CANDIDATES: &str = "SELECT i.id, n.number, i.title, i.source_seq
FROM issues i INDEXED BY issues_token_usage_page
CROSS JOIN issue_short_numbers n ON n.issue_id = i.id
WHERE i.parent_issue_id = ?1 AND (i.source_seq, i.id) < (?2, ?3)
ORDER BY i.source_seq DESC, i.id DESC LIMIT ?4";

pub(in crate::store) fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE INDEX issues_token_usage_page ON issues(parent_issue_id, source_seq DESC, id DESC);
         CREATE TABLE token_global_rollup (
             id INTEGER PRIMARY KEY CHECK (id = 1),
             summary TEXT NOT NULL
         );",
    )?;
    let mut total = Summary::default();
    let mut query = db.prepare("SELECT summary FROM token_issue_rollups WHERE scope = 'direct'")?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        total.merge(&serde_json::from_str(row.get_ref(0)?.as_str()?)?);
    }
    db.execute(
        "INSERT INTO token_global_rollup VALUES (1, ?1)",
        [serde_json::to_string(&total)?],
    )?;
    Ok(())
}

pub(super) fn read_global(db: &Connection) -> Result<Summary> {
    Ok(db
        .prepare_cached("SELECT summary FROM token_global_rollup WHERE id = 1")?
        .query_row([], |row| {
            Ok(serde_json::from_str(row.get_ref(0)?.as_str()?))
        })??)
}

pub(super) fn write_global(db: &Connection, summary: &Summary) -> Result<()> {
    ensure!(
        db.prepare_cached("UPDATE token_global_rollup SET summary = ?1 WHERE id = 1")?
            .execute([serde_json::to_string(summary)?])?
            == 1,
        "missing global Token rollup"
    );
    Ok(())
}

#[derive(Serialize)]
pub struct TokenOverview {
    #[serde(skip_serializing_if = "Option::is_none")]
    total: Option<Breakdown>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sources: Option<Vec<super::system::SourceUsage>>,
    issues: Vec<OverviewIssue>,
    next_before: Option<String>,
}

#[derive(Serialize)]
struct OverviewIssue {
    issue_id: String,
    number: i64,
    title: String,
    direct: Breakdown,
    subtree: Breakdown,
    has_children: bool,
}

impl Store {
    #[cfg(test)]
    pub fn token_overview(
        &self,
        parent: Option<&str>,
        before: Option<&TokenOverviewCursor>,
    ) -> Result<Option<TokenOverview>> {
        self.token_overview_at(
            parent,
            before,
            Window::new(
                protocol::TokenRange::All,
                chrono_tz::Asia::Shanghai,
                protocol::unix_millis(),
            )
            .expect("system clock is representable"),
        )
    }

    pub fn token_overview_at(
        &self,
        parent: Option<&str>,
        before: Option<&TokenOverviewCursor>,
        window: Window,
    ) -> Result<Option<TokenOverview>> {
        // A root page and its total must see the same sync/rebuild snapshot.
        let tx = self.db.unchecked_transaction()?;
        if let Some(parent) = parent {
            if !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM issues WHERE id = ?1)",
                [parent],
                |r| r.get::<_, bool>(0),
            )? {
                return Ok(None);
            }
        }
        let slice = window.slice();
        let overview = if window.all() {
            all_page(&tx, parent, before, &slice)?
        } else {
            matching_page(&tx, parent, before, &slice)?
        };
        tx.commit()?;
        Ok(Some(overview))
    }
}

fn bounds(before: Option<&TokenOverviewCursor>) -> (i64, &str) {
    before
        .map(|key| (key.source_seq, key.issue_id.as_str()))
        // Valid Issue IDs sort before '~', including at the largest sequence.
        .unwrap_or((i64::MAX, "~"))
}

fn all_page(
    db: &Connection,
    parent: Option<&str>,
    before: Option<&TokenOverviewCursor>,
    slice: &Slice,
) -> Result<TokenOverview> {
    let (source_seq, issue_id) = bounds(before);
    let mut issue_rows = Vec::with_capacity(PAGE_SIZE);
    let mut last = None;
    let mut next_before = None;
    {
        let mut query = db.prepare_cached(PAGE_QUERY)?;
        let mut rows = query.query(params![parent, source_seq, issue_id, PAGE_SIZE + 1])?;
        while let Some(row) = rows.next()? {
            if issue_rows.len() == PAGE_SIZE {
                next_before = last.as_ref().map(TokenOverviewCursor::encode);
                break;
            }
            let issue: String = row.get(0)?;
            last = Some(TokenOverviewCursor {
                source_seq: row.get(5)?,
                issue_id: issue.clone(),
            });
            issue_rows.push((
                issue,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, bool>(6)?,
            ));
        }
    }
    let ids: Vec<&str> = issue_rows.iter().map(|row| row.0.as_str()).collect();
    let (mut tallies, total, sources) = if parent.is_none() {
        let root = range::root_issues(db, Some(&ids), slice)?;
        let (total, sources) = root_summary(db, root.total, root.shared, slice)?;
        (root.roots, Some(total), Some(sources))
    } else {
        (range::branch_issues(db, &ids, slice)?, None, None)
    };
    let mut issues = Vec::with_capacity(issue_rows.len());
    for (issue_id, number, title, direct, subtree, has_children) in issue_rows {
        let read = |raw: Option<String>| -> Result<Summary> {
            Ok(raw
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?
                .unwrap_or_default())
        };
        let (mut direct, mut subtree) = (read(direct)?, read(subtree)?);
        if let Some(tally) = tallies.remove(&issue_id) {
            direct.tally.merge(&tally.direct, slice.sign);
            subtree.tally.merge(&tally.subtree, slice.sign);
        }
        issues.push(OverviewIssue {
            issue_id,
            number,
            title,
            direct: direct.into(),
            subtree: subtree.into(),
            has_children,
        });
    }
    Ok(TokenOverview {
        total,
        sources,
        issues,
        next_before,
    })
}

struct Candidate {
    cursor: TokenOverviewCursor,
    number: i64,
    title: String,
}

impl Candidate {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            cursor: TokenOverviewCursor {
                issue_id: row.get(0)?,
                source_seq: row.get(3)?,
            },
            number: row.get(1)?,
            title: row.get(2)?,
        })
    }

    fn project(self, tally: IssueTallies) -> OverviewIssue {
        let has_children = tally.subtree.tokens.valid_records > tally.direct.tokens.valid_records;
        OverviewIssue {
            issue_id: self.cursor.issue_id,
            number: self.number,
            title: self.title,
            direct: Summary {
                tally: tally.direct,
                ..Summary::default()
            }
            .into(),
            subtree: Summary {
                tally: tally.subtree,
                ..Summary::default()
            }
            .into(),
            has_children,
        }
    }
}

fn matching_page(
    db: &Connection,
    parent: Option<&str>,
    before: Option<&TokenOverviewCursor>,
    slice: &Slice,
) -> Result<TokenOverview> {
    let (matches, total, sources) = if let Some(parent) = parent {
        (matching_children(db, parent, before, slice)?, None, None)
    } else {
        let range::IssueSlice {
            mut roots,
            total,
            shared,
        } = range::root_issues(db, None, slice)?;
        let (seq, id) = bounds(before);
        let keys = serde_json::to_string(&roots.keys().collect::<Vec<_>>())?;
        let mut query = db.prepare_cached(MATCHING_ROOTS)?;
        let matches = query
            .query_map(params![keys, seq, id, PAGE_SIZE + 1], Candidate::read)?
            .map(|candidate| {
                let candidate = candidate?;
                let tally = roots
                    .remove(&candidate.cursor.issue_id)
                    .ok_or(rusqlite::Error::QueryReturnedNoRows)?;
                Ok((candidate, tally))
            })
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let (total, sources) = root_summary(db, total, shared, slice)?;
        (matches, Some(total), Some(sources))
    };
    let next_before = (matches.len() > PAGE_SIZE).then(|| matches[PAGE_SIZE - 1].0.cursor.encode());
    Ok(TokenOverview {
        total,
        sources,
        issues: matches
            .into_iter()
            .take(PAGE_SIZE)
            .map(|(candidate, tally)| candidate.project(tally))
            .collect(),
        next_before,
    })
}

fn matching_children(
    db: &Connection,
    parent: &str,
    before: Option<&TokenOverviewCursor>,
    slice: &Slice,
) -> Result<Vec<(Candidate, IssueTallies)>> {
    let mut matches = Vec::with_capacity(PAGE_SIZE + 1);
    let mut scanned = None;
    let mut query = db.prepare_cached(CHILD_CANDIDATES)?;
    loop {
        let (seq, id) = bounds(scanned.as_ref().or(before));
        let batch = query
            .query_map(params![parent, seq, id, PAGE_SIZE + 1], Candidate::read)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let exhausted = batch.len() <= PAGE_SIZE;
        scanned = batch.last().map(|row| TokenOverviewCursor {
            source_seq: row.cursor.source_seq,
            issue_id: row.cursor.issue_id.clone(),
        });
        let ids = batch
            .iter()
            .map(|row| row.cursor.issue_id.as_str())
            .collect::<Vec<_>>();
        let mut positive = range::branch_issues(db, &ids, slice)?;
        for candidate in batch {
            // The scan position may pass nonmatches, but only the last
            // returned match can become the public continuation cursor.
            if let Some(tally) = positive.remove(&candidate.cursor.issue_id) {
                matches.push((candidate, tally));
                if matches.len() > PAGE_SIZE {
                    return Ok(matches);
                }
            }
        }
        if exhausted {
            return Ok(matches);
        }
    }
}

fn root_summary(
    db: &Connection,
    total: super::Tally,
    shared: std::collections::BTreeMap<String, i64>,
    slice: &Slice,
) -> Result<(Breakdown, Vec<SourceUsage>)> {
    let mut summary = if slice.sign < 0 {
        read_global(db)?
    } else {
        Summary::default()
    };
    summary.tally.merge(&total, slice.sign);
    super::system::read_overview(db, summary, slice, shared)
}

#[cfg(test)]
mod tests;
