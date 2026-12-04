use super::Store;
use anyhow::{Context, Result};
use protocol::{RepoGuidanceDelta, RepoGuidanceEdit};
use rusqlite::{Connection, Transaction, params};
use serde::Deserialize;
use std::{collections::BTreeMap, path::Path};

pub(super) fn required(db: &Connection, task: &str, repo_ids: &[String]) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM tasks t,json_each(?2) repo
         WHERE t.id=?1 AND t.repo_guidance_version IS NOT NULL AND
           (SELECT guidance FROM repo_guidance_edits e WHERE e.repo=repo.value AND
            e.version<=t.repo_guidance_version ORDER BY version DESC LIMIT 1) IS NOT NULL)",
        params![task, serde_json::to_string(repo_ids)?],
        |r| r.get(0),
    )?)
}

pub(super) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE repo_guidance_edits(
            version INTEGER NOT NULL, repo TEXT NOT NULL, guidance TEXT,
            PRIMARY KEY(repo,version));
         CREATE INDEX repo_guidance_by_version ON repo_guidance_edits(version);
         ALTER TABLE tasks ADD COLUMN repo_guidance_version INTEGER;
         CREATE TRIGGER pin_task_repo_guidance AFTER INSERT ON tasks
         WHEN EXISTS(SELECT 1 FROM repo_guidance_edits)
         BEGIN
             UPDATE tasks SET repo_guidance_version=(SELECT max(version) FROM repo_guidance_edits)
             WHERE id=NEW.id;
         END;",
    )?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    repositories: BTreeMap<String, String>,
}

impl Store {
    pub fn refresh_repo_guidance(&mut self, path: &Path) -> Result<()> {
        let next = match std::fs::File::open(path) {
            Ok(file) => {
                serde_json::from_reader::<_, FileConfig>(file)
                    .with_context(|| format!("read repo guidance from {}", path.display()))?
                    .repositories
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e.into()),
        };
        let tx = self.db.transaction()?;
        let previous = tx
            .prepare(
                "SELECT e.repo,e.guidance FROM repo_guidance_edits e
                 WHERE e.guidance IS NOT NULL AND NOT EXISTS(
                     SELECT 1 FROM repo_guidance_edits later WHERE later.repo=e.repo AND later.version>e.version)",
            )?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
        if next != previous {
            let version = latest(&tx)? + 1;
            let mut insert = tx
                .prepare("INSERT INTO repo_guidance_edits(version,repo,guidance) VALUES (?,?,?)")?;
            for (id, text) in &next {
                if previous.get(id) != Some(text) {
                    insert.execute(params![version, id, text])?;
                }
            }
            for id in previous.keys().filter(|id| !next.contains_key(*id)) {
                insert.execute(params![version, id, None::<String>])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}

fn latest(db: &Connection) -> Result<i64> {
    Ok(db.query_row(
        "SELECT coalesce(max(version),0) FROM repo_guidance_edits",
        [],
        |r| r.get(0),
    )?)
}

/// Only the registered repositories whose Runner-local copies are behind.
pub(super) fn delta(
    db: &Connection,
    cursors: &BTreeMap<String, i64>,
) -> Result<Option<RepoGuidanceDelta>> {
    if cursors.is_empty() {
        return Ok(None);
    }
    let through = latest(db)?;
    let mut repositories = BTreeMap::new();
    let mut edits = db.prepare_cached(
        "SELECT version,guidance FROM repo_guidance_edits
        WHERE repo=? AND version>? AND version<=? ORDER BY version",
    )?;
    for (repo, since) in cursors.iter().filter(|(_, since)| **since < through) {
        let changes = edits
            .query_map(params![repo, since, through], |r| {
                Ok(RepoGuidanceEdit {
                    version: r.get(0)?,
                    text: r.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        repositories.insert(repo.clone(), changes);
    }
    Ok((!repositories.is_empty()).then_some(RepoGuidanceDelta {
        through,
        repositories,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updates_preserve_history_and_publish_only_registered_changes() -> Result<()> {
        let mut store = Store::test_fixture(Path::new(":memory:"))?;
        let path = std::env::temp_dir().join(protocol::new_id());
        store.refresh_repo_guidance(&path)?;
        assert_eq!(latest(&store.db)?, 0);
        std::fs::write(
            &path,
            r#"{"repositories":{"example":"first","other":"private fixture"}}"#,
        )?;
        store.refresh_repo_guidance(&path)?;
        std::fs::write(
            &path,
            r#"{"repositories":{"other":"private fixture","example":"first"}}"#,
        )?;
        store.refresh_repo_guidance(&path)?;
        assert_eq!(latest(&store.db)?, 1);
        std::fs::write(&path, "{")?;
        assert!(store.refresh_repo_guidance(&path).is_err());
        assert_eq!(latest(&store.db)?, 1);
        std::fs::remove_file(path.as_path())?;
        store.refresh_repo_guidance(&path)?;
        let registered = BTreeMap::from([("example".to_owned(), 0)]);
        let page = delta(&store.db, &registered)?.unwrap();
        assert_eq!(page.through, 2);
        assert_eq!(page.repositories.len(), 1);
        let edits = &page.repositories["example"];
        assert_eq!(edits.len(), 2);
        assert_eq!(
            (edits[0].version, edits[0].text.as_deref()),
            (1, Some("first"))
        );
        assert_eq!((edits[1].version, edits[1].text.as_deref()), (2, None));
        assert!(delta(&store.db, &BTreeMap::from([("example".into(), 2)]))?.is_none());
        Ok(())
    }
}
