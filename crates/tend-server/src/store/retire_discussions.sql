-- Keep source identities needed to suppress echoes or to scope existing Issue groups.
CREATE TABLE issue_group_origins(
    binding TEXT PRIMARY KEY REFERENCES issue_group_bindings(id),
    app TEXT NOT NULL, owner TEXT NOT NULL, bot TEXT NOT NULL,
    first_ms INTEGER NOT NULL, legacy_origin TEXT UNIQUE
);
INSERT INTO issue_group_origins
    SELECT binding,app,owner,bot,handoff_ms,discussion FROM feishu_group_discussions WHERE binding IS NOT NULL;
CREATE TABLE issue_group_seen_mentions(
    chat TEXT NOT NULL, provider_id TEXT NOT NULL,
    PRIMARY KEY(chat,provider_id)
);
INSERT INTO issue_group_seen_mentions SELECT chat,provider_id FROM feishu_discussion_mentions;
CREATE TABLE issue_group_source_keys(
    binding TEXT NOT NULL REFERENCES issue_group_bindings(id),
    container TEXT NOT NULL, token TEXT NOT NULL,
    PRIMARY KEY(binding,container,token)
);
INSERT OR IGNORE INTO issue_group_source_keys
    SELECT g.binding,k.container,k.token FROM feishu_discussion_history_keys k
    JOIN feishu_group_discussions g USING(chat) WHERE g.binding IS NOT NULL;
-- Pre-cutover numeric history and fragment cursors refer to these original
-- sequence IDs. Keep only the captured data behind an existing Issue binding.
CREATE TABLE issue_group_legacy_originals(
    seq INTEGER PRIMARY KEY,
    binding TEXT NOT NULL REFERENCES issue_group_origins(binding),
    container TEXT NOT NULL, body TEXT NOT NULL
);
CREATE INDEX issue_group_legacy_originals_page ON issue_group_legacy_originals(binding,seq);
INSERT INTO issue_group_legacy_originals
    SELECT o.seq,g.binding,o.container,o.body FROM feishu_discussion_originals o
    JOIN feishu_group_discussions g USING(chat) WHERE g.binding IS NOT NULL;
CREATE TABLE issue_group_source_pages(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    binding TEXT NOT NULL REFERENCES issue_group_bindings(id),
    body TEXT NOT NULL,
    UNIQUE(binding,body)
);
CREATE TABLE issue_group_source_cursors(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    binding TEXT NOT NULL REFERENCES issue_group_bindings(id),
    container TEXT NOT NULL, token TEXT NOT NULL,
    UNIQUE(binding,container,token)
);
-- The largest old fragment cursor is max(seq)+1, not max(seq).
WITH old(last_cursor) AS (
    SELECT max(seq)+1 FROM issue_group_legacy_originals HAVING count(*)>0
)
INSERT INTO sqlite_sequence(name,seq)
    SELECT 'issue_group_source_pages',last_cursor FROM old
    UNION ALL SELECT 'issue_group_source_cursors',last_cursor FROM old;
ALTER TABLE feishu_discussion_notice_attempts RENAME TO issue_group_notice_attempts;

CREATE TABLE feishu_item_issues(
    owner TEXT NOT NULL, chat_id TEXT NOT NULL, item_id TEXT NOT NULL, revision INTEGER NOT NULL,
    issue_id TEXT NOT NULL REFERENCES issues(id),
    PRIMARY KEY(owner,chat_id,item_id,revision)
);
CREATE TABLE feishu_item_syncs(
    owner TEXT NOT NULL, chat_id TEXT NOT NULL, item_id TEXT NOT NULL, revision INTEGER NOT NULL,
    message_id TEXT NOT NULL UNIQUE REFERENCES chat_messages(id), snapshot TEXT NOT NULL,
    PRIMARY KEY(owner,chat_id,item_id,revision)
);
-- Already-sent item syncs retain their original Main Chat message and receipt.
INSERT INTO feishu_item_syncs
    SELECT s.evidence->>'owner_identity',s.evidence->>'chat_id',s.evidence->>'$.item.id',b.revision,
           h.message_id,s.evidence
    FROM feishu_handoff_bridges b
    JOIN discussion_handoffs h ON h.chat_id=b.chat_id AND h.operation_id='discussion-handoff-'||b.chat_id
    JOIN feishu_discussion_snapshots s ON s.chat_id=b.chat_id AND s.suggestion_id=b.suggestion_id AND s.revision=b.revision
    WHERE s.evidence->>'owner_identity' IS NOT NULL AND s.evidence->>'chat_id' IS NOT NULL
      AND s.evidence->>'$.item.id' IS NOT NULL;
