#!/usr/bin/env python3
"""Native reader responses for the isolated group discovery replay."""
import json
from pathlib import Path
import sqlite3
import sys


root = Path(__file__).parent
args = sys.argv[1:]
owner = "ou_inbox_user"
other = "ou_other"
group = "oc_service"
before = "oc_before"
ignored = "oc_ignored"


def option(name):
    return json.loads(args[args.index(name) + 1])


if args == ["whoami"]:
    print(json.dumps({"brand": "feishu", "identity": "user", "available": True,
                      "onBehalfOf": {"openId": owner, "userName": "Owner"}}))
    sys.exit(0)

with sqlite3.connect(root / "server.sqlite") as db:
    epoch, = db.execute("SELECT cutover FROM feishu_board_epoch").fetchone()

def native(key):
    chat, sender, mentions, at = {
        "old": (before, other, [owner], epoch - 1),
        "ignored": (ignored, other, [owner], epoch),
        "missing": ("oc_missing", other, [owner], epoch),
        "ask": (group, other, [owner], epoch),
        "also": (group, other, [owner], epoch),
        "answer": (group, owner, [], epoch),
        "thread": (group, other, [], epoch),
    }[key]
    if key in ("answer","thread") and (root / "ordinary-rename").exists():
        at = int((root / "ordinary-rename").read_text())
    return {"chat_id": chat, "chat_name": "" if key == "missing" else "Capacity", "message_id": f"om_{key}",
            "create_time": str(at * 1000), "msg_type": "text", "sender": {"id": sender, "id_type": "open_id"},
            "mentions": [{"id": user} for user in mentions], "body": {"content": json.dumps({"text": key})}}


def result(items, token=None):
    return {"items": items, "has_more": token is not None, "page_token": token}


if args[:3] == ["im","chats","get"]:
    data = {"name":"Capacity","user_count":"30"}
    if args[-1] == "oc_missing":
        data = {"name":"Later" if (root / "resolved").exists() else "", "user_count":"4"}
    if args[-1] == group and (root / "canonical-name").exists():
        data["name"] = (root / "canonical-name").read_text()
    if (root / "count-only").exists():
        data = {"user_count":"30"}
elif args[:2] == ["api", "POST"]:
    params, filters = option("--params"), option("--data")["filter"]
    if filters.get("is_at_me"):
        if (root / "ordinary-rename").exists():
            keys, token = [], None
        elif params.get("page_token"):
            keys, token = ["also"], None
        else:
            keys, token = ["old", "ignored", "ask"], "next"
            if (root / "missing-name").exists():
                keys.insert(0,"missing")
    elif filters.get("chat_type") == "p2p":
        keys, token = [], None
    else:
        assert filters["chat_ids"] == [group]
        keys, token = ["answer", "thread"], None
    data = result([{"meta_data": {k: native(key)[k] for k in ["chat_id", "message_id"]}} for key in keys], token)
elif args[:3] == ["api", "GET", "/open-apis/im/v1/messages/mget"]:
    ids = option("--params")["message_ids"]
    assert "om_ignored" not in ids
    data = {"items": [native(i.removeprefix("om_")) for i in ids
                      if i != "om_also" or not (root / "partial").exists()]}
else:
    assert args[:3] == ["api", "GET", "/open-apis/im/v1/messages"], args
    assert option("--params")["container_id"] == group
    data = result([native("answer")])
print(json.dumps({"ok": True, "identity": "user", "data": data}))
