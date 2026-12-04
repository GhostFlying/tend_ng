CREATE TABLE review_group_profile (
    slot INTEGER PRIMARY KEY CHECK(slot=1), owner TEXT NOT NULL, app TEXT NOT NULL
);
CREATE TABLE review_group_intake (
    owner TEXT NOT NULL, app TEXT NOT NULL, chat TEXT NOT NULL,
    observed_ms INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec')*1000 AS INTEGER)),
    provider_id TEXT, sent_ms INTEGER, source TEXT,
    PRIMARY KEY(owner,app,chat)
);
CREATE TRIGGER review_group_intake_discovered AFTER INSERT ON issue_group_bindings
WHEN NEW.review_url IS NOT NULL BEGIN
    INSERT OR IGNORE INTO review_group_intake(owner,app,chat)
    SELECT owner,app,NEW.chat_id FROM review_group_profile;
END;

CREATE INDEX review_attention_origin ON issue_delivery_inputs(attention_source_message)
    WHERE attention_source_message IS NOT NULL;

-- Preserve originals and receipts, including the ability to reconcile an
-- already-offline Run. Remove eligibility only from undelivered group inputs.
ALTER TABLE issue_inputs ADD COLUMN review_intake_blocked INTEGER NOT NULL DEFAULT 0;
-- A due input can already have created a successor before the old Server
-- stopped. Without input, issuing that assignment would still start a Run.
CREATE VIEW held_review_followups AS
SELECT t.id FROM tasks t WHERE t.previous_task_id IS NOT NULL
    AND EXISTS(SELECT 1 FROM issue_inputs i WHERE i.task_id=t.id AND i.review_intake_blocked=1)
    AND NOT EXISTS(SELECT 1 FROM issue_inputs i WHERE i.task_id=t.id AND i.review_intake_blocked=0
        AND (i.wake_at IS NULL OR i.wake_at<=unixepoch('subsec')*1000))
    AND NOT EXISTS(SELECT 1 FROM task_runs r WHERE r.task_id=t.id)
    AND NOT EXISTS(SELECT 1 FROM parked_tasks p WHERE p.task_id=t.previous_task_id)
    AND NOT EXISTS(SELECT 1 FROM schedule_occurrences s WHERE s.task_id=t.id);
