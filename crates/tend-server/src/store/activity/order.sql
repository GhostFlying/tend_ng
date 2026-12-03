ALTER TABLE issue_group_inbox ADD COLUMN sent_ms INTEGER;
ALTER TABLE issue_input_steers ADD COLUMN runner_received_ms INTEGER;

-- Run clocks survive replacement of task_runs.observation by the stop receipt.
CREATE TABLE activity_runs (
    run TEXT PRIMARY KEY, start_ms INTEGER, stop_ms INTEGER, outcome TEXT,
    stop_server_clock INTEGER NOT NULL
);
WITH starts AS MATERIALIZED (
    SELECT observation->>'run_id' AS run, coalesce(observation->>'started_ms',observation->>'started_at'*1000) AS start_ms
    FROM runner_run_events WHERE observation->'phase'->>'state'='started'
)
INSERT INTO activity_runs
SELECT r.id,coalesce(start.start_ms,m.created_at*1000),
    CASE WHEN r.observation->'phase'->>'state'='stopped' THEN coalesce(r.observation->>'stopped_ms',max(o.at_ms)) END,
    r.observation->'phase'->>'outcome',r.observation->>'stopped_ms' IS NULL
FROM task_runs r LEFT JOIN issue_messages m ON m.id=r.id AND m.kind='run'
LEFT JOIN starts start ON start.run=r.id
LEFT JOIN tasks t ON t.id=r.task_id
LEFT JOIN issue_delivery_entries e ON e.kind IN ('input','activity_input') AND e.source_key=json_array('stopped',r.id)
LEFT JOIN activity_originals o ON o.entry=e.seq AND o.issue_id=t.issue_id
GROUP BY r.id;

-- A position is an immutable page boundary. A successor closes the earlier
-- interval. Removed scope memberships leave a tombstone for delta readers.
CREATE TABLE activity_positions (
    version INTEGER PRIMARY KEY, issue TEXT NOT NULL, entry INTEGER NOT NULL,
    pinned INTEGER NOT NULL, at_ms INTEGER NOT NULL, run_clock TEXT,
    visible INTEGER NOT NULL DEFAULT 1, until_version INTEGER, received INTEGER NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX activity_position_current ON activity_positions(issue,entry) WHERE until_version IS NULL;
CREATE INDEX activity_position_page ON activity_positions(issue,pinned,at_ms,received,entry) WHERE visible AND until_version IS NULL;
CREATE INDEX activity_position_history ON activity_positions(issue,entry,version);
CREATE INDEX activity_position_delta ON activity_positions(issue,version);
CREATE VIEW activity_position_source AS
SELECT s.issue_id AS issue,s.entry,(r.run IS NOT NULL AND r.outcome IS NULL) AS pinned,
    CASE WHEN x.enqueued_ms/1000=o.at_ms/1000 AND x.enqueued_ms>o.at_ms THEN x.enqueued_ms
         WHEN r.run IS NULL THEN coalesce(f.sent_ms,m.created_at*1000,o.at_ms,s.sort_ms)
         WHEN r.outcome IS NULL THEN coalesce(r.start_ms,m.created_at*1000,0)
         ELSE coalesce(r.stop_ms,0) END AS at_ms,
    CASE WHEN r.run IS NOT NULL THEN json_object('run',r.run,'start_ms',coalesce(r.start_ms,m.created_at*1000),
         'stop_ms',r.stop_ms,'outcome',r.outcome,'stop_server_clock',r.stop_server_clock) END AS run_clock,
    coalesce(o.detail->>'type'='received',0) AS received
FROM activity_scope s JOIN issue_delivery_entries e ON e.seq=s.entry
LEFT JOIN issue_messages m ON e.kind='message' AND m.id=e.source_key
LEFT JOIN issue_group_inbox f ON f.local_id=m.id
LEFT JOIN activity_originals o ON o.entry=s.entry AND o.issue_id=s.issue_id
-- Only an integer-second receipt from this exact input needs an enqueue lower bound.
LEFT JOIN issue_delivery_inputs x ON o.detail->>'type'='received' AND NOT o.server_clock
    AND coalesce(o.detail->>'precision','s')='s' AND x.input_id=o.detail->>'input'
LEFT JOIN activity_runs r ON r.run=CASE WHEN m.kind='run' THEN m.run_id
    WHEN e.kind IN ('input','activity_input') AND json_valid(e.source_key) THEN CASE WHEN e.source_key->>0='stopped'
        AND NOT EXISTS(SELECT 1 FROM issue_messages WHERE id=e.source_key->>1 AND kind='run')
        THEN e.source_key->>1 END END;
INSERT INTO activity_positions(issue,entry,pinned,at_ms,run_clock,received)
SELECT issue,entry,pinned,at_ms,run_clock,received FROM activity_position_source;

CREATE TRIGGER activity_position_replace BEFORE INSERT ON activity_positions BEGIN
    -- The successor's automatically allocated version is only known after insert.
    UPDATE activity_positions SET until_version=-1
    WHERE issue=NEW.issue AND entry=NEW.entry AND until_version IS NULL;
END;
CREATE TRIGGER activity_position_close AFTER INSERT ON activity_positions BEGIN
    UPDATE activity_positions SET until_version=NEW.version
    WHERE issue=NEW.issue AND entry=NEW.entry AND until_version=-1;
END;
CREATE INDEX activity_position_closing ON activity_positions(issue,entry) WHERE until_version=-1;
CREATE TRIGGER activity_position_added AFTER INSERT ON activity_scope BEGIN
    INSERT INTO activity_positions(issue,entry,pinned,at_ms,run_clock,received)
    SELECT issue,entry,pinned,at_ms,run_clock,received FROM activity_position_source
    WHERE issue=NEW.issue_id AND entry=NEW.entry;
END;
CREATE TRIGGER activity_position_removed AFTER DELETE ON activity_scope BEGIN
    INSERT INTO activity_positions(issue,entry,pinned,at_ms,visible) VALUES(OLD.issue_id,OLD.entry,0,OLD.sort_ms,0);
END;
CREATE TRIGGER activity_run_started AFTER INSERT ON task_runs BEGIN
    INSERT INTO activity_runs VALUES(NEW.id,coalesce(NEW.observation->>'started_ms',NEW.observation->>'started_at'*1000),
        CASE WHEN NEW.observation->'phase'->>'state'='stopped' THEN
            coalesce(NEW.observation->>'stopped_ms',CAST(unixepoch('subsec')*1000 AS INTEGER)) END,
        NEW.observation->'phase'->>'outcome',NEW.observation->>'stopped_ms' IS NULL);
END;
CREATE TRIGGER activity_run_ended AFTER UPDATE OF observation ON task_runs
WHEN OLD.observation->'phase'->>'state'='started' AND NEW.observation->'phase'->>'state'='stopped' BEGIN
    UPDATE activity_runs SET outcome=NEW.observation->'phase'->>'outcome',
        stop_ms=coalesce(NEW.observation->>'stopped_ms',CAST(unixepoch('subsec')*1000 AS INTEGER)),
        stop_server_clock=NEW.observation->>'stopped_ms' IS NULL WHERE run=NEW.id;
    INSERT INTO activity_positions(issue,entry,pinned,at_ms,run_clock,received)
    SELECT issue,entry,pinned,at_ms,run_clock,received FROM activity_position_source
    WHERE issue=(SELECT issue_id FROM tasks WHERE id=NEW.task_id)
      AND entry=(SELECT entry_seq FROM issue_delivery_messages WHERE message_id=NEW.id);
END;
