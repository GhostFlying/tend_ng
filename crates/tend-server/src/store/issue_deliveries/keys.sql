CREATE TEMP VIEW issue_delivery_message_keys AS
SELECT m.id, m.seq, m.issue_id, m.created_at,
    CASE WHEN p.entry_seq IS NOT NULL THEN e.kind
         WHEN c.id IS NOT NULL THEN 'steer'
         ELSE 'message' END AS entry_kind,
    CASE WHEN p.entry_seq IS NOT NULL THEN e.source_key
         WHEN c.id IS NOT NULL THEN c.id
         WHEN m.kind='relay' AND m.text=original.text THEN json_array('chat', m.source_message_id)
         ELSE m.id END AS source_key
FROM issue_messages m
LEFT JOIN issue_delivery_messages p ON p.message_id=m.forwarded_from
LEFT JOIN issue_delivery_entries e ON e.seq=p.entry_seq
LEFT JOIN task_controls c ON c.id=substr(m.operation_id, 7)
    AND m.operation_id GLOB 'steer-*' AND c.action->>'kind'='steer'
    AND c.action->>'text'=m.text
LEFT JOIN chat_messages original ON original.id=m.source_message_id;

CREATE TEMP VIEW issue_delivery_input_keys AS
SELECT p.id, t.issue_id AS target_issue, source.id AS source_issue, p.task_id,
    a.id AS assignment_id, p.wake_at,
    CASE WHEN m.entry_seq IS NOT NULL THEN e.kind ELSE 'input' END AS entry_kind,
    CASE WHEN m.entry_seq IS NOT NULL THEN e.source_key
         WHEN p.payload->>'kind'='external_fact' AND p.payload->>'fact_id' IS NOT NULL
             THEN json_array('github',p.payload->>'fact_id')
         WHEN p.payload->>'kind'='codebase_review_comment'
             THEN json_array('codebase',p.payload->'comment'->>'url',
                 p.payload->'comment'->>'source',p.payload->'comment'->>'id')
         WHEN p.payload->>'kind'='task_stopped' AND p.payload->>'run_id' IS NOT NULL
             THEN json_array('stopped',p.payload->>'run_id')
         ELSE p.id END AS source_key,
    CASE WHEN p.review_comment_batch_key IS NOT NULL THEN 'mr:' || p.review_comment_batch_key
         WHEN p.wake_at IS NOT NULL THEN 'window:' || p.wake_at
    END AS batch_key
FROM issue_inputs p
JOIN tasks t ON t.id=p.task_id
JOIN issues source ON source.id=p.payload->>'child_issue_id'
LEFT JOIN runner_assignments a ON a.id=t.current_assignment AND a.state='accepted'
LEFT JOIN issue_delivery_messages m ON m.message_id=p.payload->'message'->>'id'
    AND m.issue_id=source.id AND p.payload->>'kind'='issue_message'
LEFT JOIN issue_delivery_entries e ON e.seq=m.entry_seq
WHERE p.payload->>'kind' IN ('external_fact','codebase_review_comment','issue_closed',
    'issue_message','attention_requested','attention_answered','artifact_available',
    'no_candidate','review_finished','review_requested','task_cancelled','task_stopped')
  AND (p.payload->>'kind'!='issue_message' OR m.entry_seq IS NOT NULL)
  AND (p.payload->>'kind'!='codebase_review_comment' OR p.payload->>'mode'='required');

CREATE TEMP VIEW issue_delivery_steer_keys AS
SELECT c.id, t.issue_id FROM task_controls c
JOIN tasks t ON t.id=c.task_id
WHERE c.action->>'kind'='steer' AND c.run_id IS NOT NULL;
