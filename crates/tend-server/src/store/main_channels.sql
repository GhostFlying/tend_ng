CREATE TABLE IF NOT EXISTS main_chat_client_origins (
    message TEXT PRIMARY KEY REFERENCES chat_messages(id),
    client TEXT NOT NULL CHECK(client IN ('web','cli'))
);
CREATE TABLE IF NOT EXISTS main_channel_bindings (
    id TEXT PRIMARY KEY,
    platform TEXT NOT NULL,
    enabled INTEGER NOT NULL,
    cursor TEXT
);
CREATE TABLE IF NOT EXISTS main_channel_received (
    binding TEXT NOT NULL REFERENCES main_channel_bindings(id),
    event TEXT NOT NULL,
    feedback TEXT NOT NULL,
    PRIMARY KEY(binding,event)
);
CREATE TABLE IF NOT EXISTS main_channel_map (
    binding TEXT NOT NULL REFERENCES main_channel_bindings(id),
    provider_id TEXT NOT NULL,
    message TEXT NOT NULL REFERENCES chat_messages(id),
    incoming INTEGER NOT NULL,
    version INTEGER,
    PRIMARY KEY(binding,provider_id)
);
CREATE INDEX IF NOT EXISTS main_channel_map_message ON main_channel_map(binding,message);
CREATE INDEX IF NOT EXISTS main_channel_inbound ON main_channel_map(message) WHERE incoming;
CREATE TABLE IF NOT EXISTS main_channel_events (
    seq INTEGER PRIMARY KEY,
    binding TEXT NOT NULL REFERENCES main_channel_bindings(id),
    message TEXT REFERENCES chat_messages(id),
    kind TEXT NOT NULL,
    detail TEXT,
    prepared INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS main_channel_unprepared ON main_channel_events(binding,seq) WHERE prepared=0;
CREATE TABLE IF NOT EXISTS main_channel_parts (
    seq INTEGER PRIMARY KEY,
    event INTEGER NOT NULL REFERENCES main_channel_events(seq),
    binding TEXT NOT NULL REFERENCES main_channel_bindings(id),
    send_key TEXT NOT NULL UNIQUE,
    body TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'ready',
    error TEXT,
    remote TEXT,
    started INTEGER
);
CREATE INDEX IF NOT EXISTS main_channel_pending ON main_channel_parts(binding,seq)
    WHERE state IN ('ready','sending','unknown');
CREATE TRIGGER IF NOT EXISTS main_channel_new_message AFTER INSERT ON chat_messages
WHEN NEW.chat_id='main'
BEGIN
    INSERT INTO main_channel_events(binding,message,kind)
    SELECT id,NEW.id,'message' FROM main_channel_bindings WHERE enabled;
END;
CREATE TRIGGER IF NOT EXISTS main_channel_revised AFTER INSERT ON proposal_versions
BEGIN
    INSERT INTO main_channel_events(binding,message,kind,detail)
    SELECT b.id,m.id,'revision',CAST(NEW.version AS TEXT)
    FROM main_channel_bindings b JOIN attentions a ON a.id=NEW.attention_id
    JOIN chat_messages m ON m.seq=a.question_seq AND m.chat_id='main' WHERE b.enabled;
END;
CREATE TRIGGER IF NOT EXISTS main_channel_answer AFTER UPDATE OF answer_input_id ON attentions
WHEN OLD.answer_input_id IS NULL AND NEW.answer_input_id IS NOT NULL
BEGIN
    INSERT INTO main_channel_events(binding,message,kind)
    SELECT b.id,m.id,'answer' FROM main_channel_bindings b
    JOIN chat_messages m ON m.seq=NEW.question_seq AND m.chat_id='main' WHERE b.enabled;
END;
CREATE TRIGGER IF NOT EXISTS main_channel_withdrawn AFTER UPDATE OF withdrawal_operation_id ON attentions
WHEN OLD.withdrawal_operation_id IS NULL AND NEW.withdrawal_operation_id IS NOT NULL
BEGIN
    INSERT INTO main_channel_events(binding,message,kind)
    SELECT b.id,m.id,'withdrawn' FROM main_channel_bindings b
    JOIN chat_messages m ON m.seq=NEW.question_seq AND m.chat_id='main' WHERE b.enabled;
END;
CREATE TRIGGER IF NOT EXISTS main_channel_router_failure AFTER UPDATE OF outcome ON router_inputs
WHEN NEW.chat_id='main' AND NEW.outcome='failed' AND OLD.outcome IS NULL
     AND NEW.report_id IS NULL AND NEW.attention_id IS NULL AND NEW.external_batch IS NULL
BEGIN
    INSERT INTO main_channel_events(binding,message,kind,detail)
    SELECT b.id,m.id,'failure',NEW.error FROM main_channel_bindings b
    JOIN chat_messages m ON m.seq=NEW.message_seq WHERE b.enabled;
END;
