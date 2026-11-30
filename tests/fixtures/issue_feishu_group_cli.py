"""Synthetic lark-cli with an idempotent provider-side send ledger."""
from datetime import datetime
import json
import os
from pathlib import Path
import sqlite3
import sys
import time

root = Path(__file__).resolve().parent
args = sys.argv[1:]
assert args[-2:] == ["--profile", "fixture-user"] and not os.environ.get("TEND_TOKEN")
args = args[:-2]
owner = "ou_owner"
chats = {"oc_group", "oc_group2"}


def emit(value):
    print(json.dumps(value))
    sys.exit(0)


def arg(flag):
    return json.loads(args[args.index(flag) + 1]) if flag in args else {}


if args == ["whoami"]:
    emit({"brand": "feishu", "identity": "user", "available": True, "onBehalfOf": {"openId": owner}})
if args == ["whoami", "--as", "bot"]:
    emit({"brand": "feishu", "identity": "bot", "available": True, "appId": "cli_group"})
_, method, path, *flags = args
identity = flags[flags.index("--as") + 1]
params, body = arg("--params"), arg("--data")
db = sqlite3.connect(root / "provider.sqlite")
db.row_factory = sqlite3.Row
with db:
    db.execute("INSERT INTO calls(method,path,identity) VALUES(?,?,?)", (method, path, identity))

if path == "/open-apis/im/v1/chats" and method == "POST":
    assert identity == "bot" and params["user_id_type"] == "open_id" and params["set_bot_manager"]
    assert body["owner_id"] == owner and body["chat_type"] == "private" and body["chat_mode"] == "group"
    assert "Tend #1" in body["name"]
    with db:
        db.execute("INSERT OR IGNORE INTO creations VALUES(?,?,?)", (params["uuid"], body["owner_id"], body["chat_type"]))
    data = {"chat_id": "oc_group2"}
elif path == "/open-apis/im/v1/chats/oc_group":
    assert identity == "user" and method == "GET"
    data = {"chat_mode": "group", "chat_type": "private"}
elif path.endswith("/members/is_in_chat"):
    assert any(path.startswith(f"/open-apis/im/v1/chats/{chat}/") for chat in chats) and method == "GET"
    data = {"is_in_chat": True}
elif path.endswith("/put_top_notice"):
    assert any(path.startswith(f"/open-apis/im/v1/chats/{chat}/") for chat in chats) and identity == "bot" and method == "POST"
    data = {}
elif method == "POST" and path.endswith("/messages/search"):
    assert identity == "user"
    filters = body["filter"]
    if filters.get("is_at_me"):
        items = []
    else:
        [chat] = filters["chat_ids"]
        assert chat in chats
        window = filters["time_range"]
        start, end = [int(datetime.fromisoformat(window[key].replace("Z", "+00:00")).timestamp()) * 1000
                      for key in ("start_time", "end_time")]
        items = [{"meta_data": {"message_id": row[0], "chat_id": chat}} for row in db.execute(
            "SELECT id FROM messages WHERE chat=? AND author_type='user' AND created>=? AND created<? ORDER BY created DESC",
            (chat, start, end))]
    data = {"has_more": False, "items": items}
elif method == "PUT" and path.startswith("/open-apis/im/v1/messages/om_"):
    assert identity == "bot"
    mid = path.split("/")[-1]
    with db:
        changed = db.execute("UPDATE messages SET text=? WHERE id=? AND author_type='app'",
                             (json.loads(body["content"])["text"], mid)).rowcount
    assert changed == 1
    data = {"message_id": mid}
elif method == "POST" and path.endswith("/messages"):
    chat = body["receive_id"]
    assert identity == "bot" and chat in chats
    text = json.loads(body["content"])["text"]
    key = body["uuid"]
    mid = "om_" + key
    with db:
        db.execute("INSERT INTO attempts VALUES(?,?)", (key, text))
        db.execute("INSERT OR IGNORE INTO messages VALUES(?,?,?,?,?,?,?,?)",
                   (mid, int(time.time() * 1000), "app", "cli_group", "Tend", text, None, chat))
        first = db.execute("SELECT count(*) FROM attempts WHERE key=?", (key,)).fetchone()[0] == 1
    if "OWNER-ANSWER" in text and first:
        # Feishu accepted the message before the CLI lost its reply.
        sys.exit(4)
    data = {"message_id": mid}
elif method == "GET" and path in ("/open-apis/im/v1/messages", "/open-apis/im/v1/messages/mget"):
    assert identity == "user"
    if path.endswith("mget"):
        ids = params["message_ids"]
        rows = [db.execute("SELECT * FROM messages WHERE id=?", (i,)).fetchone() for i in ids]
    else:
        chat = params["container_id"]
        assert chat in chats and params["container_id_type"] == "chat"
        # The threaded response is deliberately absent from chat history.
        rows = db.execute("SELECT * FROM messages WHERE chat=? AND parent IS NULL AND created>=? AND created<? ORDER BY created",
                          (chat, int(params["start_time"]) * 1000, int(params["end_time"]) * 1000)).fetchall()
    items = []
    for row in rows:
        item = {"message_id": row["id"], "chat_id": row["chat"], "create_time": str(row["created"]),
                "msg_type": "text", "sender": {"sender_type": row["author_type"], "id": row["author"],
                "id_type": "app_id" if row["author_type"] == "app" else "open_id", "sender_name": row["name"]},
                "body": {"content": json.dumps({"text": row["text"]})}}
        if row["parent"]:
            item.update(parent_id=row["parent"], thread_id="omt_discussion")
        items.append(item)
    data = {"has_more": False, "items": items}
else:
    raise AssertionError(args)
emit({"ok": True, "identity": identity, "data": data})
