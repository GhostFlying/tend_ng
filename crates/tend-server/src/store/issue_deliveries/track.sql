-- One write-side adapter for backfill and all live durable ingress. This is
-- installed on the same Store connections as the board's projection tracking.
CREATE TEMP TABLE issue_delivery_intake (
    kind TEXT, id TEXT, at_ms INTEGER, historical INTEGER NOT NULL
);
CREATE TEMP TRIGGER issue_delivery_index_input AFTER INSERT ON issue_delivery_intake
WHEN NEW.kind='input' BEGIN
    INSERT INTO issue_delivery_entries(kind,source_key,recorded_ms)
    SELECT k.entry_kind,k.source_key,NEW.at_ms FROM issue_delivery_input_keys k WHERE k.id=NEW.id
    ON CONFLICT(kind,source_key) DO NOTHING;
    INSERT INTO issue_delivery_inputs(input_id,entry_seq,source_issue,original_issue,forward_run,target_issue,
        enqueued_task,enqueued_assignment,enqueued_ms,batch_task,batch_key,due_ms,wake_ms)
    SELECT k.id,e.seq,k.source_issue,k.original_issue,k.forward_run,k.target_issue,
        CASE WHEN NOT NEW.historical THEN k.task_id END,
        CASE WHEN NOT NEW.historical THEN k.assignment_id END,
        NEW.at_ms,k.task_id,k.batch_key,k.wake_at,k.wake_at
    FROM issue_delivery_input_keys k JOIN issue_delivery_entries e
        ON e.kind=k.entry_kind AND e.source_key=k.source_key WHERE k.id=NEW.id
    ON CONFLICT(input_id) DO NOTHING;
    INSERT OR IGNORE INTO issue_delivery_input_scope
    SELECT source_issue,entry_seq,seq FROM issue_delivery_inputs WHERE input_id=NEW.id
    UNION ALL
    SELECT target_issue,entry_seq,seq FROM issue_delivery_inputs WHERE input_id=NEW.id
    UNION ALL
    SELECT original_issue,entry_seq,seq FROM issue_delivery_inputs WHERE input_id=NEW.id;
    INSERT OR IGNORE INTO issue_delivery_scope
    SELECT source_issue,entry_seq FROM issue_delivery_inputs WHERE input_id=NEW.id
    UNION ALL
    SELECT target_issue,entry_seq FROM issue_delivery_inputs WHERE input_id=NEW.id
    UNION ALL
    SELECT original_issue,entry_seq FROM issue_delivery_inputs WHERE input_id=NEW.id;
    DELETE FROM issue_delivery_intake;
END;
CREATE TEMP TRIGGER issue_delivery_index_message AFTER INSERT ON issue_delivery_intake
WHEN NEW.kind='message' BEGIN
    INSERT INTO issue_delivery_entries(kind,source_key,recorded_ms)
    SELECT k.entry_kind,k.source_key,NEW.at_ms FROM issue_delivery_message_keys k WHERE k.id=NEW.id
    ON CONFLICT(kind,source_key) DO NOTHING;
    INSERT INTO issue_delivery_messages(message_id,issue_id,entry_seq,message_seq)
    SELECT k.id,k.issue_id,e.seq,k.seq FROM issue_delivery_message_keys k JOIN issue_delivery_entries e
        ON e.kind=k.entry_kind AND e.source_key=k.source_key WHERE k.id=NEW.id
    ON CONFLICT(message_id) DO NOTHING;
    INSERT OR IGNORE INTO issue_delivery_scope
    SELECT issue_id,entry_seq FROM issue_delivery_messages WHERE message_id=NEW.id;
    DELETE FROM issue_delivery_intake;
END;
CREATE TEMP TRIGGER issue_delivery_index_steer AFTER INSERT ON issue_delivery_intake
WHEN NEW.kind='steer' BEGIN
    INSERT INTO issue_delivery_entries(kind,source_key,recorded_ms)
    SELECT 'steer',k.id,NEW.at_ms FROM issue_delivery_steer_keys k WHERE k.id=NEW.id
    ON CONFLICT(kind,source_key) DO NOTHING;
    INSERT OR IGNORE INTO issue_delivery_scope
    SELECT k.issue_id,e.seq FROM issue_delivery_steer_keys k
    JOIN issue_delivery_entries e ON e.kind='steer' AND e.source_key=k.id WHERE k.id=NEW.id;
    DELETE FROM issue_delivery_intake;
