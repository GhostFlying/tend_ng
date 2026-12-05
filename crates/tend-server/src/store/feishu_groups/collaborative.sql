ALTER TABLE issue_group_bindings ADD COLUMN activated_at_ms INTEGER;
ALTER TABLE issue_group_bindings ADD COLUMN activated_by_message_id TEXT;
ALTER TABLE issue_group_bindings ADD COLUMN activation_floor_ms INTEGER;
ALTER TABLE issue_group_bindings ADD COLUMN source_app TEXT;
ALTER TABLE issue_group_bindings ADD COLUMN source_owner TEXT;
ALTER TABLE issue_group_bindings ADD COLUMN source_bot TEXT;
ALTER TABLE issue_group_outbox ADD COLUMN legacy_reply INTEGER NOT NULL DEFAULT 0;
ALTER TABLE issue_inputs ADD COLUMN withheld INTEGER NOT NULL DEFAULT 0;

UPDATE issue_group_bindings AS b SET
    activated_at_ms=coalesce((SELECT first_ms FROM issue_group_origins WHERE binding=b.id),since_time*1000),
    (source_app,source_owner,source_bot)=(SELECT app,owner,bot FROM issue_group_origins WHERE binding=b.id)
WHERE b.creation_key IS NULL AND b.review_url IS NULL AND b.state='active';
UPDATE issue_group_bindings SET since_time=unixepoch(),cursor=unixepoch(),
    activation_floor_ms=CAST(unixepoch('subsec')*1000 AS INTEGER)
WHERE review_url IS NOT NULL AND state<>'stopped';

-- Keep the original addressing of uncertain sends in all existing rooms. New
-- sends have no provider parent, even when their local message has a quote.
UPDATE issue_group_outbox AS o SET legacy_reply=1
WHERE reply_id IS NOT NULL AND provider_id IS NULL AND NOT skipped
  AND (single_content IS NOT NULL OR EXISTS(SELECT 1 FROM issue_group_report_parts
       WHERE seq=o.seq) OR EXISTS(SELECT 1 FROM issue_group_notice_attempts n WHERE n.seq=o.seq));
UPDATE issue_group_outbox AS o SET reply_id=NULL,reply_thread=NULL
WHERE provider_id IS NULL AND NOT skipped AND NOT legacy_reply;
UPDATE issue_group_outbox AS o SET skipped=1
WHERE provider_id IS NULL AND NOT skipped AND EXISTS(SELECT 1 FROM issue_group_bindings b
    WHERE b.id=o.binding AND b.review_url IS NOT NULL);

-- Preserve offered identities for original Run-start and Steer replays.
UPDATE issue_inputs AS i SET withheld=1 WHERE i.run_id IS NULL AND (
   EXISTS(SELECT 1 FROM issue_review_native n WHERE n.input_id=i.id)
   OR (i.payload->>'kind'='issue_message' AND EXISTS(
       SELECT 1 FROM issue_group_inbox f JOIN issue_group_bindings b ON b.id=f.binding
       WHERE f.local_id=i.payload->'message'->>'id' AND b.review_url IS NOT NULL)));
-- Keep raw and delivered history, but never publish a queued silence marker.
UPDATE issue_group_outbox AS o SET skipped=1
WHERE provider_id IS NULL AND NOT skipped AND (
    (kind IN ('message','message_post') AND EXISTS(SELECT 1 FROM issue_messages m WHERE m.id=o.source
      AND trim(m.text,char(9,10,11,12,13,32,133,160,5760,8192,8193,8194,8195,8196,8197,8198,8199,8200,8201,8202,8232,8233,8239,8287,12288))='<silent/>'))
    OR (kind IN ('report','report_parts') AND EXISTS(SELECT 1 FROM issue_reports r WHERE r.id=o.source
      AND trim(r.summary,char(9,10,11,12,13,32,133,160,5760,8192,8193,8194,8195,8196,8197,8198,8199,8200,8201,8202,8232,8233,8239,8287,12288))='<silent/>')));
-- Topic sends have independent preparation and part receipts. Leave sent
-- and already-held uncertain receipts alone, but never prepare or send the
-- remaining silence marker.
CREATE VIEW telegram_issue_silent_deliveries AS
SELECT o.seq FROM telegram_issue_outbox o JOIN issue_messages m ON m.id=o.source
WHERE o.kind='message_post'
  AND trim(m.text,char(9,10,11,12,13,32,133,160,5760,8192,8193,8194,8195,8196,8197,8198,8199,8200,8201,8202,8232,8233,8239,8287,12288))='<silent/>';
