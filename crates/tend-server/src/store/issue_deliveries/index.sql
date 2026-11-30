-- Index only. The original messages, inputs, controls and Runs remain authoritative.
CREATE TABLE IF NOT EXISTS issue_delivery_entries (
    seq INTEGER PRIMARY KEY,
    kind TEXT NOT NULL,
    source_key TEXT NOT NULL,
    recorded_ms INTEGER,
    UNIQUE(kind, source_key)
);
CREATE TABLE IF NOT EXISTS issue_delivery_scope (
    issue_id TEXT NOT NULL,
    entry_seq INTEGER NOT NULL REFERENCES issue_delivery_entries(seq),
    PRIMARY KEY(issue_id, entry_seq)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS issue_delivery_messages (
    message_id TEXT PRIMARY KEY,
    issue_id TEXT NOT NULL,
    entry_seq INTEGER NOT NULL REFERENCES issue_delivery_entries(seq),
    message_seq INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS issue_delivery_message_entries ON issue_delivery_messages(issue_id, entry_seq, message_seq);
CREATE TABLE IF NOT EXISTS issue_delivery_inputs (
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
CREATE TABLE IF NOT EXISTS issue_delivery_batch_scope (
    issue_id TEXT NOT NULL,
    cohort TEXT NOT NULL,
    input_seq INTEGER NOT NULL REFERENCES issue_delivery_inputs(seq),
    PRIMARY KEY(issue_id,cohort,input_seq)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS issue_delivery_input_scope (
    issue_id TEXT NOT NULL,
    entry_seq INTEGER NOT NULL,
    input_seq INTEGER NOT NULL REFERENCES issue_delivery_inputs(seq),
    PRIMARY KEY(issue_id,entry_seq,input_seq)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS issue_delivery_reviews (
    request_id TEXT PRIMARY KEY,
    entry_seq INTEGER NOT NULL UNIQUE REFERENCES issue_delivery_entries(seq),
    author_issue TEXT NOT NULL
);
