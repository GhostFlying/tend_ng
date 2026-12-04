#!/usr/bin/env python3
"""Isolated Feishu bot DM. Keep the actual CLI argv and provider-side receipts."""
import hashlib
import json
from pathlib import Path
import sys

from feishu_event_stream import consume
import time

args = sys.argv[1:]
data_dir = Path(__file__).resolve().parent
chat = "oc_fixture"
owner = "ou_owner"
app = "cli_fixture"
messages = data_dir / "lark-messages"
files = data_dir / "lark-files"


profile = None
if len(args) > 2 and args[-2] == "--profile":
    profile = args[-1]
    args = args[:-2]
if args[:2] == ["event", "consume"]:
    consume(data_dir, args, profile)


def flag(name, default=None):
    if name not in args:
        return default
    val = args[args.index(name) + 1]
    if name == "--data" and val == "-":
        return sys.stdin.read()
    return val


def response(data):
    print(json.dumps({"ok": True, "identity": "bot", "data": data}))
    raise SystemExit


if args[0] == "whoami":
    assert flag("--as") == "bot"
    print(json.dumps({"available": True, "identity": "bot", "brand": "feishu", "appId": app}))
    raise SystemExit

if (data_dir / "lark-offline").exists():
    sys.exit("fixture Feishu is offline")
if args[:3] in (["im", "files", "create"], ["im", "images", "create"]):
    image = args[1] == "images"
    assert flag("--file") == ("image=-" if image else "file=-")
    payload = sys.stdin.buffer.read()
    key = ("img_" if image else "file_") + hashlib.sha256(payload).hexdigest()[:16]
    (files / key).write_bytes(payload)
    response({"image_key" if image else "file_key": key})
if args[0] == "api":
    _, method, path, *_ = args
    assert flag("--as") == "bot"
    params = json.loads(flag("--params", "{}"))
    body = json.loads(flag("--data", "{}"))
    if "/reactions" in path:
        target, _, *rest = path.split("/messages/")[1].split("/")
        assert (messages / target).exists()
        record = files / f"reaction-{target}"
        own = {"reaction_id": "own-id", "reaction_type": {"emoji_type": "OnIt"},
               "operator": {"operator_type": "app", "operator_id": app}}
        if method == "GET":
            hold = data_dir / "hold-reaction-list"
            if hold.exists():
                (data_dir / "reaction-list-started").touch()
                deadline = time.monotonic() + 40
                while hold.exists():
                    assert time.monotonic() < deadline
                    time.sleep(0.05)
            assert params["reaction_type"] == "OnIt"
            if "page_token" not in params:
                foreign = {**own, "reaction_id": "foreign", "operator": {"operator_type": "app", "operator_id": "cli_other"}}
                response({"items": [foreign], "has_more": True, "page_token": "next"})
            response({"items": [own] if record.exists() else [], "has_more": False})
        if method == "POST":
            assert body["reaction_type"] == own["reaction_type"] and not record.exists()
            record.touch()
        else:
            assert method == "DELETE" and rest == ["own-id"]
            record.unlink()
        with (files / "reaction-log").open("a") as log:
            print(method, target, file=log)
        drop = data_dir / ("drop-reaction-" + method)
        if drop.exists():
            drop.unlink()
            sys.exit("lost fixture reaction response")
        response(own if method == "POST" else {})
    if method == "GET" and "/resources/" in path:
        name = path.rsplit("/", 1)[-1]
        Path(flag("--output")).write_bytes((files / name).read_bytes())
        response({})
    if method == "GET" and path == f"/open-apis/im/v1/chats/{chat}":
        response({"chat_mode": "p2p", "chat_type": "private", "chat_id": chat})
    if method == "GET" and path == "/open-apis/im/v1/messages":
        assert params["container_id"] == chat
        items = [json.loads(p.read_text()) for p in messages.glob("om_*")]
        start = int(params.get("start_time", "0")) * 1000
        end = int(params.get("end_time", str(int(time.time()) + 2))) * 1000
        items = [row for row in items if start <= int(row["create_time"]) < end]
        items.sort(key=lambda row: (int(row["create_time"]), row["message_id"]))
        response({"has_more": False, "items": items})
    if method == "GET" and path.startswith("/open-apis/im/v1/messages/om_"):
        response({"items": [json.loads((messages / path.rsplit("/", 1)[-1]).read_text())]})
    if method == "PUT":
        target = messages / path.rsplit("/", 1)[-1]
        previous = json.loads(target.read_text())
        assert previous["sender"]["sender_type"] == "app"
        previous["msg_type"] = body["msg_type"]
        previous["body"] = {"content": body["content"]}
        updated = target.with_suffix(".writing")
        updated.write_text(json.dumps(previous))
        updated.replace(target)
        response({})
    if method == "POST" and (path == "/open-apis/im/v1/messages" or path.endswith("/reply")):
        if (data_dir / "lark-unavailable").exists():
            sys.exit("fixture bot unavailable")
        message_id = "om_" + body["uuid"]
        parent = path.split("/")[-2] if path.endswith("/reply") else None
        if not parent:
            assert body["receive_id"] == owner and params["receive_id_type"] == "open_id"
        result = {"message_id": message_id, "chat_id": chat, "create_time": str(int(time.time() * 1000)),
                  "msg_type": body["msg_type"], "sender": {"id_type": "app_id", "id": app, "sender_type": "app"},
                  "body": {"content": body["content"]}, "parent_id": parent}
        output = messages / message_id
        if not output.exists():
            path = output.with_suffix(".writing")
            path.write_text(json.dumps(result))
            path.replace(output)
        response({"message_id": message_id})

raise AssertionError(args)
