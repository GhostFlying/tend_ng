"""Synthetic lark-cli with an idempotent provider-side send ledger."""
from datetime import datetime
import hashlib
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
chats = {"oc_group", "oc_group2", "oc_group3"}


def emit(value):
    print(json.dumps(value))
    sys.exit(0)


def arg(flag):
    return json.loads(args[args.index(flag) + 1]) if flag in args else {}


if args == ["whoami"]:
    emit({"brand": "feishu", "identity": "user", "available": True, "onBehalfOf": {"openId": owner}})
if args == ["whoami", "--as", "bot"]:
    emit({"brand": "feishu", "identity": "bot", "available": True, "appId": "cli_group"})
if args[:3] == ["im", "images", "create"]:
    method, path, flags = "POST", "/open-apis/im/v1/images", args[3:]
else:
    _, method, path, *flags = args
identity = flags[flags.index("--as") + 1]
params, body = arg("--params"), arg("--data")
db = sqlite3.connect(root / "provider.sqlite")
db.row_factory = sqlite3.Row
with db:
    db.execute("INSERT INTO calls(method,path,identity) VALUES(?,?,?)", (method, path, identity))

if path == "/open-apis/im/v1/images":
    assert identity == "bot" and body == {"image_type": "avatar"}
    assert flags[flags.index("--file") + 1] == "image=-"
    assert hashlib.sha256(sys.stdin.buffer.read()).hexdigest() == "ab63e5fd37f5ea0f0ed7000194b4d63eca2bc9e6bd8bdb206344c2e1c38b0177"
    if (root / "upload-unavailable").exists():
        sys.exit(1)
    count = db.execute("SELECT count(*) FROM calls WHERE path=?", (path,)).fetchone()[0]
    data = {"image_key": f"img_avatar_{count}"}
elif path == "/open-apis/im/v1/chats" and method == "POST":
    assert identity == "bot" and params["user_id_type"] == "open_id" and params["set_bot_manager"]
    assert body["owner_id"] == owner and body["chat_type"] == "private" and body["chat_mode"] == "group"
    assert "Tend #1" in body["name"]
    with db:
        db.execute("INSERT OR IGNORE INTO creations VALUES(?,?,?,?)",
                   (params["uuid"], body["owner_id"], body["chat_type"], body.get("avatar")))
    if (root / "lose-create-receipt").exists():
        (root / "lose-create-receipt").unlink()
        sys.exit(1)
    rowid = db.execute("SELECT rowid FROM creations WHERE key=?", (params["uuid"],)).fetchone()[0]
    data = {"chat_id": f"oc_group{rowid + 1}"}
elif path.rsplit("/", 1)[0] == "/open-apis/im/v1/chats" and path.rsplit("/", 1)[1] in chats:
    assert identity == "user" and method == "GET"
    data = {"chat_mode": "group", "chat_type": "private"}
    if (root / "group-counts.json").exists():
        counts = json.loads((root / "group-counts.json").read_text())
        if counts is None:
            sys.exit(1)
        data.update(counts)
elif path == "/open-apis/bot/v3/info":
    assert identity == "bot" and method == "GET"
    data = {"open_id": "ou_tend"}  # lark-cli unwraps the native bot object.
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
    if first and ("OWNER-ANSWER" in text or text.startswith("已关联 PR / MR\n")):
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
        assert chat in chats and params["container_id_type"] == "chat" and params["with_sender_name"]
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
        extra = db.execute("SELECT fields FROM message_meta WHERE id=?", (row["id"],)).fetchone()
        if extra:
            item.update(json.loads(extra[0]))
        items.append(item)
    data = {"has_more": False, "items": items}
else:
    raise AssertionError(args)
emit({"ok": True, "identity": identity, "data": data})
