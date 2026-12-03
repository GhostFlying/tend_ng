use super::{Store, external};
use crate::cq::{Round, Scope};
use anyhow::Result;
use protocol::{ExternalCondition, ExternalFact, PullRef};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

const ACTIVE: &str =
    "state='active' AND condition->>'event'='cq' AND url=?1 AND condition->>'run_id'=?2";

pub fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS cq_polls (
           url TEXT NOT NULL REFERENCES pulls(url), build TEXT NOT NULL, after_run INTEGER NOT NULL DEFAULT 0,
           due_at INTEGER DEFAULT (unixepoch()), last_error TEXT, generation INTEGER NOT NULL DEFAULT 1,
           last_terminal TEXT REFERENCES external_facts(id), PRIMARY KEY(url,build)
         );
         CREATE INDEX IF NOT EXISTS cq_due ON cq_polls(due_at) WHERE due_at IS NOT NULL;
         CREATE INDEX IF NOT EXISTS cq_active ON external_watches(url,condition->>'run_id')
           WHERE state='active' AND condition->>'event'='cq';
         CREATE TABLE IF NOT EXISTS cq_fact_keys (
           url TEXT NOT NULL, build TEXT NOT NULL, workflow INTEGER NOT NULL, attempt INTEGER NOT NULL,
           state TEXT NOT NULL, fact TEXT NOT NULL REFERENCES external_facts(id), generation INTEGER NOT NULL,
           PRIMARY KEY(url,build,workflow,attempt,state), FOREIGN KEY(url,build) REFERENCES cq_polls(url,build)
         );
         CREATE TRIGGER IF NOT EXISTS cq_watch_done AFTER UPDATE OF state ON external_watches
           WHEN NEW.state!='active' AND NEW.condition->>'event'='cq' BEGIN
             UPDATE cq_polls SET due_at=NULL WHERE url=NEW.url AND build=NEW.condition->>'run_id'
               AND NOT EXISTS (SELECT 1 FROM external_watches WHERE state='active' AND condition->>'event'='cq'
                 AND url=NEW.url AND condition->>'run_id'=NEW.condition->>'run_id');
           END;"
    )?;
    Ok(())
}

pub fn register(db: &Connection, condition: &ExternalCondition) -> Result<()> {
    db.execute(
        "INSERT INTO cq_polls(url,build) VALUES (?1,?2)
        ON CONFLICT(url,build) DO UPDATE SET due_at=unixepoch(),generation=generation+1,after_run=0 WHERE due_at IS NULL",
        params![condition.url, condition.run_id],
    )?;
    Ok(())
}

