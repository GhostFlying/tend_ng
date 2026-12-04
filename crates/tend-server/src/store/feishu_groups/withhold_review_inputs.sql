CREATE TEMP TABLE previous_review_messages AS
    SELECT f.local_id FROM issue_group_inbox f JOIN issue_group_bindings b ON b.id=f.binding
    WHERE b.review_url IS NOT NULL;
UPDATE issue_inputs SET review_intake_blocked=1 WHERE review_intake_blocked=0 AND run_id IS NULL AND (
    id IN (SELECT local_id FROM previous_review_messages)
    OR id IN (SELECT input_id FROM issue_delivery_inputs
              WHERE attention_source_message IN (SELECT local_id FROM previous_review_messages))
);
DELETE FROM issue_group_unassigned WHERE local_id IN (SELECT local_id FROM previous_review_messages);
-- Keep the independent Codebase fact. A pending fact can no longer acquire
-- owner attribution or a group reply route from its pre-activation original.
UPDATE issue_review_routes SET local_id=NULL WHERE native_input=source
    AND local_id IN (SELECT local_id FROM previous_review_messages)
    AND NOT EXISTS(SELECT 1 FROM issue_inputs i WHERE i.id=source AND i.run_id IS NOT NULL);
DELETE FROM issue_review_unresolved;
DROP TABLE previous_review_messages;

INSERT OR IGNORE INTO temp.board_dirty(id) SELECT t.issue_id FROM tasks t
    JOIN issue_inputs i ON i.task_id=t.id WHERE i.review_intake_blocked=1 AND i.run_id IS NULL;
