CREATE TABLE IF NOT EXISTS issue_group_settings (enabled INTEGER PRIMARY KEY CHECK(enabled = 1));
CREATE TABLE IF NOT EXISTS issue_group_bindings (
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
);
CREATE UNIQUE INDEX IF NOT EXISTS issue_group_current ON issue_group_bindings(issue_id) WHERE state != 'stopped';
CREATE UNIQUE INDEX IF NOT EXISTS issue_group_current_chat ON issue_group_bindings(chat_id) WHERE state != 'stopped';
CREATE TABLE IF NOT EXISTS issue_group_operations (
    id TEXT PRIMARY KEY, issue_id TEXT NOT NULL, action TEXT NOT NULL, chat TEXT, binding TEXT
);
CREATE TABLE IF NOT EXISTS issue_group_navigation (
    binding TEXT NOT NULL REFERENCES issue_group_bindings(id), provider_id TEXT NOT NULL,
    PRIMARY KEY(binding,provider_id)
);
CREATE TABLE IF NOT EXISTS issue_group_inbox (
    chat TEXT NOT NULL, provider_id TEXT NOT NULL, binding TEXT NOT NULL REFERENCES issue_group_bindings(id),
    local_id TEXT NOT NULL UNIQUE, author_id TEXT NOT NULL, is_owner INTEGER NOT NULL, parent_id TEXT, thread_id TEXT,
    PRIMARY KEY(chat,provider_id)
);
CREATE TABLE IF NOT EXISTS issue_group_outbox (
    seq INTEGER PRIMARY KEY, binding TEXT NOT NULL REFERENCES issue_group_bindings(id),
    kind TEXT NOT NULL, source TEXT NOT NULL, send_key TEXT NOT NULL UNIQUE DEFAULT (lower(hex(randomblob(16)))),
    proposal_version INTEGER, provider_id TEXT, skipped INTEGER NOT NULL DEFAULT 0,
    UNIQUE(binding,kind,source)
);
CREATE INDEX IF NOT EXISTS issue_group_outbox_pending ON issue_group_outbox(binding,seq)
    WHERE provider_id IS NULL AND skipped = 0;
CREATE INDEX IF NOT EXISTS issue_group_provider_receipt ON issue_group_outbox(binding,provider_id) WHERE provider_id IS NOT NULL;
CREATE TRIGGER IF NOT EXISTS issue_group_public_message AFTER INSERT ON issue_messages
WHEN NEW.kind IN ('agent','user','relay') AND NOT EXISTS(SELECT 1 FROM issue_group_inbox WHERE local_id=NEW.id)
BEGIN
    INSERT INTO issue_group_outbox(binding,kind,source)
    SELECT id,'message',NEW.id FROM issue_group_bindings WHERE issue_id=NEW.issue_id AND state!='stopped';
END;
CREATE TRIGGER IF NOT EXISTS issue_group_report AFTER INSERT ON issue_reports
BEGIN
    INSERT INTO issue_group_outbox(binding,kind,source)
    SELECT id,'report',NEW.id FROM issue_group_bindings WHERE issue_id=NEW.issue_id AND state!='stopped';
END;
CREATE TRIGGER IF NOT EXISTS issue_group_artifact AFTER UPDATE OF published ON artifacts
WHEN NEW.published AND NOT OLD.published
BEGIN
    INSERT INTO issue_group_outbox(binding,kind,source)
    SELECT id,'artifact',NEW.id FROM issue_group_bindings WHERE issue_id=NEW.issue_id AND state!='stopped';
END;
CREATE TRIGGER IF NOT EXISTS issue_group_question AFTER UPDATE OF question_seq ON attentions
WHEN NEW.question_seq IS NOT NULL AND OLD.question_seq IS NULL
BEGIN
    INSERT INTO issue_group_outbox(binding,kind,source,proposal_version)
    SELECT id,'attention',NEW.id,(SELECT max(version) FROM proposal_versions WHERE attention_id=NEW.id) FROM issue_group_bindings WHERE issue_id=NEW.issue_id AND state!='stopped';
END;
CREATE TRIGGER IF NOT EXISTS issue_group_revised_proposal AFTER INSERT ON proposal_versions
WHEN (SELECT question_seq FROM attentions WHERE id=NEW.attention_id) IS NOT NULL
BEGIN
    INSERT INTO issue_group_outbox(binding,kind,source,proposal_version)
    SELECT b.id,'proposal_revision',NEW.operation_id,NEW.version FROM issue_group_bindings b
    JOIN attentions a ON a.issue_id=b.issue_id WHERE a.id=NEW.attention_id AND b.state!='stopped';
END;
CREATE TABLE IF NOT EXISTS issue_group_unassigned (
    local_id TEXT PRIMARY KEY REFERENCES issue_messages(id),
    issue_id TEXT NOT NULL REFERENCES issues(id),
    summary TEXT NOT NULL, urgent INTEGER NOT NULL, received_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS issue_group_unassigned_target ON issue_group_unassigned(issue_id);
CREATE INDEX IF NOT EXISTS issue_group_issue_history ON issue_group_bindings(issue_id);
CREATE INDEX IF NOT EXISTS issue_group_chat_history ON issue_group_bindings(chat_id);
CREATE INDEX IF NOT EXISTS issue_group_replies ON issue_group_inbox(binding,parent_id) WHERE parent_id IS NOT NULL;
CREATE TRIGGER IF NOT EXISTS issue_group_answer AFTER UPDATE OF answer_input_id ON attentions
WHEN OLD.answer_input_id IS NULL AND NEW.answer_input_id IS NOT NULL AND NEW.question_seq IS NOT NULL
BEGIN
    INSERT INTO issue_group_outbox(binding,kind,source)
    SELECT id,'attention_answer',NEW.id FROM issue_group_bindings WHERE issue_id=NEW.issue_id AND state!='stopped';
END;
