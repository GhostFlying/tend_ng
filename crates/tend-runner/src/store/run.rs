use super::{Store, coordination};
use crate::config::{AppServer, Repo};
use anyhow::{Result, ensure};
use codex_app::ProcessIdentity;
use protocol::{
    IssueInput, RUNNER_SYNC_BATCH, RunObservation, RunOutcome, RunPhase, RunnerRecord,
    TaskAssignment,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

pub struct LocalRun {
    pub id: String,
    pub assignment: TaskAssignment,
    pub thread_id: Option<String>,
    pub turn_id: Option<String>,
    pub process: Option<ProcessIdentity>,
    pub inputs: Vec<IssueInput>,
    pub repos: Vec<Repo>,
    pub app_server: Option<AppServer>,
    pub resume_guard: Option<String>,
    pub resume_retry_at: i64,
    pub native_execution: Option<protocol::NativeExecutionStamp>,
    pub review_workspace: Option<String>,
    pub author_workspace_stamp: Option<protocol::WorkspaceStamp>,
}

pub struct GuardedNativeSource {
    pub execution: protocol::NativeExecutionStamp,
    pub app_server: Option<AppServer>,
}

pub(super) fn create_tables(db: &Connection) -> Result<()> {
    let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    ensure!(
        version <= 13,
        "unsupported Runner database version {version}"
    );
    if version >= 1 {
        if version == 1 {
            migrate_waits(db)?;
        }
        if version < 3 {
            super::control::migrate(db)?;
        }
        if version < 4 {
            super::handoff::migrate(db)?;
        }
        if version < 5 {
            super::reclaim::migrate(db)?;
        }
        if version < 6 {
            migrate_app_servers(db)?;
        }
        if version < 7 {
            migrate_native_context(db)?;
        }
        if version < 8 {
            migrate_shared_reviews(db)?;
        }
        if version < 9 {
            migrate_native_handoff(db)?;
        }
        if version < 10 {
            migrate_category_choices(db)?;
        }
        if version < 11 {
            super::issue_steer::create_tables(db)?;
        }
        if version < 12 {
            coordination::migrate_input_order(db)?;
        }
        if version < 13 {
            migrate_review_claims(db)?;
        }
        return Ok(());
    }
    let legacy: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'local_runs')",
        [],
        |row| row.get(0),
    )?;
    db.execute_batch(
        "ALTER TABLE received_assignments ADD COLUMN execution_state TEXT NOT NULL DEFAULT 'queued';
         UPDATE received_assignments SET execution_state = 'rejected'
             WHERE json_extract(decision, '$.status') = 'rejected';
         CREATE INDEX assignment_execution_queue ON received_assignments(execution_state);",
    )?;
    if legacy {
        db.execute_batch(
            "ALTER TABLE local_runs RENAME TO legacy_runs;
             ALTER TABLE run_outbox ADD COLUMN record_kind TEXT NOT NULL DEFAULT 'run';",
        )?;
    }
    db.execute_batch(
        "CREATE TABLE local_runs (
            id TEXT PRIMARY KEY,
            assignment_id TEXT NOT NULL REFERENCES received_assignments(id),
            state TEXT NOT NULL,
            thread_id TEXT,
            turn_id TEXT,
            process_pid INTEGER,
            process_start TEXT
         );
         CREATE TABLE IF NOT EXISTS run_outbox (
            id TEXT PRIMARY KEY,
            assignment_id TEXT NOT NULL REFERENCES received_assignments(id),
            observation TEXT NOT NULL,
            acknowledged INTEGER NOT NULL DEFAULT 0,
            record_kind TEXT NOT NULL DEFAULT 'run'
         );
         CREATE INDEX IF NOT EXISTS unsent_runs ON run_outbox(acknowledged) WHERE acknowledged = 0;",
    )?;
    if legacy {
        db.execute_batch(
            "INSERT INTO local_runs SELECT * FROM legacy_runs ORDER BY rowid;
             UPDATE received_assignments AS a
                SET execution_state = coalesce((SELECT CASE WHEN state = 'stopped'
                    THEN 'finished' ELSE 'active' END FROM legacy_runs WHERE assignment_id = a.id), execution_state)
                WHERE execution_state = 'queued';
             DROP TABLE legacy_runs;",
        )?;
    }
    db.execute_batch(
        "CREATE INDEX local_run_state ON local_runs(state);
         CREATE UNIQUE INDEX local_active_assignment ON local_runs(assignment_id)
             WHERE state IN ('prepared', 'running');",
    )?;
    coordination::create_tables(db)?;
    migrate_waits(db)?;
    super::control::migrate(db)?;
    super::handoff::migrate(db)?;
    super::reclaim::migrate(db)?;
    migrate_app_servers(db)?;
    migrate_native_context(db)?;
    migrate_shared_reviews(db)?;
    migrate_native_handoff(db)?;
    migrate_category_choices(db)?;
    super::issue_steer::create_tables(db)?;
    coordination::migrate_input_order(db)?;
    migrate_review_claims(db)?;
    Ok(())
}

fn migrate_category_choices(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS run_category_choices (
             run_id TEXT PRIMARY KEY REFERENCES local_runs(id) ON DELETE CASCADE,
             choices TEXT NOT NULL
         );
         PRAGMA user_version = 10;",
    )?;
    Ok(())
}

fn migrate_native_handoff(db: &Connection) -> Result<()> {
    db.execute_batch(
        "ALTER TABLE local_runs ADD COLUMN native_execution TEXT;
         ALTER TABLE local_runs ADD COLUMN native_terminal INTEGER NOT NULL DEFAULT 0;",
    )?;
    db.pragma_update(None, "user_version", 9)?;
    Ok(())
}

