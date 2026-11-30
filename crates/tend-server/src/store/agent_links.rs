use anyhow::Result;
use protocol::{AgentDefinitionLink, AgentNamePreview, AgentPreviewConfig, Placement, valid_id};
use rusqlite::{Connection, OptionalExtension, Row, Transaction};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

pub(super) fn assignment(db: &Connection, id: &str) -> Result<Option<Placement>> {
    let evidence = db
        .prepare_cached(
            "SELECT runner_id, json_extract(contract, '$.placement')
             FROM runner_assignments WHERE id = ?1 AND state = 'accepted'",
        )?
        .query_row([id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })
        .optional()?;
    let Some((runner, Some(raw))) = evidence else {
        return Ok(None);
    };
    // Older records may retain an author without a full original placement.
    Ok(serde_json::from_str::<Placement>(&raw).ok().filter(|p| {
        p.assignment_id == id
            && p.runner_id == runner
            && valid_id(&p.runner_id)
            && valid_id(&p.host_id)
            && valid_id(&p.agent.id)
            && !p.agent.category.is_empty()
            && !p.agent.revision.is_empty()
    }))
}

#[derive(Serialize)]
pub(crate) struct RunnerDefinitions {
    runner_id: String,
    host_id: String,
    agents: HashMap<String, AgentPreviewConfig>,
}

#[derive(Deserialize)]
struct RegisteredRunner {
    runner_id: String,
    host_id: String,
    agents: Vec<protocol::AgentProfile>,
}

fn read_runner(row: &Row<'_>) -> rusqlite::Result<Option<RunnerDefinitions>> {
    let runner_id: String = row.get(0)?;
    let host_id: String = row.get(1)?;
    let json: String = row.get(2)?;
    let Ok(profile) = serde_json::from_str::<RegisteredRunner>(&json) else {
        return Ok(None);
    };
    if profile.runner_id != runner_id || profile.host_id != host_id {
        return Ok(None);
    }
    let mut unique = HashMap::new();
    let mut duplicates = HashSet::new();
    for agent in profile.agents {
        let config = AgentPreviewConfig::from(&agent);
        if unique.insert(agent.id.clone(), config).is_some() {
            duplicates.insert(agent.id);
        }
    }
    unique.retain(|id, _| !duplicates.contains(id));
    Ok(Some(RunnerDefinitions {
        runner_id,
        host_id,
        agents: unique,
    }))
}

const ACTIVE_RUNNER: &str = "SELECT r.id, r.host_id, r.profile
    FROM runners r INDEXED BY sqlite_autoindex_runners_1
    LEFT JOIN runner_replacements p INDEXED BY sqlite_autoindex_runner_replacements_1
        ON p.predecessor = r.id
    WHERE r.id = ?1 AND p.retired_at IS NULL";

// Drive the query with compact membership and seek the two table primary
// keys. The explicit indexes also protect old databases whose ANALYZE stats
// still describe a single Runner. Recheck retirement against the source row.
const LIVE_ROSTER: &str = "SELECT r.id, r.host_id, r.profile
    FROM agent_preview_live_runners live
    CROSS JOIN runners r INDEXED BY sqlite_autoindex_runners_1 ON r.id = live.runner_id
    LEFT JOIN runner_replacements p INDEXED BY sqlite_autoindex_runner_replacements_1
        ON p.predecessor = r.id
    WHERE p.retired_at IS NULL";

pub(super) fn install_live_roster(tx: &Transaction<'_>) -> Result<()> {
    let installed: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema
         WHERE type = 'table' AND name = 'agent_preview_live_runners')",
        [],
        |row| row.get(0),
    )?;
    if !installed {
        // An additive read index. Older Servers can keep writing the original
        // tables, and SQLite maintains membership in those same transactions.
        tx.execute_batch(include_str!("agent_links/live_roster.sql"))?;
    }
    Ok(())
}

impl super::Store {
    /// The Issue Web overview can opt into a compact live roster. It depends
    /// only on registered definitions, not on the amount of Issue history.
    pub(crate) fn agent_preview_roster(&self) -> Result<Vec<RunnerDefinitions>> {
        let mut query = self.db.prepare_cached(LIVE_ROSTER)?;
        let rows = query.query_map([], read_runner)?;
        Ok(rows
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .flatten()
            .collect())
    }
}

