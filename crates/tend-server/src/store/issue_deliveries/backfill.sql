-- The old message sequence proves intake order even when timestamps (e.g. a
-- Feishu provider clock) disagree. Missing input clocks stay missing. An
-- original message must be indexed before its inputs or any explicit relays.
WITH messages AS MATERIALIZED (
    SELECT id, seq, created_at*1000 AS at_ms,
           max(created_at*1000) OVER (ORDER BY seq) AS ordering_ms
    FROM issue_messages
), other_inputs AS (
    SELECT p.id,p.rowid,coalesce(s.queued_at,x.released_at,d.decided_at)*1000 AS at_ms,
           d.input_id AS approval,d.after_issue_seq
    FROM issue_inputs p
    LEFT JOIN codebase_comment_sightings s ON s.input_id=p.id
    LEFT JOIN external_deliveries x ON x.id=p.id
    LEFT JOIN proposal_decisions d ON d.input_id=p.id
    WHERE p.payload->>'kind'!='issue_message'
), seeds AS (
    SELECT 'message' AS kind,id,at_ms,ordering_ms,seq AS anchor,0 AS lane,seq AS ordinal FROM messages
    UNION ALL SELECT 'steer',id,NULL,NULL,0,0,rowid FROM task_controls WHERE action->>'kind'='steer'
    UNION ALL SELECT 'input',i.id,i.at_ms,
        CASE WHEN i.approval IS NOT NULL THEN m.ordering_ms ELSE i.at_ms END,
        coalesce(i.after_issue_seq,0),1,i.rowid
    FROM other_inputs i LEFT JOIN messages m ON m.seq=(
        SELECT seq FROM issue_messages WHERE seq<=i.after_issue_seq ORDER BY seq DESC LIMIT 1
    )
)
INSERT INTO issue_delivery_intake(kind,id,at_ms,historical)
SELECT kind,id,at_ms,1 FROM seeds ORDER BY ordering_ms,anchor,lane,ordinal,kind;

INSERT INTO issue_delivery_intake(kind,id,at_ms,historical)
SELECT 'input',p.id,NULL,1 FROM issue_inputs p
WHERE p.payload->>'kind'='issue_message' ORDER BY p.rowid;

INSERT OR IGNORE INTO issue_delivery_reviews(request_id,entry_seq,author_issue)
SELECT v.request_id,m.entry_seq,v.author_issue_id
FROM tend_reviews v JOIN child_dispatches d ON d.operation_id=v.request_id AND d.task_id=v.review_task_id
JOIN issue_delivery_messages m ON m.message_id=d.operation_id;
INSERT OR IGNORE INTO issue_delivery_scope
SELECT author_issue,entry_seq FROM issue_delivery_reviews;

-- The old message and MR projections persist their original windows.
UPDATE issue_delivery_inputs AS x
SET (batch_key,due_ms,wake_ms)=(SELECT 'window:' || p.message_due_at,p.message_due_at,p.message_due_at
    FROM issue_inputs p WHERE p.id=x.input_id)
WHERE x.batch_key IS NULL AND EXISTS (
    SELECT 1 FROM issue_inputs p WHERE p.id=x.input_id AND p.message_due_at IS NOT NULL
);


-- Even when no old deadline survives, the original barrier membership does.
UPDATE issue_delivery_inputs AS x
SET flush_id=(SELECT f.flush_id FROM issue_input_flushes f WHERE f.input_id=x.input_id)
WHERE x.flush_id IS NULL AND EXISTS(
    SELECT 1 FROM issue_input_flushes f WHERE f.input_id=x.input_id
);
