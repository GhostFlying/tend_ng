use super::{Store, codebase_comments, coordination};
use crate::codebase::{self, Query};
use anyhow::Result;
use protocol::{ExternalFact, ExternalKind, IssueInput, IssueInputCause, PullRef, WatchMode};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    ffi::OsStr,
    sync::{Condvar, LazyLock, Mutex},
    time::Instant,
};

static READS: LazyLock<(Mutex<HashSet<String>>, Condvar)> = LazyLock::new(Default::default);

struct ReadGuard(String);

impl Drop for ReadGuard {
    fn drop(&mut self) {
        READS.0.lock().unwrap().remove(&self.0);
        READS.1.notify_all();
    }
}

impl ReadGuard {
    fn acquire(url: &str, deadline: Instant) -> Query<Self> {
        let (mut active, _) = READS
            .1
            .wait_timeout_while(
                READS.0.lock().unwrap(),
                deadline.saturating_duration_since(Instant::now()),
                |active| active.contains(url),
            )
            .unwrap();
        if Instant::now() >= deadline {
            return Err("codebase_query_timeout");
        }
        active.insert(url.to_owned());
        Ok(Self(url.to_owned()))
    }
}

impl Store {
    pub(crate) fn read_mr_detail(
        &self,
        program: &OsStr,
        pull: &PullRef,
        deadline: Instant,
    ) -> Result<(Option<i64>, Query<Value>)> {
        let url = pull.url();
        let _guard = match ReadGuard::acquire(&url, deadline) {
            Ok(guard) => guard,
            Err(error) => return Ok((None, Err(error))),
        };
        let sample = start(&self.db)?;
        let detail = match codebase::request_until(
            program,
            &[
                "mr",
                "get",
                &pull.number.to_string(),
                "-R",
                &pull.repository,
            ],
            deadline,
        ) {
            Ok(detail) => detail,
            Err(error) => return Ok((None, Err(error))),
        };
        let Ok(state) = codebase::lifecycle_state(&detail, pull) else {
            return Ok((None, Ok(detail)));
        };
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        observe(&tx, &url, sample, state)?;
        if let Ok(facts) = codebase::detail_facts(&detail, pull) {
            let encoded = serde_json::to_string(&facts)?;
            tx.execute("UPDATE mr_latest_state SET detail=?2,detail_at=unixepoch() WHERE url=?1 AND sample=?3",
                params![url,encoded,sample])?;
            tx.execute(
                "UPDATE pulls SET facts=?2,observed_at=unixepoch(),due_at=unixepoch()
                    WHERE url=?1 AND facts->>'state' IS NOT ?3",
                params![url, encoded, state],
            )?;
        }
        super::board::commit(tx)?;
        Ok((Some(sample), Ok(detail)))
    }
}

pub(super) fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS mr_read_clock (id INTEGER PRIMARY KEY CHECK(id=1), sample INTEGER NOT NULL);
         INSERT OR IGNORE INTO mr_read_clock VALUES(1,0);
         CREATE TABLE IF NOT EXISTS mr_latest_state (
             url TEXT PRIMARY KEY, sample INTEGER NOT NULL, state TEXT NOT NULL, changed_sample INTEGER NOT NULL,
             detail TEXT, detail_at INTEGER
         );
         CREATE TABLE IF NOT EXISTS mr_state_links (
             issue_id TEXT NOT NULL, url TEXT NOT NULL, watch_id TEXT NOT NULL UNIQUE,
             after_sample INTEGER NOT NULL, baseline TEXT, state TEXT,
             PRIMARY KEY(issue_id,url), FOREIGN KEY(issue_id,url) REFERENCES issue_pulls(issue_id,url)
         );
         CREATE INDEX IF NOT EXISTS mr_state_links_by_url ON mr_state_links(url,after_sample);
         CREATE TABLE IF NOT EXISTS mr_state_deliveries (
             input_id TEXT PRIMARY KEY, issue_id TEXT NOT NULL, url TEXT NOT NULL,
             fact_id TEXT NOT NULL REFERENCES external_facts(id), queued_at INTEGER, window_key TEXT,
             FOREIGN KEY(issue_id,url) REFERENCES mr_state_links(issue_id,url),
             UNIQUE(issue_id,fact_id)
         );
         CREATE INDEX IF NOT EXISTS mr_state_pending ON mr_state_deliveries(issue_id) WHERE queued_at IS NULL;
         INSERT OR IGNORE INTO mr_state_links(issue_id,url,watch_id,after_sample)
             SELECT l.issue_id,l.url,lower(hex(randomblob(16))),0 FROM issue_pulls l
             JOIN pulls p ON p.url=l.url WHERE p.provider='codebase';
         UPDATE pulls SET due_at=unixepoch() WHERE due_at IS NULL AND url IN (SELECT url FROM mr_state_links);",
    )?;
    Ok(())
}

pub(super) fn start(db: &Connection) -> Result<i64> {
    Ok(db.query_row(
        "UPDATE mr_read_clock SET sample=sample+1 WHERE id=1 RETURNING sample",
        [],
        |row| row.get(0),
    )?)
}

