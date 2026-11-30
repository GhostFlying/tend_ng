-- Clocks describe current Issue activity, not a notification or scheduled wake.
CREATE TABLE IF NOT EXISTS retention_issue_clock (
    issue_id TEXT PRIMARY KEY REFERENCES issues(id),
    terminal_at INTEGER,
    activity_at INTEGER NOT NULL,
    revision INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS retention_issue_history ON issue_activity(issue_id, seq)
    WHERE task_id IS NULL;
CREATE INDEX IF NOT EXISTS retention_issue_task_activity ON issue_activity(issue_id,changed_at);
INSERT OR IGNORE INTO retention_issue_clock (issue_id,terminal_at,activity_at)
SELECT i.id,
    CASE WHEN i.state IN ('closed','cancelled')
         THEN coalesce(CASE WHEN a.current=i.state THEN a.changed_at END, unixepoch()) END,
    max(coalesce(m.created_at,0),
        coalesce((SELECT max(x.created_at) FROM issue_messages x WHERE x.issue_id=i.id),0),
        coalesce((SELECT max(x.changed_at) FROM issue_activity x WHERE x.issue_id=i.id),0),
        coalesce((SELECT max(coalesce(p.enqueued_ms/1000,unixepoch()))
                  FROM tasks t JOIN issue_inputs x ON x.task_id=t.id
                  LEFT JOIN issue_delivery_inputs p ON p.input_id=x.id WHERE t.issue_id=i.id),0),
        coalesce((SELECT max(coalesce(r.observation->>'started_at',unixepoch()))
                  FROM tasks t JOIN task_runs r ON r.task_id=t.id WHERE t.issue_id=i.id),0))
FROM issues i JOIN chat_messages m ON m.seq=i.source_seq
LEFT JOIN issue_activity a ON a.seq=(SELECT h.seq FROM issue_activity h
     WHERE h.issue_id=i.id AND h.task_id IS NULL ORDER BY h.seq DESC LIMIT 1);

CREATE TABLE IF NOT EXISTS retention_workspaces (
    id INTEGER PRIMARY KEY,
    host TEXT NOT NULL,
    path TEXT NOT NULL,
    observed_at INTEGER,
    observation TEXT,
    measured_generation TEXT,
    size_observed_at INTEGER,
    allocated_bytes INTEGER,
    size_unavailable TEXT,
    UNIQUE(host,path)
);
CREATE INDEX IF NOT EXISTS retention_workspaces_host ON retention_workspaces(host,id);
CREATE TABLE IF NOT EXISTS retention_bindings (
    assignment_id TEXT PRIMARY KEY REFERENCES runner_assignments(id),
    workspace_id INTEGER NOT NULL REFERENCES retention_workspaces(id),
    task_id TEXT NOT NULL REFERENCES tasks(id),
    issue_id TEXT NOT NULL REFERENCES issues(id),
    legacy_review INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS retention_bindings_workspace ON retention_bindings(workspace_id);
CREATE INDEX IF NOT EXISTS retention_bindings_issue ON retention_bindings(issue_id,workspace_id);

-- All received contracts use the same fallback rules as the Runner. If an old
-- review had no frozen author binding, its inferred path is not a deletion proof.
CREATE VIEW IF NOT EXISTS retention_contract_paths AS
SELECT a.id, a.task_id, t.issue_id, r.host_id AS host,
       coalesce(a.contract->'review'->>'author_workspace',
                CASE WHEN a.contract->'review'->>'author_task_id' IS NOT NULL THEN
                    (SELECT coalesce('workspaces/' || coalesce(v.contract->>'workspace_key',
                                                            v.contract->>'parent_issue_id'),
                                     'tasks/' || v.task_id)
                     FROM runner_assignments v
                     WHERE v.task_id=a.contract->'review'->>'author_task_id'
                       AND v.runner_id=a.runner_id AND v.state='accepted'
                     ORDER BY v.rowid LIMIT 1) END,
                'workspaces/' || coalesce(a.contract->>'workspace_key',a.contract->>'parent_issue_id'),
                'tasks/' || a.task_id) AS path,
       a.contract->'review'->>'author_task_id' IS NOT NULL
           AND a.contract->'review'->>'author_workspace' IS NULL AS legacy_review
FROM runner_assignments a JOIN tasks t ON t.id=a.task_id JOIN runners r ON r.id=a.runner_id;
INSERT OR IGNORE INTO retention_workspaces(host,path)
SELECT DISTINCT host,path FROM retention_contract_paths;
INSERT OR IGNORE INTO retention_bindings
SELECT a.id,w.id,a.task_id,a.issue_id,a.legacy_review FROM retention_contract_paths a
JOIN retention_workspaces w ON (w.host,w.path)=(a.host,a.path);

CREATE TABLE IF NOT EXISTS retention_operations (
    id TEXT PRIMARY KEY,
    workspace_id INTEGER NOT NULL REFERENCES retention_workspaces(id),
    origin_runner TEXT NOT NULL REFERENCES runners(id),
    workspace_root TEXT NOT NULL,
    grant_body TEXT NOT NULL,
    receipt TEXT,
    reader TEXT REFERENCES runners(id)
);
CREATE UNIQUE INDEX IF NOT EXISTS retention_inflight ON retention_operations(workspace_id)
    WHERE receipt IS NULL;
CREATE INDEX IF NOT EXISTS retention_inflight_origin ON retention_operations(origin_runner)
    WHERE receipt IS NULL;
CREATE TABLE IF NOT EXISTS retention_runner_roots (
    runner TEXT PRIMARY KEY REFERENCES runners(id),
    path TEXT NOT NULL
);

CREATE TRIGGER IF NOT EXISTS retention_contract_insert AFTER INSERT ON runner_assignments BEGIN
    INSERT OR IGNORE INTO retention_workspaces(host,path)
        SELECT host,path FROM retention_contract_paths WHERE id=NEW.id;
    INSERT OR IGNORE INTO retention_bindings
        SELECT a.id,w.id,a.task_id,a.issue_id,a.legacy_review FROM retention_contract_paths a
        JOIN retention_workspaces w ON (w.host,w.path)=(a.host,a.path) WHERE a.id=NEW.id;
END;
CREATE TRIGGER IF NOT EXISTS retention_issue_insert AFTER INSERT ON issues BEGIN
    INSERT INTO retention_issue_clock(issue_id,terminal_at,activity_at)
    VALUES(NEW.id,CASE WHEN NEW.state IN ('closed','cancelled') THEN unixepoch() END,unixepoch());
END;
CREATE TRIGGER IF NOT EXISTS retention_issue_state AFTER UPDATE OF state ON issues
WHEN OLD.state IS NOT NEW.state BEGIN
    UPDATE retention_issue_clock SET
      terminal_at=CASE WHEN NEW.state IN ('closed','cancelled') THEN unixepoch() END,
      activity_at=max(activity_at,unixepoch()), revision=revision+1 WHERE issue_id=NEW.id;
END;
CREATE TRIGGER IF NOT EXISTS retention_message AFTER INSERT ON issue_messages BEGIN
    UPDATE retention_issue_clock SET activity_at=max(activity_at,unixepoch()),revision=revision+1
      WHERE issue_id=NEW.issue_id;
END;
CREATE TRIGGER IF NOT EXISTS retention_input AFTER INSERT ON issue_inputs BEGIN
    UPDATE retention_issue_clock SET activity_at=max(activity_at,unixepoch()),revision=revision+1
      WHERE issue_id=(SELECT issue_id FROM tasks WHERE id=NEW.task_id);
END;
CREATE TRIGGER IF NOT EXISTS retention_task_create AFTER INSERT ON tasks BEGIN
    UPDATE retention_issue_clock SET activity_at=max(activity_at,unixepoch()),revision=revision+1
      WHERE issue_id=NEW.issue_id;
END;
CREATE TRIGGER IF NOT EXISTS retention_task_change AFTER UPDATE OF status,current_assignment ON tasks
WHEN OLD.status IS NOT NEW.status OR OLD.current_assignment IS NOT NEW.current_assignment BEGIN
    UPDATE retention_issue_clock SET activity_at=max(activity_at,unixepoch()),revision=revision+1
      WHERE issue_id=NEW.issue_id;
END;

-- Existing native stop evidence can reveal a physical alias even when the
-- original filesystem alias no longer exists.
CREATE INDEX IF NOT EXISTS retention_runs_by_physical_workspace ON task_runs(
    (observation->'stopped_execution'->'workspace'->>'device'),
    (observation->'stopped_execution'->'workspace'->>'inode')
) WHERE observation->'stopped_execution'->'workspace' IS NOT NULL;