#[derive(Clone, Default)]
pub(super) struct Attribution {
    pub(super) link: Option<AgentDefinitionLink>,
    pub(super) preview: Option<Box<AgentNamePreview>>,
}

pub(super) struct Definitions<'a> {
    db: &'a Connection,
    // Bounded by the distinct assignments and Runners on this response page.
    attributions: HashMap<String, Attribution>,
    runners: HashMap<String, Option<RunnerDefinitions>>,
}

impl<'a> Definitions<'a> {
    pub(super) fn new(db: &'a Connection) -> Self {
        Self {
            db,
            attributions: HashMap::new(),
            runners: HashMap::new(),
        }
    }

    pub(super) fn attribution(
        &mut self,
        assignment_id: Option<&str>,
        author: &str,
    ) -> Result<Attribution> {
        let Some(id) = assignment_id else {
            return Ok(Attribution::default());
        };
        if !self.attributions.contains_key(id) {
            let attribution = match assignment(self.db, id)? {
                Some(p) => {
                    let current = self.definition(&p)?.cloned();
                    let link = current.as_ref().map(|_| AgentDefinitionLink::Runner {
                        runner_id: p.runner_id.clone(),
                        agent_id: p.agent.id.clone(),
                        assignment_id: p.assignment_id,
                    });
                    let source = AgentPreviewConfig::from(&p.agent);
                    Attribution {
                        link,
                        preview: Some(Box::new(AgentNamePreview::Runner {
                            agent_id: p.agent.id,
                            runner_id: p.runner_id,
                            host_id: p.host_id,
                            source,
                            current,
                        })),
                    }
                }
                None => Attribution::default(),
            };
            self.attributions.insert(id.to_owned(), attribution);
        }
        let attribution = &self.attributions[id];
        Ok(
            if attribution
                .preview
                .as_ref()
                .is_some_and(|p| p.name() == author)
            {
                attribution.clone()
            } else {
                Attribution::default()
            },
        )
    }