END;
CREATE TEMP TRIGGER issue_delivery_input AFTER INSERT ON main.issue_inputs BEGIN
    INSERT INTO issue_delivery_intake VALUES ('input',NEW.id,CAST(unixepoch('subsec')*1000 AS INTEGER),0);
END;
CREATE TEMP TRIGGER issue_delivery_message AFTER INSERT ON main.issue_messages BEGIN
    INSERT INTO issue_delivery_intake VALUES ('message',NEW.id,CAST(unixepoch('subsec')*1000 AS INTEGER),0);
END;
CREATE TEMP TRIGGER issue_delivery_steer AFTER INSERT ON main.task_controls
WHEN NEW.action->>'kind'='steer' BEGIN
    INSERT INTO issue_delivery_intake VALUES ('steer',NEW.id,CAST(unixepoch('subsec')*1000 AS INTEGER),0);
END;
CREATE TEMP TRIGGER issue_delivery_input_window
AFTER UPDATE OF wake_at,review_comment_batch_key ON main.issue_inputs
WHEN (NEW.wake_at IS NOT NULL OR NEW.review_comment_batch_key IS NOT NULL)
    AND (OLD.wake_at IS NOT NEW.wake_at OR OLD.review_comment_batch_key IS NOT NEW.review_comment_batch_key)
BEGIN
    UPDATE issue_delivery_inputs SET
        due_ms=coalesce(due_ms,NEW.wake_at),
        wake_ms=coalesce(wake_ms,NEW.wake_at),
        batch_key=coalesce(batch_key,
            'mr:' || NEW.review_comment_batch_key,'window:' || NEW.wake_at)
    WHERE input_id=NEW.id;
END;

CREATE TEMP TRIGGER issue_delivery_initial_review AFTER INSERT ON main.tend_reviews BEGIN
    INSERT OR IGNORE INTO issue_delivery_reviews(request_id,entry_seq,author_issue)
    SELECT NEW.request_id,m.entry_seq,NEW.author_issue_id
    FROM child_dispatches d CROSS JOIN issue_delivery_messages m ON m.message_id=d.operation_id
    WHERE d.operation_id=NEW.request_id AND d.task_id=NEW.review_task_id;
    INSERT OR IGNORE INTO issue_delivery_scope
    SELECT author_issue,entry_seq FROM issue_delivery_reviews WHERE request_id=NEW.request_id;
END;

CREATE TEMP TRIGGER issue_delivery_index_new_cohorts AFTER INSERT ON main.issue_delivery_inputs
WHEN NEW.batch_key IS NOT NULL OR NEW.wake_ms IS NOT NULL OR NEW.flush_id IS NOT NULL BEGIN
    INSERT OR IGNORE INTO issue_delivery_batch_scope
    SELECT scope.issue_id,c.cohort,NEW.seq
    FROM (SELECT NEW.source_issue AS issue_id UNION SELECT NEW.target_issue UNION SELECT NEW.original_issue) scope
    CROSS JOIN issue_delivery_cohorts c WHERE c.seq=NEW.seq;
END;
CREATE TEMP TRIGGER issue_delivery_index_updated_cohorts
AFTER UPDATE OF batch_key,wake_ms,flush_id ON main.issue_delivery_inputs
WHEN OLD.batch_key IS NOT NEW.batch_key OR OLD.wake_ms IS NOT NEW.wake_ms OR OLD.flush_id IS NOT NEW.flush_id BEGIN
    INSERT OR IGNORE INTO issue_delivery_batch_scope
    SELECT scope.issue_id,c.cohort,NEW.seq
    FROM (SELECT NEW.source_issue AS issue_id UNION SELECT NEW.target_issue UNION SELECT NEW.original_issue) scope
    CROSS JOIN issue_delivery_cohorts c WHERE c.seq=NEW.seq;
END;
CREATE TEMP TRIGGER issue_delivery_flush AFTER INSERT ON main.issue_input_flushes BEGIN
    UPDATE issue_delivery_inputs SET flush_id=NEW.flush_id WHERE input_id=NEW.input_id AND flush_id IS NULL;
END;
