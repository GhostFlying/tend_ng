use anyhow::{Result, ensure};
use rusqlite::Transaction;

const BASELINE: i64 = 97;
// Each entry upgrades the preceding version by one in the startup transaction.
type Migration = fn(&Transaction<'_>) -> Result<()>;
const MIGRATIONS: &[Migration] = &[
    super::reports::migrate_investigations,
    router_session_bindings,
    restricted_router_threads,
];

fn router_session_bindings(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch("CREATE TABLE router_session_bindings (
        thread_id TEXT PRIMARY KEY, fingerprint TEXT NOT NULL, home TEXT NOT NULL, backend TEXT NOT NULL
    )")?;
    Ok(())
}
fn restricted_router_threads(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch("CREATE TABLE restricted_router_threads (
        chat_id TEXT PRIMARY KEY, thread_id TEXT UNIQUE NOT NULL REFERENCES router_session_bindings(thread_id)
    )")?;
    Ok(())
}

pub(crate) const SCHEMA_VERSION: i64 = BASELINE + MIGRATIONS.len() as i64;

pub(super) fn initialize(tx: &Transaction<'_>) -> Result<()> {
    apply(tx, MIGRATIONS)
}

fn apply(tx: &Transaction<'_>, migrations: &[Migration]) -> Result<()> {
    let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let latest = BASELINE + migrations.len() as i64;
    if version == 0 {
        let empty: bool = tx.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema)",
            [],
            |row| row.get(0),
        )?;
        ensure!(empty, "unsupported nonempty unversioned Server database");
        tx.execute_batch(include_str!("baseline_v97.sql"))?;
    } else {
        ensure!(
            (BASELINE..=latest).contains(&version),
            "unsupported Server database version {version} (supported {BASELINE}..={latest})"
        );
    }
    for migrate in &migrations[(version.max(BASELINE) - BASELINE) as usize..] {
        migrate(tx)?;
    }
    if version != latest {
        tx.pragma_update(None, "user_version", latest)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
