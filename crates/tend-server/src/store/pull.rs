use super::Store;
use anyhow::Result;
#[cfg(test)]
use protocol::{ExternalFact, PullFacts};
use protocol::{GitHubPull, LinkPull, PullLink, PullLinkReceipt, PullProvider, PullRef};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

pub enum Linked {
    Saved(PullLinkReceipt),
    Conflict,
    Missing,
}

#[derive(Clone, Copy)]
pub(crate) struct WatchFrontier {
    pub watches: i64,
    pub links: i64,
}

impl WatchFrontier {
    pub fn with_watches(self, watches: i64) -> Self {
        Self { watches, ..self }
    }
}

pub(super) fn ensure_observed(db: &Connection, pull: &PullRef) -> Result<()> {
    db.execute(
        "INSERT INTO pulls(url, repository, number, provider) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(url) DO NOTHING",
        params![
            pull.url(),
            pull.repository,
            pull.number,
            pull.provider.as_str()
        ],
    )?;
    Ok(())
}

pub(super) fn bind(
    db: &Connection,
    issue: &str,
    pull: &PullRef,
    prelink: Option<&super::codebase_comments::PrelinkSnapshot>,
) -> Result<PullLinkReceipt> {
    ensure_observed(db, pull)?;
    let url = pull.url();
    let inserted = db.execute(
        "INSERT INTO issue_pulls VALUES (?1, ?2) ON CONFLICT DO NOTHING",
        params![issue, url],
    )?;
    if inserted != 0 {
        super::pull_review::bind(db, issue, &url)?;
        // Existing links reach a new group in its initial navigation message.
        db.execute(
            "INSERT INTO issue_group_outbox(binding,kind,source)
             SELECT id,'pull_link',?2 FROM issue_group_bindings WHERE issue_id=?1 AND state='active' AND review_url IS NULL AND creation_key IS NOT NULL",
            params![issue, url],
        )?;
    }
    if pull.provider == PullProvider::Codebase {
        if pull.repository.starts_with("lynx/") {
            db.execute(
                "INSERT OR IGNORE INTO review_group_watches(issue_id,url,follow_closed) VALUES(?,?,?)",
                params![issue, url, inserted != 0],
            )?;
        }
        if inserted != 0 {
            super::codebase_lifecycle::bind(
                db,
                issue,
                &url,
                prelink.and_then(|p| p.lifecycle_sample),
            )?;
            super::codebase_comments::bind(db, issue, &url, prelink)?;
        } else if let Some(prelink) = prelink {
            // The link may have committed in another request while we were
            // querying. Its own baseline stays intact, as does this observation.
            super::codebase_comments::record_existing_prelink(db, &url, prelink)?;
        }
    }
    Ok(PullLinkReceipt {
        issue_id: issue.to_owned(),
        url,
    })
}

