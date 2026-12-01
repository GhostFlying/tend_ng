UPDATE issue_group_bindings SET creation_key=id WHERE creation_key IS NULL AND 'create'=(
    SELECT action FROM issue_group_operations o WHERE o.binding=issue_group_bindings.id ORDER BY o.rowid LIMIT 1
);
DROP INDEX issue_group_current;
DROP INDEX issue_group_current_chat;
CREATE UNIQUE INDEX issue_group_current ON issue_group_bindings(issue_id)
    WHERE state!='stopped' AND review_url IS NULL;
CREATE UNIQUE INDEX issue_group_current_chat ON issue_group_bindings(chat_id)
    WHERE state!='stopped' AND review_url IS NULL;
CREATE UNIQUE INDEX IF NOT EXISTS issue_review_group ON issue_group_bindings(issue_id,review_url,chat_id)
    WHERE review_url IS NOT NULL;
CREATE TABLE IF NOT EXISTS review_group_invitations (
    chat_id TEXT NOT NULL, app_id TEXT NOT NULL, PRIMARY KEY(chat_id,app_id)
);
CREATE TABLE IF NOT EXISTS review_group_watches (
    issue_id TEXT NOT NULL, url TEXT NOT NULL, due_at INTEGER NOT NULL DEFAULT (unixepoch()), error TEXT,
    PRIMARY KEY(issue_id,url), FOREIGN KEY(issue_id,url) REFERENCES issue_pulls(issue_id,url)
);
CREATE INDEX IF NOT EXISTS review_group_due ON review_group_watches(due_at,url);
CREATE INDEX IF NOT EXISTS issue_group_thread ON issue_group_inbox(chat,thread_id) WHERE thread_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS issue_review_unresolved (
    chat TEXT NOT NULL, provider_id TEXT NOT NULL, parent_id TEXT, thread_id TEXT, root_id TEXT,
    created_ms INTEGER NOT NULL, holds_order INTEGER NOT NULL DEFAULT 1, retry_at INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(chat,provider_id)
);

CREATE INDEX IF NOT EXISTS unresolved_thread_order ON issue_review_unresolved(chat,coalesce(thread_id,root_id,parent_id),created_ms,provider_id);

