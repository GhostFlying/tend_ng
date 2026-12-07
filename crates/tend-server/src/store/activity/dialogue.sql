-- Historical v117 migration. The current Attention filters and triggers are
-- replaced by owner_message_attention_clear.sql after the new column exists.
-- A sparse index of current, visible positions in the snapshot ordering.
-- Closed historical positions still support regular keyset reads, but never
-- participate in the latest-page dialogue seek.
ALTER TABLE activity_snapshot_blocks ADD COLUMN dialogue INTEGER NOT NULL DEFAULT 0;
CREATE INDEX activity_snapshot_dialogue
    ON activity_snapshot_blocks(issue,level,block,pinned,at_ms,received,entry) WHERE dialogue;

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
                AND a.withdrawal_operation_id IS NULL)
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

CREATE INDEX activity_approval_entries ON issue_delivery_inputs(entry_seq,input_id);
CREATE INDEX activity_attention_withdrawal ON attentions(withdrawal_operation_id)
    WHERE withdrawal_operation_id IS NOT NULL;

WITH selected AS MATERIALIZED (
    SELECT p.version FROM activity_dialogue_source s
    CROSS JOIN activity_positions p ON p.issue=s.issue AND p.entry=s.entry
    WHERE p.until_version IS NULL AND p.visible AND s.dialogue)
UPDATE activity_snapshot_blocks SET dialogue=1 WHERE version IN (SELECT version FROM selected);

CREATE TRIGGER activity_dialogue_block AFTER INSERT ON activity_snapshot_blocks
WHEN EXISTS (SELECT 1 FROM activity_positions p WHERE p.version=NEW.version AND p.until_version IS NULL)
 AND EXISTS (SELECT 1 FROM activity_dialogue_source s WHERE s.issue=NEW.issue AND s.entry=NEW.entry AND s.dialogue)
BEGIN
    UPDATE activity_snapshot_blocks SET dialogue=1
    WHERE version=NEW.version AND level=NEW.level AND block=NEW.block;
END;

-- Late facts can enrich an already projected row. Reclassify by its exact
-- Issue and entry only. Old snapshots retain their ordering, like the rest
-- of the timeline whose evidence is read at its current revision.
CREATE VIEW activity_dialogue_refresh(issue,entry) AS SELECT NULL,NULL WHERE 0;
CREATE TRIGGER activity_dialogue_refresh_entry INSTEAD OF INSERT ON activity_dialogue_refresh BEGIN
    UPDATE activity_snapshot_blocks SET dialogue=EXISTS (
        SELECT 1 FROM activity_dialogue_source s WHERE s.issue=NEW.issue AND s.entry=NEW.entry AND s.dialogue)
    WHERE version=(SELECT version FROM activity_positions
        WHERE issue=NEW.issue AND entry=NEW.entry AND until_version IS NULL AND visible);
END;

CREATE TRIGGER activity_dialogue_original AFTER INSERT ON activity_originals BEGIN
    INSERT INTO activity_dialogue_refresh VALUES(NEW.issue_id,NEW.entry);
END;
CREATE TRIGGER activity_dialogue_message AFTER INSERT ON issue_delivery_messages BEGIN
    INSERT INTO activity_dialogue_refresh VALUES(NEW.issue_id,NEW.entry_seq);
END;
CREATE TRIGGER activity_dialogue_message_text AFTER UPDATE OF text ON issue_messages
WHEN NEW.text IS NOT OLD.text BEGIN
    INSERT INTO activity_dialogue_refresh SELECT issue_id,entry_seq
    FROM issue_delivery_messages WHERE message_id=NEW.id;
END;
CREATE TRIGGER activity_dialogue_native AFTER UPDATE OF explicit_message_id ON issue_native_replies
WHEN NEW.explicit_message_id IS NOT OLD.explicit_message_id BEGIN
    INSERT INTO activity_dialogue_refresh SELECT issue_id,entry_seq
    FROM issue_delivery_messages WHERE message_id=NEW.message_id;
END;

-- Republishing a prompt changes only the read revision, not its position.
-- The closed blocks lose sparse membership, and the new blocks reclassify
-- the current question against the settled or revised original.
CREATE VIEW activity_prompt_refresh(issue,attention) AS SELECT NULL,NULL WHERE 0;
CREATE TRIGGER activity_prompt_refresh_entry INSTEAD OF INSERT ON activity_prompt_refresh BEGIN
    INSERT INTO activity_positions(issue,entry,pinned,at_ms,run_clock,received)
    SELECT p.issue,p.entry,p.pinned,p.at_ms,p.run_clock,p.received FROM issue_delivery_entries e
    JOIN activity_positions p ON p.issue=NEW.issue AND p.entry=e.seq AND p.until_version IS NULL AND p.visible
    WHERE e.kind IN ('input','activity_input') AND e.source_key=NEW.attention;
END;

CREATE TRIGGER activity_dialogue_attention AFTER UPDATE OF question_seq,answer_input_id,withdrawal_operation_id ON attentions
WHEN NEW.question_seq IS NOT OLD.question_seq OR NEW.answer_input_id IS NOT OLD.answer_input_id
    OR NEW.withdrawal_operation_id IS NOT OLD.withdrawal_operation_id BEGIN
    INSERT INTO activity_prompt_refresh VALUES(NEW.issue_id,NEW.id);
END;
CREATE TRIGGER activity_dialogue_proposal AFTER INSERT ON proposal_versions BEGIN
    INSERT INTO activity_prompt_refresh SELECT issue_id,id FROM attentions
    WHERE id=NEW.attention_id AND question_seq IS NOT NULL
        AND answer_input_id IS NULL AND withdrawal_operation_id IS NULL;
END;

CREATE TRIGGER activity_dialogue_approval AFTER INSERT ON proposal_decisions BEGIN
    INSERT INTO activity_dialogue_refresh
    SELECT s.issue_id,s.entry_seq FROM issue_delivery_inputs x
    JOIN issue_delivery_input_scope s ON s.input_seq=x.seq AND s.entry_seq=x.entry_seq
        AND s.issue_id IN (x.source_issue,x.target_issue,x.original_issue)
    WHERE x.input_id=NEW.input_id;
END;
CREATE TRIGGER activity_dialogue_reassigned AFTER UPDATE OF entry_seq ON issue_delivery_inputs
WHEN NEW.entry_seq!=OLD.entry_seq BEGIN
    INSERT INTO activity_dialogue_refresh
    SELECT s.issue_id,s.entry FROM (SELECT NEW.source_issue AS issue_id
        UNION SELECT NEW.target_issue UNION SELECT NEW.original_issue) owner
    JOIN activity_scope s ON s.issue_id=owner.issue_id AND s.entry=NEW.entry_seq;
END;
