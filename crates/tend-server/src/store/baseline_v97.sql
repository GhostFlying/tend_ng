-- Persistent Server schema at v97. Append later upgrades in schema.rs.

CREATE TABLE chat_messages (
                 seq INTEGER PRIMARY KEY,
                 id TEXT NOT NULL UNIQUE,
                 chat_id TEXT NOT NULL,
                 text TEXT NOT NULL,
                 created_at INTEGER NOT NULL DEFAULT (unixepoch()),
                 operation_id TEXT UNIQUE,
                 reply_to TEXT REFERENCES chat_messages(id),
                 native_item_id TEXT,
                 UNIQUE(reply_to, native_item_id)
             );

CREATE TABLE router_threads (
                 chat_id TEXT PRIMARY KEY,
                 thread_id TEXT NOT NULL UNIQUE
             , tool_revision INTEGER NOT NULL DEFAULT 0, model TEXT);

CREATE TABLE issues (
            id TEXT PRIMARY KEY,
            source_seq INTEGER NOT NULL REFERENCES chat_messages(seq),
            title TEXT NOT NULL,
            objective TEXT NOT NULL
         , state TEXT NOT NULL DEFAULT 'open', parent_issue_id TEXT REFERENCES issues(id), board_stage TEXT, board_entered_at INTEGER, board_ready_at INTEGER, board_entry_key INTEGER
             GENERATED ALWAYS AS (COALESCE(board_entered_at, 0)) VIRTUAL);

CREATE TABLE tasks (
            id TEXT PRIMARY KEY,
            issue_id TEXT NOT NULL REFERENCES issues(id),
            category TEXT NOT NULL,
            status TEXT NOT NULL,
            repo_ids TEXT NOT NULL,
            required_capabilities TEXT NOT NULL
         , current_assignment TEXT REFERENCES runner_assignments(id), pinned_runner_id TEXT REFERENCES runners(id), pinned_agent_id TEXT, previous_task_id TEXT REFERENCES tasks(id), workspace_key TEXT, handoff TEXT, base_refs TEXT NOT NULL DEFAULT '{}', requested_agent TEXT);

CREATE TABLE runners (
            id TEXT PRIMARY KEY,
            host_id TEXT NOT NULL,
            profile TEXT NOT NULL,
            last_seen INTEGER NOT NULL
         , protocol INTEGER NOT NULL DEFAULT 1);

CREATE TABLE runner_assignments (
            id TEXT PRIMARY KEY,
            task_id TEXT NOT NULL REFERENCES tasks(id),
            runner_id TEXT NOT NULL REFERENCES runners(id),
            contract TEXT NOT NULL,
            state TEXT NOT NULL CHECK (state IN ('reserved', 'issued', 'accepted', 'rejected', 'revoked')),
            expires_at INTEGER NOT NULL,
            decision TEXT
         );

CREATE TABLE runner_run_events (
            id TEXT PRIMARY KEY,
            runner_id TEXT NOT NULL REFERENCES runners(id),
            observation TEXT NOT NULL
         );

CREATE TABLE task_runs (
            id TEXT PRIMARY KEY,
            assignment_id TEXT NOT NULL REFERENCES runner_assignments(id),
            task_id TEXT NOT NULL REFERENCES tasks(id),
            observation TEXT NOT NULL
         );

CREATE TABLE runner_operations (
            id TEXT PRIMARY KEY,
            runner_id TEXT NOT NULL REFERENCES runners(id),
            operation TEXT NOT NULL
         );

CREATE TABLE child_dispatches (
            task_id TEXT PRIMARY KEY REFERENCES tasks(id),
            operation_id TEXT NOT NULL UNIQUE REFERENCES runner_operations(id)
         );

CREATE TABLE issue_inputs (
            id TEXT PRIMARY KEY,
            task_id TEXT NOT NULL REFERENCES tasks(id),
            payload TEXT NOT NULL,
            run_id TEXT REFERENCES task_runs(id)
         , wake_at INTEGER, message_batch_id TEXT, message_due_at INTEGER, message_source_issue TEXT, review_comment_batch_key TEXT);

CREATE TABLE artifacts (
             id TEXT PRIMARY KEY REFERENCES runner_operations(id),
             issue_id TEXT NOT NULL REFERENCES issues(id),
             task_id TEXT NOT NULL REFERENCES tasks(id),
             runner_id TEXT NOT NULL REFERENCES runners(id),
             name TEXT NOT NULL,
             bytes INTEGER NOT NULL,
             available INTEGER NOT NULL DEFAULT 0,
             published INTEGER NOT NULL DEFAULT 0
         );

CREATE TABLE issue_reports (
             id TEXT PRIMARY KEY REFERENCES runner_operations(id),
             issue_id TEXT NOT NULL REFERENCES issues(id),
             summary TEXT NOT NULL
         );

CREATE TABLE report_artifacts (
             report_id TEXT NOT NULL REFERENCES issue_reports(id),
             artifact_id TEXT NOT NULL REFERENCES artifacts(id),
             PRIMARY KEY (report_id, artifact_id)
         );

CREATE TABLE chat_artifacts (
             message_id TEXT NOT NULL REFERENCES chat_messages(id),
             artifact_id TEXT NOT NULL REFERENCES artifacts(id),
             PRIMARY KEY (message_id, artifact_id)
         );

CREATE TABLE router_inputs (
             seq INTEGER PRIMARY KEY,
             chat_id TEXT NOT NULL,
             message_seq INTEGER NOT NULL REFERENCES chat_messages(seq),
             report_id TEXT UNIQUE REFERENCES issue_reports(id),
             outcome TEXT CHECK (outcome IN ('completed', 'failed')),
             error TEXT
         , attention_id TEXT REFERENCES attentions(id), external_batch TEXT REFERENCES external_route_batches(id));

CREATE TABLE router_attempts (
             seq INTEGER NOT NULL REFERENCES router_inputs(seq),
             number INTEGER NOT NULL,
             id TEXT NOT NULL UNIQUE,
             thread_id TEXT NOT NULL,
             turn_id TEXT,
             process_pid INTEGER,
             process_start TEXT,
             PRIMARY KEY (seq, number)
         );

CREATE TABLE attentions (
            id TEXT PRIMARY KEY REFERENCES runner_operations(id),
            issue_id TEXT NOT NULL REFERENCES issues(id),
            task_id TEXT NOT NULL REFERENCES tasks(id),
            source_seq INTEGER NOT NULL REFERENCES chat_messages(seq),
            request TEXT NOT NULL,
            question_seq INTEGER UNIQUE REFERENCES chat_messages(seq),
            answer_seq INTEGER REFERENCES chat_messages(seq),
            answer_input_id TEXT UNIQUE REFERENCES issue_inputs(id),
            answer TEXT
         , withdrawal_operation_id TEXT REFERENCES runner_operations(id));

CREATE TABLE issue_activity (
             seq INTEGER PRIMARY KEY,
             chat_id TEXT NOT NULL,
             issue_id TEXT NOT NULL REFERENCES issues(id),
             task_id TEXT REFERENCES tasks(id),
             previous TEXT NOT NULL,
             current TEXT NOT NULL,
             changed_at INTEGER NOT NULL DEFAULT (unixepoch())
         );

CREATE TABLE "pulls" (
             url TEXT PRIMARY KEY,
             repository TEXT NOT NULL,
             number INTEGER NOT NULL,
             due_at INTEGER DEFAULT (unixepoch()),
             facts TEXT,
             observed_at INTEGER,
             observation_error TEXT
         , provider TEXT NOT NULL DEFAULT 'github'
           CHECK (provider IN ('github', 'codebase')));

CREATE TABLE issue_pulls (
             issue_id TEXT NOT NULL REFERENCES issues(id),
             url TEXT NOT NULL REFERENCES "pulls"(url),
             PRIMARY KEY (issue_id, url)
         );

CREATE TABLE pull_link_requests (
             operation_id TEXT PRIMARY KEY,
             issue_id TEXT NOT NULL,
             url TEXT NOT NULL,
             FOREIGN KEY (issue_id, url) REFERENCES issue_pulls(issue_id, url)
         );

CREATE TABLE pull_discoveries (
            operation_id TEXT PRIMARY KEY,
            issue_id TEXT NOT NULL REFERENCES issues(id),
            task_id TEXT NOT NULL,
            automatic INTEGER NOT NULL,
            state TEXT NOT NULL,
            branches TEXT NOT NULL,
            results TEXT NOT NULL DEFAULT '[]'
         );

CREATE TABLE external_facts (
             id TEXT PRIMARY KEY, url TEXT NOT NULL REFERENCES "pulls"(url),
             fact TEXT NOT NULL, error TEXT, observed_at INTEGER NOT NULL DEFAULT (unixepoch())
         );

CREATE TABLE external_latest (
             url TEXT NOT NULL REFERENCES "pulls"(url), stream TEXT NOT NULL,
             fact_id TEXT NOT NULL REFERENCES external_facts(id), PRIMARY KEY(url, stream)
         );

CREATE TABLE external_watches (
             id TEXT PRIMARY KEY, issue_id TEXT NOT NULL REFERENCES issues(id),
             task_id TEXT NOT NULL REFERENCES tasks(id), url TEXT NOT NULL REFERENCES "pulls"(url),
             condition TEXT NOT NULL, mode TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'active'
         , route_id TEXT REFERENCES external_routes(id), origin_issue TEXT REFERENCES issues(id));

CREATE TABLE external_batches (
             task_id TEXT PRIMARY KEY REFERENCES tasks(id), due_at INTEGER NOT NULL
         );

CREATE TABLE external_deliveries (
             id TEXT PRIMARY KEY, watch_id TEXT NOT NULL REFERENCES external_watches(id),
             fact_id TEXT NOT NULL REFERENCES external_facts(id), released_at INTEGER,
             UNIQUE(watch_id, fact_id)
         );

CREATE TABLE task_controls (
            id TEXT PRIMARY KEY, task_id TEXT NOT NULL REFERENCES tasks(id),
            assignment_id TEXT REFERENCES runner_assignments(id), run_id TEXT,
            action TEXT NOT NULL, state TEXT NOT NULL
         );

CREATE TABLE issue_transitions (
            id TEXT PRIMARY KEY, issue_id TEXT NOT NULL REFERENCES issues(id), state TEXT NOT NULL, reason TEXT NOT NULL
         );

CREATE TABLE runner_replacements (
            predecessor TEXT PRIMARY KEY REFERENCES runners(id),
            successor TEXT NOT NULL REFERENCES runners(id), drained_at INTEGER, retired_at INTEGER
         , slot_budget INTEGER NOT NULL DEFAULT 0, occupied_slots INTEGER NOT NULL DEFAULT 0);

CREATE TABLE handoff_roots (root_id TEXT PRIMARY KEY REFERENCES issues(id), runner_id TEXT NOT NULL REFERENCES runners(id));

CREATE TABLE runner_handoff_proofs (id TEXT PRIMARY KEY, predecessor TEXT NOT NULL, proof TEXT NOT NULL);

CREATE TABLE issue_reviews (
            operation_id TEXT PRIMARY KEY REFERENCES runner_operations(id),
            issue_id TEXT NOT NULL REFERENCES issues(id),
            run_id TEXT NOT NULL REFERENCES task_runs(id)
         );

CREATE TABLE workspace_reclaims (
            id TEXT PRIMARY KEY, issue_id TEXT NOT NULL REFERENCES issues(id),
            runner_id TEXT NOT NULL REFERENCES runners(id), keys TEXT NOT NULL, receipt TEXT
         );

CREATE TABLE external_routes (
           id TEXT PRIMARY KEY, message_seq INTEGER NOT NULL REFERENCES chat_messages(seq),
           url TEXT NOT NULL REFERENCES "pulls"(url), condition TEXT NOT NULL,
           mode TEXT NOT NULL CHECK(mode IN ('optional', 'required'))
         );

CREATE TABLE external_route_batches (
           id TEXT PRIMARY KEY, chat_id TEXT NOT NULL, due_at INTEGER NOT NULL, released_at INTEGER
         );

CREATE TABLE external_route_deliveries (
           id TEXT PRIMARY KEY, route_id TEXT NOT NULL REFERENCES external_routes(id),
           fact_id TEXT NOT NULL REFERENCES external_facts(id),
           batch_id TEXT NOT NULL REFERENCES external_route_batches(id),
           origin_issue TEXT REFERENCES issues(id), UNIQUE(route_id, fact_id)
         );

CREATE TABLE router_dispatches (
            operation_id TEXT PRIMARY KEY,
            issue_id TEXT NOT NULL UNIQUE REFERENCES issues(id),
            task_id TEXT UNIQUE REFERENCES tasks(id),
            attempt_id TEXT NOT NULL REFERENCES router_attempts(id),
            call_id TEXT NOT NULL,
            request TEXT NOT NULL,
            recorded INTEGER NOT NULL DEFAULT 0,
            UNIQUE (attempt_id, call_id)
         );

CREATE TABLE issue_short_numbers (
             number INTEGER PRIMARY KEY AUTOINCREMENT CHECK (number > 0),
             issue_id TEXT NOT NULL UNIQUE REFERENCES issues(id)
         );

CREATE TABLE proposal_versions (
             attention_id TEXT NOT NULL REFERENCES attentions(id),
             version INTEGER NOT NULL,
             operation_id TEXT NOT NULL UNIQUE REFERENCES runner_operations(id),
             report_id TEXT NOT NULL UNIQUE REFERENCES issue_reports(id),
             artifact_id TEXT NOT NULL REFERENCES artifacts(id),
             question TEXT NOT NULL,
             title TEXT NOT NULL,
             highlights TEXT NOT NULL,
             action TEXT NOT NULL,
             updated_at INTEGER NOT NULL DEFAULT (unixepoch()),
             PRIMARY KEY(attention_id, version)
         );

