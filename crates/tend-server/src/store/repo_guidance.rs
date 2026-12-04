use super::Store;
use anyhow::{Context, Result};
use protocol::{RepoGuidanceDelta, RepoGuidanceEdit};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Deserialize;
use std::{collections::BTreeMap, path::Path};

pub(super) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE repo_guidance_snapshots(
            seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, repositories TEXT NOT NULL);
         ALTER TABLE tasks ADD COLUMN repo_guidance_version TEXT REFERENCES repo_guidance_snapshots(id);
         CREATE TRIGGER pin_task_repo_guidance AFTER INSERT ON tasks
         WHEN (SELECT repositories FROM repo_guidance_snapshots ORDER BY seq DESC LIMIT 1) <> '{}'
         BEGIN
             UPDATE tasks SET repo_guidance_version=(SELECT id FROM repo_guidance_snapshots ORDER BY seq DESC LIMIT 1)
             WHERE id=NEW.id;
         END;",
    )?;
    Ok(())
}

pub(super) fn required_for_new(db: &Connection, repos: &[String], mountable: bool) -> Result<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM json_each((SELECT repositories FROM repo_guidance_snapshots ORDER BY seq DESC LIMIT 1)) g
        WHERE ?1 OR g.key IN (SELECT value FROM json_each(?2)))", params![mountable,serde_json::to_string(repos)?], |r| r.get(0))?)
}

pub(super) fn required(
    db: &Connection,
    task: &str,
    repo_ids: &[String],
    mountable: bool,
) -> Result<bool> {
    // A legacy profile omits temporarily unusable registrations. Its mount
    // tool can use those clones immediately after an ordinary repair.
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM tasks t JOIN repo_guidance_snapshots s ON s.id=t.repo_guidance_version
         WHERE t.id=?1 AND (?2 OR EXISTS(
             SELECT 1 FROM json_each(s.repositories) guide JOIN json_each(?3) repo
             ON repo.value=guide.key)))",
        params![task,mountable,serde_json::to_string(repo_ids)?], |r| r.get(0))?)
}

pub(super) fn needed_for_replacement(db: &Connection, old: &str) -> Result<bool> {
    let categories = super::categories::read(db)?;
    let mut tasks = db.prepare(
        "SELECT t.id,t.category,i.parent_issue_id IS NULL,t.repo_ids FROM tasks t JOIN issues i ON i.id=t.issue_id
         LEFT JOIN handoff_roots h ON h.root_id=coalesce(i.parent_issue_id,i.id)
         LEFT JOIN runner_assignments a ON a.id=t.current_assignment
         WHERE t.repo_guidance_version IS NOT NULL AND t.status NOT IN ('completed','failed','cancelled')
           AND (coalesce(h.runner_id,t.pinned_runner_id)=?1 OR
                (a.runner_id=?1 AND a.state IN ('issued','accepted')))",
    )?;
    let mut rows = tasks.query([old])?;
    while let Some(row) = rows.next()? {
        let task: String = row.get(0)?;
        let category: String = row.get(1)?;
        let Some(category) = categories.iter().find(|c| c.id == category) else {
            continue;
        };
        let repo_ids = match super::tend_review::binding(db, &task)? {
            Some(review) => super::tend_review::work_for_round(db, &review)?.repo_ids,
            None => serde_json::from_str(&row.get::<_, String>(3)?)?,
        };
        let mountable =
            protocol::can_mount_registered_repo(category.role, &category.id, row.get(2)?);
        if required(db, &task, &repo_ids, mountable)? {
            return Ok(true);
        }
    }
    Ok(false)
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
        let canonical = serde_json::to_string(&next)?;
        self.db.execute(
            "INSERT INTO repo_guidance_snapshots(id,repositories) SELECT ?1,?2
             WHERE ?2 <> coalesce((SELECT repositories FROM repo_guidance_snapshots ORDER BY seq DESC LIMIT 1),'{}')",
            params![protocol::new_id(),canonical])?;
        Ok(())
    }
}

pub(super) fn delta(
    db: &Connection,
    cursors: &BTreeMap<String, Option<String>>,
) -> Result<Option<RepoGuidanceDelta>> {
    if cursors.is_empty() {
        return Ok(None);
    }
    let head: Option<String> = db
        .query_row(
            "SELECT id FROM repo_guidance_snapshots ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let Some(through) = head else {
        return Ok(None);
    };
    let mut repositories = BTreeMap::new();
    // A cursor absent from the restored snapshot belongs to a different
    // history. Replay this repo. Only immutable IDs cross the sync boundary.
    let mut changes = db.prepare_cached("SELECT s.id,
        (SELECT value FROM json_each(s.repositories) WHERE key=?1)
        FROM repo_guidance_snapshots s WHERE seq>coalesce((SELECT seq FROM repo_guidance_snapshots WHERE id=?2),0)
        ORDER BY seq")?;
    for (repo, since) in cursors {
        if since.as_ref() == Some(&through) {
            continue;
        }
        let edits = changes
            .query_map(params![repo, since], |r| {
                Ok(RepoGuidanceEdit {
                    version: r.get(0)?,
                    text: r.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        repositories.insert(repo.clone(), edits);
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
        let registered = BTreeMap::from([("example".to_owned(), None)]);
        store.refresh_repo_guidance(&path)?;
        assert!(delta(&store.db, &registered)?.is_none());
        std::fs::write(
            &path,
            r#"{"repositories":{"example":"first","other":"private fixture"}}"#,
        )?;
        store.refresh_repo_guidance(&path)?;
        let first = delta(&store.db, &registered)?.unwrap().through;
        std::fs::write(
            &path,
            r#"{"repositories":{"other":"private fixture","example":"first"}}"#,
        )?;
        store.refresh_repo_guidance(&path)?;
        let cached = BTreeMap::from([("example".into(), Some(first.clone()))]);
        assert!(delta(&store.db, &cached)?.is_none());
        std::fs::write(&path, "{")?;
        assert!(store.refresh_repo_guidance(&path).is_err());
        assert!(delta(&store.db, &cached)?.is_none());
        std::fs::remove_file(&path)?;
        store.refresh_repo_guidance(&path)?;
        let page = delta(&store.db, &registered)?.unwrap();
        assert_ne!(page.through, first);
        assert_eq!(page.repositories.len(), 1);
        let edits = &page.repositories["example"];
        assert_eq!(edits.len(), 2);
        assert_eq!(edits[0].version, first);
        assert_eq!(edits[0].text.as_deref(), Some("first"));
        assert_eq!(edits[1].version, page.through);
        assert!(edits[1].text.is_none());
        Ok(())
    }
}
