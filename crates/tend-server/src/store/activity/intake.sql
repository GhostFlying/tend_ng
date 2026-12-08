CREATE TEMP VIEW activity_intake(kind,identity,issue,source,at_ms,server_clock,detail) AS
SELECT NULL,NULL,NULL,NULL,NULL,NULL,NULL WHERE 0;
-- Reserve a separate occurrence identity if delivery hasn't happened yet.
-- A later enqueue must receive its own normal delivery sequence.
CREATE TEMP VIEW activity_write AS SELECT * FROM activity_intake;
CREATE TEMP TRIGGER activity_resolve INSTEAD OF INSERT ON activity_intake BEGIN
    INSERT INTO activity_write SELECT CASE WHEN NEW.kind='input' AND
        (EXISTS(SELECT 1 FROM issue_delivery_entries WHERE kind='activity_input' AND source_key=NEW.identity)
         OR NOT EXISTS(SELECT 1 FROM issue_delivery_entries WHERE kind='input' AND source_key=NEW.identity))
        THEN 'activity_input' ELSE NEW.kind END, NEW.identity,NEW.issue,NEW.source,NEW.at_ms,NEW.server_clock,NEW.detail;
END;
CREATE TEMP TRIGGER activity_record INSTEAD OF INSERT ON activity_write BEGIN
    INSERT INTO issue_delivery_entries(kind,source_key,recorded_ms)
    VALUES(NEW.kind,NEW.identity,NULL) ON CONFLICT(kind,source_key) DO NOTHING;
    INSERT INTO activity_originals
    SELECT seq,NEW.issue,NEW.source,NEW.at_ms,NEW.server_clock,NEW.detail FROM issue_delivery_entries
    WHERE kind=NEW.kind AND source_key=NEW.identity
    ON CONFLICT(entry,issue_id) DO UPDATE SET detail=excluded.detail
    WHERE excluded.source='workspace_preparations' AND activity_originals.detail IS NOT excluded.detail;
    INSERT INTO activity_clock SELECT seq,coalesce(NEW.at_ms,0) FROM issue_delivery_entries
    WHERE kind=NEW.kind AND source_key=NEW.identity ON CONFLICT DO NOTHING;
    INSERT INTO activity_scope SELECT NEW.issue,e.seq,c.sort_ms FROM issue_delivery_entries e
    JOIN activity_clock c ON c.entry=e.seq WHERE e.kind=NEW.kind AND e.source_key=NEW.identity
    ON CONFLICT DO NOTHING;
END;
