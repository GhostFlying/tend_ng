CREATE TABLE IF NOT EXISTS issue_group_report_parts (
    seq INTEGER NOT NULL REFERENCES issue_group_outbox(seq),
    part INTEGER NOT NULL CHECK(part >= 1),
    content TEXT,
    provider_id TEXT,
    CHECK((content IS NULL) != (provider_id IS NULL)),
    PRIMARY KEY(seq,part)
);
CREATE INDEX IF NOT EXISTS issue_group_report_part_pending
    ON issue_group_report_parts(seq,part) WHERE provider_id IS NULL;
CREATE UNIQUE INDEX IF NOT EXISTS issue_group_report_part_receipt
    ON issue_group_report_parts(provider_id) WHERE provider_id IS NOT NULL;

-- Old rows may already have been sent without a receipt. Keep their UUID and
-- payload format unchanged rather than reinterpreting them as new deliveries.
DROP TRIGGER IF EXISTS issue_group_report;
CREATE TRIGGER issue_group_report AFTER INSERT ON issue_reports
BEGIN
    INSERT INTO issue_group_outbox(binding,kind,source)
    SELECT id,'report_parts',NEW.id FROM issue_group_bindings WHERE issue_id=NEW.issue_id AND state!='stopped';
END;
