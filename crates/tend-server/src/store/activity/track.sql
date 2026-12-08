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

-- Publish a new version of the same preparation row at its original position.
CREATE TEMP TRIGGER activity_preparation_refresh AFTER UPDATE OF detail ON main.activity_originals
WHEN NEW.source='workspace_preparations' BEGIN
    INSERT INTO activity_positions(issue,entry,pinned,at_ms,run_clock,received)
    SELECT issue,entry,pinned,at_ms,run_clock,received FROM activity_positions
    WHERE issue=NEW.issue_id AND entry=NEW.entry AND until_version IS NULL AND visible;
END;

-- Refresh inline evidence on previously loaded originals, even on an old page.
CREATE TEMP TRIGGER activity_input_evidence AFTER INSERT ON main.activity_originals
WHEN NEW.detail->>'type' IN ('message_enqueued','received','steer_received') BEGIN
    INSERT INTO activity_positions(issue,entry,pinned,at_ms,run_clock,received)
    SELECT p.issue,p.entry,p.pinned,p.at_ms,p.run_clock,p.received FROM issue_delivery_inputs x
    JOIN activity_delivery_keys k ON k.delivery=x.entry_seq
    JOIN activity_scope s ON s.entry=k.original AND s.issue_id IN (x.source_issue,x.target_issue,x.original_issue)
    JOIN activity_positions p ON p.issue=s.issue_id AND p.entry=s.entry AND p.until_version IS NULL AND p.visible
    WHERE x.input_id=NEW.detail->>'input';
END;

-- A recovered Feishu send receipt can attach a decision to an old message.
-- Existing scopes keep their ordering key but must publish the changed evidence.
CREATE TEMP TRIGGER activity_input_reassigned AFTER UPDATE OF entry_seq ON main.issue_delivery_inputs
WHEN OLD.entry_seq != NEW.entry_seq BEGIN
    INSERT INTO activity_positions(issue,entry,pinned,at_ms,run_clock,received)
    SELECT issue,entry,pinned,at_ms,run_clock,received FROM activity_positions
    WHERE issue IN (NEW.source_issue,NEW.target_issue)
      AND entry=(SELECT original FROM activity_delivery_keys WHERE delivery=NEW.entry_seq)
      AND until_version IS NULL AND visible;
END;

-- The independent fact may arrive after its delivery already created a scope.
CREATE TEMP TRIGGER activity_source_clock AFTER INSERT ON main.activity_originals BEGIN
    INSERT INTO activity_positions(issue,entry,pinned,at_ms,run_clock,received)
    SELECT s.issue,s.entry,s.pinned,s.at_ms,s.run_clock,s.received FROM activity_position_source s
    JOIN activity_positions p ON p.issue=s.issue AND p.entry=s.entry AND p.until_version IS NULL
    WHERE s.issue=NEW.issue_id AND s.entry=NEW.entry AND p.visible
      AND (s.at_ms IS NOT p.at_ms OR s.run_clock IS NOT p.run_clock OR s.received!=p.received);
END;