fn migrate_shared_reviews(db: &Connection) -> Result<()> {
    db.execute_batch("ALTER TABLE local_runs ADD COLUMN workspace_stamp TEXT;")?;
    // v7 used the hard retention bit for both kinds of wait. Preserve all
    // external waits, including the ones already queued or assigned in handoff.
    let retained = {
        let mut query = db.prepare("SELECT id FROM received_assignments WHERE retains_workspace = 1 AND execution_state != 'waiting_external'")?;
        query
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for id in retained {
        if !coordination::waiting_for_external(db, &id)? {
            db.execute(
                "UPDATE received_assignments SET retains_workspace = 0 WHERE id = ?1",
                [&id],
            )?;
        }
    }
    db.pragma_update(None, "user_version", 8)?;
    Ok(())
}

fn migrate_native_context(db: &Connection) -> Result<()> {
    db.execute_batch(
        "ALTER TABLE local_runs ADD COLUMN native_context TEXT;
        ALTER TABLE local_runs ADD COLUMN app_server TEXT;
        ALTER TABLE local_runs ADD COLUMN resume_guard TEXT;
        ALTER TABLE local_runs ADD COLUMN resume_retry_at INTEGER NOT NULL DEFAULT 0;
        CREATE INDEX local_runs_by_assignment ON local_runs(assignment_id);",
    )?;
    db.pragma_update(None, "user_version", 7)?;
    Ok(())
}

fn migrate_review_claims(db: &Connection) -> Result<()> {
    // The assignment contract is immutable. A queued re-review takes its
    // author from the latest request, even before a Run claims that input.
    // Preserve explicit legacy paths used by recovery and reassignment, just
    // as TaskAssignment::workspace_path does.
    db.execute_batch(
        "DROP VIEW IF EXISTS local_workspace_claims;
         DROP VIEW IF EXISTS local_workspace_paths;
         CREATE VIEW local_workspace_paths AS
         SELECT a.id, a.task_id, a.execution_state, a.retains_workspace,
                a.binding->>'author_task_id' AS author_task,
                a.binding->>'request_id' AS review_request,
                CASE WHEN substr(a.contract->>'workspace_key', 1, 6) = 'tasks/' THEN a.contract->>'workspace_key'
                     ELSE coalesce('workspaces/' || coalesce(a.contract->>'workspace_key',
                                                            a.contract->>'root_issue_id',
                                                            a.contract->>'parent_issue_id'),
                                   'tasks/' || a.task_id) END AS own_path,
                a.binding->>'author_workspace' AS bound_path
           FROM (
                SELECT original.*, CASE WHEN original.contract->'review' IS NOT NULL THEN
                    coalesce((SELECT i.payload->'review' FROM local_issue_inputs i
                              WHERE i.assignment_id = original.id AND i.payload->>'kind' = 'review_requested'
                              ORDER BY coalesce(i.order_seq, 0) DESC, i.rowid DESC LIMIT 1),
                             original.contract->'review') END AS binding
                FROM received_assignments original
           ) a;
         CREATE VIEW local_workspace_claims AS
         SELECT a.*, CASE WHEN a.author_task IS NULL THEN a.own_path ELSE coalesce(a.bound_path, (
                    SELECT author.own_path FROM local_workspace_paths author
                    WHERE author.task_id = a.author_task AND author.execution_state NOT IN ('rejected','handed_off')
                    ORDER BY author.id LIMIT 1
                )) END AS path,
                (a.execution_state IN ('waiting','waiting_external','queued') AND EXISTS(
                    SELECT 1 FROM local_task_intents o
                     WHERE o.assignment_id = a.id AND json_extract(o.operation, '$.action.kind') = 'request_review'
                       AND NOT EXISTS(SELECT 1 FROM local_work_operations c WHERE c.assignment_id = a.id
                         AND c.rowid > o.rowid AND json_extract(c.operation, '$.action.kind') = 'close_issue')
                       AND NOT EXISTS(SELECT 1 FROM local_issue_inputs i WHERE i.assignment_id = a.id
                         AND i.run_id IS NOT NULL AND json_extract(i.payload, '$.kind') = 'review_finished'
                         AND json_extract(i.payload, '$.review.request_id') = o.id)
                )) AS pending_review,
                EXISTS(SELECT 1 FROM json_each(original.contract, '$.handoff.operations') o
                       WHERE o.value->'action'->>'kind' = 'request_review'
                         AND NOT EXISTS(SELECT 1 FROM local_workspace_paths reviewer
                           WHERE reviewer.task_id = o.value->'action'->>'task_id' AND reviewer.author_task = a.task_id
                             AND reviewer.review_request = o.value->>'operation_id'
                             AND reviewer.execution_state NOT IN ('rejected','handed_off','cancelled'))
                         AND NOT EXISTS(SELECT 1 FROM local_issue_inputs i WHERE i.assignment_id = a.id
                           AND i.payload->>'kind' = 'review_finished'
                           AND i.payload->'review'->>'request_id' = o.value->>'operation_id')) AS awaiting_review_placement
           FROM local_workspace_paths a JOIN received_assignments original ON original.id = a.id;
         PRAGMA user_version = 13;",
    )?;
    Ok(())
}

fn migrate_app_servers(db: &Connection) -> Result<()> {
    db.execute_batch("ALTER TABLE received_assignments ADD COLUMN app_server TEXT;")?;
    db.pragma_update(None, "user_version", 6)?;
    Ok(())
}

fn migrate_waits(db: &Connection) -> Result<()> {
    db.execute_batch(
        "ALTER TABLE received_assignments ADD COLUMN retains_workspace INTEGER NOT NULL DEFAULT 0;",
    )?;
    db.pragma_update(None, "user_version", 2)?;
    Ok(())
}

fn ready_assignment(db: &Connection) -> Result<Option<String>> {
    // A successor can receive the author's wake before Server has its claim
    // receipt and can place the Reviewer. Hold the author until the exact
    // round is placed locally or settles without one, whatever woke it.
    Ok(db.query_row(
            "SELECT a.id FROM local_workspace_claims a JOIN received_assignments original ON original.id = a.id
               WHERE a.execution_state = 'queued' AND NOT a.awaiting_review_placement
                 AND NOT EXISTS (SELECT 1 FROM local_workspace_claims holder
                    WHERE holder.id != a.id AND holder.path = a.path AND (
                        holder.execution_state = 'active'
                        OR (holder.retains_workspace = 1 AND holder.task_id IS NOT a.author_task)
                        OR (holder.pending_review AND holder.task_id IS NOT a.author_task)
                        OR (holder.execution_state = 'queued' AND holder.author_task = a.task_id
                            AND a.pending_review)
                    ))
               ORDER BY original.rowid LIMIT 1",
            [],
            |row| row.get::<_, String>(0),
    ).optional()?)
}

#[cfg(test)]
#[test]
fn migrated_claims_allow_only_the_current_bound_reviewer_through_an_external_wait() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(
        r#"PRAGMA user_version = 12;
         CREATE TABLE received_assignments(id, task_id, contract, execution_state, retains_workspace);
         CREATE TABLE local_issue_inputs(id, assignment_id, payload, run_id, order_seq);
         CREATE TABLE local_task_intents(id, assignment_id, operation);
         CREATE TABLE local_work_operations(assignment_id, operation);
         CREATE VIEW local_workspace_paths AS SELECT id, contract->'review'->>'author_task_id' AS author_task
            FROM received_assignments;
         CREATE VIEW local_workspace_claims AS SELECT * FROM local_workspace_paths;
         INSERT INTO received_assignments VALUES
            ('legacy','legacy-task','{}','waiting_external',1),
            ('legacy-reassigned','reassigned-task','{"workspace_key":"tasks/legacy-task"}','queued',0),
            ('old','t1','{"workspace_key":"shared"}','finished',0),
            ('author','t2','{"workspace_key":"shared"}','waiting_external',1),
            ('other','child','{"root_issue_id":"shared","parent_issue_id":"nested"}','queued',0),
            ('reviewer','review','{"review":{"author_task_id":"t1","author_workspace":"workspaces/shared"}}','queued',0);
         INSERT INTO local_task_intents VALUES
            ('round2','author','{"action":{"kind":"request_review"}}');"#,
    )?;
    create_tables(&db)?;
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?,
        13
    );
    let store = Store(db, None);
    let db = &store.0;
    assert_eq!(ready_assignment(db)?, None);
    assert_eq!(store.unfinished()?, 0);
    db.execute_batch(
        r#"INSERT INTO local_issue_inputs VALUES
                ('round2','reviewer','{"kind":"review_requested","review":{"request_id":"round2","author_task_id":"t2","author_workspace":"workspaces/shared"}}',NULL,2),
                ('round1','reviewer','{"kind":"review_requested","review":{"request_id":"round1","author_task_id":"t1","author_workspace":"workspaces/shared"}}','earlier',1);"#,
    )?;
    let enqueue = |state| {
        db.execute(
            "UPDATE received_assignments SET execution_state=?1 WHERE id='author'",
            [state],
        )
    };
    let reviewer = Some("reviewer".into());
    assert_eq!(ready_assignment(db)?, reviewer);
    assert_eq!(store.unfinished()?, 1);
    enqueue("active")?;
    assert_eq!(ready_assignment(db)?, None);
    enqueue("queued")?;
    assert_eq!(ready_assignment(db)?, reviewer);
    assert_eq!(store.unfinished()?, 1);
    db.execute(
        "UPDATE received_assignments SET execution_state='active' WHERE id='reviewer'",
        [],
    )?;
    assert_eq!(ready_assignment(db)?, None);
    db.execute(
        "UPDATE received_assignments SET execution_state='finished' WHERE id='reviewer'",
        [],
    )?;
    assert_eq!(ready_assignment(db)?.as_deref(), Some("author"));
    db.execute_batch(
        r#"UPDATE received_assignments SET contract=json_set(contract, '$.handoff',
              json('{"operations":[{"operation_id":"round2","action":{"kind":"request_review","task_id":"review"}}]}'))
              WHERE id='author';
           DELETE FROM received_assignments WHERE id='reviewer';
           INSERT INTO local_issue_inputs VALUES
              ('earlier-result','author','{"kind":"review_finished","review":{"request_id":"round1"}}',NULL,3);"#,
    )?;
    assert_eq!(ready_assignment(db)?, None);
    assert_eq!(store.unfinished()?, 0);
    db.execute(
        r#"INSERT INTO received_assignments VALUES
               ('reviewer','review','{"review":{"author_task_id":"t1","author_workspace":"workspaces/shared"}}','queued',0)"#,
        [],
    )?;
    assert_eq!(ready_assignment(db)?, reviewer);
    db.execute(
        "UPDATE received_assignments SET execution_state='waiting' WHERE id='reviewer'",
        [],
    )?;
    assert_eq!(ready_assignment(db)?.as_deref(), Some("author"));
    db.execute(
        "UPDATE received_assignments SET execution_state='cancelled' WHERE id='reviewer'",
        [],
    )?;
    assert_eq!(ready_assignment(db)?, None);
    db.execute(
        r#"INSERT INTO local_issue_inputs VALUES
            ('settled','author','{"kind":"review_finished","review":{"request_id":"round2"}}',NULL,4)"#,
        [],
    )?;
    assert_eq!(ready_assignment(db)?.as_deref(), Some("author"));
    assert_eq!(store.unfinished()?, 1);
    Ok(())
}

