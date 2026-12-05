"""Persistent, keyed native history independent of the stdio writer's lifetime."""
import json
from pathlib import Path
import select
import sys
import time
import uuid

from work_turn_input import context

root = Path(sys.argv[1])
mode = sys.argv[2]


def read():
    return json.loads(input())


def respond(frame, result):
    print(json.dumps({"id": frame["id"], "result": result}), flush=True)


def trace(kind, value):
    with (root / "native.jsonl").open("a") as output:
        output.write(json.dumps([kind, value]) + "\n")


def history(frame):
    assert frame["params"]["itemsView"] == "full"
    path = root / (frame["params"]["threadId"] + ".json")
    turns = [json.loads(path.read_text())] if path.exists() else []
    if mode == "lost-after" and turns and turns[0]["status"] == "completed" and not (root / "show-full").exists():
        if (root / "partial-history").exists():
            turns[0]["itemsView"] = "summary"
            (root / "summary-history").touch()
        else:
            turns[0].pop("itemsView")
        turns[0]["items"] = turns[0]["items"][:1]
        (root / "partial-history").touch()
    respond(frame, {"data": turns, "nextCursor": None})


respond(read(), {})
assert read()["method"] == "initialized"
start = read()
if start["method"] == "model/list":
    respond(start, {"data": [], "nextCursor": None})
    sys.exit(0)
if mode == "stop-fence":
    (root / "unexpected-native-request").write_text(json.dumps(start))
    sys.exit(1)
if start["method"] == "thread/turns/list":
    history(start)
    sys.exit(0)
assert start["method"] in {"thread/start", "thread/resume"}, start
thread = start["params"].get("threadId", str(uuid.uuid4()))
respond(start, {"thread": {"id": thread, "status": {"type": "idle"}}})
frame = read()
if frame["method"] == "thread/turns/list":
    history(frame)
    frame = read()
assert frame["method"] == "turn/start", frame
run = frame["params"]["clientUserMessageId"]
turn = {"id": str(uuid.uuid4()), "status": "inProgress", "itemsView": "full",
        "items": [{"type": "userMessage", "clientId": run}]}
path = root / (thread + ".json")
path.write_text(json.dumps(turn))
batch = [entry["input_id"] for entry in context(frame["params"]["input"]).get("child_inputs", [])]
trace("start", batch)
respond(frame, {"turn": turn})
while not batch and not (root / "finish").exists():
    if not select.select([sys.stdin], [], [], 0.1)[0]:
        continue
    frame = read()
    if frame["method"] == "thread/turns/list":
        history(frame)
        continue
    assert frame["method"] == "turn/steer", frame
    args = frame["params"]
    assert args["threadId"] == thread and args["expectedTurnId"] == turn["id"]
    msg = json.loads(args["input"][0]["text"])
    key = args["clientUserMessageId"]
    assert key == msg["input_id"] == msg["message"]["id"]
    assert msg["message"]["owner_source"]["origin"] == "issue_user"
    trace("attempt", key)
    if mode == "rejected":
        print(json.dumps({"id": frame["id"], "error": {"code": -32602, "message": "Expected turn has ended"}}), flush=True)
        break
    if mode != "lost-before":
        turn["items"].append({"type": "userMessage", "clientId": key})
    if mode.startswith("lost-"):
        turn["status"] = "completed"
        path.write_text(json.dumps(turn))
        (root / "native-stored").touch()
        while not (root / "writer-stopped").exists():
            time.sleep(0.02)
        sys.exit(0)
    path.write_text(json.dumps(turn))
    respond(frame, {"turnId": turn["id"]})
turn["status"] = "completed"
path.write_text(json.dumps(turn))
print(json.dumps({"method": "turn/completed", "params": {"threadId": thread, "turn": turn}}), flush=True)
