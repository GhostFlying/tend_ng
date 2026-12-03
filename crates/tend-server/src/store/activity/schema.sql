-- Business entries keep their existing public identity and evidence endpoints.
-- Scope and clock are separate from the legacy delivery cursor.
CREATE TABLE IF NOT EXISTS activity_clock(
    entry INTEGER PRIMARY KEY REFERENCES issue_delivery_entries(seq),
    sort_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS activity_scope(
    issue_id TEXT NOT NULL, entry INTEGER NOT NULL, sort_ms INTEGER NOT NULL,
    PRIMARY KEY(issue_id, entry)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS activity_page ON activity_scope(issue_id, sort_ms, entry);
CREATE TABLE IF NOT EXISTS activity_originals(
    entry INTEGER NOT NULL, issue_id TEXT NOT NULL, source TEXT NOT NULL,
    at_ms INTEGER, server_clock INTEGER NOT NULL, detail TEXT NOT NULL,
    PRIMARY KEY(entry, issue_id)
) WITHOUT ROWID;


CREATE TABLE IF NOT EXISTS activity_external_objects(
    url TEXT NOT NULL, issue_id TEXT NOT NULL, PRIMARY KEY(url,issue_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS activity_facts_by_url ON external_facts(url);
CREATE INDEX IF NOT EXISTS activity_message_time ON issue_delivery_messages(entry_seq,message_seq);
