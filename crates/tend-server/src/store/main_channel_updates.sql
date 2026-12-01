CREATE INDEX IF NOT EXISTS main_channel_message_event ON main_channel_events(binding,message) WHERE kind='message';
CREATE INDEX IF NOT EXISTS main_channel_event_parts ON main_channel_parts(event,seq);

-- The public question now shows whether its answer actually reached a Run.
CREATE TRIGGER IF NOT EXISTS main_channel_answer_continuation AFTER UPDATE OF run_id ON issue_inputs
WHEN OLD.run_id IS NULL AND NEW.run_id IS NOT NULL
BEGIN
    INSERT INTO main_channel_events(binding,message,kind)
    SELECT b.id,m.id,'continuation' FROM attentions a JOIN chat_messages m ON m.seq=a.question_seq
    JOIN main_channel_bindings b ON b.enabled
    WHERE a.task_id=NEW.task_id AND a.answer_input_id=NEW.id AND m.chat_id='main';
END;

-- Re-project wholly unsent historical work. Preserve ambiguous receipts for
-- operator reconciliation; never start or replay a legacy standalone update.
UPDATE main_channel_events AS e SET prepared=0
WHERE e.prepared AND e.message IS NOT NULL
  AND EXISTS(SELECT 1 FROM main_channel_parts p WHERE p.event=e.seq AND p.state='ready')
  AND NOT EXISTS(SELECT 1 FROM main_channel_parts p WHERE p.event=e.seq AND p.state!='ready');
DELETE FROM main_channel_parts WHERE state='ready' AND event IN
    (SELECT seq FROM main_channel_events WHERE NOT prepared);
UPDATE main_channel_parts SET state='skipped',error='superseded standalone state update'
WHERE state IN ('sending','ready','unknown') AND event IN
    (SELECT seq FROM main_channel_events WHERE kind IN ('revision','answer','withdrawn','failure'));
