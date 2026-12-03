ALTER TABLE issue_group_bindings ADD COLUMN synced_title TEXT;
ALTER TABLE issue_group_creation_attempts ADD COLUMN initial_title TEXT;
ALTER TABLE issue_group_operations ADD COLUMN error TEXT;

CREATE TABLE issue_group_pending_owner_commands (
    operation_id TEXT PRIMARY KEY REFERENCES runner_operations(id),
    issue_id TEXT NOT NULL REFERENCES issues(id),
    action TEXT NOT NULL,
    chat_id TEXT
);
CREATE INDEX issue_group_pending_owner_issue ON issue_group_pending_owner_commands(issue_id);

CREATE TABLE telegram_forum (
    channel TEXT PRIMARY KEY REFERENCES main_channel_bindings(id),
    chat_id INTEGER NOT NULL CHECK(chat_id<0)
);

CREATE TABLE telegram_issue_topics (
    issue_id TEXT PRIMARY KEY REFERENCES issues(id),
    channel TEXT NOT NULL REFERENCES main_channel_bindings(id),
    chat_id INTEGER NOT NULL CHECK(chat_id<0),
    thread INTEGER NOT NULL DEFAULT 0,
    dedicated INTEGER NOT NULL CHECK(dedicated IN (0,1)),
    stopped INTEGER NOT NULL DEFAULT 0,
    create_state TEXT NOT NULL DEFAULT 'pending' CHECK(create_state IN ('pending','confirmed','uncertain')),
    synced_title TEXT,
    synced_closed INTEGER NOT NULL DEFAULT 0,
    nav_id INTEGER, nav_text TEXT, nav_pinned INTEGER NOT NULL DEFAULT 0, nav_uncertain INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    CHECK(dedicated OR create_state='confirmed')
);
CREATE UNIQUE INDEX telegram_room ON telegram_issue_topics(channel,chat_id,thread)
    WHERE create_state='confirmed';
CREATE INDEX telegram_bindings ON telegram_issue_topics(channel, stopped);