-- A NULL local_id records mixed origins. Such an output stays in Tend.
CREATE TABLE IF NOT EXISTS issue_review_routes (
    source TEXT PRIMARY KEY, local_id TEXT REFERENCES issue_group_inbox(local_id), native_input TEXT
);
CREATE INDEX IF NOT EXISTS review_route_native ON issue_review_routes(native_input) WHERE native_input IS NOT NULL;
CREATE TABLE IF NOT EXISTS issue_review_deferred (
    issue TEXT NOT NULL, kind TEXT NOT NULL, source TEXT NOT NULL, origin TEXT NOT NULL, version INTEGER,
    PRIMARY KEY(kind,source)
);
CREATE INDEX IF NOT EXISTS review_deferred_origin ON issue_review_deferred(origin);
CREATE TABLE IF NOT EXISTS issue_review_native (
    input_id TEXT PRIMARY KEY,issue_id TEXT NOT NULL,url TEXT NOT NULL,chat TEXT NOT NULL,provider_id TEXT NOT NULL,
    retry_at INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS review_native_lookup ON issue_review_native(chat,provider_id,url,issue_id);
CREATE INDEX IF NOT EXISTS review_native_recovery ON issue_review_native(issue_id,url,chat,retry_at);
CREATE TABLE IF NOT EXISTS issue_group_creation_attempts (
    key TEXT PRIMARY KEY, owner TEXT, app TEXT, started INTEGER NOT NULL
);
-- A legacy pending create can already have succeeded without a local receipt.
INSERT OR IGNORE INTO issue_group_creation_attempts(key,started)
SELECT creation_key,0 FROM issue_group_bindings WHERE creation_key IS NOT NULL AND chat_id IS NULL;
CREATE INDEX IF NOT EXISTS review_outbox_thread ON issue_group_outbox(binding,reply_thread,seq)
    WHERE provider_id IS NULL AND skipped=0;
CREATE VIEW IF NOT EXISTS issue_group_dispatch(issue,kind,source,origin,version) AS SELECT NULL,NULL,NULL,NULL,NULL WHERE 0;
CREATE TRIGGER IF NOT EXISTS dispatch_to_issue_group INSTEAD OF INSERT ON issue_group_dispatch BEGIN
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
CREATE TRIGGER IF NOT EXISTS review_origin_confirmed AFTER UPDATE OF local_id ON issue_review_routes
WHEN OLD.local_id IS NULL AND NEW.local_id IS NOT NULL BEGIN
    INSERT INTO issue_group_dispatch SELECT issue,kind,source,origin,version FROM issue_review_deferred WHERE origin=NEW.source ORDER BY rowid;
    DELETE FROM issue_review_deferred WHERE origin=NEW.source;
END;
DROP TRIGGER issue_group_public_message;
CREATE TRIGGER issue_group_public_message AFTER INSERT ON issue_messages
WHEN NEW.kind IN ('agent','user','relay') AND NOT EXISTS(SELECT 1 FROM issue_group_inbox WHERE local_id=NEW.id)
BEGIN
    INSERT OR IGNORE INTO issue_review_routes(source,local_id,native_input)
    SELECT NEW.id,r.local_id,r.native_input FROM issue_review_routes r WHERE r.source=coalesce(NEW.reply_to,NEW.forwarded_from);
    INSERT INTO issue_group_dispatch VALUES(NEW.issue_id,'message_post',NEW.id,NEW.id,NULL);
END;
DROP TRIGGER issue_group_report;
CREATE TRIGGER issue_group_report AFTER INSERT ON issue_reports BEGIN
    INSERT INTO issue_group_dispatch VALUES(NEW.issue_id,'report_parts',NEW.id,NEW.id,NULL);
END;
DROP TRIGGER issue_group_question;
CREATE TRIGGER issue_group_question AFTER UPDATE OF question_seq ON attentions
WHEN NEW.question_seq IS NOT NULL AND OLD.question_seq IS NULL BEGIN
    INSERT INTO issue_group_dispatch VALUES(NEW.issue_id,'attention',NEW.id,NEW.id,
        (SELECT max(version) FROM proposal_versions WHERE attention_id=NEW.id));
END;
DROP TRIGGER issue_group_revised_proposal;
CREATE TRIGGER issue_group_revised_proposal AFTER INSERT ON proposal_versions
WHEN (SELECT question_seq FROM attentions WHERE id=NEW.attention_id) IS NOT NULL BEGIN
    INSERT INTO issue_group_dispatch SELECT issue_id,'proposal_revision',NEW.operation_id,NEW.attention_id,NEW.version
    FROM attentions WHERE id=NEW.attention_id;
END;
DROP TRIGGER issue_group_answer;
CREATE TRIGGER issue_group_answer AFTER UPDATE OF answer_input_id ON attentions
WHEN OLD.answer_input_id IS NULL AND NEW.answer_input_id IS NOT NULL AND NEW.question_seq IS NOT NULL BEGIN
    INSERT INTO issue_group_dispatch VALUES(NEW.issue_id,'attention_answer',NEW.id,NEW.id,NULL);
    INSERT OR IGNORE INTO issue_review_routes SELECT NEW.answer_input_id,local_id,native_input FROM issue_review_routes WHERE source=NEW.id;
END;
DROP TRIGGER issue_group_artifact;
CREATE TRIGGER issue_group_artifact AFTER UPDATE OF published ON artifacts
WHEN NEW.published AND NOT OLD.published BEGIN
    INSERT INTO issue_group_outbox(binding,kind,source)
    SELECT id,'artifact',NEW.id FROM issue_group_bindings WHERE issue_id=NEW.issue_id AND state!='stopped'
      AND review_url IS NULL AND NOT EXISTS(SELECT 1 FROM issue_review_routes WHERE source=NEW.id)
      AND NOT EXISTS(SELECT 1 FROM report_artifacts f JOIN issue_review_routes r ON r.source=f.report_id WHERE f.artifact_id=NEW.id);
END;
