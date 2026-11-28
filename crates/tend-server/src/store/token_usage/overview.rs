use super::{Breakdown, Summary, range::Window};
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
        let (source_seq, issue_id) = before
            .map(|key| (key.source_seq, key.issue_id.as_str()))
            // Valid Issue IDs sort before '~', including at the largest sequence.
            .unwrap_or((i64::MAX, "~"));
        let mut issue_rows = Vec::with_capacity(PAGE_SIZE);
        let mut last = None;
        let mut next_before = None;
        {
            let mut query = tx.prepare_cached(PAGE_QUERY)?;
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
        let slice = window.slice();
        let ids: Vec<&str> = issue_rows.iter().map(|row| row.0.as_str()).collect();
        let super::range::IssueSlice {
            page: mut tallies,
            total,
            shared,
        } = super::range::issues(&tx, parent.is_none(), &ids, &slice)?;
        let (total, sources) = if parent.is_none() {
            let mut issue = if window.all() {
                read_global(&tx)?
            } else {
                Summary::default()
            };
            issue.tally.merge(&total, slice.sign);
            let (total, sources) = super::system::read_overview(&tx, issue, &slice, shared)?;
            (Some(total), Some(sources))
        } else {
            (None, None)
        };
        let mut issues = Vec::with_capacity(issue_rows.len());
        for (issue_id, number, title, direct, subtree, has_children) in issue_rows {
            let read = |raw: Option<String>| -> Result<Summary> {
                Ok(if window.all() {
                    raw.as_deref()
                        .map(serde_json::from_str)
                        .transpose()?
                        .unwrap_or_default()
                } else {
                    Summary::default()
                })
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
        tx.commit()?;
        Ok(Some(TokenOverview {
            total,
            sources,
            issues,
            next_before,
        }))
    }
}

#[cfg(test)]
mod tests;
