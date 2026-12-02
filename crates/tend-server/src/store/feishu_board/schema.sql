CREATE TABLE IF NOT EXISTS feishu_board_epoch (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1), cutover INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS feishu_boards (
    owner_identity TEXT NOT NULL,chat_id TEXT NOT NULL,chat_name TEXT NOT NULL,
    task_id TEXT NOT NULL UNIQUE, observe_from INTEGER NOT NULL, scanned_at INTEGER NOT NULL, processed_at INTEGER NOT NULL,
    source_at INTEGER NOT NULL, last_assessed_at INTEGER,
    session TEXT,session_home TEXT,last_error TEXT,retry_at INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(owner_identity,chat_id)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS feishu_board_runs (
    id TEXT PRIMARY KEY,owner_identity TEXT NOT NULL,chat_id TEXT NOT NULL,task_id TEXT NOT NULL,
    started_at INTEGER NOT NULL,through_at INTEGER NOT NULL,from_at INTEGER NOT NULL,
    triggers TEXT NOT NULL, rule_version INTEGER NOT NULL, state TEXT NOT NULL,
    previous_run TEXT,finished_at INTEGER,error TEXT,session TEXT,turn TEXT,session_home TEXT,
    read_ids TEXT NOT NULL DEFAULT '[]',read_gaps TEXT NOT NULL DEFAULT '[]', read_checkpoint TEXT, recovery_proof TEXT, result_key TEXT, FOREIGN KEY(owner_identity,chat_id) REFERENCES feishu_boards
);
CREATE UNIQUE INDEX IF NOT EXISTS feishu_board_single_run
ON feishu_board_runs(owner_identity,chat_id) WHERE state='running';
CREATE INDEX IF NOT EXISTS feishu_board_run_history
ON feishu_board_runs(owner_identity,chat_id,started_at,id);
CREATE TABLE IF NOT EXISTS feishu_board_inputs (
    seq INTEGER PRIMARY KEY,owner_identity TEXT NOT NULL,chat_id TEXT NOT NULL,
    message_id TEXT NOT NULL,version_key TEXT NOT NULL,source_at INTEGER NOT NULL,due_at INTEGER NOT NULL,
    cause TEXT NOT NULL,run_id TEXT REFERENCES feishu_board_runs,state TEXT NOT NULL DEFAULT 'queued',
    FOREIGN KEY(owner_identity,chat_id) REFERENCES feishu_boards,
    UNIQUE(owner_identity,chat_id,message_id,version_key)
);
CREATE INDEX IF NOT EXISTS feishu_board_due ON feishu_board_inputs(owner_identity,state,due_at,chat_id);
CREATE INDEX IF NOT EXISTS feishu_board_batch ON feishu_board_inputs(owner_identity,chat_id,state,seq);
CREATE INDEX IF NOT EXISTS feishu_board_run_inputs ON feishu_board_inputs(run_id,state);
CREATE TABLE IF NOT EXISTS feishu_board_items (
    owner_identity TEXT NOT NULL,chat_id TEXT NOT NULL,id TEXT NOT NULL,revision INTEGER NOT NULL,
    body TEXT NOT NULL,ignored INTEGER NOT NULL DEFAULT 0,
    state TEXT GENERATED ALWAYS AS (json_extract(body,'$.state')) STORED,
    title TEXT GENERATED ALWAYS AS (json_extract(body,'$.title')) STORED,
    todos TEXT GENERATED ALWAYS AS (json_extract(body,'$.todos')) STORED,
    PRIMARY KEY(owner_identity,chat_id,id), FOREIGN KEY(owner_identity,chat_id) REFERENCES feishu_boards
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS feishu_board_item_summary ON feishu_board_items(owner_identity,chat_id,ignored,state);
CREATE TABLE IF NOT EXISTS feishu_board_versions (
    owner_identity TEXT NOT NULL,chat_id TEXT NOT NULL,item_id TEXT NOT NULL,revision INTEGER NOT NULL,
    body TEXT NOT NULL,run_id TEXT NOT NULL REFERENCES feishu_board_runs,
    PRIMARY KEY(owner_identity,chat_id,item_id,revision)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS feishu_board_sources (
    owner_identity TEXT NOT NULL,chat_id TEXT NOT NULL,message_id TEXT NOT NULL,version_key TEXT NOT NULL,
    body TEXT NOT NULL, PRIMARY KEY(owner_identity,chat_id,message_id)
) WITHOUT ROWID;
