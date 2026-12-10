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
    migrate_group_discussion,
    migrate_group_discussion_delivery,
    migrate_group_discussion_reads,
    super::schedules::migrate,
    super::direct_issues::migrate,
    super::run_commentary::migrate,
    retire_discussions,
    super::feishu_realtime::migrate,
    super::telegram_topics::migrate,
    super::repo_guidance::migrate,
    super::main_channels::migrate_feishu_references,
    super::feishu_realtime::migrate_progress_placement,
    super::feishu_groups::history::migrate,
    |tx| {
        tx.execute_batch("ALTER TABLE task_agent_versions RENAME TO legacy_task_agent_versions;
            CREATE TABLE task_agent_versions(task_id TEXT NOT NULL REFERENCES tasks(id),
                host_id TEXT NOT NULL, runner_id TEXT NOT NULL, agent TEXT NOT NULL,
                PRIMARY KEY(task_id,host_id,runner_id));
            INSERT INTO task_agent_versions SELECT task_id,host_id,'',agent FROM legacy_task_agent_versions;
            DROP TABLE legacy_task_agent_versions;
            CREATE TABLE agent_capability_snapshot(singleton INTEGER PRIMARY KEY CHECK(singleton=1), catalogue TEXT NOT NULL);
            CREATE TABLE dispatch_capability_corrections(attempt TEXT NOT NULL REFERENCES router_attempts(id), call_id TEXT NOT NULL,
                task_id TEXT NOT NULL REFERENCES tasks(id), receipt TEXT NOT NULL, PRIMARY KEY(attempt,call_id));")?;
        Ok(())
    },
    super::activity::migrate_dialogue,
    task_model_requirements,
    super::feishu_groups::collaborative::migrate,
    |tx| {
        tx.execute_batch("ALTER TABLE router_dispatches ADD COLUMN category_defaulted INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE router_dispatches ADD COLUMN replay_request TEXT GENERATED ALWAYS AS
                (CASE WHEN category_defaulted THEN json_remove(request, '$.category') ELSE request END) VIRTUAL;
            UPDATE agent_category_snapshot
            SET catalogue=json_set(catalogue, entry.fullkey || '.enabled', json('false'))
            FROM json_each((SELECT catalogue FROM agent_category_snapshot WHERE singleton=1)) entry
            WHERE entry.value->>'id'='issue-router'")?;
        Ok(())
    },
    recursive_issue_trees,
    super::feishu_groups::scheduled_runs::migrate,
    super::feishu::board_scan::migrate_peer_dm,
    super::board::reconcile_backlog,
    owner_message_attention_clear,
    super::issue_completion::migrate,
    feishu_room_progress_order,
    super::pull_review::migrate,
    super::preparation::migrate,
    crate::chat_uploads::migrate,
    super::main_channels::migrate_feishu_forwards,
    super::issue_user_close::migrate,
];

fn feishu_room_progress_order(tx: &Transaction<'_>) -> Result<()> {
    // Older sends have no reservation watermark. NULL keeps that distinct
    // from a new reservation in a room with no inbox entries yet.
    tx.execute_batch(
        "ALTER TABLE issue_group_progress ADD COLUMN inbox_rowid INTEGER;
         ALTER TABLE issue_group_progress ADD COLUMN provider_sent_ms INTEGER;
         ALTER TABLE issue_group_report_parts ADD COLUMN provider_sent_ms INTEGER;",
    )?;
    Ok(())
}

fn owner_message_attention_clear(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(include_str!("owner_message_attention_clear.sql"))?;
    Ok(())
}

fn recursive_issue_trees(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch("ALTER TABLE issues ADD COLUMN root_issue_id TEXT REFERENCES issues(id);
        ALTER TABLE issues ADD COLUMN depth INTEGER NOT NULL DEFAULT 0;
        WITH RECURSIVE tree(id, root, depth) AS (
            SELECT id, id, 0 FROM issues WHERE parent_issue_id IS NULL
            UNION ALL
            SELECT i.id, t.root, t.depth + 1 FROM tree t JOIN issues i ON i.parent_issue_id=t.id
        )
        UPDATE issues SET (root_issue_id, depth)=(tree.root, tree.depth) FROM tree WHERE issues.id=tree.id;
        CREATE INDEX issues_by_root ON issues(root_issue_id);
        CREATE TRIGGER issue_tree_insert AFTER INSERT ON issues BEGIN
            UPDATE issues SET (root_issue_id, depth) = (
                SELECT root_issue_id, depth + 1 FROM issues WHERE id=NEW.parent_issue_id
                UNION ALL SELECT NEW.id, 0 WHERE NEW.parent_issue_id IS NULL
            ) WHERE id=NEW.id;
        END;
        ALTER TABLE attentions ADD COLUMN pending_parent_issue_id TEXT REFERENCES issues(id);
        UPDATE attentions AS a SET pending_parent_issue_id=i.parent_issue_id FROM issues i
        WHERE i.id=a.issue_id AND i.parent_issue_id IS NOT NULL AND a.answer_input_id IS NULL
          AND a.question_seq IS NULL AND a.withdrawal_operation_id IS NULL
          AND NOT EXISTS(SELECT 1 FROM router_inputs r WHERE r.attention_id=a.id);
        CREATE INDEX attentions_by_pending_parent ON attentions(pending_parent_issue_id) WHERE pending_parent_issue_id IS NOT NULL;
        CREATE INDEX report_artifacts_by_file ON report_artifacts(artifact_id, report_id);")?;
    Ok(())
}

fn migrate_group_discussion(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "
        CREATE TABLE feishu_group_discussions(
            chat TEXT PRIMARY KEY, discussion TEXT NOT NULL UNIQUE REFERENCES discussions(chat_id),
            app TEXT NOT NULL, owner TEXT NOT NULL, bot TEXT NOT NULL,
            binding TEXT UNIQUE REFERENCES issue_group_bindings(id), handoff_ms INTEGER);
        CREATE TABLE feishu_discussion_mentions(
            chat TEXT NOT NULL REFERENCES feishu_group_discussions(chat), provider_id TEXT NOT NULL,
            message TEXT NOT NULL UNIQUE REFERENCES chat_messages(id), fact TEXT NOT NULL,
            PRIMARY KEY(chat,provider_id));
        CREATE TABLE feishu_discussion_history_keys(
            chat TEXT NOT NULL REFERENCES feishu_group_discussions(chat), container TEXT NOT NULL,
            token TEXT NOT NULL, PRIMARY KEY(chat,container,token));
        CREATE TABLE feishu_discussion_replies(
            seq INTEGER PRIMARY KEY, discussion TEXT NOT NULL REFERENCES discussions(chat_id),
            target TEXT NOT NULL, text TEXT NOT NULL, send_key TEXT UNIQUE NOT NULL,
            first_attempt INTEGER, receipt TEXT);
        CREATE INDEX feishu_discussion_pending ON feishu_discussion_replies(discussion,seq)
            WHERE receipt IS NULL;
    ",
    )?;
    Ok(())
}

fn migrate_group_discussion_delivery(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch("
        ALTER TABLE feishu_discussion_replies ADD COLUMN retry_at INTEGER NOT NULL DEFAULT 0;
        CREATE TABLE feishu_discussion_notice_attempts(seq INTEGER PRIMARY KEY REFERENCES issue_group_outbox(seq) ON DELETE CASCADE, first_attempt INTEGER NOT NULL);
        CREATE TABLE feishu_discussion_decisions(
            message_seq INTEGER PRIMARY KEY REFERENCES chat_messages(seq), proposal TEXT NOT NULL,
            verifier_thread TEXT NOT NULL, verifier_turn TEXT NOT NULL, authorized INTEGER NOT NULL);
        CREATE TABLE feishu_discussion_originals(
            seq INTEGER PRIMARY KEY, chat TEXT NOT NULL REFERENCES feishu_group_discussions(chat),
            provider_id TEXT NOT NULL, container TEXT NOT NULL, body TEXT NOT NULL,
            digest BLOB NOT NULL, UNIQUE(chat,provider_id,digest));
        CREATE INDEX feishu_originals_page ON feishu_discussion_originals(chat,seq);
    ")?;
    Ok(())
}

fn migrate_group_discussion_reads(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE feishu_discussion_reads(
        message_seq INTEGER NOT NULL REFERENCES chat_messages(seq), provider_id TEXT NOT NULL,
        original_seq INTEGER NOT NULL REFERENCES feishu_discussion_originals(seq),
        container TEXT NOT NULL, PRIMARY KEY(message_seq, provider_id))",
    )?;
    Ok(())
}

fn retire_discussions(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(include_str!("retire_discussions.sql"))?;
    Ok(())
}

fn activity_order(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(include_str!("activity/order.sql"))?;
    tx.execute_batch(include_str!("activity/snapshot.sql"))?;
    tx.execute_batch(include_str!("activity/intake.sql"))?;
    let enqueue = include_str!("activity/enqueued.sql").replace("$row", "1");
    tx.execute_batch(&format!("INSERT INTO activity_intake {enqueue}"))?;
    tx.execute_batch("DROP VIEW activity_write; DROP VIEW activity_intake;")?;
    Ok(())
}

fn task_model_requirements(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "ALTER TABLE tasks ADD COLUMN requested_model TEXT;
                      ALTER TABLE tasks ADD COLUMN requested_effort TEXT;
                      ALTER TABLE tasks ADD COLUMN resolved_effort TEXT;
                      ALTER TABLE issue_admission_operations ADD COLUMN requirements TEXT;",
    )?;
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
