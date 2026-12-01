use super::{PAGE_SIZE, Range, Store, Window};
use anyhow::Result;
use rusqlite::{Connection, params};
use serde::Serialize;

pub(in crate::store) fn migrate_additional_work(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS router_category_choices (
            input_seq INTEGER PRIMARY KEY REFERENCES router_inputs(seq) ON DELETE CASCADE,
            choices TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS additional_work_claims (
            seq INTEGER PRIMARY KEY,
            child_issue_id TEXT NOT NULL UNIQUE REFERENCES issues(id),
            parent_issue_id TEXT NOT NULL REFERENCES issues(id),
            operation_id TEXT NOT NULL UNIQUE REFERENCES runner_operations(id),
            assignment_id TEXT NOT NULL REFERENCES runner_assignments(id),
            previous_category TEXT NOT NULL,
            new_category TEXT NOT NULL,
            claimed_at INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS additional_work_claims_time
           ON additional_work_claims(claimed_at, seq);",
    )?;
    // Older ordinary delegations do not preserve an explicit scope-change
    // attribution. Do not infer one from titles, tiers or current ownership.
    Ok(())
}

pub(in crate::store) fn record_additional_claim(
    db: &Connection,
    task: &str,
    assignment: &str,
) -> Result<()> {
    // The operation's original Run and claimed assignment establish the
    // delegator. The receipt must belong to the child's original dispatch Task.
    db.execute(
        "INSERT INTO additional_work_claims(
             child_issue_id, parent_issue_id, operation_id, assignment_id,
             previous_category, new_category, claimed_at
         )
         SELECT child.issue_id, parent.issue_id, op.id, claim.id,
                parent.category, child.category, unixepoch()
         FROM child_dispatches d
         JOIN tasks child ON child.id = d.task_id
         JOIN issues child_issue ON child_issue.id = child.issue_id
         JOIN runner_operations op ON op.id = d.operation_id
         JOIN task_runs origin_run ON origin_run.id = op.operation->>'$.run_id'
         JOIN runner_assignments origin ON origin.id = origin_run.assignment_id
              AND origin.id = op.operation->>'$.assignment_id'
         JOIN tasks parent ON parent.id = origin_run.task_id AND parent.id = origin.task_id
              AND parent.issue_id = child_issue.parent_issue_id
         JOIN runner_assignments claim ON claim.task_id = child.id
         WHERE child.id = ?1 AND claim.id = ?2 AND child.previous_task_id IS NULL
           AND op.operation->>'$.action.kind' = 'delegate'
           AND op.operation->>'$.action.task_id' = child.id
           AND op.operation->>'$.action.issue_id' = child.issue_id
           AND op.operation->>'$.action.category' = child.category
           AND json_type(op.operation, '$.action.additional_work_reason') = 'text'
           AND origin.state = 'accepted' AND origin.contract->>'$.placement.agent.category' = parent.category
           AND CASE WHEN parent.category IN ('implementation','implementation-economy','investigation') THEN 'work'
                    ELSE origin.contract->>'$.agent_role' END = 'work'
           AND claim.state = 'accepted' AND claim.contract->>'$.placement.agent.category' = child.category
           AND CASE WHEN child.category IN ('implementation','implementation-economy','investigation') THEN 'work'
                    ELSE claim.contract->>'$.agent_role' END = 'work'
         ON CONFLICT(child_issue_id) DO NOTHING",
        params![task, assignment],
    )?;
    Ok(())
}

#[derive(Serialize)]
pub(super) struct AdditionalDelegations {
    count: u64,
    through: i64,
}

#[derive(Serialize)]
struct AdditionalDelegation {
    original: IssueLink,
    child: IssueLink,
    previous_category: String,
    new_category: String,
    raised: Option<bool>,
    claimed_at: i64,
}

#[derive(Serialize)]
struct IssueLink {
    issue_id: String,
    short_number: u64,
    title: String,
}

#[derive(Serialize)]
pub(crate) struct AdditionalIssues {
    window: Window,
    delegations: Vec<AdditionalDelegation>,
    next_before: Option<String>,
}