fn deliver(db: &Connection, scope: &Scope, facts: &[ExternalFact]) -> Result<()> {
    let mut query = db.prepare_cached(&format!(
        "SELECT id,task_id FROM external_watches WHERE {ACTIVE} AND rowid<=?3"
    ))?;
    let url = scope.pull.url();
    let watchers = query
        .query_map(params![url, scope.build, scope.watch_frontier], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if watchers.is_empty() {
        return Ok(());
    }
    for fact in facts {
        let (run, attempt) = fact
            .cq_node
            .as_ref()
            .map(|node| (node.workflow_run_id, node.node_run_id))
            .unwrap_or((0, scope.generation));
        let key = params![url, scope.build, run, attempt, fact.state];
        let existing=db.query_row("SELECT fact,generation FROM cq_fact_keys WHERE url=?1 AND build=?2 AND workflow=?3 AND attempt=?4 AND state=?5",
            key, |row| Ok((row.get::<_,String>(0)?,row.get::<_,i64>(1)?))).optional()?;
        let id = match existing {
            Some((_, generation)) if generation != scope.generation => continue,
            Some((id, _)) => id,
            None => {
                let id = protocol::new_id();
                db.execute(
                    "INSERT INTO external_facts(id,url,fact) VALUES (?1,?2,?3)",
                    params![id, url, serde_json::to_string(fact)?],
                )?;
                db.execute(
                    "INSERT INTO cq_fact_keys VALUES (?1,?2,?3,?4,?5,?6,?7)",
                    params![
                        url,
                        scope.build,
                        run,
                        attempt,
                        fact.state,
                        id,
                        scope.generation
                    ],
                )?;
                id
            }
        };
        for (watch, task) in &watchers {
            external::queue_delivery(db, watch, task, &id, 0)?;
            if fact.cq_node.is_none() {
                db.execute(
                    "UPDATE external_watches SET state='matched' WHERE id=?1",
                    [watch],
                )?;
            }
        }
        if fact.cq_node.is_none() {
            db.execute(
                "UPDATE cq_polls SET last_terminal=?3 WHERE url=?1 AND build=?2",
                params![url, scope.build, id],
            )?;
        }
    }
    Ok(())
}

impl Store {
    pub fn due_cq(&self) -> Result<Option<Scope>> {
        let row = self
            .db
            .query_row(
                "SELECT url,build,after_run,generation,(SELECT coalesce(max(rowid),0) FROM external_watches)
             FROM cq_polls WHERE due_at<=unixepoch()
            ORDER BY due_at,rowid LIMIT 1",
                [],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .optional()?;
        Ok(row.map(
            |(url, build, after_run, generation, watch_frontier)| Scope {
                pull: PullRef::parse(&url).expect("validated CQ URL"),
                build,
                after_run,
                generation,
                watch_frontier,
            },
        ))
    }

    pub fn cq_active(&self, scope: &Scope) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM cq_polls WHERE url=?1 AND build=?2
            AND due_at IS NOT NULL AND generation=?3)",
            params![scope.pull.url(), scope.build, scope.generation],
            |row| row.get(0),
        )?)
    }

    pub fn cq_progress(&self, scope: &Scope, facts: &[ExternalFact]) -> Result<()> {
        let tx = rusqlite::Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        if self.cq_active(scope)? {
            deliver(&tx, scope, facts)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn finish_cq(&mut self, scope: &Scope, round: Round) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = tx.execute(
            &format!("UPDATE cq_polls SET due_at=unixepoch()+CASE WHEN EXISTS
               (SELECT 1 FROM external_watches WHERE {ACTIVE} AND rowid>?6) THEN 0 ELSE 600 END,last_error=?3,after_run=?4
            WHERE url=?1 AND build=?2 AND generation=?5 AND due_at IS NOT NULL"),
            params![
                scope.pull.url(),
                scope.build,
                round.error,
                round.after_run,
                scope.generation,scope.watch_frontier
            ],
        )?;
        if current != 0
            && let Some(fact) = round.terminal
        {
            deliver(&tx, scope, &[fact])?;
            tx.execute(
                "UPDATE cq_polls SET due_at=unixepoch(),generation=generation+1,after_run=0
                WHERE url=?1 AND build=?2 AND due_at IS NOT NULL",
                params![scope.pull.url(), scope.build],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{CqNode, ExternalKind, WatchMode};
    use std::path::Path;

    #[test]
    fn one_scope_distributes_once_to_each_recipient_and_discards_withdrawn_reads() -> Result<()> {
        let mut store = Store::test_fixture(Path::new(":memory:"))?;
        store.db.execute_batch(
            "INSERT INTO chat_messages(id,chat_id,text) VALUES ('source','main','test');
            INSERT INTO issues(id,source_seq,title,objective) VALUES ('a',1,'A',''),('b',1,'B','');
            INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities) VALUES
            ('one','a','fixture','waiting','[]','[]'),('two','b','fixture','waiting','[]','[]');",
        )?;
        let condition = ExternalCondition {
            url: "https://code.byted.org/example/repo/merge_requests/1".into(),
            event: ExternalKind::Cq,
            state: "terminal".into(),
            head_sha: None,
            check: None,
            run_id: Some("11".into()),
        };
        external::register(&store.db, "wait", "a", "one", &condition, WatchMode::Wait)?;
        external::register(
            &store.db,
            "sub",
            "b",
            "two",
            &condition,
            WatchMode::Required,
        )?;
        assert_eq!(
            store
                .db
                .query_row("SELECT count(*) FROM cq_polls", [], |r| r.get::<_, i64>(0))?,
            1
        );
        let scope = store.due_cq()?.unwrap();
        let failure = ExternalFact {
            url: condition.url.clone(),
            event: ExternalKind::Cq,
            state: "node_failure".into(),
            head_sha: None,
            check: Some("lint".into()),
            run_id: condition.run_id.clone(),
            cq_node: Some(CqNode {
                workflow: "build".into(),
                workflow_run_id: 1,
                run_number: 2,
                node_run_id: 3,
                tested_sha: None,
            }),
        };
        for _ in 0..2 {
            store.cq_progress(&scope, std::slice::from_ref(&failure))?;
        }
        external::register(&store.db, "late", "a", "one", &condition, WatchMode::Wait)?;
        external::clear_waits(&store.db, "one")?;
        external::register(
            &store.db,
            "overlap",
            "b",
            "two",
            &condition,
            WatchMode::Required,
        )?;
        store.cq_progress(&scope, std::slice::from_ref(&failure))?;
        assert_eq!(
            store.db.query_row(
                "SELECT count(*) FROM external_deliveries WHERE watch_id='overlap'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            0
        );
        let terminal = ExternalFact {
            state: "failure".into(),
            cq_node: None,
            check: None,
            ..failure.clone()
        };
        store.finish_cq(
            &scope,
            Round {
                terminal: Some(terminal),
                ..Round::default()
            },
        )?;
        let counts = store.db.prepare(
            "SELECT watch_id,count(*) FROM external_deliveries GROUP BY watch_id ORDER BY watch_id",
        )?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(counts, vec![("sub".into(), 2), ("wait".into(), 1)]);
        let overlap = store.due_cq()?.unwrap();
        assert!(overlap.generation > scope.generation);
        assert_eq!(store.external_watches("b")?[0]["state"], "active");
        store.finish_cq(
            &overlap,
            Round {
                terminal: Some(ExternalFact {
                    state: "success".into(),
                    cq_node: None,
                    check: None,
                    ..failure.clone()
                }),
                ..Round::default()
            },
        )?;
        assert!(store.due_cq()?.is_none());
        external::register(&store.db, "retry", "a", "one", &condition, WatchMode::Wait)?;
        let retry = store.due_cq()?.unwrap();
        store.cq_progress(&retry, std::slice::from_ref(&failure))?;
        assert_eq!(
            store.db.query_row(
                "SELECT count(*) FROM external_deliveries WHERE watch_id='retry'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            0
        );
        assert!(retry.generation > scope.generation && !store.cq_active(&scope)?);
        let status = store.external_watches("a")?.remove(0);
        assert_eq!(status["state"], "active");
        assert_eq!(
            status["last_observed_build_result"]["fact"]["state"],
            "success"
        );
        let terminal = ExternalFact {
            url: condition.url,
            event: ExternalKind::Cq,
            state: "failure".into(),
            head_sha: None,
            check: None,
            run_id: condition.run_id,
            cq_node: None,
        };
        store.finish_cq(
            &scope,
            Round {
                terminal: Some(terminal.clone()),
                ..Round::default()
            },
        )?;
        assert!(store.cq_active(&retry)?);
        store.finish_cq(
            &retry,
            Round {
                terminal: Some(terminal),
                ..Round::default()
            },
        )?;
        assert_eq!(
            store.db.query_row(
                "SELECT count(*) FROM cq_fact_keys WHERE workflow=0",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            3
        );
        Ok(())
    }
}
