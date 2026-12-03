use anyhow::{Result, ensure};
use rusqlite::Transaction;

const BASELINE: i64 = 97;
// Each entry upgrades the preceding version by one in the startup transaction.
type Migration = fn(&Transaction<'_>) -> Result<()>;
const MIGRATIONS: &[Migration] = &[
    super::reports::migrate_investigations,
    router_session_bindings,
    restricted_router_threads,
    startup_failure_inputs,
    activity_order,
    super::group_discussion::migrate,
    super::group_discussion::migrate_delivery,
    super::group_discussion::migrate_reads,
    super::schedules::migrate,
    super::direct_issues::migrate,
    super::run_commentary::migrate,
];

fn activity_order(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(include_str!("activity/order.sql"))?;
    tx.execute_batch(include_str!("activity/snapshot.sql"))?;
    tx.execute_batch(include_str!("activity/intake.sql"))?;
    let enqueue = include_str!("activity/enqueued.sql").replace("$row", "1");
    tx.execute_batch(&format!("INSERT INTO activity_intake {enqueue}"))?;
    tx.execute_batch("DROP VIEW activity_write; DROP VIEW activity_intake;")?;
    Ok(())
}

fn router_signatures(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS router_attempt_profiles (
        attempt TEXT PRIMARY KEY REFERENCES router_attempts(id), profile TEXT NOT NULL, launch_key TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS router_message_authors (
        message TEXT PRIMARY KEY REFERENCES chat_messages(id),
        attempt TEXT NOT NULL REFERENCES router_attempt_profiles(attempt)
    );",
    )?;
    Ok(())
}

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

fn startup_failure_inputs(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch("ALTER TABLE router_inputs ADD COLUMN failed_start_run TEXT REFERENCES task_runs(id);
        ALTER TABLE router_inputs ADD COLUMN is_request INTEGER GENERATED ALWAYS AS
            (report_id IS NULL AND attention_id IS NULL AND external_batch IS NULL AND failed_start_run IS NULL) VIRTUAL;
        CREATE UNIQUE INDEX router_failed_start ON router_inputs(failed_start_run) WHERE failed_start_run IS NOT NULL;
        DROP INDEX router_user_input;
        CREATE UNIQUE INDEX router_user_input ON router_inputs(message_seq) WHERE is_request;
        DROP TRIGGER main_channel_router_failure;
        CREATE TRIGGER main_channel_router_failure AFTER UPDATE OF outcome ON router_inputs
        WHEN NEW.chat_id='main' AND NEW.outcome='failed' AND OLD.outcome IS NULL AND NEW.is_request
        BEGIN
            INSERT INTO main_channel_events(binding,message,kind,detail)
            SELECT b.id,m.id,'failure',NEW.error FROM main_channel_bindings b
            JOIN chat_messages m ON m.seq=NEW.message_seq WHERE b.enabled;
        END;")?;
    Ok(())
}

pub(crate) const SCHEMA_VERSION: i64 = BASELINE + MIGRATIONS.len() as i64;

pub(super) fn initialize(tx: &Transaction<'_>) -> Result<()> {
    apply(tx, MIGRATIONS)?;
    // These attribution tables alone do not advance the compatibility version.
    // The migration version checked above still governs any binary rollback.
    router_signatures(tx)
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