UPDATE telegram_issue_parts SET state='skipped'
WHERE state='pending' AND provider_id IS NULL AND seq IN (SELECT seq FROM telegram_issue_silent_deliveries);
UPDATE telegram_issue_outbox SET prepared=1
WHERE NOT prepared AND seq IN (SELECT seq FROM telegram_issue_silent_deliveries);
DELETE FROM issue_group_unassigned WHERE local_id IN (
    SELECT f.local_id FROM issue_group_inbox f JOIN issue_group_bindings b ON b.id=f.binding
    WHERE b.review_url IS NOT NULL);
UPDATE codebase_comment_sightings AS s SET input_id=NULL,window_key=NULL
WHERE EXISTS(SELECT 1 FROM issue_review_native n WHERE n.input_id=s.input_id)
  AND NOT EXISTS(SELECT 1 FROM issue_inputs i WHERE i.id=s.input_id AND i.run_id IS NOT NULL);
DELETE FROM codebase_comment_batches AS b WHERE NOT EXISTS(
    SELECT 1 FROM codebase_comment_sightings s WHERE s.window_key=b.receipt_batch_key AND s.input_id IS NOT NULL)
  AND NOT EXISTS(SELECT 1 FROM mr_state_deliveries s WHERE s.window_key=b.receipt_batch_key);
DELETE FROM issue_review_unresolved;
DELETE FROM issue_review_deferred;

CREATE TABLE issue_external_handoffs (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id),
    binding TEXT NOT NULL REFERENCES issue_group_bindings(id),
    local_id TEXT NOT NULL REFERENCES issue_group_inbox(local_id)
);
CREATE TABLE issue_external_handoff_sources (
    task_id TEXT NOT NULL REFERENCES issue_external_handoffs(task_id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    source_id TEXT NOT NULL,
    PRIMARY KEY(task_id,kind,source_id)
) WITHOUT ROWID;
CREATE INDEX issue_external_handoff_binding ON issue_external_handoffs(binding);
CREATE TRIGGER external_handoff_stop_binding AFTER UPDATE OF state ON issue_group_bindings
WHEN NEW.state='stopped' BEGIN
    DELETE FROM issue_external_handoffs WHERE binding=NEW.id;
END;
CREATE TRIGGER external_handoff_cancel_issue AFTER UPDATE OF state ON issues
WHEN NEW.state='cancelled' BEGIN
    DELETE FROM issue_external_handoffs WHERE task_id IN (SELECT id FROM tasks WHERE issue_id=NEW.id);
END;
CREATE TRIGGER external_handoff_cancel_task AFTER UPDATE OF status ON tasks
WHEN NEW.status='cancelled' BEGIN
    DELETE FROM issue_external_handoffs WHERE task_id=NEW.id;
END;
CREATE TRIGGER external_handoff_park_task AFTER INSERT ON parked_tasks BEGIN
    DELETE FROM issue_external_handoffs WHERE task_id=NEW.task_id;
END;

DROP TRIGGER dispatch_to_issue_group;
CREATE TRIGGER dispatch_to_issue_group INSTEAD OF INSERT ON issue_group_dispatch BEGIN
    INSERT INTO issue_group_outbox(binding,kind,source,proposal_version)
    SELECT b.id,NEW.kind,NEW.source,NEW.version FROM issue_group_bindings b
    WHERE b.issue_id=NEW.issue AND b.state<>'stopped' AND b.creation_key IS NOT NULL AND b.review_url IS NULL
      AND (NEW.kind IN ('attention','attention_answer','proposal_revision')
           OR NOT EXISTS(SELECT 1 FROM issue_review_routes WHERE source=NEW.origin));
END;

DROP TRIGGER issue_group_artifact;
CREATE TRIGGER issue_group_artifact AFTER UPDATE OF published ON artifacts
WHEN NEW.published AND NOT OLD.published BEGIN
    INSERT INTO issue_group_outbox(binding,kind,source)
    SELECT id,'artifact',NEW.id FROM issue_group_bindings WHERE issue_id=NEW.issue_id AND state<>'stopped'
      AND creation_key IS NOT NULL AND review_url IS NULL
      AND NOT EXISTS(SELECT 1 FROM issue_review_routes WHERE source=NEW.id)
      AND NOT EXISTS(SELECT 1 FROM report_artifacts f JOIN issue_review_routes r ON r.source=f.report_id WHERE f.artifact_id=NEW.id);
END;
