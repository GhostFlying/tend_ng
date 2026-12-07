ALTER TABLE attentions ADD COLUMN cleared_by_message_id TEXT REFERENCES issue_messages(id);
CREATE INDEX attentions_by_cleared_message ON attentions(cleared_by_message_id)
    WHERE cleared_by_message_id IS NOT NULL;

DROP INDEX board_open_attentions;
CREATE INDEX board_open_attentions ON attentions(issue_id)
    WHERE question_seq IS NOT NULL AND answer_input_id IS NULL
      AND withdrawal_operation_id IS NULL AND cleared_by_message_id IS NULL;

CREATE TRIGGER main_channel_cleared AFTER UPDATE OF cleared_by_message_id ON attentions
WHEN OLD.cleared_by_message_id IS NULL AND NEW.cleared_by_message_id IS NOT NULL
BEGIN
    INSERT INTO main_channel_events(binding,message,kind)
    SELECT b.id,m.id,'withdrawn' FROM main_channel_bindings b
    JOIN chat_messages m ON m.seq=NEW.question_seq AND m.chat_id='main' WHERE b.enabled;
END;

-- Upgrade the current projection without altering the v117 dialogue migration.
DROP VIEW activity_dialogue_source;
DROP TRIGGER activity_dialogue_attention;
DROP TRIGGER activity_dialogue_proposal;

CREATE VIEW activity_dialogue_source AS
SELECT s.issue_id AS issue,s.entry,
    (
      NOT EXISTS (SELECT 1 FROM issue_delivery_inputs x
          JOIN proposal_decisions d ON d.input_id=x.input_id
          WHERE x.entry_seq=coalesce(delivery.seq,e.seq))
      AND NOT EXISTS (SELECT 1 FROM proposal_decisions d WHERE d.input_id=o.detail->>'input')
      AND (
        EXISTS (
          SELECT 1 FROM issue_delivery_messages l JOIN issue_messages m ON m.seq=l.message_seq
          WHERE l.issue_id=s.issue_id AND l.entry_seq=coalesce(delivery.seq,e.seq)
            AND m.kind IN ('user','agent','dispatch','relay') AND trim(m.text)<>''
            AND NOT EXISTS (SELECT 1 FROM issue_native_replies f
                WHERE f.message_id=m.id AND f.explicit_message_id IS NOT NULL)
            AND NOT EXISTS (SELECT 1 FROM attentions a WHERE a.withdrawal_operation_id=m.id)
        )
        OR CASE o.detail->>'type'
          WHEN 'report' THEN coalesce(trim(o.detail->>'summary')<>'',0)
          WHEN 'review' THEN coalesce(trim(o.detail->>'conclusion')<>'',0)
          WHEN 'answer' THEN coalesce(trim(o.detail->>'answer')<>'',0)
          WHEN 'attention' THEN EXISTS (
              SELECT 1 FROM attentions a JOIN chat_messages q ON q.seq=a.question_seq
              WHERE a.id=o.detail->>'attention' AND a.answer_input_id IS NULL
                AND a.withdrawal_operation_id IS NULL AND a.cleared_by_message_id IS NULL)
          ELSE 0 END
        OR (payload.payload->>'kind'='attention_answered'
            AND coalesce(trim(payload.payload->>'answer')<>'',0))
        OR (payload.payload->>'kind'='review_finished' AND coalesce(trim(payload.payload->'result'->>'conclusion')<>'',0))
        OR (payload.payload->>'kind'='artifact_available' AND coalesce(trim(payload.payload->>'text')<>'',0))
      )
    ) IS TRUE AS dialogue
FROM activity_scope s CROSS JOIN issue_delivery_entries e ON e.seq=s.entry
LEFT JOIN issue_delivery_entries delivery ON e.kind='activity_input' AND delivery.kind='input'
    AND delivery.source_key=e.source_key
LEFT JOIN activity_originals o ON o.entry=s.entry AND o.issue_id=s.issue_id
LEFT JOIN issue_inputs payload ON e.kind IN ('input','activity_input') AND payload.id=e.source_key;

CREATE TRIGGER activity_dialogue_attention AFTER UPDATE OF question_seq,answer_input_id,withdrawal_operation_id,cleared_by_message_id ON attentions
WHEN NEW.question_seq IS NOT OLD.question_seq OR NEW.answer_input_id IS NOT OLD.answer_input_id
    OR NEW.withdrawal_operation_id IS NOT OLD.withdrawal_operation_id
    OR NEW.cleared_by_message_id IS NOT OLD.cleared_by_message_id BEGIN
    INSERT INTO activity_prompt_refresh VALUES(NEW.issue_id,NEW.id);
END;
CREATE TRIGGER activity_dialogue_proposal AFTER INSERT ON proposal_versions BEGIN
    INSERT INTO activity_prompt_refresh SELECT issue_id,id FROM attentions
    WHERE id=NEW.attention_id AND question_seq IS NOT NULL
        AND answer_input_id IS NULL AND withdrawal_operation_id IS NULL AND cleared_by_message_id IS NULL;
END;
