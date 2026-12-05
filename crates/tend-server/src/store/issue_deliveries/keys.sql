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
SELECT p.id, t.issue_id AS target_issue, coalesce(sender.issue_id,source.id) AS source_issue,
    coalesce(question.issue_id,source.id) AS original_issue, CASE WHEN sender.id IS NOT NULL THEN sent.id END AS forward_run, p.task_id,
    a.id AS assignment_id, p.wake_at,
    CASE WHEN m.entry_seq IS NOT NULL THEN e.kind
         WHEN p.payload->>'kind'='child_report' THEN 'activity' ELSE 'input' END AS entry_kind,
    CASE WHEN m.entry_seq IS NOT NULL THEN e.source_key
         WHEN p.payload->>'kind'='child_report' THEN json_array('report',p.id)
         WHEN p.payload->>'kind'='attention_requested' THEN coalesce(p.payload->>'attention_id',p.id)
         WHEN p.payload->>'kind'='external_fact' AND p.payload->>'fact_id' IS NOT NULL
             THEN json_array(CASE WHEN p.payload->'fact'->>'event'='cq' THEN 'cq'
                 WHEN p.payload->'fact'->>'url' LIKE 'https://code.byted.org/%' THEN 'codebase_pull'
                 ELSE 'github' END,p.payload->>'fact_id')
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
LEFT JOIN attentions question ON p.payload->>'kind'='attention_requested' AND question.id=p.payload->>'attention_id'
LEFT JOIN runner_assignments a ON a.id=t.current_assignment AND a.state='accepted'
LEFT JOIN issue_delivery_messages m ON m.message_id=p.payload->'message'->>'id'
    AND m.issue_id=source.id AND p.payload->>'kind'='issue_message'
LEFT JOIN issue_messages relay ON relay.id=m.message_id AND relay.forwarded_from IS NOT NULL
LEFT JOIN issue_messages original ON original.id=relay.forwarded_from
LEFT JOIN runner_operations op ON op.id=relay.id
    AND op.operation->'action'->>'kind'='forward_issue_message'
    AND op.operation->'action'->>'message_id'=original.id
    AND op.operation->'action'->>'child_issue_id'=relay.issue_id
LEFT JOIN runner_assignments author ON author.id=op.operation->>'assignment_id' AND author.runner_id=op.runner_id
LEFT JOIN task_runs sent ON sent.id=op.operation->>'run_id' AND sent.assignment_id=author.id
    AND sent.task_id=p.payload->>'child_task_id' AND sent.task_id=author.task_id
LEFT JOIN tasks sender ON sender.id=sent.task_id AND sender.issue_id=original.issue_id
LEFT JOIN issue_delivery_entries e ON e.seq=m.entry_seq
WHERE p.payload->>'kind' IN ('timer_due','external_fact','codebase_review_comment','issue_closed',
    'issue_message','child_report','attention_requested','attention_answered','artifact_available',
    'no_candidate','review_finished','review_requested','task_cancelled','task_stopped')
  AND (p.payload->>'kind'!='issue_message' OR m.entry_seq IS NOT NULL)
  AND (p.payload->>'kind'!='codebase_review_comment' OR p.payload->>'mode'='required');

CREATE TEMP VIEW issue_delivery_steer_keys AS
SELECT c.id, t.issue_id FROM task_controls c
JOIN tasks t ON t.id=c.task_id
WHERE c.action->>'kind'='steer' AND c.run_id IS NOT NULL;


-- Keys distinguish an actual scheduling window from an explicit early flush.
-- A shared wake connects separately named batches only when the scheduler
-- stored the exact same Task and wake timestamp on their inputs.
CREATE TEMP VIEW issue_delivery_cohorts AS
SELECT seq,CASE WHEN batch_key GLOB 'github:*' OR batch_key GLOB 'external:*' OR batch_key GLOB 'mr:codebase:*'
                THEN json_array('batch',batch_key)
                ELSE json_array('batch',batch_task,batch_key) END AS cohort
FROM issue_delivery_inputs WHERE batch_key IS NOT NULL
UNION ALL
SELECT seq,json_array('wake',batch_task,wake_ms) FROM issue_delivery_inputs WHERE wake_ms IS NOT NULL
UNION ALL
SELECT seq,json_array('flush',flush_id) FROM issue_delivery_inputs WHERE flush_id IS NOT NULL;