impl Store {
    /// Older Runner generations can retain their database without a thread
    /// index. Only use a sibling ledger from the per-generation layout.
    pub fn retained_turn_home(
        &self,
        reader: &str,
        host: &str,
        origin: &str,
        run: &str,
        native: &protocol::NativeTurnRef,
    ) -> anyhow::Result<Option<String>> {
        let Some(path) = self.0.path().map(std::path::Path::new) else {
            return Ok(None);
        };
        if !protocol::valid_id(origin)
            || path.file_name() != Some(std::ffi::OsStr::new(&format!("{reader}.sqlite")))
        {
            return Ok(None);
        }
        let source = path.with_file_name(format!("{origin}.sqlite"));
        match source.symlink_metadata() {
            Ok(meta) if meta.is_file() => (),
            Ok(_) => return Ok(None),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err.into()),
        }
        let db = rusqlite::Connection::open_with_flags(
            source,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        Ok(db.query_row(
            "SELECT r.app_server->>'codex_home' FROM runner_instance i JOIN local_runs r ON r.id=?3
             WHERE i.singleton=1 AND i.runner_id=?1 AND i.host_id=?2 AND r.thread_id=?4 AND r.turn_id=?5",
            rusqlite::params![origin,host,run,native.thread_id,native.turn_id],
            |row| row.get::<_,Option<String>>(0),
        ).optional()?.flatten())
    }

