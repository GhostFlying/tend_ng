CREATE TABLE IF NOT EXISTS issue_group_post_decisions (
    seq INTEGER PRIMARY KEY REFERENCES issue_group_outbox(seq),
    run_id TEXT NOT NULL REFERENCES task_runs(id),
    report_seq INTEGER REFERENCES issue_group_outbox(seq)
);
CREATE INDEX IF NOT EXISTS report_operations_by_run ON runner_operations(operation->>'run_id')
    WHERE operation->'action'->>'kind'='report_issue';
