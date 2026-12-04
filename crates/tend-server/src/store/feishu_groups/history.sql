-- The caller has just inserted the first dedicated binding in this write
-- transaction. Live dispatch sees that binding starting with the next writer.
WITH questions AS (
    SELECT a.*, q.created_at AS asked_at, e.seq AS asked_seq FROM attentions a
    JOIN chat_messages q ON q.seq=a.question_seq
    LEFT JOIN issue_delivery_entries e ON e.kind='activity' AND e.source_key=json_array('decision_route',a.id)
    WHERE a.issue_id=:issue AND NOT EXISTS(SELECT 1 FROM issue_review_routes WHERE source=a.id)
), versions AS (
    SELECT v.*,e.seq AS entry FROM proposal_versions v JOIN questions q ON q.id=v.attention_id
    LEFT JOIN issue_delivery_entries e ON e.kind='activity' AND e.source_key=json_array('proposal',v.attention_id,v.version)
), history(kind,source,version,original_time,entry) AS (
    SELECT 'message_post',m.id,NULL,m.created_at,l.entry_seq FROM issue_messages m
    LEFT JOIN issue_delivery_messages l ON l.message_id=m.id
    WHERE m.issue_id=:issue AND m.kind IN ('dispatch','user','agent','relay')
      AND NOT EXISTS(SELECT 1 FROM issue_group_inbox WHERE local_id=m.id)
      AND NOT EXISTS(SELECT 1 FROM issue_review_routes WHERE source=m.id)
      AND NOT EXISTS(SELECT 1 FROM investigation_conclusions WHERE message_id=m.id)
      AND NOT (m.kind='agent' AND m.id='startup-failure-'||coalesce(m.run_id,''))
      AND NOT EXISTS(SELECT 1 FROM issue_native_replies n WHERE n.message_id=m.id
          AND (n.explicit_message_id IS NOT NULL OR n.result_id IS NOT NULL OR EXISTS(
              SELECT 1 FROM issue_group_inbox WHERE local_id=m.reply_to)))
      AND NOT EXISTS(SELECT 1 FROM runner_operations op JOIN issue_attention_replies a
          ON a.input_id=op.operation->'action'->>'reply_to' WHERE op.id=m.id AND a.feishu_local_id IS NOT NULL)
    UNION ALL
    SELECT 'report_parts',r.id,NULL,o.at_ms/1000,e.seq FROM issue_reports r
    LEFT JOIN issue_delivery_entries e ON e.kind='activity' AND e.source_key=json_array('report',r.id)
    LEFT JOIN activity_originals o ON o.issue_id=r.issue_id AND o.entry=e.seq
    WHERE r.issue_id=:issue AND NOT EXISTS(SELECT 1 FROM issue_review_routes WHERE source=r.id)
    UNION ALL
    SELECT 'artifact',a.id,NULL,o.at_ms/1000,o.entry FROM artifacts a
    LEFT JOIN activity_originals o ON o.issue_id=a.issue_id AND o.entry=(
        SELECT max(e.seq) FROM issue_delivery_entries e WHERE e.source_key=a.id AND e.kind IN ('activity_input','input'))
    WHERE a.issue_id=:issue AND a.published AND NOT EXISTS(SELECT 1 FROM issue_review_routes WHERE source=a.id)
      AND NOT EXISTS(SELECT 1 FROM report_artifacts f JOIN issue_review_routes r ON r.source=f.report_id WHERE f.artifact_id=a.id)
    UNION ALL
    SELECT 'attention',q.id,(SELECT max(version) FROM versions v WHERE v.attention_id=q.id
        AND (v.version=1 OR v.entry<=q.asked_seq)),q.asked_at,q.asked_seq FROM questions q
    UNION ALL
    SELECT 'proposal_revision',v.operation_id,v.version,v.updated_at,v.entry FROM versions v
    JOIN questions q ON q.id=v.attention_id WHERE v.version>1 AND v.entry>q.asked_seq
    UNION ALL
    SELECT 'attention_answer',q.id,NULL,coalesce(m.created_at,r.received_at,d.decided_at,e.recorded_ms/1000,q.asked_at),
        coalesce(e.seq,q.asked_seq) FROM questions q
    LEFT JOIN chat_messages m ON m.seq=q.answer_seq
    LEFT JOIN issue_attention_replies r ON r.input_id=q.answer_input_id
    LEFT JOIN proposal_decisions d ON d.attention_id=q.id
    LEFT JOIN issue_delivery_entries e ON e.kind='input' AND e.source_key=q.answer_input_id
    WHERE q.answer_input_id IS NOT NULL AND r.feishu_local_id IS NULL
)
INSERT INTO issue_group_outbox(binding,kind,source,proposal_version)
SELECT :binding,kind,source,version FROM history ORDER BY original_time,entry,source