    fn definition(&mut self, placement: &Placement) -> Result<Option<&AgentPreviewConfig>> {
        let runner = &placement.runner_id;
        if !self.runners.contains_key(runner) {
            let roster = self
                .db
                .prepare_cached(ACTIVE_RUNNER)?
                .query_row([runner], read_runner)
                .optional()?
                .flatten();
            self.runners.insert(runner.to_owned(), roster);
        }
        Ok(self.runners[runner]
            .as_ref()
            .filter(|roster| roster.host_id == placement.host_id)
            .and_then(|roster| roster.agents.get(&placement.agent.id)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::StatementStatus::VmStep;
    use serde_json::json;

    fn legacy_db() -> Result<Connection> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE runners (id TEXT PRIMARY KEY, host_id TEXT NOT NULL,
                                   profile TEXT NOT NULL, last_seen INTEGER NOT NULL);
             CREATE TABLE runner_replacements (
                predecessor TEXT PRIMARY KEY REFERENCES runners(id),
                successor TEXT NOT NULL REFERENCES runners(id), drained_at INTEGER, retired_at INTEGER
             );",
        )?;
        Ok(db)
    }

    fn register(db: &Connection, runner: &str) -> Result<()> {
        db.execute(
            "INSERT INTO runners (id,host_id,profile,last_seen) VALUES (?1, 'host', ?2, 1)
             ON CONFLICT(id) DO UPDATE SET profile=excluded.profile, last_seen=2",
            (
                runner,
                json!({"runner_id": runner, "host_id": "host",
                       "agents": [{"id": "Aster", "category": "implementation", "revision": "1"}]})
                .to_string(),
            ),
        )?;
        Ok(())
    }

    fn install(db: &mut Connection) -> Result<()> {
        let tx = db.transaction()?;
        install_live_roster(&tx)?;
        tx.commit()?;
        Ok(())
    }

    #[test]
    fn roster_bootstraps_and_follows_registration_and_retirement() -> Result<()> {
        let mut db = legacy_db()?;
        for runner in ["predecessor", "retired", "survivor"] {
            register(&db, runner)?;
        }
        db.execute_batch(
            "INSERT INTO runner_replacements VALUES ('predecessor', 'survivor', 1, NULL);
             INSERT INTO runner_replacements VALUES ('retired', 'survivor', 1, 2);",
        )?;
        install(&mut db)?;
        install(&mut db)?;
        let store = super::super::Store { db };
        let active = || -> Result<Vec<String>> {
            let mut ids: Vec<_> = store
                .agent_preview_roster()?
                .into_iter()
                .map(|runner| runner.runner_id)
                .collect();
            ids.sort_unstable();
            Ok(ids)
        };
        assert_eq!(active()?, ["predecessor", "survivor"]);

        register(&store.db, "new")?;
        assert_eq!(active()?, ["new", "predecessor", "survivor"]);
        store.db.execute_batch(
            "UPDATE runner_replacements SET retired_at=3 WHERE predecessor='predecessor';",
        )?;
        register(&store.db, "predecessor")?;
        assert_eq!(active()?, ["new", "survivor"]);

        // A stale derived row, if created by manual repair, is not authority
        // to present a retired Runner as current.
        store.db.execute_batch(
            "INSERT INTO agent_preview_live_runners VALUES ('predecessor');
             INSERT INTO runner_replacements VALUES ('new', 'survivor', 3, 4);",
        )?;
        assert_eq!(active()?, ["survivor"]);
        store.db.execute_batch(
            "DELETE FROM runner_replacements WHERE predecessor='new';
             UPDATE runner_replacements SET retired_at=NULL WHERE predecessor='retired';",
        )?;
        assert_eq!(active()?, ["new", "retired", "survivor"]);
        Ok(())
    }

    #[test]
    fn roster_vm_steps_do_not_grow_with_retired_runner_history() -> Result<()> {
        use super::super::Store;

        struct Fixture(std::path::PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let fixture =
            Fixture(std::env::temp_dir().join(format!("tend-live-roster-{}", protocol::new_id())));
        std::fs::create_dir(&fixture.0)?;
        let read = |db: &Connection| -> Result<i32> {
            let mut stmt = db.prepare(LIVE_ROSTER)?;
            {
                let mut rows = stmt.query([])?;
                let runner = read_runner(rows.next()?.expect("one live Runner"))?.unwrap();
                assert_eq!(runner.runner_id, "active");
                assert_eq!(runner.agents["Aster"].category, "implementation");
                assert!(rows.next()?.is_none());
            }
            Ok(stmt.get_status(VmStep))
        };
        for stale_stats in [false, true] {
            let path = fixture.0.join(format!("{stale_stats}.sqlite"));
            let mut store = Store::initialize(&path)?;
            register(&store.db, "active")?;
            if stale_stats {
                store.db.execute_batch("ANALYZE")?;
            }
            let before = read(&store.db)?;

            let tx = store.db.transaction()?;
            tx.execute_batch(
                "WITH RECURSIVE n(i) AS (VALUES (1) UNION ALL SELECT i + 1 FROM n WHERE i < 10000)
                 INSERT INTO runners (id,host_id,profile,last_seen)
                 SELECT 'old-' || i, 'host', '{}', 1 FROM n;
                 INSERT INTO runner_replacements (predecessor,successor,drained_at,retired_at)
                 SELECT id, 'active', 1, 2 FROM runners WHERE id <> 'active';",
            )?;
            tx.commit()?;
            drop(store);

            // Disk-persisted statistics must still describe the earlier tiny
            // roster when the production query first prepares after restart.
            let store = Store::open(&path)?;
            if stale_stats {
                let stat: String = store.db.query_row(
                    "SELECT stat FROM sqlite_stat1 WHERE idx='sqlite_autoindex_runners_1'",
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(stat.split_whitespace().next(), Some("1"));
            }

            let mut explain = store
                .db
                .prepare(&format!("EXPLAIN QUERY PLAN {LIVE_ROSTER}"))?;
            let lines = explain
                .query_map([], |row| row.get::<_, String>(3))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            assert!(lines.iter().any(|line| line == "SCAN live"), "{lines:?}");
            for (alias, key) in [("r", "id"), ("p", "predecessor")] {
                assert!(
                    lines
                        .iter()
                        .any(|line| line.starts_with(&format!("SEARCH {alias} "))
                            && line.contains(&format!("({key}=?)"))),
                    "{lines:?}"
                );
            }
            let after = read(&store.db)?;
            println!(
                "live roster VM steps (stale stats: {stale_stats}): 0 retired={before}; 10000 retired={after}"
            );
            assert_eq!(before, after);
        }
        Ok(())
    }
}