    pub(crate) fn owner_original_stopped(&self, runner: &str, run: &str) -> Result<bool> {
        Ok(self.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM local_runs r JOIN received_assignments a ON a.id=r.assignment_id
               WHERE r.id=?1 AND r.state='stopped' AND a.contract->'placement'->>'runner_id'=?2)",
            params![run, runner], |row| row.get(0),
        )?)
    }

    pub fn native_turn(&self, run: &str) -> Result<Option<(String, String, Option<AppServer>)>> {
        self.0
            .query_row(
                "SELECT r.thread_id, r.turn_id,
                        CASE WHEN r.native_context IS NULL THEN a.app_server ELSE r.app_server END FROM local_runs r
                 JOIN received_assignments a ON a.id = r.assignment_id
                 WHERE r.id = ?1 AND r.thread_id IS NOT NULL AND r.turn_id IS NOT NULL",
                [run],
                |row| Ok((row.get(0)?, row.get(1)?, row.get::<_, Option<String>>(2)?)),
            )
            .optional()?
            .map(|(thread, turn, app)| {
                Ok((
                    thread,
                    turn,
                    app.as_deref().map(serde_json::from_str).transpose()?,
                ))
            })
            .transpose()
    }

    pub fn native_turn_active(&self, run: &str) -> Result<bool> {
        Ok(self.0.query_row(
            "SELECT state IN ('prepared', 'running') FROM local_runs WHERE id = ?1",
            [run],
            |row| row.get(0),
        )?)
    }

    pub fn active_runs(&self) -> Result<Vec<String>> {
        let mut query = self.0.prepare(
            "SELECT id FROM local_runs WHERE state IN ('prepared', 'running') ORDER BY rowid",
        )?;
        Ok(query
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn next_queued_run(&mut self, slot_limit: u32) -> Result<Option<LocalRun>> {
        // Idle and blocked queues need no writer. Recheck under the same
        // transaction that installs the exclusive Run.
        let can_start = |db: &Connection| -> rusqlite::Result<bool> {
            db.query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM local_drain)
                    AND (SELECT count(*) FROM local_runs WHERE state IN ('prepared', 'running'))
                        < min(?1, coalesce((SELECT slots FROM local_execution_limit), ?1))",
                [slot_limit],
                |row| row.get(0),
            )
        };
        if !can_start(&self.0)? || ready_assignment(&self.0)?.is_none() {
            return Ok(None);
        }
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !can_start(&tx)? {
            return Ok(None);
        }
        let Some(assignment_id) = ready_assignment(&tx)? else {
            return Ok(None);
        };

        let acquired = tx.execute(
            "UPDATE received_assignments SET execution_state = 'active'
              WHERE id = ?1 AND execution_state = 'queued'",
            [&assignment_id],
        )?;
        if acquired == 0 {
            return Ok(None);
        }
        let id = protocol::new_id();
        tx.execute(
            "INSERT INTO local_runs (id, assignment_id, state) VALUES (?1, ?2, 'prepared')",
            params![id, assignment_id],
        )?;
        // Claim the entire pending set. load_run reads it in Server intake order.
        tx.execute(
            "UPDATE local_issue_inputs SET run_id = ?1 WHERE assignment_id = ?2 AND run_id IS NULL",
            params![id, assignment_id],
        )?;
        tx.commit()?;
        self.load_run(&id).map(Some)
    }

    pub(crate) fn run_category_choices(&self, id: &str) -> Result<serde_json::Value> {
        let tx = rusqlite::Transaction::new_unchecked(
            &self.0,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let choices: String = match self
            .0
            .query_row(
                "SELECT choices FROM run_category_choices WHERE run_id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()?
        {
            Some(saved) => saved,
            None => {
                let choices = protocol::selection_choices(
                    &self.agent_categories()?,
                    self.capabilities()?,
                    false,
                );
                self.0.query_row(
                    "INSERT INTO run_category_choices VALUES (?1, ?2)
                     ON CONFLICT(run_id) DO UPDATE SET choices = run_category_choices.choices
                     RETURNING choices",
                    params![id, choices.to_string()],
                    |row| row.get(0),
                )?
            }
        };
        tx.commit()?;
        Ok(serde_json::from_str(&choices)?)
    }

    pub fn load_run(&self, id: &str) -> Result<LocalRun> {
        let (contract, repositories, thread_id, turn_id, process, app, resume_guard, resume_retry_at,
            native_execution) = self.0.query_row(
            "SELECT a.contract, a.repositories, r.thread_id, r.turn_id, r.process_pid, r.process_start,
                    CASE WHEN r.native_context IS NULL THEN a.app_server ELSE r.app_server END,
                    r.resume_guard, r.resume_retry_at, r.native_execution
             FROM local_runs r JOIN received_assignments a ON a.id = r.assignment_id
             WHERE r.id = ?1", [id],
            |row| {
                let process = match row.get::<_, Option<u32>>(4)? {
                    Some(pid) => Some(ProcessIdentity { pid, started_at: row.get(5)? }),
                    None => None,
                };
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get(2)?, row.get(3)?, process,
                    row.get::<_, Option<String>>(6)?, row.get(7)?, row.get(8)?,
                    row.get::<_, Option<String>>(9)?))
            },
        )?;
        let mut assignment: TaskAssignment = serde_json::from_str(&contract)?;
        if assignment.review.is_some() {
            let request = self.0.query_row(
                "SELECT i.payload FROM local_issue_inputs i JOIN local_runs prior ON prior.id = i.run_id
                   JOIN local_runs r ON r.id = ?1 AND r.assignment_id = prior.assignment_id
                   WHERE prior.rowid <= r.rowid AND json_extract(i.payload, '$.kind') = 'review_requested'
                   ORDER BY prior.rowid DESC, coalesce(i.order_seq, 0) DESC, i.rowid DESC LIMIT 1",
                [id], |row| row.get::<_, String>(0),
            ).optional()?;
            if let Some(request) = request {
                let input: IssueInput = serde_json::from_str(&request)?;
                if let protocol::IssueInputCause::ReviewRequested { review, base_refs } =
                    input.cause
                {
                    assignment.work.objective = format!(
                        "Independently review {}. Scope: {}.",
                        review.candidate, review.scope
                    );
                    assignment.work.repo_ids = base_refs.keys().cloned().collect();
                    assignment.work.base_refs = base_refs;
                    assignment.review = Some(review);
                }
            }
        }
        let author_workspace = if let Some(review) = &assignment.review {
            self.0.query_row(
                "SELECT p.own_path, coalesce((
                       SELECT r.workspace_stamp FROM local_runs r WHERE r.assignment_id = a.id AND r.turn_id IS NOT NULL
                       ORDER BY r.rowid DESC LIMIT 1
                     ), json_extract(a.contract, '$.handoff.workspace_stamp'))
                   FROM local_workspace_paths p JOIN received_assignments a ON a.id = p.id
                   WHERE p.task_id = ?1 AND json_extract(a.contract, '$.issue_id') = ?2
                     AND a.execution_state NOT IN ('rejected','handed_off','active')
                     AND (EXISTS(SELECT 1 FROM local_runs r WHERE r.assignment_id = a.id AND r.turn_id IS NOT NULL)
                          OR json_extract(a.contract, '$.handoff') IS NOT NULL)
                   ORDER BY a.rowid DESC LIMIT 1",
                params![review.author_task_id, review.author_issue_id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
            ).optional()?.filter(|(path, _)| review.author_workspace.as_ref().is_none_or(|bound| bound == path))
        } else {
            None
        };
        let (review_workspace, stamp) =
            author_workspace.map_or((None, None), |(path, stamp)| (Some(path), stamp));
        Ok(LocalRun {
            id: id.to_owned(),
            assignment,
            repos: serde_json::from_str(&repositories)?,
            thread_id,
            turn_id,
            process,
            app_server: app.as_deref().map(serde_json::from_str).transpose()?,
            inputs: coordination::run_inputs(&self.0, id)?,
            resume_guard,
            resume_retry_at,
            native_execution: native_execution
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?,
            review_workspace,
            author_workspace_stamp: stamp.as_deref().map(serde_json::from_str).transpose()?,
        })
    }

    pub fn reusable_thread(&self, run: &LocalRun, native_context: &str) -> Result<Option<String>> {
        // Only the immediately preceding execution of this assignment can
        // supply a candidate, and only with a recorded stop and turn.
        let previous = self
            .0
            .query_row(
                &format!(
                    "SELECT {COMPLETED_NATIVE_TURN}, thread_id, native_context FROM local_runs r
             WHERE assignment_id = ?1 AND id != ?2 AND (NOT ?3 OR turn_id IS NOT NULL)
             ORDER BY rowid DESC LIMIT 1"
                ),
                params![
                    run.assignment.placement.assignment_id,
                    run.id,
                    run.assignment.review.is_some()
                ],
                |row| {
                    Ok((
                        row.get::<_, bool>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()?;
        Ok(previous.and_then(|(completed, thread, context)| {
            (completed && context.as_deref() == Some(native_context))
                .then_some(thread)
                .flatten()
        }))
    }

    /// Never resurrect a transfer's older thread after a local Run selected
    /// a different one.
    pub fn incoming_thread<'a>(
        &self,
        run: &'a LocalRun,
    ) -> Result<Option<&'a protocol::NativeThreadBinding>> {
        let binding = run
            .assignment
            .handoff
            .as_ref()
            .and_then(|handoff| handoff.native_thread.as_ref());
        if binding.is_none() || self.has_earlier_run(run)? {
            return Ok(None);
        }
        Ok(binding)
    }

    pub(crate) fn has_earlier_run(&self, run: &LocalRun) -> Result<bool> {
        Ok(self.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM local_runs WHERE assignment_id = ?1 AND id != ?2)",
            params![run.assignment.placement.assignment_id, run.id],
            |row| row.get(0),
        )?)
    }

    /// An Owner follow-up starts with a new assignment but can extend a
    /// verified thread from this Issue. A later Run of this assignment uses
    /// the ordinary same-Task path, never a stale cross-Task snapshot.
    pub fn followup_threads(&self, run: &LocalRun) -> Result<Vec<protocol::NativeThreadBinding>> {
        let Some(followup) = &run.assignment.followup else {
            return Ok(Vec::new());
        };
        if followup.native_candidates.is_empty()
            || run.assignment.review.is_some()
            || self.has_earlier_run(run)?
        {
            return Ok(Vec::new());
        }
        let mut local = self.0.prepare_cached(&format!(
            "SELECT r.id, r.turn_id, r.native_execution, {COMPLETED_NATIVE_TURN}, r.native_terminal
             FROM local_runs r JOIN received_assignments a ON a.id = r.assignment_id
             WHERE r.thread_id = ?1 AND r.id != ?2
               AND json_extract(a.contract, '$.issue_id') = ?3
               AND json_extract(a.contract, '$.placement.agent.id') = ?4
             ORDER BY r.rowid DESC LIMIT 1",
        ))?;
        let mut bindings = Vec::new();
        for candidate in &followup.native_candidates {
            let local_frontier = local
                .query_row(
                    params![
                        candidate.thread_id,
                        run.id,
                        run.assignment.issue_id,
                        run.assignment.placement.agent.id
                    ],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, Option<String>>(1)?,
                            row.get::<_, Option<String>>(2)?,
                            row.get::<_, bool>(3)?,
                            row.get::<_, bool>(4)?,
                        ))
                    },
                )
                .optional()?;
            let execution = match local_frontier {
                Some((id, turn, raw, true, true))
                    if id == candidate.run_id && turn.as_ref() == Some(&candidate.turn_id) =>
                {
                    match &candidate.execution {
                        Some(execution) => Some(execution.clone()),
                        None => raw.as_deref().map(serde_json::from_str).transpose()?,
                    }
                }
                // The current frontier may be on a predecessor, but never
                // override local evidence that this candidate failed or is stale.
                Some(_) => None,
                None => candidate.execution.clone(),
            };
            if let Some(execution) = execution {
                bindings.push(protocol::NativeThreadBinding {
                    run_id: candidate.run_id.clone(),
                    thread_id: candidate.thread_id.clone(),
                    turn_id: candidate.turn_id.clone(),
                    execution,
                });
            }
        }
        Ok(bindings)
    }

    pub fn retry_native_turn(&self, run_id: &str) -> Result<()> {
        ensure!(
            self.0.execute(
                "UPDATE local_runs SET resume_retry_at = unixepoch() + 2
                 WHERE id = ?1 AND state IN ('prepared','running')
                   AND process_pid IS NOT NULL AND native_execution IS NOT NULL",
                [run_id],
            )? == 1,
            "cannot reconcile the original native Run"
        );
        Ok(())
    }

    pub fn defer_active_resume(&self, run_id: &str, thread: &str) -> Result<()> {
        ensure!(
            self.0.execute(
                "UPDATE local_runs SET resume_guard = ?2, resume_retry_at = unixepoch() + 5
                 WHERE id = ?1 AND state = 'prepared' AND process_pid IS NULL
                   AND (resume_guard IS NULL OR resume_guard = ?2)",
                params![run_id, thread],
            )? == 1,
            "cannot defer the original prepared Run"
        );
        Ok(())
    }

    pub fn release_guarded_resume(&self, run_id: &str, thread: &str) -> Result<()> {
        ensure!(
            self.0.execute(
                "UPDATE local_runs SET resume_guard = NULL, resume_retry_at = unixepoch() + 1
                 WHERE id = ?1 AND state = 'prepared' AND process_pid IS NULL
                   AND resume_guard = ?2",
                params![run_id, thread],
            )? == 1,
            "cannot release the verified guarded Run"
        );
        Ok(())
    }

    pub fn guarded_native_source(
        &self,
        run: &LocalRun,
        thread: &str,
    ) -> Result<Option<GuardedNativeSource>> {
        let source = self
            .0
            .query_row(
                "SELECT r.native_execution,
                        CASE WHEN r.native_context IS NULL THEN a.app_server ELSE r.app_server END
                 FROM local_runs r JOIN received_assignments a ON a.id = r.assignment_id
                 WHERE r.id != ?1 AND r.thread_id = ?2 AND r.state = 'stopped'
                   AND r.native_execution IS NOT NULL
                 ORDER BY r.rowid DESC LIMIT 1",
                params![run.id, thread],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
            )
            .optional()?;
        source
            .map(|(execution, app_server)| {
                Ok(GuardedNativeSource {
                    execution: serde_json::from_str(&execution)?,
                    app_server: app_server
                        .as_deref()
                        .map(serde_json::from_str)
                        .transpose()?,
                })
            })
            .transpose()
    }

    pub fn completed_fetch_retry(&self, run: &str, repo: &str) -> Result<bool> {
        let result: Option<Option<String>> = self
            .0
            .query_row(
                "SELECT result FROM local_fetch_retries WHERE run_id=?1 AND repo_id=?2",
                params![run, repo],
                |r| r.get(0),
            )
            .optional()?;
        match result {
            None => Ok(false),
            Some(None) => {
                anyhow::bail!("Runner stopped before the reserved fetch retry result was saved")
            }
            Some(Some(error)) => {
                ensure!(error.is_empty(), "{error}");
                Ok(true)
            }
        }
    }

    pub fn reserve_fetch_retry(&self, run: &str, repo: &str, first_error: &str) -> Result<bool> {
        Ok(self.0.execute(
            "INSERT INTO local_fetch_retries(run_id, repo_id, first_error) VALUES (?1, ?2, ?3)
             ON CONFLICT(run_id) DO NOTHING",
            params![run, repo, first_error],
        )? == 1)
    }

    pub fn finish_fetch_retry(&self, run: &str, result: &str) -> Result<()> {
        ensure!(
            self.0.execute(
                "UPDATE local_fetch_retries SET result=?2 WHERE run_id=?1 AND result IS NULL",
                params![run, result]
            )? == 1,
            "missing fetch retry reservation"
        );
        Ok(())
    }

    pub fn retry_resume(&self, run_id: &str) -> Result<()> {
        ensure!(
            self.0.execute(
                "UPDATE local_runs SET resume_retry_at = unixepoch() + 2
              WHERE id = ?1 AND state = 'prepared' AND process_pid IS NULL",
                [run_id],
            )? == 1,
            "cannot retry the original prepared Run"
        );
        Ok(())
    }

    pub fn retry_idle_frontier(&self, run_id: &str, thread: &str) -> Result<()> {
        ensure!(
            self.0.execute(
                "UPDATE local_runs SET resume_guard = NULL, resume_retry_at = unixepoch() + 2
                 WHERE id = ?1 AND state = 'prepared' AND process_pid IS NULL
                   AND (resume_guard IS NULL OR resume_guard = ?2)",
                params![run_id, thread],
            )? == 1,
            "cannot retry the original idle frontier"
        );
        Ok(())
    }

    pub fn native_task_default(&self, task: &str) -> Result<Option<String>> {
        Ok(self
            .0
            .query_row(
                "SELECT reasoning_effort FROM local_task_defaults WHERE task_id=?1",
                [task],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn freeze_native_default(&self, task: &str, effort: &str) -> Result<()> {
        ensure!(
            !effort.trim().is_empty(),
            "native reasoning effort is empty"
        );
        self.0.execute(
            "INSERT OR IGNORE INTO local_task_defaults VALUES (?1,?2)",
            params![task, effort],
        )?;
        ensure!(
            self.native_task_default(task)?.as_deref() == Some(effort),
            "conflicting Task default reasoning effort"
        );
        Ok(())
    }

    /// A process with no thread recorded may only allocate an empty thread.
    /// Recording it before the RPC fences a retry even across Runner restart.
    pub fn begin_empty_thread(&self, run_id: &str, process: &ProcessIdentity) -> Result<()> {
        ensure!(
            self.0.execute(
                "UPDATE local_runs SET process_pid = ?2, process_start = ?3
                 WHERE id = ?1 AND state = 'prepared' AND process_pid IS NULL
                   AND thread_id IS NULL AND resume_guard IS NULL",
                params![run_id, process.pid, process.started_at],
            )? == 1,
            "cannot reserve the App Server for empty thread allocation"
        );
        Ok(())
    }

    pub fn release_empty_thread(&self, run_id: &str, process: &ProcessIdentity) -> Result<()> {
        ensure!(
            self.0.execute(
                "UPDATE local_runs SET process_pid = NULL, process_start = NULL
                 WHERE id = ?1 AND state = 'prepared' AND process_pid = ?2 AND process_start = ?3
                   AND thread_id IS NULL AND turn_id IS NULL",
                params![run_id, process.pid, process.started_at],
            )? == 1,
            "cannot release the stopped empty thread allocation process"
        );
        Ok(())
    }

    pub fn attach_process(
        &self,
        run_id: &str,
        thread_id: &str,
        process: &ProcessIdentity,
        native_context: &str,
        app_server: Option<&AppServer>,
        execution: &protocol::NativeExecutionStamp,
    ) -> Result<()> {
        ensure!(
            self.0.execute(
                "UPDATE local_runs SET thread_id = ?2, process_pid = ?3, process_start = ?4, native_context = ?5, app_server = ?6, workspace_stamp = ?7, native_execution = ?8, resume_guard = NULL, resume_retry_at = 0
             WHERE id = ?1 AND state = 'prepared' AND thread_id IS NULL
               AND (process_pid IS NULL OR (process_pid = ?3 AND process_start = ?4))",
                params![run_id, thread_id, process.pid, process.started_at, native_context,
                    app_server.map(serde_json::to_string).transpose()?, serde_json::to_string(&execution.workspace)?,
                    serde_json::to_string(execution)?],
            )? == 1,
            "original Run is already attached"
        );
        Ok(())
    }

    pub fn mark_started(
        &mut self,
        run: &LocalRun,
        turn_id: &str,
        branches: &[protocol::WorkBranch],
    ) -> Result<()> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            tx.execute(
                "UPDATE local_runs SET state = 'running', turn_id = ?2
             WHERE id = ?1 AND state = 'prepared' AND thread_id IS NOT NULL",
                params![run.id, turn_id],
            )? == 1,
            "cannot start the original Run"
        );
        let started_ms = tx.query_row(
            "SELECT CAST(unixepoch('subsec')*1000 AS INTEGER)",
            [],
            |r| r.get(0),
        )?;
        save_event(
            &tx,
            run,
            RunPhase::Started,
            branches,
            Some(started_ms),
            None,
        )?;
        super::preparation::finish_active(&tx, run, protocol::PreparationStatus::Complete)?;
        tx.commit()?;
        self.wake_sync();
        Ok(())
    }

    pub fn finish(
        &mut self,
        run: &LocalRun,
        outcome: RunOutcome,
        error: Option<String>,
        recovered_turn: Option<&str>,
        branches: &[protocol::WorkBranch],
        native_turn: Option<&codex_app::Turn>,
    ) -> Result<()> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        super::preparation::finish_active(&tx, run, protocol::PreparationStatus::Interrupted)?;
        if let Some(turn) = recovered_turn {
            ensure!(
                tx.execute(
                    "UPDATE local_runs SET turn_id = ?2 WHERE id = ?1 AND state = 'prepared'
                 AND turn_id IS NULL AND thread_id IS NOT NULL",
                    params![run.id, turn],
                )? == 1,
                "cannot attach the recovered turn"
            );
            save_event(&tx, run, RunPhase::Started, branches, None, None)?;
        }
        // Records sync in outbox order. A recovered Started must precede
        // the messages, which in turn precede the final answer in Stopped.
        if let Some(turn) = native_turn {
            coordination::stage_async_user_messages(
                &tx,
                run,
                &turn.id,
                turn.async_user_messages(),
            )?;
        }
        ensure!(
            tx.execute(
                "UPDATE local_runs SET state = 'stopped', native_terminal = ?2
             WHERE id = ?1 AND state IN ('prepared', 'running')",
                params![run.id, native_turn.is_some()],
            )? == 1,
            "cannot settle the original Run"
        );
        let assignment_id = &run.assignment.placement.assignment_id;
        let (cancelled, commands) = super::control::stopped(
            &tx,
            assignment_id,
            &run.id,
            native_turn
                .map(|turn| turn.items.as_slice())
                .unwrap_or_default(),
        )?;
        let outcome = if cancelled {
            RunOutcome::Cancelled
        } else {
            outcome
        };
        let can_continue = !cancelled && tx.query_row(
            "SELECT coalesce((SELECT operation->'action'->>'state'='open' FROM local_work_operations
             WHERE assignment_id=?1 AND operation->'action'->>'kind'='set_issue_state'
             ORDER BY rowid DESC LIMIT 1),NOT ?2)",
            params![assignment_id, run.assignment.issue_cancelled_at_assignment], |row| row.get::<_, bool>(0),
        )?;
        let waiting_for_external =
            can_continue && coordination::waiting_for_external(&tx, assignment_id)?;
        let waiting_for_attention =
            can_continue && coordination::waiting_for_attention(&tx, assignment_id)?;
        let has_unread = coordination::has_unread_input(&tx, assignment_id)?;
        let queued_input = outcome == RunOutcome::Completed && has_unread;
        let waiting_for_review =
            can_continue && coordination::waiting_for_review(&tx, assignment_id)?;
        let waiting_for_children = can_continue
            && !queued_input
            && (waiting_for_review || coordination::has_followup(&tx, assignment_id)?);
        // A successful stop can already prove same-Task queued input. Otherwise
        // do not start another native Run solely on an Attention wait that the
        // Server might already have removed. Store the raw stop and the fence
        // together, so late inputs and recovery follow the same decision.
        let fenced = waiting_for_attention
            && !waiting_for_children
            && !waiting_for_external
            && !queued_input
            && coordination::attention_wait_covered_by_withdrawals(&tx, assignment_id)?;
        if fenced {
            tx.execute(
                "INSERT INTO local_attention_stop_fences (assignment_id, run_id) VALUES (?1, ?2)",
                params![assignment_id, run.id],
            )?;
        }
        let next_state = if cancelled {
            "cancelled"
        } else if queued_input
            || !fenced
                && (waiting_for_attention || waiting_for_children || waiting_for_external)
                && has_unread
        {
            "queued"
        } else if waiting_for_external {
            "waiting_external"
        } else if waiting_for_attention || waiting_for_children {
            "waiting"
        } else {
            "finished"
        };
        tx.execute(
            "UPDATE received_assignments SET execution_state = ?2, retains_workspace = ?3 WHERE id = ?1",
            params![assignment_id, next_state, waiting_for_external],
        )?;
        let final_reply = native_turn
            .filter(|_| outcome == RunOutcome::Completed)
            .and_then(codex_app::Turn::final_reply);
        let final_reply = discussion_final(&tx, &run.id, final_reply)?;
        save_event(
            &tx,
            run,
            RunPhase::Stopped {
                outcome,
                error,
                waiting_for_children,
                waiting_for_attention,
                queued_input,
                waiting_for_external,
            },
            branches,
            None,
            final_reply,
        )?;
        for (command, state) in commands {
            super::control::finish(&tx, &command, state)?;
        }
        tx.commit()?;
        self.wake_sync();
        Ok(())
    }

    pub fn running_slots(&self) -> Result<u32> {
        let mut statement = self
            .0
            .prepare("SELECT process_pid, process_start FROM local_runs WHERE state = 'running'")?;
        let mut running = 0;
        for process in statement.query_map([], |row| {
            Ok(ProcessIdentity {
                pid: row.get(0)?,
                started_at: row.get(1)?,
            })
        })? {
            if !process?.is_stopped()? {
                running += 1;
            }
        }
        Ok(running)
    }

    pub fn records(&self) -> Result<Vec<RunnerRecord>> {
        let mut statement = self.0.prepare(
            "SELECT o.observation, o.record_kind FROM run_outbox o
             JOIN received_assignments a ON a.id = o.assignment_id
             WHERE o.acknowledged = 0 AND (a.acknowledged = 1 OR a.id IN (
                 SELECT id FROM received_assignments WHERE acknowledged = 0 ORDER BY rowid LIMIT ?1
             ))
             ORDER BY o.rowid LIMIT ?1",
        )?;
        statement
            .query_map([RUNNER_SYNC_BATCH], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .map(|row| {
                let (payload, kind) = row?;
                decode_record(&payload, &kind)
            })
            .collect()
    }
}