CREATE TABLE proposal_decisions (
             attention_id TEXT PRIMARY KEY,
             version INTEGER NOT NULL,
             input_id TEXT NOT NULL UNIQUE REFERENCES issue_inputs(id),
             decided_at INTEGER NOT NULL DEFAULT (unixepoch()),
             after_issue_seq INTEGER NOT NULL,
             FOREIGN KEY(attention_id, version) REFERENCES proposal_versions(attention_id, version)
         );

CREATE TABLE issue_report_publications (
             message_id TEXT PRIMARY KEY REFERENCES chat_messages(id),
             report_id TEXT NOT NULL REFERENCES issue_reports(id)
         );

CREATE TABLE report_revisions (
             previous_report_id TEXT NOT NULL PRIMARY KEY REFERENCES issue_reports(id),
             report_id TEXT NOT NULL UNIQUE REFERENCES issue_reports(id),
             previous_message_id TEXT NOT NULL REFERENCES issue_report_publications(message_id),
             message_id TEXT NOT NULL REFERENCES issue_report_publications(message_id),
             CHECK (previous_report_id != report_id AND previous_message_id != message_id)
         );

CREATE TABLE report_revision_receipts (
             operation_id TEXT NOT NULL PRIMARY KEY,
             previous_report_id TEXT NOT NULL REFERENCES report_revisions(previous_report_id),
             created INTEGER NOT NULL CHECK (created IN (0, 1))
         );

CREATE TABLE issue_parks (issue_id TEXT PRIMARY KEY REFERENCES issues(id));

CREATE TABLE parked_tasks (
             task_id TEXT PRIMARY KEY REFERENCES tasks(id), control_id TEXT REFERENCES task_controls(id)
         );

CREATE TABLE issue_admission_operations (
             actor TEXT NOT NULL, id TEXT NOT NULL, issue_id TEXT NOT NULL REFERENCES issues(id),
             action TEXT NOT NULL, receipt TEXT NOT NULL, PRIMARY KEY(actor, id)
         );

CREATE TABLE issue_input_order (
             seq INTEGER PRIMARY KEY, input_id TEXT NOT NULL UNIQUE
         );

CREATE TABLE issue_input_flushes (
             input_id TEXT PRIMARY KEY REFERENCES issue_inputs(id) ON DELETE CASCADE,
             flush_id TEXT NOT NULL
         );

CREATE TABLE issue_attention_replies (
            operation_id TEXT PRIMARY KEY,
            scope_issue_id TEXT NOT NULL REFERENCES issues(id),
            owner_issue_id TEXT NOT NULL REFERENCES issues(id),
            attention_id TEXT NOT NULL UNIQUE REFERENCES attentions(id),
            input_id TEXT NOT NULL UNIQUE REFERENCES issue_inputs(id)
         , received_at INTEGER, feishu_local_id TEXT);

CREATE TABLE web_sessions (
             id_digest BLOB PRIMARY KEY NOT NULL CHECK(length(id_digest) = 32),
             credential_generation BLOB NOT NULL CHECK(length(credential_generation) = 32),
             origin TEXT NOT NULL,
             expires_at INTEGER NOT NULL
         ) WITHOUT ROWID;

CREATE TABLE tend_reviews (
            request_id TEXT PRIMARY KEY REFERENCES runner_operations(id),
            author_issue_id TEXT NOT NULL REFERENCES issues(id),
            author_task_id TEXT NOT NULL REFERENCES tasks(id),
            review_issue_id TEXT NOT NULL REFERENCES issues(id),
            review_task_id TEXT NOT NULL REFERENCES tasks(id),
            candidate TEXT NOT NULL,
            scope TEXT NOT NULL,
            result_input_id TEXT UNIQUE REFERENCES issue_inputs(id),
            author_workspace TEXT
         );

CREATE TABLE discussions (
            chat_id TEXT PRIMARY KEY, operation_id TEXT NOT NULL UNIQUE, creation TEXT NOT NULL,
            title TEXT NOT NULL, origin TEXT, quoted_text TEXT,
            created_at INTEGER NOT NULL DEFAULT (unixepoch()), updated_at INTEGER NOT NULL DEFAULT (unixepoch())
         , archived INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0, 1)), title_source TEXT NOT NULL DEFAULT 'manual'
           CHECK (title_source IN ('default','prompt','manual')));

CREATE TABLE discussion_references (
            chat_id TEXT NOT NULL REFERENCES discussions(chat_id), id TEXT NOT NULL, reference TEXT NOT NULL,
            PRIMARY KEY(chat_id, id)
         );

CREATE TABLE discussion_drafts (
            id TEXT PRIMARY KEY, chat_id TEXT NOT NULL REFERENCES discussions(chat_id),
            message_id TEXT NOT NULL UNIQUE REFERENCES chat_messages(id), draft TEXT
         , manual INTEGER NOT NULL DEFAULT 0
           CHECK (manual IN (0, 1)));

CREATE TABLE discussion_handoffs (
            operation_id TEXT PRIMARY KEY, chat_id TEXT NOT NULL REFERENCES discussions(chat_id),
            draft_id TEXT NOT NULL UNIQUE REFERENCES discussion_drafts(id), intent TEXT NOT NULL,
            message_id TEXT NOT NULL UNIQUE REFERENCES chat_messages(id)
         );

CREATE TABLE issue_messages (
             seq INTEGER PRIMARY KEY,
             id TEXT NOT NULL UNIQUE,
             issue_id TEXT NOT NULL REFERENCES issues(id),
             kind TEXT NOT NULL CHECK(kind IN ('user', 'agent', 'dispatch', 'relay', 'run', 'takeover')),
             author TEXT NOT NULL,
             text TEXT NOT NULL,
             reply_to TEXT REFERENCES issue_messages(id),
             run_id TEXT REFERENCES task_runs(id),
             source_message_id TEXT REFERENCES chat_messages(id),
             forwarded_from TEXT REFERENCES issue_messages(id),
             operation_id TEXT UNIQUE,
             viewed_issue_id TEXT REFERENCES issues(id),
             created_at INTEGER DEFAULT (unixepoch()),
             dispatcher_name TEXT CHECK(dispatcher_name IS NULL OR kind = 'dispatch'),
             assignment_id TEXT UNIQUE REFERENCES runner_assignments(id),
             CHECK((kind = 'takeover') = (assignment_id IS NOT NULL))
         );

CREATE TABLE runner_auto_assignment_order (
            runner_id TEXT PRIMARY KEY NOT NULL REFERENCES runners(id),
            last_selected INTEGER NOT NULL
         );

CREATE TABLE token_issue_tree (
    ancestor TEXT NOT NULL REFERENCES issues(id),
    descendant TEXT NOT NULL REFERENCES issues(id),
    PRIMARY KEY (ancestor, descendant)
) WITHOUT ROWID;

CREATE TABLE token_issue_rollups (
    issue_id TEXT NOT NULL REFERENCES issues(id),
    scope TEXT NOT NULL CHECK (scope IN ('direct', 'subtree')),
    summary TEXT NOT NULL,
    PRIMARY KEY (issue_id, scope)
) WITHOUT ROWID;