CREATE TABLE telegram_topic_operations (
    id TEXT PRIMARY KEY, issue_id TEXT NOT NULL REFERENCES issues(id), action TEXT NOT NULL
);
CREATE TABLE telegram_issue_entries (
    issue_id TEXT PRIMARY KEY REFERENCES issues(id),
    channel TEXT NOT NULL REFERENCES main_channel_bindings(id),
    blank_origin INTEGER NOT NULL,
    requires_topic INTEGER NOT NULL,
    origin_chat INTEGER,
    origin_thread INTEGER,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    notice_state INTEGER NOT NULL DEFAULT 0,
    forum_notice_state INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX telegram_pending_entries ON telegram_issue_entries(channel) WHERE notice_state=0;
CREATE TABLE telegram_issue_inbox (
    issue TEXT NOT NULL REFERENCES telegram_issue_topics(issue_id),
    provider_id INTEGER NOT NULL,
    local_id TEXT NOT NULL UNIQUE,
    author_id INTEGER NOT NULL,
    owner INTEGER NOT NULL,
    PRIMARY KEY(issue,provider_id)
);
CREATE TABLE telegram_issue_uploads (
    local_id TEXT NOT NULL REFERENCES telegram_issue_inbox(local_id),
    upload_id TEXT NOT NULL REFERENCES chat_uploads(id),
    PRIMARY KEY(local_id,upload_id)
);
CREATE TABLE telegram_room_pending (
    seq INTEGER PRIMARY KEY,
    channel TEXT NOT NULL REFERENCES main_channel_bindings(id),
    chat INTEGER NOT NULL,
    thread INTEGER NOT NULL,
    event TEXT NOT NULL,
    original TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    retry_at INTEGER NOT NULL DEFAULT 0,
    awaiting_topic_until INTEGER,
    UNIQUE(channel,event)
);
CREATE INDEX telegram_room_intake_order ON telegram_room_pending(channel,chat,thread,seq);
CREATE INDEX telegram_room_awaiting_topic ON telegram_room_pending(channel,chat,thread)
    WHERE awaiting_topic_until IS NOT NULL;
CREATE TABLE telegram_room_notices (
    channel TEXT NOT NULL REFERENCES main_channel_bindings(id),
    event TEXT NOT NULL,
    chat INTEGER NOT NULL,
    thread INTEGER NOT NULL,
    reply_to INTEGER NOT NULL,
    text TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','sent','uncertain','skipped')),
    provider_id INTEGER,
    retry_at INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(channel,event)
);
CREATE INDEX telegram_room_notice_pending ON telegram_room_notices(channel,retry_at) WHERE state='pending';
CREATE TABLE telegram_issue_outbox (
    seq INTEGER PRIMARY KEY,
    issue TEXT NOT NULL REFERENCES telegram_issue_topics(issue_id),
    kind TEXT NOT NULL,
    source TEXT NOT NULL,
    version INTEGER,
    detail TEXT,
    prepared INTEGER NOT NULL DEFAULT 0,
    UNIQUE(issue,kind,source)
);
CREATE INDEX telegram_issue_outbox_pending ON telegram_issue_outbox(issue,seq) WHERE prepared=0;
CREATE TABLE telegram_issue_parts (
    seq INTEGER NOT NULL REFERENCES telegram_issue_outbox(seq),
    part INTEGER NOT NULL,
    body TEXT NOT NULL,
    reply_to INTEGER,
    provider_id INTEGER,
    state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','sent','uncertain','skipped')),
    retry_at INTEGER NOT NULL DEFAULT 0,
    artifact TEXT,
    PRIMARY KEY(seq, part)
);
CREATE INDEX telegram_pending_parts ON telegram_issue_parts(seq,part) WHERE state='pending';
CREATE TABLE telegram_issue_progress (
    issue TEXT NOT NULL REFERENCES telegram_issue_topics(issue_id),
    run TEXT NOT NULL REFERENCES task_runs(id),
    reply_to INTEGER,
    provider_id INTEGER,
    item TEXT,
    edit_after INTEGER NOT NULL DEFAULT 0,
    fenced INTEGER NOT NULL DEFAULT 0,
    finished INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(issue,run)
);
CREATE TABLE telegram_issue_reactions (
    channel TEXT NOT NULL REFERENCES main_channel_bindings(id),
    issue TEXT NOT NULL REFERENCES issues(id),
    chat INTEGER NOT NULL,
    message INTEGER NOT NULL,
    input_id TEXT,
    initial_task TEXT,
    in_room INTEGER NOT NULL DEFAULT 1,
    attempted INTEGER NOT NULL DEFAULT 0,
    applied INTEGER NOT NULL DEFAULT 0,
    finished INTEGER NOT NULL DEFAULT 0,
    retry_at INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(channel,chat,message)
);
CREATE INDEX telegram_pending_reactions ON telegram_issue_reactions(channel) WHERE NOT finished;

CREATE TRIGGER dispatch_to_telegram_issue INSTEAD OF INSERT ON issue_group_dispatch BEGIN
    INSERT OR IGNORE INTO telegram_issue_outbox(issue,kind,source,version)
    SELECT b.issue_id,NEW.kind,NEW.source,NEW.version
    FROM telegram_issue_topics b WHERE b.issue_id=NEW.issue AND NOT b.stopped
      AND NEW.kind IN ('message_post','report_parts','attention','proposal_revision','artifact')
      AND NOT EXISTS(SELECT 1 FROM issue_review_routes r WHERE r.source=NEW.origin)
      AND NOT EXISTS(SELECT 1 FROM telegram_issue_inbox f WHERE f.local_id=NEW.source);
END;
CREATE TRIGGER telegram_issue_artifact AFTER UPDATE OF published ON artifacts
WHEN NEW.published AND NOT OLD.published BEGIN
    INSERT OR IGNORE INTO telegram_issue_outbox(issue,kind,source)
    SELECT issue_id,'artifact',NEW.id FROM telegram_issue_topics WHERE issue_id=NEW.issue_id AND NOT stopped
      AND NOT EXISTS(SELECT 1 FROM issue_review_routes r WHERE r.source=NEW.id)
      AND NOT EXISTS(SELECT 1 FROM report_artifacts f WHERE f.artifact_id=NEW.id);
END;
