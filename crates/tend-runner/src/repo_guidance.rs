//! Deployment history shared by Runner generations on the same Host.
//! Only a Task's selected text crosses into a native turn or tool receipt.
use crate::{config::Repo, workspace};
use anyhow::{Context, Result};
use protocol::{RepoGuidanceDelta, TaskAssignment};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

pub const SCOPE: &str = "Apply this supplemental guidance only to the named Task and repositories within the user's authorization. Follow their AGENTS.md and skills.";

pub struct Cache(PathBuf);

impl Cache {
    pub fn open(root: &Path) -> Result<Self> {
        let cache = Self(root.join("repo-guidance.sqlite"));
        cache.connect()?.execute_batch("CREATE TABLE IF NOT EXISTS edits (
            repo TEXT NOT NULL, version TEXT NOT NULL, guidance TEXT, PRIMARY KEY(repo,version));
            CREATE TABLE IF NOT EXISTS cursors (repo TEXT PRIMARY KEY, version TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS task_mounts (task TEXT NOT NULL, repo TEXT NOT NULL, PRIMARY KEY(task,repo));")?;
        Ok(cache)
    }

    fn connect(&self) -> Result<Connection> {
        let db = Connection::open(&self.0)?;
        db.busy_timeout(Duration::from_secs(5))?;
        Ok(db)
    }

    pub fn cursors(&self, repos: &[Repo]) -> Result<BTreeMap<String, Option<String>>> {
        if repos.is_empty() {
            return Ok(BTreeMap::new());
        }
        let db = self.connect()?;
        let mut cursor = db.prepare("SELECT version FROM cursors WHERE repo=?")?;
        repos
            .iter()
            .map(|repo| {
                let version = cursor.query_row([&repo.id], |r| r.get(0)).optional()?;
                Ok((repo.id.clone(), version))
            })
            .collect()
    }

    pub fn install(&self, delta: RepoGuidanceDelta) -> Result<()> {
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (repo, edits) in delta.repositories {
            for edit in edits {
                tx.execute(
                    "INSERT OR IGNORE INTO edits VALUES (?,?,?)",
                    params![repo, edit.version, edit.text],
                )?;
            }
            tx.execute(
                "INSERT INTO cursors VALUES (?,?)
                        ON CONFLICT(repo) DO UPDATE SET version=excluded.version",
                params![repo, delta.through],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn mounted(&self, task: &str, repo: &str, version: &str) -> Result<Option<String>> {
        let db = self.connect()?;
        let text = lookup(&db, repo, version)?;
        if text.is_some() {
            db.execute(
                "INSERT OR IGNORE INTO task_mounts VALUES (?,?)",
                params![task, repo],
            )?;
        }
        Ok(text)
    }

    pub fn for_turn(
        &self,
        assignment: &TaskAssignment,
        cwd: &Path,
        version: &str,
    ) -> Result<BTreeMap<String, String>> {
        let db = self.connect()?;
        let mut result = BTreeMap::new();
        let mut mounted = db.prepare("SELECT 1 FROM task_mounts WHERE task=? AND repo=?")?;
        for repo in workspace::mounted_repo_ids(cwd)? {
            if (assignment.work.repo_ids.contains(&repo)
                || mounted.exists(params![assignment.task_id, repo])?)
                && let Some(text) = lookup(&db, &repo, version)?
            {
                result.insert(repo, text);
            }
        }
        Ok(result)
    }
}

fn lookup(db: &Connection, repo: &str, version: &str) -> Result<Option<String>> {
    db.query_row(
        "SELECT guidance FROM edits WHERE repo=? AND version=?",
        params![repo, version],
        |r| r.get(0),
    )
    .optional()?
    .context("waiting for the registered repository's guidance to sync")
}