CREATE TABLE token_runs (
    run_id TEXT NOT NULL PRIMARY KEY REFERENCES task_runs(id),
    assignment_id TEXT NOT NULL REFERENCES runner_assignments(id),
    issue_id TEXT NOT NULL REFERENCES issues(id),
    thread_id TEXT NOT NULL,
    turn_id TEXT NOT NULL,
    legacy INTEGER NOT NULL,
    tally TEXT NOT NULL,
    valid_records INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE token_requests (
    thread_id TEXT NOT NULL,
    turn_id TEXT NOT NULL,
    response_id TEXT NOT NULL,
    run_id TEXT NOT NULL REFERENCES token_runs(run_id),
    last TEXT NOT NULL,
    observed_at INTEGER NOT NULL,
    conflict TEXT, agent_occurrence_ms INTEGER,
    PRIMARY KEY (thread_id, turn_id, response_id)
) WITHOUT ROWID;

CREATE TABLE token_usage_pending (
    event_id TEXT NOT NULL PRIMARY KEY,
    run_id TEXT NOT NULL,
    runner_id TEXT NOT NULL REFERENCES runners(id),
    payload TEXT NOT NULL
);

CREATE TABLE codebase_comment_polls (
             url TEXT PRIMARY KEY REFERENCES pulls(url), due_at INTEGER NOT NULL DEFAULT (unixepoch()),
             observed_at INTEGER, error TEXT
         );

CREATE TABLE codebase_comment_links (
             issue_id TEXT NOT NULL, url TEXT NOT NULL, linked_at_ms INTEGER, baseline_at INTEGER, baseline_error TEXT,
             PRIMARY KEY(issue_id, url),
             FOREIGN KEY(issue_id, url) REFERENCES issue_pulls(issue_id, url)
         );

CREATE TABLE codebase_comment_facts (
             url TEXT NOT NULL REFERENCES codebase_comment_polls(url), comment_key TEXT NOT NULL,
             fact TEXT NOT NULL, PRIMARY KEY(url, comment_key)
         );

CREATE TABLE codebase_comment_sightings (
             issue_id TEXT NOT NULL, url TEXT NOT NULL, comment_key TEXT NOT NULL,
             input_id TEXT UNIQUE, queued_at INTEGER, window_key TEXT,
             PRIMARY KEY(issue_id, url, comment_key),
             FOREIGN KEY(issue_id, url) REFERENCES codebase_comment_links(issue_id, url),
             FOREIGN KEY(url, comment_key) REFERENCES codebase_comment_facts(url, comment_key)
         );

CREATE TABLE token_backfill_jobs (
    id TEXT PRIMARY KEY,
    request TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE TABLE token_backfill_readers (
    runner_id TEXT PRIMARY KEY REFERENCES runners(id)
);

CREATE TABLE token_backfill_items (
    id INTEGER PRIMARY KEY,
    job_id TEXT NOT NULL REFERENCES token_backfill_jobs(id),
    run_id TEXT NOT NULL REFERENCES token_runs(run_id),
    reader_id TEXT REFERENCES runners(id),
    offset INTEGER NOT NULL DEFAULT 0,
    snapshot TEXT,
    last_response TEXT,
    state TEXT NOT NULL DEFAULT 'pending',
    gap TEXT, occurrence_snapshot TEXT,
    UNIQUE (job_id, run_id)
);

CREATE TABLE token_backfill_seen (
    item INTEGER NOT NULL REFERENCES token_backfill_items(id),
    response_id TEXT NOT NULL,
    result TEXT NOT NULL,
    PRIMARY KEY (item, response_id)
) WITHOUT ROWID;

CREATE TABLE token_backfill_keys (
    thread_id TEXT NOT NULL,
    turn_id TEXT NOT NULL,
    response_id TEXT NOT NULL,
    run_id TEXT NOT NULL REFERENCES token_runs(run_id),
    job_id TEXT NOT NULL REFERENCES token_backfill_jobs(id),
    evidence TEXT NOT NULL,
    PRIMARY KEY (thread_id, turn_id, response_id)
) WITHOUT ROWID;

CREATE TABLE token_backfill_audit (
    id INTEGER PRIMARY KEY,
    job_id TEXT NOT NULL REFERENCES token_backfill_jobs(id),
    run_id TEXT NOT NULL REFERENCES token_runs(run_id),
    response_id TEXT NOT NULL,
    source TEXT NOT NULL,
    evidence TEXT NOT NULL,
    UNIQUE (job_id, run_id, response_id, source, evidence)
);

CREATE TABLE token_backfill_ambiguous (
    thread_id TEXT NOT NULL, turn_id TEXT NOT NULL, PRIMARY KEY(thread_id, turn_id)
) WITHOUT ROWID;

CREATE TABLE token_run_tallies (
    run_id TEXT NOT NULL PRIMARY KEY REFERENCES token_runs(run_id),
    tally TEXT NOT NULL, valid_records INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE token_rebuild_runs (
    run_id TEXT NOT NULL PRIMARY KEY REFERENCES token_runs(run_id),
    tally TEXT NOT NULL, valid_records INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE token_rebuild_issues (
    issue_id TEXT NOT NULL REFERENCES issues(id),
    scope TEXT NOT NULL CHECK (scope IN ('direct','subtree')),
    summary TEXT NOT NULL,
    PRIMARY KEY (issue_id, scope)
) WITHOUT ROWID;

CREATE TABLE token_rebuild_state (
    id INTEGER PRIMARY KEY CHECK(id = 1), collecting INTEGER NOT NULL
);

CREATE TABLE token_rebuild_dirty (
    run_id TEXT PRIMARY KEY REFERENCES token_runs(run_id),
    revision INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE discussion_quick_handoffs (
           operation_id TEXT PRIMARY KEY,
           draft_id TEXT NOT NULL UNIQUE REFERENCES discussion_drafts(id),
           references_snapshot TEXT NOT NULL,
           generation INTEGER NOT NULL DEFAULT 1,
           after_attempt INTEGER NOT NULL DEFAULT 0,
           native_thread_id TEXT,
           native_turn_frontier TEXT
         );

CREATE TABLE attention_report_dependencies (
            attention_id TEXT PRIMARY KEY REFERENCES attentions(id),
            report_id TEXT NOT NULL REFERENCES issue_reports(id)
         );

CREATE TABLE token_global_rollup (
             id INTEGER PRIMARY KEY CHECK (id = 1),
             summary TEXT NOT NULL
         );

CREATE TABLE feishu_scan (
            owner TEXT PRIMARY KEY, checkpoint_at INTEGER, last_success_at INTEGER,
            phase TEXT NOT NULL, gap TEXT
         );

CREATE TABLE feishu_suggestions (
            id TEXT PRIMARY KEY, owner TEXT NOT NULL, chat_id TEXT NOT NULL, topic TEXT,
            first_at INTEGER NOT NULL, last_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
            checked_at INTEGER NOT NULL DEFAULT 0, assessed_at INTEGER NOT NULL DEFAULT 0,
            ignored_material_revision INTEGER, material_revision INTEGER NOT NULL DEFAULT 1,
            context_cursor TEXT, evidence TEXT NOT NULL, assessment_state TEXT NOT NULL DEFAULT 'pending'
         , aux_first_at INTEGER, source_at INTEGER NOT NULL DEFAULT 0, source_order_until INTEGER);

CREATE TABLE feishu_mentions (
            owner TEXT NOT NULL, message_id TEXT NOT NULL, suggestion_id TEXT NOT NULL REFERENCES feishu_suggestions(id) ON DELETE CASCADE,
            created_at INTEGER NOT NULL, PRIMARY KEY(owner,message_id)
         );

CREATE TABLE feishu_discussion_snapshots (
            chat_id TEXT NOT NULL REFERENCES discussions(chat_id), suggestion_id TEXT NOT NULL,
            revision INTEGER NOT NULL, evidence TEXT NOT NULL,
            PRIMARY KEY(chat_id,suggestion_id,revision)
         );

CREATE TABLE feishu_discussion_links (
            owner TEXT NOT NULL, suggestion_id TEXT NOT NULL, chat_id TEXT NOT NULL REFERENCES discussions(chat_id),
            revision INTEGER NOT NULL, is_default INTEGER NOT NULL,
            PRIMARY KEY(owner,suggestion_id,chat_id)
         );

CREATE TABLE feishu_suggestion_aliases (
            owner TEXT NOT NULL, former_id TEXT NOT NULL,
            suggestion_id TEXT NOT NULL REFERENCES feishu_suggestions(id) ON DELETE CASCADE,
            PRIMARY KEY(owner,former_id)
         );

CREATE TABLE feishu_handoff_bridges (
            owner TEXT NOT NULL, suggestion_id TEXT NOT NULL, revision INTEGER NOT NULL,
            chat_id TEXT NOT NULL UNIQUE REFERENCES discussions(chat_id),
            PRIMARY KEY(owner,suggestion_id,revision)
         );

CREATE TABLE router_chat_feedback (
            message_seq INTEGER PRIMARY KEY REFERENCES chat_messages(seq),
            issue_id TEXT REFERENCES issues(id),
            progress_input INTEGER UNIQUE REFERENCES router_inputs(seq),
            CHECK ((issue_id IS NULL) <> (progress_input IS NULL))
         );

CREATE TABLE token_agent_attempts (
    id TEXT PRIMARY KEY NOT NULL,
    source TEXT NOT NULL,
    thread TEXT NOT NULL,
    turn TEXT,
    rollout TEXT,
    process_pid INTEGER,
    process_start TEXT,
    legacy INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE token_agent_turns (
    thread TEXT NOT NULL,
    turn TEXT NOT NULL,
    source TEXT NOT NULL,
    attempt TEXT NOT NULL REFERENCES token_agent_attempts(id),
    observed INTEGER NOT NULL DEFAULT 0,
    legacy INTEGER NOT NULL,
    PRIMARY KEY (thread, turn)
) WITHOUT ROWID;

CREATE TABLE token_agent_requests (
    thread TEXT NOT NULL,
    turn TEXT NOT NULL,
    response TEXT NOT NULL,
    meter TEXT NOT NULL,
    conflict TEXT,
    shadowed INTEGER NOT NULL,
    PRIMARY KEY (thread, turn, response),
    FOREIGN KEY (thread, turn) REFERENCES token_agent_turns(thread, turn)
) WITHOUT ROWID;

CREATE TABLE token_agent_rollups (
    source TEXT PRIMARY KEY NOT NULL,
    stats TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE token_agent_backfill (
    job TEXT NOT NULL REFERENCES token_backfill_jobs(id),
    attempt TEXT NOT NULL REFERENCES token_agent_attempts(id),
    state TEXT NOT NULL DEFAULT 'pending',
    detail TEXT,
    responses INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (job, attempt)
) WITHOUT ROWID;

CREATE TABLE discussion_progress (
            ordinal INTEGER PRIMARY KEY,
            attempt_id TEXT NOT NULL REFERENCES router_attempts(id),
            item_id TEXT NOT NULL,
            text TEXT NOT NULL,
            UNIQUE(attempt_id, item_id)
         );

CREATE TABLE token_feishu_attempt_launch (
            attempt TEXT PRIMARY KEY NOT NULL REFERENCES token_agent_attempts(id),
            codex_home TEXT NOT NULL,
            selected_model TEXT NOT NULL
         , turn_sent_ms INTEGER, turn_completed INTEGER NOT NULL DEFAULT 0) WITHOUT ROWID;

CREATE TABLE maintenance_cases (
            seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE,
            kind TEXT NOT NULL, subject TEXT NOT NULL, status TEXT NOT NULL,
            first_seen INTEGER NOT NULL, last_seen INTEGER NOT NULL, changed_at INTEGER NOT NULL,
            revision INTEGER NOT NULL, ignored_revision INTEGER,
            fault TEXT NOT NULL, followup TEXT,
            UNIQUE(kind,subject)
         );

CREATE TABLE maintenance_scan_progress (
            owner TEXT PRIMARY KEY REFERENCES feishu_scan(owner),
            advanced_at INTEGER, completed_through INTEGER, completed_at INTEGER
         );

CREATE TABLE maintenance_default_discussions (
            case_id TEXT NOT NULL REFERENCES maintenance_cases(id),
            revision INTEGER NOT NULL,
            chat_id TEXT NOT NULL UNIQUE REFERENCES discussions(chat_id),
            PRIMARY KEY(case_id,revision)
         );

CREATE TABLE maintenance_notes (
            case_id TEXT NOT NULL REFERENCES maintenance_cases(id), revision INTEGER NOT NULL,
            chat_id TEXT NOT NULL, message_id TEXT NOT NULL UNIQUE REFERENCES chat_messages(id),
            PRIMARY KEY(case_id,revision,chat_id)
         );

CREATE TABLE issue_title_changes (
             seq INTEGER PRIMARY KEY,
             issue_id TEXT NOT NULL REFERENCES issues(id),
             operation_id TEXT NOT NULL,
             runner_operation_id TEXT UNIQUE REFERENCES runner_operations(id),
             agent_id TEXT,
             old_title TEXT NOT NULL,
             new_title TEXT NOT NULL,
             changed_at INTEGER NOT NULL DEFAULT (unixepoch()),
             CHECK ((agent_id IS NULL) = (runner_operation_id IS NULL)),
             CHECK (runner_operation_id IS NULL OR runner_operation_id = operation_id)
         );

CREATE TABLE archived_chats (chat_id TEXT PRIMARY KEY NOT NULL);

CREATE TABLE agent_category_snapshot (
             singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
             catalogue TEXT NOT NULL
         );

CREATE TABLE task_agent_versions (
             task_id TEXT NOT NULL REFERENCES tasks(id),
             host_id TEXT NOT NULL,
             agent TEXT NOT NULL,
             PRIMARY KEY(task_id, host_id)
         );

CREATE TABLE issue_native_replies (
            run_id TEXT PRIMARY KEY REFERENCES task_runs(id),
            message_id TEXT NOT NULL UNIQUE REFERENCES issue_messages(id),
            user_message_ids TEXT NOT NULL,
            explicit_message_id TEXT UNIQUE REFERENCES issue_messages(id),
            result_id TEXT REFERENCES runner_operations(id)
         );

CREATE TABLE feishu_chat_rules (
            owner TEXT NOT NULL, chat_id TEXT NOT NULL, chat_name TEXT,
            ignored_at_ms INTEGER, resumed_at_ms INTEGER, version INTEGER NOT NULL, mute_until_ms INTEGER, name_excluded INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (owner, chat_id)
         ) WITHOUT ROWID;

CREATE TABLE token_feishu_rejected_native_keys (
             attempt TEXT NOT NULL REFERENCES token_agent_attempts(id),
             thread TEXT NOT NULL,
             turn TEXT NOT NULL,
             response TEXT NOT NULL,
             native_ms INTEGER,
             PRIMARY KEY (attempt, thread, turn, response)
         ) WITHOUT ROWID;

CREATE TABLE implementation_selections (
            seq INTEGER PRIMARY KEY,
            issue_id TEXT NOT NULL UNIQUE REFERENCES issues(id),
            source TEXT NOT NULL CHECK(source IN ('router','owner')),
            category TEXT NOT NULL,
            dispatched_at INTEGER NOT NULL
         );

CREATE TABLE feishu_assessment_attempts (
            attempt TEXT PRIMARY KEY REFERENCES token_agent_attempts(id) NOT NULL,
            owner TEXT NOT NULL,
            suggestion_id TEXT NOT NULL,
            revision INTEGER NOT NULL CHECK(revision > 0),
            started_at INTEGER
         , material_revision INTEGER, chat_rule_version INTEGER, recovery_proof TEXT) WITHOUT ROWID;

CREATE TABLE feishu_assessment_sessions (
             suggestion_id TEXT PRIMARY KEY REFERENCES feishu_suggestions(id) ON DELETE CASCADE,
             thread TEXT NOT NULL UNIQUE, binding TEXT NOT NULL, home_stamp TEXT NOT NULL,
             last_attempt TEXT NOT NULL REFERENCES feishu_assessment_attempts(attempt),
             frontier TEXT, pending_frontier TEXT,
             covered_revision INTEGER, covered_rule_version INTEGER,
             feedback_revision INTEGER, feedback TEXT, blocked INTEGER NOT NULL DEFAULT 0
         ) WITHOUT ROWID;

CREATE TABLE issue_run_reopens (
             activity_seq INTEGER PRIMARY KEY REFERENCES issue_activity(seq),
             run_id TEXT NOT NULL UNIQUE REFERENCES task_runs(id)
         );

CREATE TABLE issue_group_settings (enabled INTEGER PRIMARY KEY CHECK(enabled = 1));

CREATE TABLE issue_group_bindings (
    id TEXT PRIMARY KEY,
    issue_id TEXT NOT NULL REFERENCES issues(id),
    chat_id TEXT,
    state TEXT NOT NULL CHECK (state IN ('pending','active','stopped')),
    cursor INTEGER NOT NULL DEFAULT (unixepoch()),
    since_time INTEGER NOT NULL DEFAULT (unixepoch()),
    last_error TEXT,
    nav_id TEXT,
    nav_text TEXT,
    pinned INTEGER NOT NULL DEFAULT 0
, review_url TEXT REFERENCES pulls(url), creation_key TEXT);

CREATE TABLE issue_group_operations (
    id TEXT PRIMARY KEY, issue_id TEXT NOT NULL, action TEXT NOT NULL, chat TEXT, binding TEXT
);

CREATE TABLE issue_group_navigation (
    binding TEXT NOT NULL REFERENCES issue_group_bindings(id), provider_id TEXT NOT NULL,
    PRIMARY KEY(binding,provider_id)
);

CREATE TABLE issue_group_inbox (
    chat TEXT NOT NULL, provider_id TEXT NOT NULL, binding TEXT NOT NULL REFERENCES issue_group_bindings(id),
    local_id TEXT NOT NULL UNIQUE, author_id TEXT NOT NULL, is_owner INTEGER NOT NULL, parent_id TEXT, thread_id TEXT, sender_kind TEXT, root_id TEXT,
    PRIMARY KEY(chat,provider_id)
);

CREATE TABLE issue_group_outbox (
    seq INTEGER PRIMARY KEY, binding TEXT NOT NULL REFERENCES issue_group_bindings(id),
    kind TEXT NOT NULL, source TEXT NOT NULL, send_key TEXT NOT NULL UNIQUE DEFAULT (lower(hex(randomblob(16)))),
    proposal_version INTEGER, provider_id TEXT, skipped INTEGER NOT NULL DEFAULT 0, reply_id TEXT, reply_thread TEXT, retry_at INTEGER,
    UNIQUE(binding,kind,source)
);

CREATE TABLE issue_group_unassigned (
    local_id TEXT PRIMARY KEY REFERENCES issue_messages(id),
    issue_id TEXT NOT NULL REFERENCES issues(id),
    summary TEXT NOT NULL, urgent INTEGER NOT NULL, received_ms INTEGER NOT NULL
);

CREATE TABLE issue_group_report_parts (
    seq INTEGER NOT NULL REFERENCES issue_group_outbox(seq),
    part INTEGER NOT NULL CHECK(part >= 1),
    content TEXT,
    provider_id TEXT,
    CHECK((content IS NULL) != (provider_id IS NULL)),
    PRIMARY KEY(seq,part)
);

CREATE TABLE issue_input_steers(
                input_id TEXT PRIMARY KEY REFERENCES issue_inputs(id),
                run_id TEXT NOT NULL REFERENCES task_runs(id),
                receipt_id TEXT UNIQUE, received_ms INTEGER
            );

CREATE TABLE issue_delivery_entries (
    seq INTEGER PRIMARY KEY,
    kind TEXT NOT NULL,
    source_key TEXT NOT NULL,
    recorded_ms INTEGER,
    UNIQUE(kind, source_key)
);

CREATE TABLE issue_delivery_scope (
    issue_id TEXT NOT NULL,
    entry_seq INTEGER NOT NULL REFERENCES issue_delivery_entries(seq),
    PRIMARY KEY(issue_id, entry_seq)
) WITHOUT ROWID;

CREATE TABLE issue_delivery_messages (
    message_id TEXT PRIMARY KEY,
    issue_id TEXT NOT NULL,
    entry_seq INTEGER NOT NULL REFERENCES issue_delivery_entries(seq),
    message_seq INTEGER NOT NULL
);

CREATE TABLE issue_delivery_inputs (
    seq INTEGER PRIMARY KEY,
    input_id TEXT NOT NULL UNIQUE,
    attention_source_message TEXT,
    entry_seq INTEGER NOT NULL REFERENCES issue_delivery_entries(seq),
    source_issue TEXT NOT NULL,
    original_issue TEXT NOT NULL,
    forward_run TEXT,
    target_issue TEXT NOT NULL,
    enqueued_task TEXT,
    enqueued_assignment TEXT,
    enqueued_ms INTEGER,
    batch_task TEXT NOT NULL,
    batch_key TEXT,
    due_ms INTEGER,
    wake_ms INTEGER,
    flush_id TEXT
);

CREATE TABLE issue_delivery_batch_scope (
    issue_id TEXT NOT NULL,
    cohort TEXT NOT NULL,
    input_seq INTEGER NOT NULL REFERENCES issue_delivery_inputs(seq),
    PRIMARY KEY(issue_id,cohort,input_seq)
) WITHOUT ROWID;

CREATE TABLE issue_delivery_input_scope (
    issue_id TEXT NOT NULL,
    entry_seq INTEGER NOT NULL,
    input_seq INTEGER NOT NULL REFERENCES issue_delivery_inputs(seq),
    PRIMARY KEY(issue_id,entry_seq,input_seq)
) WITHOUT ROWID;

CREATE TABLE issue_delivery_reviews (
    request_id TEXT PRIMARY KEY,
    entry_seq INTEGER NOT NULL UNIQUE REFERENCES issue_delivery_entries(seq),
    author_issue TEXT NOT NULL
);

CREATE TABLE main_chat_client_origins (
    message TEXT PRIMARY KEY REFERENCES chat_messages(id),
    client TEXT NOT NULL CHECK(client IN ('web','cli'))
);

CREATE TABLE main_channel_bindings (
    id TEXT PRIMARY KEY,
    platform TEXT NOT NULL,
    enabled INTEGER NOT NULL,
    cursor TEXT
);

CREATE TABLE main_channel_received (
    binding TEXT NOT NULL REFERENCES main_channel_bindings(id),
    event TEXT NOT NULL,
    feedback TEXT NOT NULL,
    PRIMARY KEY(binding,event)
);

CREATE TABLE main_channel_map (
    binding TEXT NOT NULL REFERENCES main_channel_bindings(id),
    provider_id TEXT NOT NULL,
    message TEXT NOT NULL REFERENCES chat_messages(id),
    incoming INTEGER NOT NULL,
    version INTEGER, artifact_id TEXT, individual_reaction INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY(binding,provider_id)
);

CREATE TABLE main_channel_events (
    seq INTEGER PRIMARY KEY,
    binding TEXT NOT NULL REFERENCES main_channel_bindings(id),
    message TEXT REFERENCES chat_messages(id),
    kind TEXT NOT NULL,
    detail TEXT,
    prepared INTEGER NOT NULL DEFAULT 0
, settles_source TEXT REFERENCES chat_messages(id), settles_final INTEGER NOT NULL DEFAULT 0);

CREATE TABLE main_channel_parts (
    seq INTEGER PRIMARY KEY,
    event INTEGER NOT NULL REFERENCES main_channel_events(seq),
    binding TEXT NOT NULL REFERENCES main_channel_bindings(id),
    send_key TEXT NOT NULL UNIQUE,
    body TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'ready',
    error TEXT,
    remote TEXT,
    started INTEGER
, album INTEGER);

CREATE TABLE chat_uploads (
             id TEXT PRIMARY KEY, name TEXT NOT NULL, bytes INTEGER NOT NULL,
             sha256 TEXT NOT NULL);

CREATE TABLE chat_message_uploads (
             message_seq INTEGER NOT NULL REFERENCES chat_messages(seq),
             position INTEGER NOT NULL, upload_id TEXT NOT NULL REFERENCES chat_uploads(id),
             PRIMARY KEY(message_seq, position), UNIQUE(message_seq, upload_id));

CREATE TABLE retention_issue_clock (
    issue_id TEXT PRIMARY KEY REFERENCES issues(id),
    terminal_at INTEGER,
    activity_at INTEGER NOT NULL,
    revision INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE retention_workspaces (
    id INTEGER PRIMARY KEY,
    host TEXT NOT NULL,
    path TEXT NOT NULL,
    observed_at INTEGER,
    observation TEXT,
    measured_generation TEXT,
    size_observed_at INTEGER,
    allocated_bytes INTEGER,
    size_unavailable TEXT,
    UNIQUE(host,path)
);

CREATE TABLE retention_bindings (
    assignment_id TEXT PRIMARY KEY REFERENCES runner_assignments(id),
    workspace_id INTEGER NOT NULL REFERENCES retention_workspaces(id),
    task_id TEXT NOT NULL REFERENCES tasks(id),
    issue_id TEXT NOT NULL REFERENCES issues(id),
    legacy_review INTEGER NOT NULL
);

CREATE TABLE retention_operations (
    id TEXT PRIMARY KEY,
    workspace_id INTEGER NOT NULL REFERENCES retention_workspaces(id),
    origin_runner TEXT NOT NULL REFERENCES runners(id),
    workspace_root TEXT NOT NULL,
    grant_body TEXT NOT NULL,
    receipt TEXT,
    reader TEXT REFERENCES runners(id)
);

CREATE TABLE retention_runner_roots (
    runner TEXT PRIMARY KEY REFERENCES runners(id),
    path TEXT NOT NULL
);

CREATE TABLE router_category_choices (
            input_seq INTEGER PRIMARY KEY REFERENCES router_inputs(seq) ON DELETE CASCADE,
            choices TEXT NOT NULL
         );

CREATE TABLE additional_work_claims (
            seq INTEGER PRIMARY KEY,
            child_issue_id TEXT NOT NULL UNIQUE REFERENCES issues(id),
            parent_issue_id TEXT NOT NULL REFERENCES issues(id),
            operation_id TEXT NOT NULL UNIQUE REFERENCES runner_operations(id),
            assignment_id TEXT NOT NULL REFERENCES runner_assignments(id),
            previous_category TEXT NOT NULL,
            new_category TEXT NOT NULL,
            claimed_at INTEGER NOT NULL
         );

CREATE TABLE review_group_invitations (
    chat_id TEXT NOT NULL, app_id TEXT NOT NULL, PRIMARY KEY(chat_id,app_id)
);

CREATE TABLE review_group_watches (
    issue_id TEXT NOT NULL, url TEXT NOT NULL, due_at INTEGER NOT NULL DEFAULT (unixepoch()), error TEXT, follow_closed INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(issue_id,url), FOREIGN KEY(issue_id,url) REFERENCES issue_pulls(issue_id,url)
);

CREATE TABLE issue_review_unresolved (
    chat TEXT NOT NULL, provider_id TEXT NOT NULL, parent_id TEXT, thread_id TEXT, root_id TEXT,
    created_ms INTEGER NOT NULL, holds_order INTEGER NOT NULL DEFAULT 1, retry_at INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(chat,provider_id)
);

CREATE TABLE issue_review_routes (
    source TEXT PRIMARY KEY, local_id TEXT REFERENCES issue_group_inbox(local_id), native_input TEXT
);

CREATE TABLE issue_review_deferred (
    issue TEXT NOT NULL, kind TEXT NOT NULL, source TEXT NOT NULL, origin TEXT NOT NULL, version INTEGER,
    PRIMARY KEY(kind,source)
);

CREATE TABLE issue_review_native (
    input_id TEXT PRIMARY KEY,issue_id TEXT NOT NULL,url TEXT NOT NULL,chat TEXT NOT NULL,provider_id TEXT NOT NULL,
    retry_at INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE issue_group_creation_attempts (
    key TEXT PRIMARY KEY, owner TEXT, app TEXT, started INTEGER NOT NULL
);

CREATE TABLE main_processing_inputs (
    input INTEGER PRIMARY KEY REFERENCES router_inputs(seq),
    source TEXT NOT NULL UNIQUE REFERENCES chat_messages(id),
    accepted INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE main_processing_reactions (
    binding TEXT NOT NULL REFERENCES main_channel_bindings(id),
    source TEXT NOT NULL REFERENCES chat_messages(id),
    phase TEXT NOT NULL DEFAULT 'active' CHECK(phase IN ('active','waiting','clear')),
    target TEXT,
    applied INTEGER NOT NULL DEFAULT 0,
    retry_after INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(binding,source),
    FOREIGN KEY(binding,target) REFERENCES main_channel_map(binding,provider_id)
);

CREATE TABLE issue_group_post_decisions (
    seq INTEGER PRIMARY KEY REFERENCES issue_group_outbox(seq),
    run_id TEXT NOT NULL REFERENCES task_runs(id),
    report_seq INTEGER REFERENCES issue_group_outbox(seq)
);

CREATE TABLE cq_polls (
           url TEXT NOT NULL REFERENCES pulls(url), build TEXT NOT NULL, after_run INTEGER NOT NULL DEFAULT 0,
           due_at INTEGER DEFAULT (unixepoch()), last_error TEXT, generation INTEGER NOT NULL DEFAULT 1,
           last_terminal TEXT REFERENCES external_facts(id), PRIMARY KEY(url,build)
         );

CREATE TABLE cq_fact_keys (
           url TEXT NOT NULL, build TEXT NOT NULL, workflow INTEGER NOT NULL, attempt INTEGER NOT NULL,
           state TEXT NOT NULL, fact TEXT NOT NULL REFERENCES external_facts(id), generation INTEGER NOT NULL,
           PRIMARY KEY(url,build,workflow,attempt,state), FOREIGN KEY(url,build) REFERENCES cq_polls(url,build)
         );

CREATE TABLE feishu_board_epoch (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1), cutover INTEGER NOT NULL
);

CREATE TABLE feishu_boards (
    owner_identity TEXT NOT NULL,chat_id TEXT NOT NULL,chat_name TEXT NOT NULL,
    task_id TEXT NOT NULL UNIQUE, observe_from INTEGER NOT NULL, scanned_at INTEGER NOT NULL, processed_at INTEGER NOT NULL,
    source_at INTEGER NOT NULL, last_assessed_at INTEGER,
    session TEXT,session_home TEXT,last_error TEXT,retry_at INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(owner_identity,chat_id)
) WITHOUT ROWID;

CREATE TABLE feishu_board_runs (
    id TEXT PRIMARY KEY,owner_identity TEXT NOT NULL,chat_id TEXT NOT NULL,task_id TEXT NOT NULL,
    started_at INTEGER NOT NULL,through_at INTEGER NOT NULL,from_at INTEGER NOT NULL,
    triggers TEXT NOT NULL, rule_version INTEGER NOT NULL, state TEXT NOT NULL,
    previous_run TEXT,finished_at INTEGER,error TEXT,session TEXT,turn TEXT,session_home TEXT,
    read_ids TEXT NOT NULL DEFAULT '[]',read_gaps TEXT NOT NULL DEFAULT '[]', read_checkpoint TEXT, recovery_proof TEXT, result_key TEXT, FOREIGN KEY(owner_identity,chat_id) REFERENCES feishu_boards
);

CREATE TABLE feishu_board_inputs (
    seq INTEGER PRIMARY KEY,owner_identity TEXT NOT NULL,chat_id TEXT NOT NULL,
    message_id TEXT NOT NULL,version_key TEXT NOT NULL,source_at INTEGER NOT NULL,due_at INTEGER NOT NULL,
    cause TEXT NOT NULL,run_id TEXT REFERENCES feishu_board_runs,state TEXT NOT NULL DEFAULT 'queued', source_created_ms INTEGER,
    FOREIGN KEY(owner_identity,chat_id) REFERENCES feishu_boards,
    UNIQUE(owner_identity,chat_id,message_id,version_key)
);

CREATE TABLE feishu_board_items (
    owner_identity TEXT NOT NULL,chat_id TEXT NOT NULL,id TEXT NOT NULL,revision INTEGER NOT NULL,
    body TEXT NOT NULL,ignored INTEGER NOT NULL DEFAULT 0,
    state TEXT GENERATED ALWAYS AS (json_extract(body,'$.state')) STORED,
    title TEXT GENERATED ALWAYS AS (json_extract(body,'$.title')) STORED,
    todos TEXT GENERATED ALWAYS AS (json_extract(body,'$.todos')) STORED,
    PRIMARY KEY(owner_identity,chat_id,id), FOREIGN KEY(owner_identity,chat_id) REFERENCES feishu_boards
) WITHOUT ROWID;

CREATE TABLE feishu_board_versions (
    owner_identity TEXT NOT NULL,chat_id TEXT NOT NULL,item_id TEXT NOT NULL,revision INTEGER NOT NULL,
    body TEXT NOT NULL,run_id TEXT NOT NULL REFERENCES feishu_board_runs,
    PRIMARY KEY(owner_identity,chat_id,item_id,revision)
) WITHOUT ROWID;

CREATE TABLE feishu_board_sources (
    owner_identity TEXT NOT NULL,chat_id TEXT NOT NULL,message_id TEXT NOT NULL,version_key TEXT NOT NULL,
    body TEXT NOT NULL, PRIMARY KEY(owner_identity,chat_id,message_id)
) WITHOUT ROWID;

CREATE TABLE feishu_board_scan_pages (
           owner TEXT NOT NULL, scope TEXT NOT NULL, start_at INTEGER NOT NULL, through_at INTEGER NOT NULL,
           stage TEXT NOT NULL, token TEXT NOT NULL, failures INTEGER NOT NULL DEFAULT 0,
           retry_at INTEGER NOT NULL DEFAULT 0, gap TEXT, PRIMARY KEY(owner,scope)
         ) WITHOUT ROWID;

CREATE TABLE feishu_board_scan_tokens (
           owner TEXT NOT NULL, scope TEXT NOT NULL, stage TEXT NOT NULL, token TEXT NOT NULL,
           PRIMARY KEY(owner,scope,stage,token), FOREIGN KEY(owner,scope)
             REFERENCES feishu_board_scan_pages(owner,scope) ON DELETE CASCADE
         ) WITHOUT ROWID;

CREATE TABLE feishu_board_evidence_gaps (
           owner TEXT NOT NULL, chat_id TEXT NOT NULL, message_id TEXT NOT NULL, gap TEXT NOT NULL, PRIMARY KEY(owner,chat_id,message_id)
         ) WITHOUT ROWID;

CREATE TABLE feishu_board_evidence_cursor (
           owner TEXT PRIMARY KEY, chat_id TEXT NOT NULL, message_id TEXT NOT NULL
         ) WITHOUT ROWID;

CREATE TABLE mr_read_clock (id INTEGER PRIMARY KEY CHECK(id=1), sample INTEGER NOT NULL);

CREATE TABLE mr_latest_state (
             url TEXT PRIMARY KEY, sample INTEGER NOT NULL, state TEXT NOT NULL, changed_sample INTEGER NOT NULL,
             detail TEXT, detail_at INTEGER
         );

CREATE TABLE mr_state_links (
             issue_id TEXT NOT NULL, url TEXT NOT NULL, watch_id TEXT NOT NULL UNIQUE,
             after_sample INTEGER NOT NULL, baseline TEXT, state TEXT,
             PRIMARY KEY(issue_id,url), FOREIGN KEY(issue_id,url) REFERENCES issue_pulls(issue_id,url)
         );

CREATE TABLE mr_state_deliveries (
             input_id TEXT PRIMARY KEY, issue_id TEXT NOT NULL, url TEXT NOT NULL,
             fact_id TEXT NOT NULL REFERENCES external_facts(id), queued_at INTEGER, window_key TEXT,
             FOREIGN KEY(issue_id,url) REFERENCES mr_state_links(issue_id,url),
             UNIQUE(issue_id,fact_id)
         );

CREATE TABLE codebase_comment_batches (
            issue_id TEXT NOT NULL REFERENCES issues(id), due_at INTEGER NOT NULL,
            retry_at INTEGER NOT NULL, blocked TEXT, ordinary_task_id TEXT REFERENCES tasks(id),
            github_task_id TEXT REFERENCES tasks(id), receipt_batch_key TEXT NOT NULL,
            UNIQUE(issue_id,receipt_batch_key),
            CHECK (ordinary_task_id IS NULL OR github_task_id IS NULL)
        );

CREATE TABLE owner_timers (
            id TEXT PRIMARY KEY, task_id TEXT NOT NULL REFERENCES tasks(id),
            timer TEXT NOT NULL, deadline_ms INTEGER NOT NULL, fired_ms INTEGER,
            state TEXT NOT NULL DEFAULT 'active'
         );

CREATE TABLE feishu_board_router_failures (
            input INTEGER NOT NULL REFERENCES router_inputs(seq),
            generation INTEGER NOT NULL,
            after_attempt INTEGER NOT NULL,
            error TEXT NOT NULL,
            retried INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY(input,generation)
        ) WITHOUT ROWID;

CREATE TABLE feishu_todo_removals (
    seq INTEGER PRIMARY KEY,owner_identity TEXT NOT NULL, chat_id TEXT NOT NULL, item_id TEXT NOT NULL, todo_id TEXT NOT NULL,
    revision INTEGER NOT NULL, removed_at_ms INTEGER NOT NULL, last_run INTEGER NOT NULL,
    UNIQUE(owner_identity,chat_id,item_id,todo_id,revision),
    FOREIGN KEY(owner_identity,chat_id,item_id) REFERENCES feishu_board_items
);

CREATE TABLE feishu_removal_sources (
    owner_identity TEXT NOT NULL,chat_id TEXT NOT NULL,message_id TEXT NOT NULL,
    decision INTEGER NOT NULL REFERENCES feishu_todo_removals(seq),
    PRIMARY KEY(owner_identity,chat_id,message_id,decision)
) WITHOUT ROWID;

CREATE TABLE feishu_tracking_settings (
    owner_identity TEXT PRIMARY KEY, member_threshold INTEGER NOT NULL CHECK(member_threshold>0)
) WITHOUT ROWID;

CREATE TABLE feishu_board_members (
    owner_identity TEXT NOT NULL, chat_id TEXT NOT NULL, member_count INTEGER, ordinary_from_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(owner_identity,chat_id)
) WITHOUT ROWID;

CREATE TABLE discussion_action_sources(
             draft_id TEXT PRIMARY KEY REFERENCES discussion_drafts(id),
             prompt_seq INTEGER REFERENCES chat_messages(seq),
             requires_final INTEGER NOT NULL DEFAULT 0,
             source_draft_id TEXT REFERENCES discussion_drafts(id)
         );

CREATE TABLE discussion_prompt_references(
             prompt_seq INTEGER PRIMARY KEY REFERENCES chat_messages(seq), refs TEXT NOT NULL
         );

CREATE TABLE discussion_thread_tools(
             thread_id TEXT PRIMARY KEY, revision INTEGER NOT NULL
         );

CREATE TABLE discussion_scope_refresh(
             attempt_id TEXT PRIMARY KEY REFERENCES router_attempts(id),
             completed INTEGER NOT NULL DEFAULT 0
         );

CREATE TABLE discussion_edit_sends(
             operation_id TEXT PRIMARY KEY, draft_id TEXT NOT NULL UNIQUE REFERENCES discussion_drafts(id),
             quick_operation TEXT NOT NULL REFERENCES discussion_quick_handoffs(operation_id),
             intent TEXT NOT NULL, body TEXT
         );

CREATE TABLE feishu_name_rules (
        id INTEGER PRIMARY KEY AUTOINCREMENT, owner TEXT NOT NULL, kind TEXT NOT NULL CHECK(kind IN ('literal','regex')),
        pattern TEXT NOT NULL, UNIQUE(owner,kind,pattern));

CREATE TABLE feishu_name_releases (
            owner TEXT NOT NULL, kind TEXT NOT NULL, pattern TEXT NOT NULL, through_ms INTEGER NOT NULL,
            PRIMARY KEY(owner,kind,pattern)) WITHOUT ROWID;

CREATE TABLE feishu_unresolved_mentions (
            owner TEXT NOT NULL, chat_id TEXT NOT NULL, message_id TEXT NOT NULL,retry_at INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY(owner,chat_id,message_id)) WITHOUT ROWID;

CREATE TABLE feishu_name_samples (
            owner TEXT NOT NULL, chat_id TEXT NOT NULL, sample INTEGER NOT NULL DEFAULT 0, hint_ms INTEGER NOT NULL DEFAULT 0, checked_ms INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY(owner,chat_id)) WITHOUT ROWID;

CREATE TABLE feishu_todo_deliveries (
    owner TEXT NOT NULL,
    chat_id TEXT NOT NULL,
    item_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    todo_id TEXT NOT NULL,
    mode TEXT NOT NULL CHECK(mode IN ('work','sync')),
    message_id TEXT NOT NULL UNIQUE REFERENCES chat_messages(id),
    snapshot TEXT NOT NULL,
    PRIMARY KEY(owner, chat_id, item_id, revision, todo_id, mode)
) WITHOUT ROWID;

CREATE TABLE activity_clock(
    entry INTEGER PRIMARY KEY REFERENCES issue_delivery_entries(seq),
    sort_ms INTEGER NOT NULL
);

CREATE TABLE activity_scope(
    issue_id TEXT NOT NULL, entry INTEGER NOT NULL, sort_ms INTEGER NOT NULL,
    PRIMARY KEY(issue_id, entry)
) WITHOUT ROWID;

CREATE TABLE activity_originals(
    entry INTEGER NOT NULL, issue_id TEXT NOT NULL, source TEXT NOT NULL,
    at_ms INTEGER, server_clock INTEGER NOT NULL, detail TEXT NOT NULL,
    PRIMARY KEY(entry, issue_id)
) WITHOUT ROWID;

CREATE TABLE activity_external_objects(
    url TEXT NOT NULL, issue_id TEXT NOT NULL, PRIMARY KEY(url,issue_id)
) WITHOUT ROWID;

CREATE TABLE agent_preview_live_runners (
    runner_id TEXT PRIMARY KEY REFERENCES runners(id) ON DELETE CASCADE
) WITHOUT ROWID;

CREATE INDEX chat_history ON chat_messages(chat_id, seq);

CREATE INDEX issues_by_source ON issues(source_seq);

CREATE INDEX tasks_by_status ON tasks(status, id);

CREATE INDEX runners_by_contact ON runners(last_seen);

CREATE INDEX assignment_delivery ON runner_assignments(runner_id, state);

CREATE INDEX assignment_expiration ON runner_assignments(state, expires_at);

CREATE INDEX pending_task_order ON tasks(status) WHERE status = 'awaiting_assignment';

CREATE INDEX task_runs_by_task ON task_runs(task_id);

CREATE INDEX tasks_by_issue ON tasks(issue_id);

CREATE INDEX artifacts_by_issue ON artifacts(issue_id);

CREATE INDEX pending_artifacts ON artifacts(runner_id) WHERE available = 0;

CREATE INDEX pending_inputs ON router_inputs(chat_id, seq) WHERE outcome IS NULL;

CREATE INDEX settled_inputs ON router_inputs(chat_id, message_seq)
             WHERE outcome IS NOT NULL AND report_id IS NULL;

CREATE INDEX attentions_by_source ON attentions(source_seq);

CREATE UNIQUE INDEX router_attention_input ON router_inputs(attention_id);

CREATE INDEX issues_by_parent ON issues(parent_issue_id);

CREATE INDEX issue_activity_by_chat ON issue_activity(chat_id, seq);

CREATE INDEX pull_discoveries_by_issue ON pull_discoveries(issue_id);

CREATE UNIQUE INDEX pull_discoveries_auto ON pull_discoveries(task_id) WHERE automatic = 1;

CREATE INDEX pull_discoveries_pending ON pull_discoveries(state) WHERE state = 'pending';

CREATE INDEX external_active ON external_watches(url) WHERE state = 'active';

CREATE INDEX external_task ON external_watches(task_id);

CREATE INDEX external_batches_due ON external_batches(due_at);

CREATE INDEX external_undelivered ON external_deliveries(watch_id) WHERE released_at IS NULL;

CREATE INDEX task_controls_pending ON task_controls(assignment_id) WHERE state = 'pending';

CREATE INDEX replacement_successor ON runner_replacements(successor);

CREATE INDEX issue_reviews_by_issue ON issue_reviews(issue_id);

CREATE INDEX reclaim_runner ON workspace_reclaims(runner_id) WHERE receipt IS NULL;

CREATE UNIQUE INDEX reclaim_issue ON workspace_reclaims(issue_id) WHERE receipt IS NULL;

CREATE INDEX issue_pulls_by_url ON issue_pulls(url);

CREATE INDEX external_routes_by_url ON external_routes(url);

CREATE UNIQUE INDEX external_route_router ON external_routes(message_seq, condition)
           WHERE mode = 'optional';

CREATE UNIQUE INDEX external_watch_route ON external_watches(route_id, task_id) WHERE route_id IS NOT NULL;

CREATE UNIQUE INDEX open_external_route_batch
           ON external_route_batches(chat_id) WHERE released_at IS NULL;

CREATE INDEX due_external_route_batch
           ON external_route_batches(due_at) WHERE released_at IS NULL;

CREATE INDEX external_routes_by_batch ON external_route_deliveries(batch_id);

CREATE UNIQUE INDEX router_user_input ON router_inputs(message_seq)
           WHERE report_id IS NULL AND attention_id IS NULL AND external_batch IS NULL;

CREATE UNIQUE INDEX router_external_input ON router_inputs(external_batch)
           WHERE external_batch IS NOT NULL;

CREATE INDEX pending_child_windows ON issue_inputs(task_id, wake_at)
           WHERE run_id IS NULL AND wake_at IS NOT NULL;

CREATE INDEX due_child_windows ON issue_inputs(wake_at, task_id)
           WHERE run_id IS NULL AND wake_at IS NOT NULL;

CREATE INDEX attentions_by_issue ON attentions(issue_id);

CREATE INDEX report_proposal_candidates
           ON runner_operations(json_extract(operation, '$.action.proposal.report_id'))
           WHERE json_extract(operation, '$.action.kind') = 'ask_attention';

CREATE INDEX pending_issue_inputs ON issue_inputs(task_id, wake_at) WHERE run_id IS NULL;

CREATE INDEX board_entry_order ON issues(board_entry_key DESC, id DESC);

CREATE INDEX board_deadline_order ON issues(board_ready_at DESC, id DESC)
             WHERE board_ready_at IS NOT NULL;

CREATE INDEX issue_attention_reply_history ON issue_attention_replies(owner_issue_id);

CREATE INDEX web_sessions_by_expiry ON web_sessions(expires_at);

CREATE INDEX tend_reviews_by_author ON tend_reviews(author_task_id);

CREATE INDEX tend_reviews_by_reviewer ON tend_reviews(review_task_id);

CREATE INDEX discussion_drafts_by_chat ON discussion_drafts(chat_id);

CREATE INDEX discussion_handoffs_by_chat ON discussion_handoffs(chat_id);

CREATE INDEX discussions_by_activity ON discussions(archived, updated_at);

CREATE INDEX issue_message_pages ON issue_messages(issue_id, seq);

CREATE UNIQUE INDEX issue_relay_by_source ON issue_messages(issue_id, source_message_id) WHERE kind = 'relay';

CREATE UNIQUE INDEX issue_relay_by_message ON issue_messages(issue_id, forwarded_from) WHERE forwarded_from IS NOT NULL;

CREATE INDEX pulls_due ON pulls(provider, due_at) WHERE due_at IS NOT NULL;

CREATE INDEX token_issue_ancestors ON token_issue_tree(descendant, ancestor);

CREATE INDEX token_request_run ON token_requests(run_id);

CREATE INDEX token_pending_run ON token_usage_pending(run_id);

CREATE INDEX codebase_comment_polls_due ON codebase_comment_polls(due_at, url);

CREATE INDEX codebase_comment_links_by_url ON codebase_comment_links(url, issue_id);

CREATE INDEX codebase_comment_pending ON codebase_comment_sightings(issue_id)
           WHERE input_id IS NOT NULL AND queued_at IS NULL;

CREATE INDEX token_backfill_original_run ON token_backfill_items(run_id);

CREATE INDEX token_backfill_pending ON token_backfill_items(reader_id, id) WHERE state = 'pending';

CREATE INDEX token_backfill_audit_page ON token_backfill_audit(job_id, id);

CREATE INDEX token_runs_issue ON token_runs(issue_id);

CREATE INDEX token_runs_assignment ON token_runs(assignment_id);

CREATE INDEX token_runs_native ON token_runs(thread_id, turn_id);

CREATE INDEX issues_token_usage_page ON issues(parent_issue_id, source_seq DESC, id DESC);

CREATE INDEX feishu_suggestions_topic ON feishu_suggestions(owner,chat_id,topic,last_at);

CREATE INDEX feishu_suggestions_recent ON feishu_suggestions(owner,updated_at DESC,id DESC);

CREATE INDEX feishu_suggestions_context ON feishu_suggestions(owner,checked_at);

CREATE INDEX feishu_suggestions_expiry ON feishu_suggestions(first_at);

CREATE INDEX feishu_suggestions_assessment ON feishu_suggestions(owner,assessment_state,assessed_at);

CREATE INDEX feishu_mentions_by_suggestion ON feishu_mentions(suggestion_id);

CREATE INDEX feishu_mentions_expiry ON feishu_mentions(created_at);

CREATE UNIQUE INDEX feishu_discussion_new ON feishu_discussion_links(owner,suggestion_id) WHERE is_default=1;

CREATE INDEX feishu_suggestion_aliases_target ON feishu_suggestion_aliases(suggestion_id);

CREATE INDEX token_agent_turns_attempt ON token_agent_turns(attempt);

CREATE INDEX token_backfill_keys_run ON token_backfill_keys(run_id);

CREATE INDEX token_agent_backfill_pending ON token_agent_backfill(job, attempt) WHERE state = 'pending';

CREATE INDEX maintenance_cases_pending ON maintenance_cases(kind, subject)
            WHERE status!='recovered';

CREATE INDEX maintenance_cases_active ON maintenance_cases(seq)
            WHERE status='active' AND ignored_revision IS NOT revision;

CREATE INDEX maintenance_cases_history ON maintenance_cases(seq)
            WHERE status!='active' AND ignored_revision IS NOT revision;

CREATE INDEX maintenance_cases_ignored ON maintenance_cases(seq)
            WHERE ignored_revision=revision;

CREATE UNIQUE INDEX user_issue_title_operations ON issue_title_changes(operation_id)
             WHERE runner_operation_id IS NULL;

CREATE INDEX issue_title_history ON issue_title_changes(issue_id, seq)
             WHERE old_title <> new_title;

CREATE INDEX feishu_suggestions_aux_expiry ON feishu_suggestions(aux_first_at)
            WHERE aux_first_at IS NOT NULL;

CREATE INDEX issue_explicit_replies_by_run ON issue_messages(run_id, reply_to)
            WHERE kind = 'agent' AND reply_to IS NOT NULL;

CREATE INDEX feishu_chat_rules_ignored
           ON feishu_chat_rules(owner, ignored_at_ms DESC, chat_id) WHERE ignored_at_ms IS NOT NULL;

CREATE INDEX token_requests_occurrence
         ON token_requests(json_extract(last, '$.occurrence.millis'))
         WHERE conflict IS NULL AND json_extract(last, '$.occurrence.millis') IS NOT NULL;

CREATE INDEX token_requests_run_occurrence
         ON token_requests(run_id, json_extract(last, '$.occurrence.millis'))
         WHERE conflict IS NULL AND json_extract(last, '$.occurrence.millis') IS NOT NULL;

CREATE INDEX token_runs_by_issue ON token_runs(issue_id, run_id);

CREATE INDEX token_agent_requests_occurrence
         ON token_agent_requests(json_extract(meter, '$.occurrence.millis'))
         WHERE json_extract(meter, '$.occurrence.millis') IS NOT NULL;

CREATE INDEX token_agent_shared_occurrence
         ON token_agent_requests(json_extract(meter, '$.occurrence.millis'))
         WHERE shadowed = 1 AND conflict IS NULL
           AND json_extract(meter, '$.occurrence.millis') IS NOT NULL;

CREATE INDEX token_requests_run_agent_occurrence
    ON token_requests(run_id, agent_occurrence_ms)
    WHERE conflict IS NULL AND agent_occurrence_ms IS NOT NULL;

CREATE INDEX token_agent_attempts_turn
         ON token_agent_attempts(thread, turn) WHERE turn IS NOT NULL;

CREATE INDEX implementation_selections_time
           ON implementation_selections(dispatched_at, source, category, seq);

CREATE INDEX implementation_selections_cell
           ON implementation_selections(source, category, dispatched_at, seq);

CREATE INDEX feishu_assessment_attempts_by_suggestion
            ON feishu_assessment_attempts(owner,suggestion_id);

CREATE INDEX feishu_suggestions_source_order
         ON feishu_suggestions(owner,source_at DESC,id DESC);

CREATE INDEX feishu_suggestions_source_order_expiry
         ON feishu_suggestions(source_order_until)
         WHERE source_order_until IS NOT NULL;

CREATE UNIQUE INDEX attention_withdrawal_by_operation ON attentions(withdrawal_operation_id)
            WHERE withdrawal_operation_id IS NOT NULL;

CREATE INDEX board_open_attentions ON attentions(issue_id)
            WHERE question_seq IS NOT NULL AND answer_input_id IS NULL AND withdrawal_operation_id IS NULL;

CREATE INDEX attention_waits_by_task ON attentions(task_id);

CREATE INDEX issue_group_outbox_pending ON issue_group_outbox(binding,seq)
    WHERE provider_id IS NULL AND skipped = 0;

CREATE INDEX issue_group_provider_receipt ON issue_group_outbox(binding,provider_id) WHERE provider_id IS NOT NULL;

CREATE INDEX issue_group_unassigned_target ON issue_group_unassigned(issue_id);

CREATE INDEX issue_group_issue_history ON issue_group_bindings(issue_id);

CREATE INDEX issue_group_chat_history ON issue_group_bindings(chat_id);

CREATE INDEX issue_group_replies ON issue_group_inbox(binding,parent_id) WHERE parent_id IS NOT NULL;

CREATE INDEX pending_message_receipts
             ON issue_inputs(message_source_issue)
             WHERE run_id IS NULL AND message_batch_id IS NOT NULL;

CREATE INDEX issue_group_report_part_pending
    ON issue_group_report_parts(seq,part) WHERE provider_id IS NULL;

CREATE UNIQUE INDEX issue_group_report_part_receipt
    ON issue_group_report_parts(provider_id) WHERE provider_id IS NOT NULL;

CREATE INDEX issue_steer_receipts_by_run ON issue_input_steers(run_id)
                WHERE receipt_id IS NOT NULL;

CREATE INDEX issue_delivery_message_entries ON issue_delivery_messages(issue_id, entry_seq, message_seq);

CREATE INDEX main_channel_map_message ON main_channel_map(binding,message);

CREATE INDEX main_channel_inbound ON main_channel_map(message) WHERE incoming;

CREATE INDEX main_channel_unprepared ON main_channel_events(binding,seq) WHERE prepared=0;

CREATE INDEX main_channel_pending ON main_channel_parts(binding,seq)
    WHERE state IN ('ready','sending','unknown');

CREATE INDEX retention_issue_history ON issue_activity(issue_id, seq)
    WHERE task_id IS NULL;

CREATE INDEX retention_issue_task_activity ON issue_activity(issue_id,changed_at);

CREATE INDEX retention_workspaces_host ON retention_workspaces(host,id);

CREATE INDEX retention_bindings_workspace ON retention_bindings(workspace_id);

CREATE INDEX retention_bindings_issue ON retention_bindings(issue_id,workspace_id);

CREATE UNIQUE INDEX retention_inflight ON retention_operations(workspace_id)
    WHERE receipt IS NULL;

CREATE INDEX retention_inflight_origin ON retention_operations(origin_runner)
    WHERE receipt IS NULL;

CREATE INDEX retention_runs_by_physical_workspace ON task_runs(
    (observation->'stopped_execution'->'workspace'->>'device'),
    (observation->'stopped_execution'->'workspace'->>'inode')
) WHERE observation->'stopped_execution'->'workspace' IS NOT NULL;

CREATE INDEX main_channel_message_event ON main_channel_events(binding,message) WHERE kind='message';

CREATE INDEX main_channel_event_parts ON main_channel_parts(event,seq);

CREATE INDEX additional_work_claims_time
           ON additional_work_claims(claimed_at, seq);

CREATE INDEX main_channel_album_parts ON main_channel_parts(album) WHERE album IS NOT NULL;

CREATE UNIQUE INDEX issue_group_current ON issue_group_bindings(issue_id)
    WHERE state!='stopped' AND review_url IS NULL;

CREATE UNIQUE INDEX issue_group_current_chat ON issue_group_bindings(chat_id)
    WHERE state!='stopped' AND review_url IS NULL;

CREATE UNIQUE INDEX issue_review_group ON issue_group_bindings(issue_id,review_url,chat_id)
    WHERE review_url IS NOT NULL;

CREATE INDEX review_group_due ON review_group_watches(due_at,url);

CREATE INDEX issue_group_thread ON issue_group_inbox(chat,thread_id) WHERE thread_id IS NOT NULL;

CREATE INDEX unresolved_thread_order ON issue_review_unresolved(chat,coalesce(thread_id,root_id,parent_id),created_ms,provider_id);

CREATE INDEX review_route_native ON issue_review_routes(native_input) WHERE native_input IS NOT NULL;

CREATE INDEX review_deferred_origin ON issue_review_deferred(origin);

CREATE INDEX review_native_lookup ON issue_review_native(chat,provider_id,url,issue_id);

CREATE INDEX review_native_recovery ON issue_review_native(issue_id,url,chat,retry_at);

CREATE INDEX review_outbox_thread ON issue_group_outbox(binding,reply_thread,seq)
    WHERE provider_id IS NULL AND skipped=0;

CREATE INDEX main_processing_source ON main_processing_reactions(source);

CREATE INDEX main_channel_settles ON main_channel_events(binding,settles_source)
    WHERE settles_source IS NOT NULL;

CREATE INDEX report_operations_by_run ON runner_operations(operation->>'run_id')
    WHERE operation->'action'->>'kind'='report_issue';

CREATE INDEX cq_due ON cq_polls(due_at) WHERE due_at IS NOT NULL;

CREATE INDEX cq_active ON external_watches(url,condition->>'run_id')
           WHERE state='active' AND condition->>'event'='cq';

CREATE UNIQUE INDEX feishu_board_single_run
ON feishu_board_runs(owner_identity,chat_id) WHERE state='running';

CREATE INDEX feishu_board_run_history
ON feishu_board_runs(owner_identity,chat_id,started_at,id);

CREATE INDEX feishu_board_due ON feishu_board_inputs(owner_identity,state,due_at,chat_id);

CREATE INDEX feishu_board_batch ON feishu_board_inputs(owner_identity,chat_id,state,seq);

CREATE INDEX feishu_board_run_inputs ON feishu_board_inputs(run_id,state);

CREATE INDEX feishu_board_item_summary ON feishu_board_items(owner_identity,chat_id,ignored,state);

CREATE INDEX mr_state_links_by_url ON mr_state_links(url,after_sample);

CREATE INDEX mr_state_pending ON mr_state_deliveries(issue_id) WHERE queued_at IS NULL;

CREATE INDEX codebase_comment_batches_due ON codebase_comment_batches(retry_at,issue_id);

CREATE INDEX codebase_comment_batches_github ON codebase_comment_batches(github_task_id) WHERE github_task_id IS NOT NULL;

CREATE INDEX codebase_issue_windows ON codebase_comment_batches(issue_id,due_at);

CREATE INDEX owner_timers_due ON owner_timers(deadline_ms) WHERE state='active';

CREATE INDEX owner_timers_task ON owner_timers(task_id);

CREATE INDEX feishu_removals_by_group ON feishu_todo_removals(owner_identity,chat_id,seq);

CREATE UNIQUE INDEX discussion_selected_edit ON discussion_edit_sends(quick_operation) WHERE body IS NOT NULL;

CREATE INDEX feishu_unresolved_due ON feishu_unresolved_mentions(owner,retry_at);

CREATE INDEX feishu_last_sample ON feishu_name_samples(sample);

CREATE INDEX activity_page ON activity_scope(issue_id, sort_ms, entry);

CREATE INDEX activity_facts_by_url ON external_facts(url);

CREATE INDEX activity_message_time ON issue_delivery_messages(entry_seq,message_seq);

CREATE INDEX token_backfill_explicit_pending ON token_backfill_items(reader_id, id)
               WHERE state='pending' AND job_id NOT GLOB 'stop:*';

CREATE INDEX artifacts_by_task_producer ON artifacts(task_id, runner_id);

CREATE INDEX assignments_by_task ON runner_assignments(task_id, runner_id);

CREATE INDEX handoff_proofs_by_assignment ON runner_handoff_proofs(predecessor, json_extract(proof, '$.assignment_id'));

CREATE INDEX chat_artifacts_by_file ON chat_artifacts(artifact_id, message_id);

CREATE INDEX issue_reports_by_issue ON issue_reports(issue_id);

CREATE INDEX owner_message_inputs_by_task ON issue_inputs(task_id)
               WHERE run_id IS NOT NULL AND payload->>'kind' = 'issue_message'
                 AND payload->'message'->>'kind' IN ('user', 'relay');

CREATE INDEX issue_report_publications_by_report ON issue_report_publications(report_id);

CREATE INDEX attention_report_dependencies_by_report ON attention_report_dependencies(report_id);

CREATE INDEX task_runs_active ON task_runs(task_id)
         WHERE json_extract(observation, '$.phase.state') = 'started';

CREATE VIEW runner_handoff_limits AS
           SELECT successor, min(slot_budget - occupied_slots) AS limit_slots
           FROM runner_replacements WHERE drained_at IS NULL AND retired_at IS NULL
           GROUP BY successor;

CREATE VIEW retention_contract_paths AS
SELECT a.id, a.task_id, t.issue_id, r.host_id AS host,
       coalesce(a.contract->'review'->>'author_workspace',
                CASE WHEN a.contract->'review'->>'author_task_id' IS NOT NULL THEN
                    (SELECT coalesce('workspaces/' || coalesce(v.contract->>'workspace_key',
                                                            v.contract->>'parent_issue_id'),
                                     'tasks/' || v.task_id)
                     FROM runner_assignments v
                     WHERE v.task_id=a.contract->'review'->>'author_task_id'
                       AND v.runner_id=a.runner_id AND v.state='accepted'
                     ORDER BY v.rowid LIMIT 1) END,
                'workspaces/' || coalesce(a.contract->>'workspace_key',a.contract->>'parent_issue_id'),
                'tasks/' || a.task_id) AS path,
       a.contract->'review'->>'author_task_id' IS NOT NULL
           AND a.contract->'review'->>'author_workspace' IS NULL AS legacy_review
FROM runner_assignments a JOIN tasks t ON t.id=a.task_id JOIN runners r ON r.id=a.runner_id;

CREATE VIEW issue_group_dispatch(issue,kind,source,origin,version) AS SELECT NULL,NULL,NULL,NULL,NULL WHERE 0;

CREATE VIEW feishu_open_responsibilities AS
SELECT i.owner_identity,i.chat_id,i.id AS item_id,t.value->>'id' AS todo_id,i.ignored,coalesce(t.value->>'tracking_after',0) AS tracking_after,
       CASE t.value->>'assignee' WHEN 'me' THEN 'mine' ELSE 'waiting' END AS kind
FROM feishu_board_items i JOIN json_each(i.todos) t
WHERE i.state<>'done' AND t.value->>'status'='open'
  AND coalesce(t.value->>'tracking_withheld',0)=0
  AND (t.value->>'assignee'='me' OR
       (t.value->>'assignee'='other' AND length(trim(t.value->>'owner_next_step'))>0));

CREATE VIEW feishu_personal_todos AS
SELECT t.* FROM feishu_open_responsibilities t
WHERE NOT t.ignored AND NOT EXISTS (
    SELECT 1 FROM feishu_todo_removals r WHERE r.owner_identity=t.owner_identity
      AND r.chat_id=t.chat_id AND r.item_id=t.item_id AND r.todo_id=t.todo_id AND r.seq>t.tracking_after);

CREATE VIEW feishu_small_groups AS
SELECT m.owner_identity,m.chat_id FROM feishu_board_members m
LEFT JOIN feishu_tracking_settings s USING(owner_identity)
WHERE m.member_count<=coalesce(s.member_threshold,30);

CREATE VIEW feishu_board_rules AS SELECT *,
            ignored_at_ms IS NOT NULL OR coalesce(mute_until_ms=-1 OR mute_until_ms>unixepoch('subsec')*1000,0) AS explicitly_blocked,
            ignored_at_ms IS NOT NULL OR coalesce(mute_until_ms=-1 OR mute_until_ms>unixepoch('subsec')*1000,0) OR name_excluded AS blocked,
            nullif(max(coalesce(resumed_at_ms,0),coalesce(mute_until_ms,0)),0) AS observe_from_ms FROM feishu_chat_rules;

CREATE TRIGGER notify_issue_state AFTER UPDATE OF state ON issues
         WHEN NEW.state != OLD.state
         BEGIN
             INSERT INTO issue_activity (chat_id, issue_id, previous, current)
             SELECT m.chat_id, NEW.id, OLD.state, NEW.state
             FROM chat_messages m WHERE m.seq = NEW.source_seq;
         END;

CREATE TRIGGER notify_task_status AFTER UPDATE OF status ON tasks
         WHEN NEW.status != OLD.status AND NEW.status IN ('running', 'waiting', 'completed', 'failed', 'cancelled')
         BEGIN
             INSERT INTO issue_activity (chat_id, issue_id, task_id, previous, current)
             SELECT m.chat_id, i.id, NEW.id, OLD.status, NEW.status
             FROM issues i JOIN chat_messages m ON m.seq = i.source_seq WHERE i.id = NEW.issue_id;
         END;

CREATE TRIGGER allocate_issue_short_number AFTER INSERT ON issues
         BEGIN
             INSERT INTO issue_short_numbers (issue_id) VALUES (NEW.id);
         END;

CREATE TRIGGER immutable_issue_short_number_update BEFORE UPDATE ON issue_short_numbers
         BEGIN
             SELECT RAISE(ABORT, 'issue short number is immutable');
         END;

CREATE TRIGGER immutable_issue_short_number_delete BEFORE DELETE ON issue_short_numbers
         BEGIN
             SELECT RAISE(ABORT, 'issue short number is immutable');
         END;

CREATE TRIGGER immutable_issue_short_number_replace BEFORE INSERT ON issue_short_numbers
         WHEN EXISTS (SELECT 1 FROM issue_short_numbers WHERE number = NEW.number)
           OR EXISTS (SELECT 1 FROM issue_short_numbers WHERE issue_id = NEW.issue_id)
         BEGIN
             SELECT RAISE(ABORT, 'issue short number is immutable');
         END;

CREATE TRIGGER token_issue_tree_insert AFTER INSERT ON issues BEGIN
    INSERT INTO token_issue_tree (ancestor, descendant)
    SELECT NEW.id, NEW.id UNION ALL
    SELECT ancestor, NEW.id FROM token_issue_tree WHERE descendant = NEW.parent_issue_id;
END;

CREATE TRIGGER token_backfill_reroute AFTER UPDATE OF retired_at ON runner_replacements
WHEN NEW.retired_at IS NOT NULL AND OLD.retired_at IS NULL
BEGIN
    UPDATE token_backfill_items SET reader_id = NEW.successor
    WHERE reader_id = NEW.predecessor AND state = 'pending'
      AND EXISTS (
          SELECT 1 FROM runners p JOIN runners s ON s.host_id = p.host_id
          WHERE p.id = NEW.predecessor AND s.id = NEW.successor
      );
END;

CREATE TRIGGER token_rebuild_track_start AFTER INSERT ON token_runs
WHEN (SELECT collecting FROM token_rebuild_state WHERE id = 1)
BEGIN
    INSERT INTO token_rebuild_dirty VALUES (NEW.run_id, 1)
    ON CONFLICT(run_id) DO UPDATE SET revision = revision + 1;
END;

CREATE TRIGGER token_rebuild_track_insert AFTER INSERT ON token_requests
WHEN (SELECT collecting FROM token_rebuild_state WHERE id = 1)
BEGIN
    INSERT INTO token_rebuild_dirty VALUES (NEW.run_id, 1)
    ON CONFLICT(run_id) DO UPDATE SET revision = revision + 1;
END;

CREATE TRIGGER token_rebuild_track_update AFTER UPDATE OF last, conflict ON token_requests
WHEN (SELECT collecting FROM token_rebuild_state WHERE id = 1)
BEGIN
    INSERT INTO token_rebuild_dirty VALUES (NEW.run_id, 1)
    ON CONFLICT(run_id) DO UPDATE SET revision = revision + 1;
END;

CREATE TRIGGER token_rebuild_track_delete AFTER DELETE ON token_requests
WHEN (SELECT collecting FROM token_rebuild_state WHERE id = 1)
BEGIN
    INSERT INTO token_rebuild_dirty VALUES (OLD.run_id, 1)
    ON CONFLICT(run_id) DO UPDATE SET revision = revision + 1;
END;

CREATE TRIGGER token_request_bind_agent_occurrence
AFTER INSERT ON token_requests
BEGIN
    UPDATE token_requests
    SET agent_occurrence_ms = json_extract(a.meter, '$.occurrence.millis')
    FROM token_agent_requests a
    WHERE (token_requests.thread_id, token_requests.turn_id, token_requests.response_id) =
          (NEW.thread_id, NEW.turn_id, NEW.response_id)
      AND (a.thread, a.turn, a.response) = (NEW.thread_id, NEW.turn_id, NEW.response_id)
      AND a.conflict IS NULL AND json_extract(a.meter, '$.occurrence.millis') IS NOT NULL;
END;

CREATE TRIGGER token_agent_occurrence_insert
AFTER INSERT ON token_agent_requests
WHEN NEW.conflict IS NULL AND json_extract(NEW.meter, '$.occurrence.millis') IS NOT NULL
BEGIN
    UPDATE token_requests
    SET agent_occurrence_ms = json_extract(NEW.meter, '$.occurrence.millis')
    WHERE (thread_id, turn_id, response_id) = (NEW.thread, NEW.turn, NEW.response);
END;

CREATE TRIGGER token_agent_occurrence_update
AFTER UPDATE OF meter, conflict ON token_agent_requests
WHEN (CASE WHEN NEW.conflict IS NULL THEN json_extract(NEW.meter, '$.occurrence.millis') END)
     IS NOT (CASE WHEN OLD.conflict IS NULL THEN json_extract(OLD.meter, '$.occurrence.millis') END)
BEGIN
    UPDATE token_requests
    SET agent_occurrence_ms = CASE WHEN NEW.conflict IS NULL
                              THEN json_extract(NEW.meter, '$.occurrence.millis') END
    WHERE (thread_id, turn_id, response_id) = (NEW.thread, NEW.turn, NEW.response);
END;

CREATE TRIGGER token_agent_occurrence_delete
AFTER DELETE ON token_agent_requests
WHEN OLD.conflict IS NULL AND json_extract(OLD.meter, '$.occurrence.millis') IS NOT NULL
BEGIN
    UPDATE token_requests
    SET agent_occurrence_ms = NULL
    WHERE (thread_id, turn_id, response_id) = (OLD.thread, OLD.turn, OLD.response);
END;

CREATE TRIGGER main_channel_new_message AFTER INSERT ON chat_messages
WHEN NEW.chat_id='main'
BEGIN
    INSERT INTO main_channel_events(binding,message,kind)
    SELECT id,NEW.id,'message' FROM main_channel_bindings WHERE enabled;
END;

CREATE TRIGGER main_channel_revised AFTER INSERT ON proposal_versions
BEGIN
    INSERT INTO main_channel_events(binding,message,kind,detail)
    SELECT b.id,m.id,'revision',CAST(NEW.version AS TEXT)
    FROM main_channel_bindings b JOIN attentions a ON a.id=NEW.attention_id
    JOIN chat_messages m ON m.seq=a.question_seq AND m.chat_id='main' WHERE b.enabled;
END;

CREATE TRIGGER main_channel_answer AFTER UPDATE OF answer_input_id ON attentions
WHEN OLD.answer_input_id IS NULL AND NEW.answer_input_id IS NOT NULL
BEGIN
    INSERT INTO main_channel_events(binding,message,kind)
    SELECT b.id,m.id,'answer' FROM main_channel_bindings b
    JOIN chat_messages m ON m.seq=NEW.question_seq AND m.chat_id='main' WHERE b.enabled;
END;

CREATE TRIGGER main_channel_withdrawn AFTER UPDATE OF withdrawal_operation_id ON attentions
WHEN OLD.withdrawal_operation_id IS NULL AND NEW.withdrawal_operation_id IS NOT NULL
BEGIN
    INSERT INTO main_channel_events(binding,message,kind)
    SELECT b.id,m.id,'withdrawn' FROM main_channel_bindings b
    JOIN chat_messages m ON m.seq=NEW.question_seq AND m.chat_id='main' WHERE b.enabled;
END;

CREATE TRIGGER main_channel_router_failure AFTER UPDATE OF outcome ON router_inputs
WHEN NEW.chat_id='main' AND NEW.outcome='failed' AND OLD.outcome IS NULL
     AND NEW.report_id IS NULL AND NEW.attention_id IS NULL AND NEW.external_batch IS NULL
BEGIN
    INSERT INTO main_channel_events(binding,message,kind,detail)
    SELECT b.id,m.id,'failure',NEW.error FROM main_channel_bindings b
    JOIN chat_messages m ON m.seq=NEW.message_seq WHERE b.enabled;
END;

CREATE TRIGGER retention_contract_insert AFTER INSERT ON runner_assignments BEGIN
    INSERT OR IGNORE INTO retention_workspaces(host,path)
        SELECT host,path FROM retention_contract_paths WHERE id=NEW.id;
    INSERT OR IGNORE INTO retention_bindings
        SELECT a.id,w.id,a.task_id,a.issue_id,a.legacy_review FROM retention_contract_paths a
        JOIN retention_workspaces w ON (w.host,w.path)=(a.host,a.path) WHERE a.id=NEW.id;
END;

CREATE TRIGGER retention_issue_insert AFTER INSERT ON issues BEGIN
    INSERT INTO retention_issue_clock(issue_id,terminal_at,activity_at)
    VALUES(NEW.id,CASE WHEN NEW.state IN ('closed','cancelled') THEN unixepoch() END,unixepoch());
END;

CREATE TRIGGER retention_issue_state AFTER UPDATE OF state ON issues
WHEN OLD.state IS NOT NEW.state BEGIN
    UPDATE retention_issue_clock SET
      terminal_at=CASE WHEN NEW.state IN ('closed','cancelled') THEN unixepoch() END,
      activity_at=max(activity_at,unixepoch()), revision=revision+1 WHERE issue_id=NEW.id;
END;

CREATE TRIGGER retention_message AFTER INSERT ON issue_messages BEGIN
    UPDATE retention_issue_clock SET activity_at=max(activity_at,unixepoch()),revision=revision+1
      WHERE issue_id=NEW.issue_id;
END;

CREATE TRIGGER retention_input AFTER INSERT ON issue_inputs BEGIN
    UPDATE retention_issue_clock SET activity_at=max(activity_at,unixepoch()),revision=revision+1
      WHERE issue_id=(SELECT issue_id FROM tasks WHERE id=NEW.task_id);
END;

CREATE TRIGGER retention_task_create AFTER INSERT ON tasks BEGIN
    UPDATE retention_issue_clock SET activity_at=max(activity_at,unixepoch()),revision=revision+1
      WHERE issue_id=NEW.issue_id;
END;

CREATE TRIGGER retention_task_change AFTER UPDATE OF status,current_assignment ON tasks
WHEN OLD.status IS NOT NEW.status OR OLD.current_assignment IS NOT NEW.current_assignment BEGIN
    UPDATE retention_issue_clock SET activity_at=max(activity_at,unixepoch()),revision=revision+1
      WHERE issue_id=NEW.issue_id;
END;

CREATE TRIGGER main_channel_answer_continuation AFTER UPDATE OF run_id ON issue_inputs
WHEN OLD.run_id IS NULL AND NEW.run_id IS NOT NULL
BEGIN
    INSERT INTO main_channel_events(binding,message,kind)
    SELECT b.id,m.id,'continuation' FROM attentions a JOIN chat_messages m ON m.seq=a.question_seq
    JOIN main_channel_bindings b ON b.enabled
    WHERE a.task_id=NEW.task_id AND a.answer_input_id=NEW.id AND m.chat_id='main';
END;

CREATE TRIGGER dispatch_to_issue_group INSTEAD OF INSERT ON issue_group_dispatch BEGIN
    INSERT OR IGNORE INTO issue_review_deferred SELECT NEW.issue,NEW.kind,NEW.source,NEW.origin,NEW.version
    FROM issue_review_routes WHERE source=NEW.origin AND local_id IS NULL AND native_input IS NOT NULL;
    INSERT INTO issue_group_outbox(binding,kind,source,proposal_version,reply_id,reply_thread)
    SELECT b.id,NEW.kind,NEW.source,NEW.version,f.provider_id,coalesce(f.thread_id,f.root_id,f.provider_id)
    FROM issue_group_bindings b
    LEFT JOIN issue_review_routes r ON r.source=NEW.origin
    LEFT JOIN issue_group_inbox f ON f.local_id=r.local_id
    WHERE b.issue_id=NEW.issue AND b.state!='stopped'
      AND ((b.review_url IS NULL AND r.source IS NULL) OR (b.review_url IS NOT NULL AND b.id=f.binding));
END;

CREATE TRIGGER review_origin_confirmed AFTER UPDATE OF local_id ON issue_review_routes
WHEN OLD.local_id IS NULL AND NEW.local_id IS NOT NULL BEGIN
    INSERT INTO issue_group_dispatch SELECT issue,kind,source,origin,version FROM issue_review_deferred WHERE origin=NEW.source ORDER BY rowid;
    DELETE FROM issue_review_deferred WHERE origin=NEW.source;
END;

CREATE TRIGGER issue_group_public_message AFTER INSERT ON issue_messages
WHEN NEW.kind IN ('agent','user','relay') AND NOT EXISTS(SELECT 1 FROM issue_group_inbox WHERE local_id=NEW.id)
BEGIN
    INSERT OR IGNORE INTO issue_review_routes(source,local_id,native_input)
    SELECT NEW.id,r.local_id,r.native_input FROM issue_review_routes r WHERE r.source=coalesce(NEW.reply_to,NEW.forwarded_from);
    INSERT INTO issue_group_dispatch VALUES(NEW.issue_id,'message_post',NEW.id,NEW.id,NULL);
END;

CREATE TRIGGER issue_group_report AFTER INSERT ON issue_reports BEGIN
    INSERT INTO issue_group_dispatch VALUES(NEW.issue_id,'report_parts',NEW.id,NEW.id,NULL);
END;

CREATE TRIGGER issue_group_question AFTER UPDATE OF question_seq ON attentions
WHEN NEW.question_seq IS NOT NULL AND OLD.question_seq IS NULL BEGIN
    INSERT INTO issue_group_dispatch VALUES(NEW.issue_id,'attention',NEW.id,NEW.id,
        (SELECT max(version) FROM proposal_versions WHERE attention_id=NEW.id));
END;

CREATE TRIGGER issue_group_revised_proposal AFTER INSERT ON proposal_versions
WHEN (SELECT question_seq FROM attentions WHERE id=NEW.attention_id) IS NOT NULL BEGIN
    INSERT INTO issue_group_dispatch SELECT issue_id,'proposal_revision',NEW.operation_id,NEW.attention_id,NEW.version
    FROM attentions WHERE id=NEW.attention_id;
END;

CREATE TRIGGER issue_group_answer AFTER UPDATE OF answer_input_id ON attentions
WHEN OLD.answer_input_id IS NULL AND NEW.answer_input_id IS NOT NULL AND NEW.question_seq IS NOT NULL BEGIN
    INSERT INTO issue_group_dispatch VALUES(NEW.issue_id,'attention_answer',NEW.id,NEW.id,NULL);
    INSERT OR IGNORE INTO issue_review_routes SELECT NEW.answer_input_id,local_id,native_input FROM issue_review_routes WHERE source=NEW.id;
END;

CREATE TRIGGER issue_group_artifact AFTER UPDATE OF published ON artifacts
WHEN NEW.published AND NOT OLD.published BEGIN
    INSERT INTO issue_group_outbox(binding,kind,source)
    SELECT id,'artifact',NEW.id FROM issue_group_bindings WHERE issue_id=NEW.issue_id AND state!='stopped'
      AND review_url IS NULL AND NOT EXISTS(SELECT 1 FROM issue_review_routes WHERE source=NEW.id)
      AND NOT EXISTS(SELECT 1 FROM report_artifacts f JOIN issue_review_routes r ON r.source=f.report_id WHERE f.artifact_id=NEW.id);
END;

CREATE TRIGGER cq_watch_done AFTER UPDATE OF state ON external_watches
           WHEN NEW.state!='active' AND NEW.condition->>'event'='cq' BEGIN
             UPDATE cq_polls SET due_at=NULL WHERE url=NEW.url AND build=NEW.condition->>'run_id'
               AND NOT EXISTS (SELECT 1 FROM external_watches WHERE state='active' AND condition->>'event'='cq'
                 AND url=NEW.url AND condition->>'run_id'=NEW.condition->>'run_id');
           END;

CREATE TRIGGER agent_preview_register_runner
AFTER INSERT ON runners
WHEN NOT EXISTS (
    SELECT 1 FROM runner_replacements p
    WHERE p.predecessor = NEW.id AND p.retired_at IS NOT NULL
)
BEGIN
    INSERT INTO agent_preview_live_runners (runner_id) VALUES (NEW.id)
    ON CONFLICT DO NOTHING;
END;

CREATE TRIGGER agent_preview_insert_retirement
AFTER INSERT ON runner_replacements
WHEN NEW.retired_at IS NOT NULL
BEGIN
    DELETE FROM agent_preview_live_runners WHERE runner_id = NEW.predecessor;
END;

CREATE TRIGGER agent_preview_change_retirement
AFTER UPDATE OF retired_at ON runner_replacements
WHEN (OLD.retired_at IS NULL) <> (NEW.retired_at IS NULL)
BEGIN
    DELETE FROM agent_preview_live_runners
    WHERE runner_id = NEW.predecessor AND NEW.retired_at IS NOT NULL;

    INSERT INTO agent_preview_live_runners (runner_id)
    SELECT id FROM runners WHERE id = NEW.predecessor AND NEW.retired_at IS NULL
    ON CONFLICT DO NOTHING;
END;

CREATE TRIGGER agent_preview_delete_retirement
AFTER DELETE ON runner_replacements
WHEN OLD.retired_at IS NOT NULL
BEGIN
    INSERT INTO agent_preview_live_runners (runner_id)
    SELECT id FROM runners WHERE id = OLD.predecessor
    ON CONFLICT DO NOTHING;
END;

-- Initial rows produced by the released Server before application startup.
INSERT INTO mr_read_clock (id, sample) VALUES (1, 0);
INSERT INTO token_global_rollup (id, summary) VALUES (1, '{"started_runs":0,"observed_runs":0,"legacy_unobserved":0,"tally":{"valid_records":0,"known":[0,0,0,0,0,0],"sums":[0,0,0,0,0,0],"model_usage":{"confirmed":{},"fresh":{"known":0,"zero":0,"units":0},"unknown_cache":{"requests":0,"input":0,"read":0}}}}');
INSERT INTO token_agent_rollups (source, stats) VALUES ('discussion', '{"attempts_without_turn":0,"shared_turn_attempts":0,"shared_issue_responses":0,"responses_without_usage":0,"conflicts":0,"summary":{"started_runs":0,"observed_runs":0,"legacy_unobserved":0,"tally":{"valid_records":0,"known":[0,0,0,0,0,0],"sums":[0,0,0,0,0,0]}}}');
INSERT INTO token_agent_rollups (source, stats) VALUES ('discussion_summary', '{"attempts_without_turn":0,"shared_turn_attempts":0,"shared_issue_responses":0,"responses_without_usage":0,"conflicts":0,"summary":{"started_runs":0,"observed_runs":0,"legacy_unobserved":0,"tally":{"valid_records":0,"known":[0,0,0,0,0,0],"sums":[0,0,0,0,0,0]}}}');
INSERT INTO token_agent_rollups (source, stats) VALUES ('feishu', '{"attempts_without_turn":0,"shared_turn_attempts":0,"shared_issue_responses":0,"responses_without_usage":0,"conflicts":0,"summary":{"started_runs":0,"observed_runs":0,"legacy_unobserved":0,"tally":{"valid_records":0,"known":[0,0,0,0,0,0],"sums":[0,0,0,0,0,0]}}}');
INSERT INTO token_agent_rollups (source, stats) VALUES ('handoff_receiver', '{"attempts_without_turn":0,"shared_turn_attempts":0,"shared_issue_responses":0,"responses_without_usage":0,"conflicts":0,"summary":{"started_runs":0,"observed_runs":0,"legacy_unobserved":0,"tally":{"valid_records":0,"known":[0,0,0,0,0,0],"sums":[0,0,0,0,0,0]}}}');
INSERT INTO token_agent_rollups (source, stats) VALUES ('router', '{"attempts_without_turn":0,"shared_turn_attempts":0,"shared_issue_responses":0,"responses_without_usage":0,"conflicts":0,"summary":{"started_runs":0,"observed_runs":0,"legacy_unobserved":0,"tally":{"valid_records":0,"known":[0,0,0,0,0,0],"sums":[0,0,0,0,0,0]}}}');
INSERT INTO token_rebuild_state (id, collecting) VALUES (1, 0);
INSERT INTO sqlite_sequence (name, seq) VALUES ('issue_short_numbers', 0);
INSERT INTO feishu_board_epoch VALUES (1, unixepoch());
