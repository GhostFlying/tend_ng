CREATE TABLE issue_schedules (
    seq INTEGER PRIMARY KEY, issue_id TEXT NOT NULL REFERENCES issues(id),
    name TEXT NOT NULL, objective TEXT NOT NULL, timezone TEXT NOT NULL, rule TEXT NOT NULL,
    notify TEXT NOT NULL, creator TEXT NOT NULL, creator_ref TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('active','paused','finished')),
    next_ms INTEGER, last_ms INTEGER, UNIQUE(issue_id,name),
    CHECK ((state='active')=(next_ms IS NOT NULL))
);
CREATE INDEX schedule_due ON issue_schedules(next_ms) WHERE state='active';
CREATE TABLE schedule_occurrences (
    seq INTEGER PRIMARY KEY, schedule INTEGER NOT NULL REFERENCES issue_schedules(seq),
    planned_ms INTEGER NOT NULL, manual INTEGER NOT NULL, task_id TEXT UNIQUE,
    objective TEXT NOT NULL, state TEXT NOT NULL, notify TEXT NOT NULL
);
CREATE UNIQUE INDEX schedule_planned ON schedule_occurrences(schedule,planned_ms) WHERE manual=0;
CREATE INDEX schedule_history ON schedule_occurrences(schedule,seq DESC);
CREATE INDEX schedule_unfinished ON schedule_occurrences(schedule) WHERE state IN ('queued','admitted');
CREATE INDEX schedule_queue ON schedule_occurrences(seq) WHERE state='queued';
CREATE TABLE schedule_operations (
    id TEXT PRIMARY KEY, issue_id TEXT NOT NULL REFERENCES issues(id), actor TEXT NOT NULL,
    request TEXT NOT NULL, result TEXT NOT NULL
);
CREATE TRIGGER schedule_issue_terminal AFTER UPDATE OF state ON issues
WHEN NEW.state!=OLD.state AND NEW.state!='open' BEGIN
    UPDATE issue_schedules SET state='paused',next_ms=NULL WHERE issue_id=NEW.id AND state='active';
    UPDATE schedule_occurrences SET state='cancelled' WHERE state='queued'
        AND schedule IN (SELECT seq FROM issue_schedules WHERE issue_id=NEW.id);
    -- A delivered claim can already be durable on an offline Runner. Reconcile
    -- it through the ordinary stop protocol instead of revoking its identity.
    INSERT INTO task_controls(id,task_id,assignment_id,action,state)
        SELECT lower(hex(randomblob(16))),t.id,t.current_assignment,'{"kind":"stop"}','pending'
        FROM tasks t JOIN schedule_occurrences o ON o.task_id=t.id AND o.state='admitted'
        WHERE t.issue_id=NEW.id AND t.status IN ('awaiting_receipt','accepted')
          AND NOT EXISTS(SELECT 1 FROM task_controls c WHERE c.task_id=t.id AND c.state='pending' AND c.action->>'kind'='stop');
    UPDATE runner_assignments SET state='revoked' WHERE state='reserved' AND task_id IN
       (SELECT t.id FROM tasks t JOIN schedule_occurrences o ON o.task_id=t.id WHERE t.issue_id=NEW.id AND o.state='admitted');
    UPDATE tasks SET status='cancelled',current_assignment=NULL WHERE issue_id=NEW.id AND status IN ('awaiting_assignment','reserved')
       AND id IN (SELECT task_id FROM schedule_occurrences WHERE state='admitted');
END;
CREATE TRIGGER schedule_task_finished AFTER UPDATE OF status ON tasks
WHEN NEW.status!=OLD.status AND NEW.status IN ('completed','failed','cancelled') BEGIN
    UPDATE schedule_occurrences SET state=NEW.status WHERE task_id=NEW.id AND state='admitted';
END;
CREATE TRIGGER schedule_queued_failure AFTER UPDATE OF state ON schedule_occurrences
WHEN OLD.state='queued' AND NEW.state IN ('failed','cancelled') BEGIN
    INSERT INTO issue_activity(chat_id,issue_id,previous,current)
    SELECT m.chat_id,i.id,'scheduled','schedule_'||NEW.state FROM issue_schedules s
    JOIN issues i ON i.id=s.issue_id JOIN chat_messages m ON m.seq=i.source_seq WHERE s.seq=NEW.schedule;
END;
CREATE TRIGGER schedule_overlap_notice AFTER INSERT ON schedule_occurrences WHEN NEW.state='overlap' BEGIN
    INSERT INTO issue_activity(chat_id,issue_id,previous,current)
    SELECT m.chat_id,i.id,'scheduled','schedule_overlap' FROM issue_schedules s
    JOIN issues i ON i.id=s.issue_id JOIN chat_messages m ON m.seq=i.source_seq WHERE s.seq=NEW.schedule;
END;
