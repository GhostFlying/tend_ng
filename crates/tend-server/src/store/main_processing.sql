-- Only live ordinary inputs appear here. Keep a work acceptance through native
-- retries until finish, so replaying started cannot open another reaction.
CREATE TABLE main_processing_inputs (
    input INTEGER PRIMARY KEY REFERENCES router_inputs(seq),
    source TEXT NOT NULL UNIQUE REFERENCES chat_messages(id),
    accepted INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE main_processing_reactions (
    binding TEXT NOT NULL REFERENCES main_channel_bindings(id),
    source TEXT NOT NULL REFERENCES chat_messages(id),
    phase TEXT NOT NULL DEFAULT 'active' CHECK(phase IN ('active','waiting','clear')),
    target TEXT,
    applied INTEGER NOT NULL DEFAULT 0,
    retry_after INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(binding,source),
    FOREIGN KEY(binding,target) REFERENCES main_channel_map(binding,provider_id)
);
CREATE INDEX main_processing_source ON main_processing_reactions(source);
-- A Telegram album has one shared reaction surface. Prior ingests lack
-- media_group_id, so an unfinished Telegram upload has no proven solo target.
ALTER TABLE main_channel_map ADD COLUMN individual_reaction INTEGER NOT NULL DEFAULT 1;
UPDATE main_channel_map SET individual_reaction=0 WHERE incoming
  AND binding IN (SELECT id FROM main_channel_bindings WHERE platform='telegram')
  AND message IN (
    SELECT m.id FROM router_inputs i JOIN chat_messages m ON m.seq=i.message_seq
    WHERE i.chat_id='main' AND i.outcome IS NULL AND EXISTS (
        SELECT 1 FROM chat_message_uploads u WHERE u.message_seq=m.seq));

ALTER TABLE main_channel_events ADD COLUMN settles_source TEXT REFERENCES chat_messages(id);
ALTER TABLE main_channel_events ADD COLUMN settles_final INTEGER NOT NULL DEFAULT 0;
CREATE INDEX main_channel_settles ON main_channel_events(binding,settles_source)
    WHERE settles_source IS NOT NULL;

-- Upgrade an already confirmed, unfinished ordinary input. Older servers
-- never added reactions, including for acceptances already visible on Web.
INSERT INTO main_processing_inputs(input,source,accepted)
SELECT i.seq,m.id,EXISTS(
    SELECT 1 FROM chat_messages reply JOIN router_chat_feedback f ON f.message_seq=reply.seq
    WHERE reply.reply_to=m.id AND f.issue_id IS NOT NULL)
FROM router_inputs i JOIN chat_messages m ON m.seq=i.message_seq
WHERE i.chat_id='main' AND i.outcome IS NULL AND i.report_id IS NULL
    AND i.attention_id IS NULL AND i.external_batch IS NULL
    AND NOT EXISTS(SELECT 1 FROM discussion_handoffs h WHERE h.message_id=m.id)
    AND EXISTS(SELECT 1 FROM router_attempts a WHERE a.seq=i.seq AND a.turn_id IS NOT NULL);
INSERT INTO main_processing_reactions(binding,source)
SELECT b.id,p.source FROM main_processing_inputs p JOIN main_channel_bindings b ON b.enabled
WHERE NOT p.accepted;