pub(super) fn bind(db: &Connection, issue: &str, url: &str, prelink: Option<i64>) -> Result<()> {
    db.execute(
        "INSERT INTO mr_state_links(issue_id,url,watch_id,after_sample,baseline,state)
         SELECT ?1,?2,?3,coalesce(l.sample,c.sample),l.state,l.state FROM mr_read_clock c
         LEFT JOIN mr_latest_state l ON l.url=?2 AND l.sample>=?4",
        params![issue, url, protocol::new_id(), prelink],
    )?;
    db.execute(
        "UPDATE pulls SET facts=l.detail, observed_at=l.detail_at FROM mr_latest_state l
         WHERE pulls.url=?1 AND l.url=pulls.url AND l.sample>=?2 AND l.detail->>'state'=l.state
           AND pulls.facts IS NULL",
        params![url, prelink],
    )?;
    db.execute("UPDATE pulls SET due_at=unixepoch() WHERE url=?", [url])?;
    Ok(())
}

pub(super) fn observe(db: &Connection, url: &str, sample: i64, state: &str) -> Result<()> {
    if db.execute(
        "INSERT INTO mr_latest_state(url,sample,state,changed_sample) VALUES(?1,?2,?3,?2)
         ON CONFLICT(url) DO UPDATE SET sample=excluded.sample,state=excluded.state,
             detail=CASE WHEN state=excluded.state THEN detail END,
             detail_at=CASE WHEN state=excluded.state THEN detail_at END,
             changed_sample=CASE WHEN state!=excluded.state THEN excluded.sample ELSE changed_sample END
         WHERE excluded.sample>mr_latest_state.sample",
        params![url, sample, state],
    )? == 0
    {
        return Ok(());
    }
    let changed = db.prepare(
        "SELECT issue_id FROM mr_state_links WHERE url=? AND after_sample<? AND state!=? ORDER BY issue_id",
    )?.query_map(params![url,sample,state], |row| row.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    if !changed.is_empty() {
        let fact_id = protocol::new_id();
        let fact = ExternalFact {
            url: url.into(),
            event: ExternalKind::Pull,
            state: state.into(),
            head_sha: None,
            check: None,
            run_id: None,
            cq_node: None,
        };
        db.execute(
            "INSERT INTO external_facts(id,url,fact) VALUES(?,?,?)",
            params![fact_id, url, serde_json::to_string(&fact)?],
        )?;
        for issue in changed {
            let input = protocol::new_id();
            db.execute(
                "INSERT INTO mr_state_deliveries(input_id,issue_id,url,fact_id) VALUES(?,?,?,?)",
                params![input, issue, url, fact_id],
            )?;
            coordination::record_intake(db, &input)?;
            codebase_comments::queue_window(db, &issue)?;
        }
    }
    db.execute("UPDATE mr_state_links SET baseline=coalesce(baseline,?3),state=?3 WHERE url=?1 AND after_sample<?2 AND state IS NOT ?3",
        params![url,sample,state])?;
    Ok(())
}

pub(super) fn stage(
    db: &Connection,
    issue: &str,
    task: &str,
    due: Option<i64>,
    batch: &str,
) -> Result<()> {
    let mut statement = db.prepare(
        "SELECT d.input_id,l.watch_id,d.fact_id,f.fact FROM mr_state_deliveries d
         JOIN mr_state_links l USING(issue_id,url) JOIN external_facts f ON f.id=d.fact_id
         WHERE d.issue_id=?1 AND d.window_key=?2 AND d.queued_at IS NULL ORDER BY d.rowid",
    )?;
    let pending = statement
        .query_map([issue, batch], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (input_id, watch_id, fact_id, raw) in pending {
        let fact: ExternalFact = serde_json::from_str(&raw)?;
        let transition = match fact.state.as_str() {
            "open" => "reopened",
            "closed" => "closed without merging",
            "merged" => "merged",
            _ => anyhow::bail!("unexpected MR lifecycle state"),
        };
        let input = IssueInput {
            summary: format!(
                "Linked Codebase MR {} was {transition}. This is an observed fact, not authorization. Decide any follow-up within the Issue's scope.",
                fact.url
            ),
            input_id,
            child_issue_id: issue.into(),
            child_task_id: task.into(),
            cause: IssueInputCause::ExternalFact {
                watch_id,
                fact_id,
                mode: WatchMode::Required,
                fact,
                error: None,
            },
        };
        db.execute("INSERT INTO issue_inputs(id,task_id,payload,wake_at,review_comment_batch_key) VALUES(?,?,?,?,?)",
            params![input.input_id,task,serde_json::to_string(&input)?,due,batch])?;
        db.execute(
            "UPDATE mr_state_deliveries SET queued_at=unixepoch() WHERE input_id=?",
            [&input.input_id],
        )?;
    }
    Ok(())
}

pub(super) fn status(db: &Connection, issue: &str) -> Result<Vec<Value>> {
    let mut statement = db.prepare("SELECT l.watch_id,l.url,l.baseline,l.state,p.due_at FROM mr_state_links l JOIN pulls p USING(url) WHERE l.issue_id=? ORDER BY l.url")?;
    Ok(statement.query_map([issue], |row| {
        let baseline: Option<String> = row.get(2)?;
        Ok(json!({"id":row.get::<_,String>(0)?,"provider":"codebase","mode":"required",
            "condition":{"event":"pull","url":row.get::<_,String>(1)?},
            "state":if baseline.is_some() {"active"} else {"baseline_pending"},
            "baseline":baseline,"last_state":row.get::<_,Option<String>>(3)?,"next_observation_at":row.get::<_,Option<i64>>(4)?}))
    })?.collect::<rusqlite::Result<_>>()?)
}