CREATE TABLE maintenance_issue_links(
    case_id TEXT NOT NULL REFERENCES maintenance_cases(id), revision INTEGER NOT NULL,
    issue_id TEXT NOT NULL REFERENCES issues(id),
    PRIMARY KEY(case_id,revision)
);
-- A historical generated handoff or its reply is context, never a fresh user request.
CREATE TABLE legacy_chat_handoffs(
    message_id TEXT PRIMARY KEY REFERENCES chat_messages(id),
    generated INTEGER NOT NULL
);
INSERT INTO legacy_chat_handoffs
    SELECT h.message_id,q.draft_id IS NOT NULL FROM discussion_handoffs h
    LEFT JOIN discussion_quick_handoffs q ON q.draft_id=h.draft_id;

-- Settle only pending retired work. No native attempt is started or declared
-- successful by cutover. Existing answers, attempts and receipts stay intact.
CREATE TEMP TABLE retiring_router_inputs(
    seq INTEGER PRIMARY KEY, message_id TEXT NOT NULL, reference_only INTEGER NOT NULL
);
INSERT INTO retiring_router_inputs
    SELECT i.seq,m.id,s.message_id IS NOT NULL
           AND NOT EXISTS(SELECT 1 FROM router_attempts a WHERE a.seq=i.seq)
    FROM router_inputs i JOIN chat_messages m ON m.seq=i.message_seq
    LEFT JOIN feishu_item_syncs s ON s.message_id=m.id
    WHERE i.outcome IS NULL AND (
        (i.is_request AND EXISTS(SELECT 1 FROM legacy_chat_handoffs h WHERE h.message_id=m.id))
        OR (EXISTS(SELECT 1 FROM discussions d WHERE d.chat_id=i.chat_id)
            AND (i.is_request OR NOT EXISTS(
                 SELECT 1 FROM issue_group_origins g WHERE g.legacy_origin=i.chat_id)))
    );
-- Clear an in-flight processing indicator without scheduling any new turn.
DELETE FROM main_processing_inputs WHERE input IN (SELECT seq FROM retiring_router_inputs);
DELETE FROM main_processing_reactions
    WHERE target IS NULL AND source IN (SELECT message_id FROM retiring_router_inputs);
UPDATE main_processing_reactions SET phase='clear',retry_after=0
    WHERE phase='active' AND source IN (SELECT message_id FROM retiring_router_inputs);
DROP TRIGGER main_channel_router_failure;
CREATE TRIGGER main_channel_router_failure AFTER UPDATE OF outcome ON router_inputs
WHEN NEW.chat_id='main' AND NEW.outcome='failed' AND OLD.outcome IS NULL AND NEW.is_request
    AND NOT EXISTS(SELECT 1 FROM legacy_chat_handoffs h JOIN chat_messages m ON m.id=h.message_id
                   WHERE m.seq=NEW.message_seq)
BEGIN
    INSERT INTO main_channel_events(binding,message,kind,detail)
    SELECT b.id,m.id,'failure',NEW.error FROM main_channel_bindings b
    JOIN chat_messages m ON m.seq=NEW.message_seq WHERE b.enabled;
END;
UPDATE router_inputs
    SET outcome=CASE WHEN retired.reference_only THEN 'completed' ELSE 'failed' END,
        error=CASE WHEN NOT retired.reference_only
            THEN 'Standalone Discussion handoff retired before a Router outcome was confirmed' END
    FROM retiring_router_inputs AS retired WHERE router_inputs.seq=retired.seq;
DROP TABLE retiring_router_inputs;

DROP TABLE feishu_discussion_reads;
DROP TABLE feishu_discussion_originals;
DROP TABLE feishu_discussion_decisions;
DROP TABLE feishu_discussion_replies;
DROP TABLE feishu_discussion_mentions;
DROP TABLE feishu_discussion_history_keys;
DROP TABLE feishu_group_discussions;
DROP TABLE discussion_edit_sends;
DROP TABLE discussion_action_sources;
DROP TABLE discussion_prompt_references;
DROP TABLE discussion_thread_tools;
DROP TABLE discussion_scope_refresh;
DROP TABLE discussion_progress;
DROP TABLE feishu_handoff_bridges;
DROP TABLE feishu_discussion_links;
DROP TABLE feishu_discussion_snapshots;
DROP TABLE maintenance_default_discussions;
DROP TABLE discussion_handoffs;
DROP TABLE discussion_quick_handoffs;
DROP TABLE discussion_drafts;
DROP TABLE discussion_references;
DROP TABLE discussions;