pub(super) fn decode_record(payload: &str, kind: &str) -> Result<RunnerRecord> {
    if kind == "run" {
        Ok(RunnerRecord::Run(serde_json::from_str(payload)?))
    } else if kind == "handoff" {
        Ok(RunnerRecord::Handoff(serde_json::from_str(payload)?))
    } else if kind == "control" {
        Ok(RunnerRecord::Control(serde_json::from_str(payload)?))
    } else if kind == "issue_steered" {
        Ok(RunnerRecord::IssueSteered(serde_json::from_str(payload)?))
    } else {
        Ok(RunnerRecord::Operation(serde_json::from_str(payload)?))
    }
}

fn discussion_final(
    db: &Connection,
    run: &str,
    final_reply: Option<String>,
) -> Result<Option<String>> {
    let Some(mut text) = final_reply else {
        return Ok(None);
    };
    let mut query = db.prepare("SELECT o.operation->'action'->>'text' FROM local_work_operations o
        WHERE (o.run_id=?1 OR o.id IN (SELECT operation_id FROM local_report_review_replays WHERE run_id=?1))
          AND o.operation->'action'->>'kind'='publish_investigation' ORDER BY o.rowid")?;
    let conclusions = query
        .query_map([run], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if conclusions.is_empty() {
        return Ok(Some(text));
    }
    // Explicit publication owns the delivery. Keep a final answer when the
    // turn still owes a response, including to a confirmed mid-turn steer.
    let unanswered: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM local_issue_inputs i
        WHERE i.run_id=?1 AND i.payload->>'kind' IN ('issue_message','attention_answered','codebase_review_comment')
        AND NOT EXISTS (SELECT 1 FROM local_work_operations o WHERE o.run_id=i.run_id
          AND o.operation->'action'->>'kind'='post_issue_message'
          AND o.operation->'action'->>'reply_to' IN (i.id,i.payload->'message'->>'id',i.payload->>'user_message_id')))",
        [run], |r| r.get(0))?;
    if !unanswered {
        return Ok(None);
    }
    // Remove a repeated conclusion block, preserving its words when they
    // occur within a new answer (for example a one-word conclusion).
    for body in conclusions {
        protocol::remove_conclusion_echo(&mut text, &body);
    }
    Ok((!text.is_empty()).then_some(text))
}

