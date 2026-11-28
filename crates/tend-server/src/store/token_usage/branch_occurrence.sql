-- A lookup hint, not a second piece of evidence. Keep one candidate time
-- on the Issue row so branch queries can seek by both original Run and time.
-- Rust still verifies usage compatibility and selects the effective time.
CREATE INDEX IF NOT EXISTS token_requests_run_agent_occurrence
    ON token_requests(run_id, agent_occurrence_ms)
    WHERE conflict IS NULL AND agent_occurrence_ms IS NOT NULL;

CREATE TRIGGER IF NOT EXISTS token_request_bind_agent_occurrence
AFTER INSERT ON token_requests
BEGIN
    UPDATE token_requests
    SET agent_occurrence_ms = json_extract(a.meter, '$.occurrence.millis')
    FROM token_agent_requests a
    WHERE (token_requests.thread_id, token_requests.turn_id, token_requests.response_id) =
          (NEW.thread_id, NEW.turn_id, NEW.response_id)
      AND (a.thread, a.turn, a.response) = (NEW.thread_id, NEW.turn_id, NEW.response_id)
      AND a.conflict IS NULL AND json_extract(a.meter, '$.occurrence.millis') IS NOT NULL;
END;

CREATE TRIGGER IF NOT EXISTS token_agent_occurrence_insert
AFTER INSERT ON token_agent_requests
WHEN NEW.conflict IS NULL AND json_extract(NEW.meter, '$.occurrence.millis') IS NOT NULL
BEGIN
    UPDATE token_requests
    SET agent_occurrence_ms = json_extract(NEW.meter, '$.occurrence.millis')
    WHERE (thread_id, turn_id, response_id) = (NEW.thread, NEW.turn, NEW.response);
END;

CREATE TRIGGER IF NOT EXISTS token_agent_occurrence_update
AFTER UPDATE OF meter, conflict ON token_agent_requests
WHEN (CASE WHEN NEW.conflict IS NULL THEN json_extract(NEW.meter, '$.occurrence.millis') END)
     IS NOT (CASE WHEN OLD.conflict IS NULL THEN json_extract(OLD.meter, '$.occurrence.millis') END)
BEGIN
    UPDATE token_requests
    SET agent_occurrence_ms = CASE WHEN NEW.conflict IS NULL
                              THEN json_extract(NEW.meter, '$.occurrence.millis') END
    WHERE (thread_id, turn_id, response_id) = (NEW.thread, NEW.turn, NEW.response);
END;

CREATE TRIGGER IF NOT EXISTS token_agent_occurrence_delete
AFTER DELETE ON token_agent_requests
WHEN OLD.conflict IS NULL AND json_extract(OLD.meter, '$.occurrence.millis') IS NOT NULL
BEGIN
    UPDATE token_requests
    SET agent_occurrence_ms = NULL
    WHERE (thread_id, turn_id, response_id) = (OLD.thread, OLD.turn, OLD.response);
END;