impl Store {
    pub fn codebase_prelink_needed(&self, issue: &str, pull: &PullRef) -> Result<bool> {
        if pull.provider != PullProvider::Codebase {
            return Ok(false);
        }
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM issues WHERE id=?1)
             AND NOT EXISTS(SELECT 1 FROM issue_pulls WHERE issue_id=?1 AND url=?2)",
            params![issue, pull.url()],
            |row| row.get(0),
        )?)
    }

    pub fn link_pull(
        &mut self,
        issue: &str,
        request: &LinkPull,
        pull: &PullRef,
        codebase_cli: Option<&std::ffi::OsStr>,
    ) -> Result<Linked> {
        let prelink = if let Some(program) = codebase_cli
            && self.codebase_prelink_needed(issue, pull)?
            && !self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM pull_link_requests WHERE operation_id=?1)",
                [&request.operation_id],
                |row| row.get::<_, bool>(0),
            )? {
            Some(self.prelink_codebase_snapshot(
                program,
                pull,
                crate::codebase_comments::link_deadline(),
            )?)
        } else {
            None
        };
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some((saved_issue, saved_url)) = tx
            .query_row(
                "SELECT issue_id, url FROM pull_link_requests WHERE operation_id = ?1",
                [&request.operation_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?
        {
            return Ok(if saved_issue == issue && saved_url == pull.url() {
                if let Some(prelink) = prelink.as_ref() {
                    super::codebase_comments::record_existing_prelink(&tx, &saved_url, prelink)?;
                    tx.commit()?;
                }
                Linked::Saved(PullLinkReceipt {
                    issue_id: saved_issue,
                    url: saved_url,
                })
            } else {
                Linked::Conflict
            });
        }
        if !issue_exists(&tx, issue)? {
            return Ok(Linked::Missing);
        }
        let receipt = bind(&tx, issue, pull, prelink.as_ref())?;
        tx.execute(
            "INSERT INTO pull_link_requests VALUES (?1, ?2, ?3)",
            params![request.operation_id, receipt.issue_id, receipt.url],
        )?;
        tx.commit()?;
        crate::feishu::wake_issue_groups();
        Ok(Linked::Saved(receipt))
    }

    pub fn issue_pulls(&self, issue: &str) -> Result<Option<Vec<PullLink>>> {
        if !issue_exists(&self.db, issue)? {
            return Ok(None);
        }
        Ok(Some(
            pulls(&self.db, &[issue])?
                .into_iter()
                .map(|(_, pull)| pull)
                .collect(),
        ))
    }

    pub fn due_pull(&self, provider: PullProvider) -> Result<Option<PullRef>> {
        Ok(self
            .db
            .query_row(
                "SELECT repository, number FROM pulls WHERE provider = ?1 AND due_at <= unixepoch()
             ORDER BY due_at, rowid LIMIT 1",
                [provider.as_str()],
                |row| {
                    Ok(PullRef {
                        provider,
                        repository: row.get(0)?,
                        number: row.get(1)?,
                    })
                },
            )
            .optional()?)
    }

    #[cfg(test)]
    pub fn observe_pull(
        &mut self,
        pull: &PullRef,
        observation: Result<(PullFacts, Vec<ExternalFact>), &'static str>,
    ) -> Result<()> {
        self.finish_pull(
            pull,
            observation.map(|(facts, checks)| crate::pull_worker::Observation {
                facts,
                checks,
                review_verified: false,
                ci_error: None,
            }),
            None,
            self.pull_watch_frontier()?,
        )
    }

    pub fn finish_pull(
        &mut self,
        pull: &PullRef,
        observation: Result<crate::pull_worker::Observation, &'static str>,
        lifecycle_sample: Option<i64>,
        frontier: WatchFrontier,
    ) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if pull.provider == PullProvider::Codebase
            && let Some(sample) = lifecycle_sample
            && tx.execute(
                "UPDATE pulls SET due_at=unixepoch() WHERE url=?1
                AND EXISTS(SELECT 1 FROM mr_latest_state WHERE url=?1 AND changed_sample>?2)",
                params![pull.url(), sample],
            )? != 0
        {
            tx.commit()?;
            return Ok(());
        }
        match &observation {
            Ok(observed) if observed.ci_error.is_none() || observed.review_verified => {
                let facts = &observed.facts;
                let refresh = facts.state == "open" || facts.ci.as_deref() == Some("pending")
                    || (pull.provider == PullProvider::Codebase && tx.query_row("SELECT EXISTS(SELECT 1 FROM mr_state_links WHERE url=?)", [pull.url()], |row| row.get::<_,bool>(0))?)
                    || tx.query_row("SELECT EXISTS(SELECT 1 FROM external_watches WHERE url = ?1 AND state = 'active')
                                            OR EXISTS(SELECT 1 FROM external_routes WHERE url = ?1)",
                        [pull.url()], |row| row.get::<_, bool>(0))?;
                tx.execute(
                    "UPDATE pulls SET facts = ?2, observed_at = unixepoch(), observation_error = ?4,
                       due_at = CASE WHEN ?3 THEN unixepoch() + 300 END WHERE url = ?1",
                    params![pull.url(), serde_json::to_string(&facts)?, refresh, observed.ci_error],
                )?;
            }
            unavailable => {
                let reason = match unavailable {
                    Err(reason) => Some(*reason),
                    Ok(observed) => observed.ci_error,
                };
                tx.execute(
                    "UPDATE pulls SET observation_error = ?2, due_at = unixepoch() + 300 WHERE url = ?1",
                    params![pull.url(), reason],
                )?;
            }
        }
        let (facts, checks) = match &observation {
            Ok(observed) => (Ok(&observed.facts), observed.checks.as_slice()),
            Err(error) => (Err(*error), &[][..]),
        };
        if let Some(github_pull) = pull.github() {
            super::external::observe(&tx, &github_pull, facts, checks, frontier.watches)?;
        }
        let url = pull.url();
        if let Ok(observed) = &observation {
            super::pull_review::observe(
                &tx,
                &url,
                &observed.facts,
                observed.review_verified,
                frontier,
            )?;
        }
        // A wait or link registered during this read needs its own observation.
        tx.execute(
            "UPDATE pulls SET due_at=unixepoch() WHERE url=?1 AND (
              EXISTS(SELECT 1 FROM external_watches WHERE url=?1 AND state='active' AND rowid>?2)
              OR EXISTS(SELECT 1 FROM pull_review_links WHERE url=?1 AND rowid>?3 AND NOT baseline_ready))",
            params![url, frontier.watches, frontier.links],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn pull_watch_frontier(&self) -> Result<WatchFrontier> {
        Ok(self.db.query_row(
            "SELECT (SELECT coalesce(max(rowid),0) FROM external_watches),
                    (SELECT coalesce(max(rowid),0) FROM pull_review_links)",
            [],
            |r| {
                Ok(WatchFrontier {
                    watches: r.get(0)?,
                    links: r.get(1)?,
                })
            },
        )?)
    }

    pub fn github_watch_scope(&self, pull: &GitHubPull) -> Result<crate::github::WatchScope> {
        let url = pull.url();
        let frontier = self.db.query_row(
            "SELECT coalesce(max(rowid),0) FROM external_watches",
            [],
            |r| r.get(0),
        )?;
        let mut statement = self.db.prepare(
            "SELECT DISTINCT condition->>'head_sha', condition->>'run_id', condition->>'run_attempt'
             FROM (
                 SELECT condition FROM external_watches WHERE url=?1 AND state='active' AND rowid<=?2
                 UNION ALL SELECT condition FROM external_routes WHERE url=?1
             ) WHERE condition->>'event'='ci' AND condition->>'head_sha' IS NOT NULL
               AND (condition->>'run_attempt' IS NULL OR NOT EXISTS (
                 SELECT 1 FROM external_latest l JOIN external_facts f ON f.id=l.fact_id
                 WHERE l.url=?1 AND l.stream=printf('workflow:%s:%s:%d',condition->>'head_sha',
                         condition->>'run_id',condition->>'run_attempt')
                   AND f.error IS NULL AND f.fact->>'state' IN ('success','failure','cancelled','skipped')
               ))",
        )?;
        let mut scope = crate::github::WatchScope {
            frontier,
            ..Default::default()
        };
        let mut rows = statement.query(params![url, frontier])?;
        while let Some(row) = rows.next()? {
            let sha: String = row.get(0)?;
            if let Some(attempt) = row.get(2)? {
                scope.attempts.push((sha, row.get(1)?, attempt));
            } else if !scope.heads.contains(&sha) {
                scope.heads.push(sha);
            }
        }
        Ok(scope)
    }
}