// ACK retains the original outbox rows for full reconciliation. Native
// terminal evidence proves the process stopped, not that its turn succeeded.
pub(super) const COMPLETED_NATIVE_TURN: &str = "(r.state='stopped' AND r.turn_id IS NOT NULL
    AND EXISTS(SELECT 1 FROM run_outbox e WHERE e.assignment_id=r.assignment_id
        AND e.record_kind='run' AND e.observation->>'run_id'=r.id
        AND e.observation->'phase'->>'state'='stopped'
        AND e.observation->'phase'->>'outcome'='completed'))";

fn save_event(
    db: &Connection,
    run: &LocalRun,
    phase: RunPhase,
    branches: &[protocol::WorkBranch],
    started_ms: Option<i64>,
    final_reply: Option<String>,
) -> Result<()> {
    let (thread_id, turn_id, stopped_execution) = db.query_row(
        "SELECT thread_id, turn_id,
                CASE WHEN state = 'stopped' AND native_terminal = 1 AND turn_id IS NOT NULL
                     THEN native_execution END
         FROM local_runs WHERE id = ?1",
        [&run.id],
        |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        },
    )?;
    let startup_retry = if turn_id.is_none()
        && matches!(
            phase,
            RunPhase::Stopped {
                outcome: RunOutcome::Failed,
                ..
            }
        ) {
        let first: Option<(String, bool)> = db
            .query_row(
                "SELECT first_error, result IS NULL FROM local_fetch_retries WHERE run_id=?1",
                [&run.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Some(match first {
            Some((first_error, true)) => protocol::StartupRetry::Interrupted { first_error },
            Some((first_error, false)) => protocol::StartupRetry::Retried { first_error },
            None => protocol::StartupRetry::NotRetried,
        })
    } else {
        None
    };
    let resolved_effort = if turn_id.is_some()
        && run
            .assignment
            .work
            .requirements
            .needs_native_default(&run.assignment.placement.agent)
    {
        db.query_row(
            "SELECT reasoning_effort FROM local_task_defaults WHERE task_id=?1",
            [&run.assignment.task_id],
            |r| r.get(0),
        )
        .optional()?
    } else {
        None
    };
    let event = RunObservation {
        resolved_effort,
        startup_retry,
        event_id: protocol::new_id(),
        assignment_id: run.assignment.placement.assignment_id.clone(),
        task_id: run.assignment.task_id.clone(),
        run_id: run.id.clone(),
        thread_id,
        turn_id,
        input_ids: run
            .inputs
            .iter()
            .map(|input| input.input_id.clone())
            .collect(),
        branches: branches.to_vec(),
        started_at: started_ms.map(|ms| ms / 1000),
        started_ms,
        stopped_ms: if matches!(phase, RunPhase::Stopped { .. }) {
            Some(db.query_row(
                "SELECT CAST(unixepoch('subsec')*1000 AS INTEGER)",
                [],
                |r| r.get(0),
            )?)
        } else {
            None
        },
        final_reply,
        stopped_execution: stopped_execution
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?,
        phase,
    };
    db.execute(
        "INSERT INTO run_outbox (id, assignment_id, observation) VALUES (?1, ?2, ?3)",
        params![
            event.event_id,
            event.assignment_id,
            serde_json::to_string(&event)?
        ],
    )?;
    Ok(())
}

impl Store {
    pub fn discussion_workspace_binding(
        &self,
        issue: &str,
        task: &str,
        assignment: &str,
    ) -> Result<Option<(String, protocol::WorkspaceStamp, Vec<String>)>> {
        let row = self
            .0
            .query_row(
                "SELECT p.path, coalesce((
                 SELECT r.workspace_stamp FROM local_runs r
                  WHERE r.assignment_id = a.id AND r.workspace_stamp IS NOT NULL
                  ORDER BY r.rowid DESC LIMIT 1
               ), json_extract(a.contract, '$.handoff.workspace_stamp')),
               json_extract(a.contract, '$.work.repo_ids')
               FROM local_workspace_claims p JOIN received_assignments a ON a.id = p.id
              WHERE p.task_id = ?1 AND json_extract(a.contract, '$.issue_id') = ?2 AND a.id = ?3
                AND p.path IS NOT NULL AND p.execution_state NOT IN ('rejected','handed_off')
              ORDER BY a.rowid DESC LIMIT 1",
                params![task, issue, assignment],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((path, Some(stamp), repos)) = row else {
            return Ok(None);
        };
        Ok(Some((
            path,
            serde_json::from_str(&stamp)?,
            repos
                .map(|repos| serde_json::from_str(&repos))
                .transpose()?
                .unwrap_or_default(),
        )))
    }
}

