use super::Store;
use anyhow::{Result, ensure};
use rusqlite::{
    backup::{Backup, StepResult},
    functions::FunctionFlags,
};
use std::{
    fs::File,
    path::Path,
    sync::{LazyLock, Mutex},
};

// Only the source is shared. SQLite backup copies the main database pages,
// leaving connection-local triggers to the normal connection setup.
static TEMPLATE: LazyLock<Mutex<Store>> = LazyLock::new(|| {
    Mutex::new(Store::initialize(Path::new(":memory:")).expect("initialize Server test template"))
});

impl Store {
    pub(crate) fn fixture_db(&self) -> &rusqlite::Connection {
        &self.db
    }

    pub(crate) fn test_fixture(path: &Path) -> Result<Self> {
        if path != Path::new(":memory:") {
            File::create_new(path)?;
        }
        let mut store = Store::connect(path)?;
        {
            let source = TEMPLATE.lock().unwrap();
            let backup = Backup::new(&source.db, &mut store.db)?;
            ensure!(
                backup.step(-1)? == StepResult::Done,
                "incomplete fixture copy"
            );
        }
        store.db.pragma_update(None, "journal_mode", "WAL")?;
        Self::install_connection_tracking(&store.db)?;
        Ok(store)
    }

    pub(crate) fn register_full_fixture_runner(&self, category: &str) -> Result<()> {
        let id = format!("fixture-full-{category}");
        let profile = serde_json::json!({"runner_id":id,"host_id":"host","repos":[],
            "agents":[{"id":"owner","category":category,"revision":"one"}],
            "slot_limit":1,"running_slots":1,"available_for_assignment":0,"direct_issue_owners":true});
        self.db.execute(
            "INSERT INTO runners(id,host_id,profile,last_seen) VALUES (?,'host',?,0)",
            [id, profile.to_string()],
        )?;
        Ok(())
    }

    // Override only the current-time forms on this test's connection. SQLite
    // defaults, views and triggers see the same timestamp as the caller.
    pub(super) fn set_test_now(&self, seconds: i64) -> Result<()> {
        let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_INNOCUOUS;
        self.db
            .create_scalar_function("unixepoch", 0, flags, move |_| Ok(seconds))?;
        self.db
            .create_scalar_function("unixepoch", 1, flags, move |ctx| {
                assert_eq!(ctx.get::<String>(0)?, "subsec");
                Ok(seconds)
            })?;
        Ok(())
    }
}

#[test]
fn independent_wal_copies_survive_reopen() -> Result<()> {
    use crate::store::feishu_usage::tests::TempDir;
    let dir = TempDir::new()?;
    let first = dir.0.join("a.db");
    let second = dir.0.join("b.db");
    let a = Store::test_fixture(&first)?;
    let b = Store::test_fixture(&second)?;
    for store in [&a, &b] {
        let mode: String = store
            .db
            .pragma_query_value(None, "journal_mode", |row| row.get(0))?;
        assert_eq!(mode, "wal");
        let sync: i64 = store
            .db
            .pragma_query_value(None, "synchronous", |row| row.get(0))?;
        assert_eq!(sync, 2);
    }
    a.db.execute(
        "INSERT INTO chat_messages(id,chat_id,text) VALUES ('only-a','main','A')",
        [],
    )?;
    let count = |s: &Store| {
        s.db.query_row(
            "SELECT count(*) FROM chat_messages WHERE id='only-a'",
            [],
            |row| row.get::<_, i64>(0),
        )
    };
    assert_eq!(count(&b)?, 0);
    assert!(Store::test_fixture(&first).is_err());
    drop(a);
    assert_eq!(count(&Store::open(&first)?)?, 1);
    Ok(())
}
