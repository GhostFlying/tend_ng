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
    WHERE kind=NEW.kind AND source_key=NEW.identity ON CONFLICT DO NOTHING;
    INSERT INTO activity_clock SELECT seq,coalesce(NEW.at_ms,0) FROM issue_delivery_entries
    WHERE kind=NEW.kind AND source_key=NEW.identity ON CONFLICT DO NOTHING;
    INSERT INTO activity_scope SELECT NEW.issue,e.seq,c.sort_ms FROM issue_delivery_entries e
    JOIN activity_clock c ON c.entry=e.seq WHERE e.kind=NEW.kind AND e.source_key=NEW.identity
    ON CONFLICT DO NOTHING;
END;
CREATE TEMP VIEW activity_delivery_keys AS
SELECT e.seq AS delivery,coalesce(o.seq,e.seq) AS original,e.recorded_ms,
    (SELECT m.created_at*1000 FROM issue_delivery_messages l JOIN issue_messages m ON m.id=l.message_id
        WHERE l.entry_seq=e.seq ORDER BY l.message_seq LIMIT 1) AS message_ms
FROM issue_delivery_entries e LEFT JOIN issue_delivery_entries o
ON e.kind='input' AND o.kind='activity_input' AND o.source_key=e.source_key;
CREATE TEMP TRIGGER activity_delivery_scope AFTER INSERT ON main.issue_delivery_scope BEGIN
    INSERT INTO activity_clock SELECT original,coalesce(message_ms,recorded_ms,0) FROM activity_delivery_keys
    WHERE delivery=NEW.entry_seq ON CONFLICT DO NOTHING;
    INSERT INTO activity_scope SELECT NEW.issue_id,entry,sort_ms FROM activity_clock
    WHERE entry=(SELECT original FROM activity_delivery_keys WHERE delivery=NEW.entry_seq) ON CONFLICT DO NOTHING;
END;
CREATE TEMP TRIGGER activity_delivery_unlink AFTER DELETE ON main.issue_delivery_scope BEGIN
    DELETE FROM activity_scope WHERE issue_id=OLD.issue_id AND entry=(SELECT original FROM activity_delivery_keys WHERE delivery=OLD.entry_seq) AND NOT EXISTS(
        SELECT 1 FROM activity_originals WHERE entry=activity_scope.entry AND issue_id=OLD.issue_id
    );
END;

CREATE TEMP TRIGGER activity_pull_object AFTER INSERT ON main.issue_pulls BEGIN
    INSERT INTO activity_external_objects VALUES(NEW.url,NEW.issue_id) ON CONFLICT DO NOTHING;
END;
CREATE TEMP TRIGGER activity_watch_object AFTER INSERT ON main.external_watches BEGIN
    INSERT INTO activity_external_objects VALUES(NEW.url,NEW.issue_id) ON CONFLICT DO NOTHING;
END;
CREATE TEMP TRIGGER activity_task_phase AFTER UPDATE OF status ON main.tasks
WHEN OLD.status!=NEW.status AND NEW.status NOT IN ('running','waiting','completed','failed','cancelled') BEGIN
    INSERT INTO activity_intake VALUES('activity',lower(hex(randomblob(16))),NEW.issue_id,'tasks',
        CAST(unixepoch('subsec')*1000 AS INTEGER),1,json_object('type','task_phase','task',NEW.id,
        'previous',OLD.status,'state',NEW.status,'assignment',NEW.current_assignment));
END;

-- The provider replaces its PR snapshot on every probe. Compare public
-- metadata fields separately from CI/lifecycle facts and preserve A→B→A.
CREATE TEMP TRIGGER activity_pull_metadata AFTER UPDATE OF facts ON main.pulls
WHEN NEW.facts IS NOT NULL AND (
    OLD.facts->>'title' IS NOT NEW.facts->>'title' OR OLD.facts->>'draft' IS NOT NEW.facts->>'draft'
    OR OLD.facts->>'head_branch' IS NOT NEW.facts->>'head_branch'
    OR OLD.facts->>'head_repository' IS NOT NEW.facts->>'head_repository'
    OR OLD.facts->>'merge_commit_sha' IS NOT NEW.facts->>'merge_commit_sha'
) BEGIN
    INSERT INTO activity_intake SELECT 'activity',json_array('pull_detail',v.id),o.issue_id,'pulls',
        NEW.observed_at*1000,1,json_object('type','pull_detail','url',NEW.url,'title',NEW.facts->>'title',
        'draft',NEW.facts->>'draft','branch',NEW.facts->>'head_branch','repository',NEW.facts->>'head_repository',
        'merge_sha',NEW.facts->>'merge_commit_sha')
    FROM (SELECT lower(hex(randomblob(16))) AS id LIMIT 1) v CROSS JOIN activity_external_objects o WHERE o.url=NEW.url;
END;
