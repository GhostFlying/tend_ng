use super::*;
use crate::store::Store;
use rusqlite::Connection;
use std::{fs, path::PathBuf, process::Command};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Result<Self> {
        let path = std::env::temp_dir().join(format!("tend-schema-{}", protocol::new_id()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn version(db: &Connection) -> Result<i64> {
    Ok(db.pragma_query_value(None, "user_version", |r| r.get(0))?)
}

fn migrate(db: &mut Connection, steps: &[Migration]) -> Result<()> {
    let tx = db.transaction()?;
    apply(&tx, steps)?;
    tx.commit()?;
    Ok(())
}

#[test]
fn released_schema_and_populated_database_survive_startup() -> Result<()> {
    let fixture = Fixture::new()?;
    let packed = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/server-v97/issue_business_deliveries.sqlite.gz"
    );
    let unpack = Command::new("gzip").args(["-dc", packed]).output()?;
    ensure!(unpack.status.success(), "unpack released fixture");
    let original = fixture.0.join("released.sqlite");
    fs::write(&original, unpack.stdout)?;
    let candidate = fixture.0.join("server.sqlite");
    fs::copy(&original, &candidate)?;

    let mut baseline = Connection::open_in_memory()?;
    migrate(&mut baseline, &[])?;
    baseline.execute("ATTACH ?1 AS released", [original.to_str().unwrap()])?;
    let schema = "type, name, tbl_name, sql";
    assert_same_rows(&baseline, "sqlite_schema", schema)?;
    assert_eq!(version(&baseline)?, BASELINE);

    let store = Store::initialize(&candidate)?;
    assert_eq!(version(&store.db)?, SCHEMA_VERSION);
    assert_eq!(
        store
            .db
            .pragma_query_value(None, "foreign_keys", |r| r.get::<_, i64>(0))?,
        1
    );
    assert!(!store.db.prepare("PRAGMA foreign_key_check")?.exists([])?);
    store
        .db
        .execute("ATTACH ?1 AS released", [original.to_str().unwrap()])?;
    // Compare every committed column and row identity, including allocator state.
    // A later migration that intentionally transforms rows needs its own assertions here.
    let tables = store.db.prepare("SELECT name,wr FROM pragma_table_list WHERE schema='released' AND type='table' AND name != 'sqlite_schema'")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?,r.get::<_, bool>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    for (name, without_rowid) in tables {
        if name == "router_inputs" {
            assert!(
                !store
                    .db
                    .prepare("SELECT 1 FROM router_inputs WHERE failed_start_run IS NOT NULL")?
                    .exists([])?
            );
        }
        let columns = store
            .db
            .prepare("SELECT name FROM pragma_table_info(?1,'released') ORDER BY cid")?
            .query_map([&name], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .join(",");
        let columns = if without_rowid {
            columns
        } else {
            format!("rowid,{columns}")
        };
        // New activity occurrences can add projection rows, never replace a released identity.
        if matches!(
            name.as_str(),
            "issue_delivery_entries" | "activity_originals" | "activity_scope" | "activity_clock"
        ) {
            assert!(!store.db.prepare(&format!("SELECT {columns} FROM released.{name} EXCEPT SELECT {columns} FROM main.{name}"))?.exists([])?);
        } else {
            assert_same_rows(&store.db, &name, &columns)?;
        }
    }
    Ok(())
}

fn assert_same_rows(db: &Connection, table: &str, columns: &str) -> Result<()> {
    for (left, right) in [("main", "released"), ("released", "main")] {
        let sql = format!(
            "SELECT {columns} FROM {left}.\"{table}\" EXCEPT SELECT {columns} FROM {right}.\"{table}\""
        );
        assert!(!db.prepare(&sql)?.exists([])?, "{table} differs in {left}");
    }
    Ok(())
}

#[test]
fn baseline_and_later_steps_commit_together_and_resume_once() -> Result<()> {
    fn add_column(tx: &Transaction<'_>) -> Result<()> {
        tx.execute_batch("ALTER TABLE web_sessions ADD COLUMN label TEXT DEFAULT 'existing'")?;
        Ok(())
    }
    fn fail(tx: &Transaction<'_>) -> Result<()> {
        tx.execute_batch("INSERT INTO missing_table VALUES(1)")?;
        Ok(())
    }
    let mut db = Connection::open_in_memory()?;
    assert!(migrate(&mut db, &[add_column, fail]).is_err());
    assert_eq!(version(&db)?, 0);
    assert!(!db.table_exists(None, "web_sessions")?);
    migrate(&mut db, &[])?;
    db.execute("INSERT INTO web_sessions VALUES (zeroblob(32),zeroblob(32),'https://fixture.example',9000)", [])?;
    assert!(
        db.execute(
            "INSERT INTO web_sessions VALUES (zeroblob(1),zeroblob(32),'other',9000)",
            []
        )
        .is_err()
    );
    assert!(migrate(&mut db, &[add_column, fail]).is_err());
    assert_eq!(version(&db)?, BASELINE);
    for _ in 0..2 {
        migrate(&mut db, &[add_column])?;
        assert_eq!(version(&db)?, BASELINE + 1);
        assert_eq!(db.query_row("SELECT label FROM web_sessions WHERE id_digest=zeroblob(32) AND origin='https://fixture.example'", [], |r| r.get::<_,String>(0))?, "existing");
    }
    // A fresh installation also runs the same post-baseline chain.
    let mut fresh = Connection::open_in_memory()?;
    migrate(&mut fresh, &[add_column])?;
    fresh.prepare("SELECT label FROM web_sessions")?;
    assert_eq!(version(&fresh)?, BASELINE + 1);
    Ok(())
}

#[test]
fn unknown_versions_and_nonempty_unversioned_databases_keep_their_data() -> Result<()> {
    for v in [0, BASELINE - 1, SCHEMA_VERSION + 1] {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE original(id INTEGER PRIMARY KEY); INSERT INTO original VALUES(42)",
        )?;
        db.pragma_update(None, "user_version", v)?;
        assert!(migrate(&mut db, MIGRATIONS).is_err());
        assert_eq!(version(&db)?, v);
        assert_eq!(
            db.query_row("SELECT id FROM original", [], |r| r.get::<_, i64>(0))?,
            42
        );
        assert!(!db.table_exists(None, "chat_messages")?);
    }
    Ok(())
}