impl Store {
    fn additional_work_window(
        &self,
        range: Range,
        as_of: i64,
        through: Option<i64>,
    ) -> Result<Window> {
        let through = match through {
            Some(value) => value,
            None => self.db.query_row(
                "SELECT coalesce(max(seq), 0) FROM additional_work_claims",
                [],
                |row| row.get(0),
            )?,
        };
        self.implementation_window(range, as_of, Some(through))
    }

    pub(super) fn additional_work_overview(
        &self,
        range: Range,
        as_of: i64,
    ) -> Result<AdditionalDelegations> {
        let window = self.additional_work_window(range, as_of, None)?;
        Ok(AdditionalDelegations {
            count: self.db.query_row(
                "SELECT count(*) FROM additional_work_claims
                 WHERE claimed_at BETWEEN ?1 AND ?2 AND seq <= ?3",
                params![window.starts_at.unwrap_or(i64::MIN), as_of, window.through],
                |row| row.get(0),
            )?,
            through: window.through,
        })
    }

    pub(crate) fn additional_work_issues(
        &self,
        range: Range,
        as_of: i64,
        through: Option<i64>,
        before: Option<(i64, i64)>,
    ) -> Result<AdditionalIssues> {
        let window = self.additional_work_window(range, as_of, through)?;
        let (before_time, before_seq) = before.unwrap_or((i64::MAX, i64::MAX));
        let mut statement = self.db.prepare(
            "SELECT c.seq, c.claimed_at, c.previous_category, c.new_category,
                    parent.id, pn.number, parent.title, child.id, cn.number, child.title
             FROM additional_work_claims c
             JOIN issues parent ON parent.id = c.parent_issue_id
             JOIN issue_short_numbers pn ON pn.issue_id = c.parent_issue_id
             JOIN issues child ON child.id = c.child_issue_id
             JOIN issue_short_numbers cn ON cn.issue_id = c.child_issue_id
             WHERE c.claimed_at BETWEEN ?1 AND ?2 AND c.seq <= ?3 AND (c.claimed_at, c.seq) < (?4, ?5)
             ORDER BY c.claimed_at DESC, c.seq DESC LIMIT ?6",
        )?;
        let mut rows = statement.query(params![
            window.starts_at.unwrap_or(i64::MIN),
            window.as_of,
            window.through,
            before_time,
            before_seq,
            PAGE_SIZE + 1,
        ])?;
        let mut delegations = Vec::new();
        let mut cursor = None;
        let mut next_before = None;
        while let Some(row) = rows.next()? {
            if delegations.len() == PAGE_SIZE {
                next_before = cursor;
                break;
            }
            let claimed_at = row.get(1)?;
            let previous_category: String = row.get(2)?;
            let new_category: String = row.get(3)?;
            cursor = Some(format!("{claimed_at}.{}", row.get::<_, i64>(0)?));
            let issue_link = |column| -> rusqlite::Result<IssueLink> {
                Ok(IssueLink {
                    issue_id: row.get(column)?,
                    short_number: row.get(column + 1)?,
                    title: row.get(column + 2)?,
                })
            };
            delegations.push(AdditionalDelegation {
                original: issue_link(4)?,
                child: issue_link(7)?,
                raised: raised(&previous_category, &new_category),
                previous_category,
                new_category,
                claimed_at,
            });
        }
        Ok(AdditionalIssues {
            window,
            delegations,
            next_before,
        })
    }
}

fn raised(previous: &str, next: &str) -> Option<bool> {
    // These IDs have a known ordering, but their availability is deployment
    // policy. Do not infer a rank for any other deployment-defined ID.
    let rank = |id: &str| match id {
        "implementation-economy" => Some(1),
        "implementation" => Some(2),
        "implementation-complex" => Some(3),
        _ => None,
    };
    if previous == next {
        return Some(false);
    }
    Some(rank(next)? > rank(previous)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_cross_tier_order_can_be_compared() {
        assert_eq!(
            raised("implementation", "implementation-complex"),
            Some(true)
        );
        assert_eq!(
            raised("implementation", "implementation-economy"),
            Some(false)
        );
        assert_eq!(raised("custom", "custom"), Some(false));
        assert_eq!(raised("implementation", "custom"), None);
    }
}