pub(super) fn issue_exists(db: &Connection, issue: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM issues WHERE id = ?1)",
        [issue],
        |row| row.get(0),
    )?)
}

pub(super) fn pulls(db: &Connection, issues: &[&str]) -> Result<Vec<(String, PullLink)>> {
    if issues.is_empty() {
        return Ok(Vec::new());
    }
    // An explicit "all" board read may include more issues than SQLite's
    // host parameter limit. Bind a single set without changing link order.
    let mut query = db.prepare_cached(
        "SELECT link.issue_id, p.url, p.number, p.facts, p.observed_at, p.observation_error, p.repository, p.provider = 'codebase'
         FROM issue_pulls link JOIN pulls p ON p.url = link.url
         WHERE link.issue_id IN (SELECT value FROM json_each(?1)) ORDER BY link.issue_id, link.rowid",
    )?;
    query
        .query_map([serde_json::to_string(issues)?], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get::<_, bool>(7)?,
            ))
        })?
        .map(|row| {
            let (id, url, number, json, observed_at, observation_error, repository, codebase) =
                row?;
            let facts = json.as_deref().map(serde_json::from_str).transpose()?;
            Ok((
                id,
                PullLink {
                    url,
                    number,
                    repository,
                    provider: if codebase {
                        PullProvider::Codebase
                    } else {
                        PullProvider::GitHub
                    },
                    facts,
                    observed_at,
                    observation_error,
                },
            ))
        })
        .collect()
}
