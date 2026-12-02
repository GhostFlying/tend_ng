CREATE TABLE IF NOT EXISTS feishu_todo_removals (
    seq INTEGER PRIMARY KEY,owner_identity TEXT NOT NULL, chat_id TEXT NOT NULL, item_id TEXT NOT NULL, todo_id TEXT NOT NULL,
    revision INTEGER NOT NULL, removed_at_ms INTEGER NOT NULL, last_run INTEGER NOT NULL,
    UNIQUE(owner_identity,chat_id,item_id,todo_id,revision),
    FOREIGN KEY(owner_identity,chat_id,item_id) REFERENCES feishu_board_items
);
CREATE INDEX IF NOT EXISTS feishu_removals_by_group ON feishu_todo_removals(owner_identity,chat_id,seq);
CREATE TABLE IF NOT EXISTS feishu_removal_sources (
    owner_identity TEXT NOT NULL,chat_id TEXT NOT NULL,message_id TEXT NOT NULL,
    decision INTEGER NOT NULL REFERENCES feishu_todo_removals(seq),
    PRIMARY KEY(owner_identity,chat_id,message_id,decision)
) WITHOUT ROWID;
CREATE VIEW IF NOT EXISTS feishu_open_responsibilities AS
SELECT i.owner_identity,i.chat_id,i.id AS item_id,t.value->>'id' AS todo_id,i.ignored,coalesce(t.value->>'tracking_after',0) AS tracking_after,
       CASE t.value->>'assignee' WHEN 'me' THEN 'mine' ELSE 'waiting' END AS kind
FROM feishu_board_items i JOIN json_each(i.todos) t
WHERE i.state<>'done' AND t.value->>'status'='open'
  AND coalesce(t.value->>'tracking_withheld',0)=0
  AND (t.value->>'assignee'='me' OR
       (t.value->>'assignee'='other' AND length(trim(t.value->>'owner_next_step'))>0));

CREATE VIEW IF NOT EXISTS feishu_personal_todos AS
SELECT t.* FROM feishu_open_responsibilities t
WHERE NOT t.ignored AND NOT EXISTS (
    SELECT 1 FROM feishu_todo_removals r WHERE r.owner_identity=t.owner_identity
      AND r.chat_id=t.chat_id AND r.item_id=t.item_id AND r.todo_id=t.todo_id AND r.seq>t.tracking_after);

CREATE TABLE IF NOT EXISTS feishu_tracking_settings (
    owner_identity TEXT PRIMARY KEY, member_threshold INTEGER NOT NULL CHECK(member_threshold>0)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS feishu_board_members (
    owner_identity TEXT NOT NULL, chat_id TEXT NOT NULL, member_count INTEGER, ordinary_from_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(owner_identity,chat_id)
) WITHOUT ROWID;
CREATE VIEW IF NOT EXISTS feishu_small_groups AS
SELECT m.owner_identity,m.chat_id FROM feishu_board_members m
LEFT JOIN feishu_tracking_settings s USING(owner_identity)
WHERE m.member_count<=coalesce(s.member_threshold,30);

CREATE VIEW IF NOT EXISTS feishu_board_rules AS
SELECT *, ignored_at_ms IS NOT NULL OR coalesce(mute_until_ms=-1 OR mute_until_ms>unixepoch('subsec')*1000,0) AS blocked,
       nullif(max(coalesce(resumed_at_ms,0),coalesce(mute_until_ms,0)),0) AS observe_from_ms
FROM feishu_chat_rules;

UPDATE feishu_board_inputs AS p SET state='untracked'
WHERE state IN ('queued','running') AND cause<>'mention' AND NOT EXISTS (
    SELECT 1 FROM feishu_personal_todos t WHERE t.owner_identity=p.owner_identity AND t.chat_id=p.chat_id);
UPDATE feishu_board_runs AS r SET state='untracked',finished_at=unixepoch()
WHERE state='running' AND NOT EXISTS (
    SELECT 1 FROM feishu_board_inputs p WHERE p.run_id=r.id AND p.state='running');
