CREATE TABLE agent_preview_live_runners (
    runner_id TEXT PRIMARY KEY REFERENCES runners(id) ON DELETE CASCADE
) WITHOUT ROWID;

INSERT INTO agent_preview_live_runners (runner_id)
SELECT r.id FROM runners r
WHERE NOT EXISTS (
    SELECT 1 FROM runner_replacements p
    WHERE p.predecessor = r.id AND p.retired_at IS NOT NULL
);

CREATE TRIGGER agent_preview_register_runner
AFTER INSERT ON runners
WHEN NOT EXISTS (
    SELECT 1 FROM runner_replacements p
    WHERE p.predecessor = NEW.id AND p.retired_at IS NOT NULL
)
BEGIN
    INSERT INTO agent_preview_live_runners (runner_id) VALUES (NEW.id)
    ON CONFLICT DO NOTHING;
END;

CREATE TRIGGER agent_preview_insert_retirement
AFTER INSERT ON runner_replacements
WHEN NEW.retired_at IS NOT NULL
BEGIN
    DELETE FROM agent_preview_live_runners WHERE runner_id = NEW.predecessor;
END;

CREATE TRIGGER agent_preview_change_retirement
AFTER UPDATE OF retired_at ON runner_replacements
WHEN (OLD.retired_at IS NULL) <> (NEW.retired_at IS NULL)
BEGIN
    DELETE FROM agent_preview_live_runners
    WHERE runner_id = NEW.predecessor AND NEW.retired_at IS NOT NULL;

    INSERT INTO agent_preview_live_runners (runner_id)
    SELECT id FROM runners WHERE id = NEW.predecessor AND NEW.retired_at IS NULL
    ON CONFLICT DO NOTHING;
END;

CREATE TRIGGER agent_preview_delete_retirement
AFTER DELETE ON runner_replacements
WHEN OLD.retired_at IS NOT NULL
BEGIN
    INSERT INTO agent_preview_live_runners (runner_id)
    SELECT id FROM runners WHERE id = OLD.predecessor
    ON CONFLICT DO NOTHING;
END;