#[cfg(test)]
mod retained_history_tests {
    use super::*;

    #[test]
    fn retired_turn_requires_matching_ledger_and_recorded_identity() -> Result<()> {
        let dir = std::env::temp_dir().join(protocol::new_id());
        std::fs::create_dir(&dir)?;
        let store = Store(Connection::open(dir.join("successor.sqlite"))?, None);
        let source = Connection::open(dir.join("old.sqlite"))?;
        source.execute_batch(r#"
            CREATE TABLE runner_instance(singleton, runner_id, host_id);
            CREATE TABLE local_runs(id, thread_id, turn_id, app_server);
            INSERT INTO runner_instance VALUES(1, 'old', 'host');
            INSERT INTO local_runs VALUES('run', 'thread', 'turn', '{"codex_home":"/original/home"}');
        "#)?;
        let native = protocol::NativeTurnRef {
            thread_id: "thread".into(),
            turn_id: "turn".into(),
        };
        let read = |host, origin, run, native: &protocol::NativeTurnRef| {
            store.retained_turn_home("successor", host, origin, run, native)
        };
        assert_eq!(
            read("host", "old", "run", &native)?.as_deref(),
            Some("/original/home")
        );
        assert!(read("another", "old", "run", &native)?.is_none());
        assert!(read("host", "old", "other", &native)?.is_none());
        assert!(read("host", "missing", "run", &native)?.is_none());
        assert!(!dir.join("missing.sqlite").exists());
        assert!(
            read(
                "host",
                "old",
                "run",
                &protocol::NativeTurnRef {
                    turn_id: "other".into(),
                    ..native
                }
            )?
            .is_none()
        );
        drop(source);
        drop(store);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
}
