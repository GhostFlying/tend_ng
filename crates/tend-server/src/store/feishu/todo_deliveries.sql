CREATE TABLE IF NOT EXISTS feishu_todo_deliveries (
    owner TEXT NOT NULL,
    chat_id TEXT NOT NULL,
    item_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    todo_id TEXT NOT NULL,
    mode TEXT NOT NULL CHECK(mode IN ('work','sync')),
    message_id TEXT NOT NULL UNIQUE REFERENCES chat_messages(id),
    snapshot TEXT NOT NULL,
    PRIMARY KEY(owner, chat_id, item_id, revision, todo_id, mode)
) WITHOUT ROWID;
