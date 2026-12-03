"""Synthetic Feishu CLI used by the chat-board and system metering suites."""
import json
import os
import signal
import subprocess
import time
from datetime import datetime
from pathlib import Path
import sys

root = Path(__file__).resolve().parent
state = json.loads((root / "feishu-scenario.json").read_text())
owner = "ou_fixture_owner"
args = sys.argv[1:]
assert args[-2:] == ["--profile", "fixture-user"]
assert not os.environ.get("TEND_TOKEN")


def arg(key):
    return args[args.index(key) + 1]


def page(rows):
    print(json.dumps({"ok": True, "identity": "user",
                      "data": {"items": rows, "has_more": False, "page_token": ""}}))


def make(raw):
    i, chat, at = (raw[k] for k in ("id", "chat", "at"))
    if "native" in raw:
        return {**raw["native"], "chat_id": chat, "message_id": i, "create_time": str(at * 1000),
                "update_time": str(at * 1000)}
    text = raw["text"]
    target = raw.get("mention_target", owner)
    m = {"message_id": i, "chat_id": chat, "create_time": str(at * 1000),
         "update_time": str(at * 1000), "updated": False, "deleted": False,
         "msg_type": "text", "message_position": str(raw.get("pos", 1)),
         "body": {"content": json.dumps({"text": text})},
         "mentions": [{"id": {"open_id": target}, "key": "@_user_1",
                       "name": "本人" if target == owner else "同事"}] if raw.get("mention") else [],
         "sender": {"id_type": "open_id", "id": raw.get("sender", "ou_peer"),
                    "sender_type": "user", "sender_name": "小林" if raw.get("sender") == owner else "同事"}}
    if raw.get("thread"):
        m.update(thread_id=raw["thread"], root_id=raw.get("root", i))
    if raw.get("parent_id"):
        m["parent_id"] = raw["parent_id"]
    return m


rows = state.get("rows", [])
if state.get("mode") == "recover":
    rows = [{"id": f"om_meter_{n}", "chat": f"oc_meter_{n}", "at": state["at"],
             "text": "@_user_1 确认事项", "mention": True} for n in range(4)]
messages = [make(row) for row in rows]
if args[0] == "whoami" and state.get("mode") == "hang":
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(300)"])
    marker = root / "pids-next"
    marker.write_text(json.dumps([os.getpid(), child.pid]))
    marker.replace(root / "hung-provider-pids")
    time.sleep(300)
elif args[0] == "whoami":
    print(json.dumps({"brand": "feishu", "identity": "user", "available": True,
                      "onBehalfOf": {"openId": owner, "userName": "小林"}}))
elif args[:3] == ["im", "chats", "get"]:
    print(json.dumps({"ok": True, "identity": "user", "data": {"name": "测试协作 " + arg("--chat-id"), "user_count": str(state.get("members", 30))}}))
elif args[:3] == ["api", "GET", "/open-apis/im/v1/messages/mget"]:
    query = json.loads(arg("--params"))
    assert "card_msg_content_type" not in query
    page([m for m in messages if m["message_id"] in query["message_ids"]])
elif args[:3] == ["api", "POST", "/open-apis/im/v1/messages/search"]:
    data = json.loads(arg("--data"))
    f = data["filter"]
    window = f["time_range"]
    lo, hi = [datetime.fromisoformat(window[k]).timestamp() for k in ("start_time", "end_time")]
    matches = [m for m in messages if lo <= int(m["create_time"]) / 1000 < hi
               and (not f.get("is_at_me") or any(mark["id"] in (owner, {"open_id": owner}) for mark in m["mentions"]))
               and ("chat_ids" not in f or m["chat_id"] in f["chat_ids"])
               and ("from_ids" not in f or m["sender"]["id"] in f["from_ids"])
               and data.get("query", "") in json.dumps(json.loads(m["body"]["content"]), ensure_ascii=False)]
    page([{"meta_data": {k: m[k] for k in ("message_id", "chat_id", "create_time", "update_time")}}
          for m in matches])
elif args[:3] == ["api", "GET", "/open-apis/im/v1/messages"]:
    q = json.loads(arg("--params"))
    assert "card_msg_content_type" not in q
    field = "thread_id" if q["container_id_type"] == "thread" else "chat_id"
    thread_only = {r["id"] for r in rows if r.get("thread_only")}
    matches = [m for m in messages if m.get(field) == q["container_id"]
               and (field == "thread_id" or m["message_id"] not in thread_only)
               and int(q.get("start_time", 0)) <= int(m["create_time"]) // 1000 < int(q.get("end_time", 2**40))]
    page(sorted(matches, key=lambda m: (m["create_time"], m["message_id"]), reverse=q.get("sort_type") == "ByCreateTimeDesc"))
else:
    raise AssertionError(args)
