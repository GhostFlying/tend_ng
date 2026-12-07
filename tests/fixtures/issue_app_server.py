"""A fixed local Issue Agent turn with a controllable completion point."""
import json
from pathlib import Path
import sys
import time


def request(method):
    call = json.loads(sys.stdin.readline())
    assert call["method"] == method, call
    return call


def respond(call, result):
    print(json.dumps({"id": call["id"], "result": result}), flush=True)


root = Path(sys.argv[1])
respond(request("initialize"), {})
request("initialized")
start = json.loads(sys.stdin.readline())
if start["method"] == "model/list":
    respond(start, {"data": [], "nextCursor": None})
    sys.exit(0)
if start["method"] == "thread/turns/list":
    assert start["params"]["threadId"] == "fixture-issue-thread"
    saved = json.loads((root / "issue-turn.json").read_text())
    respond(start, {"data": [saved], "nextCursor": None})
    sys.exit(0)
assert start["method"] == "thread/start"
assert start["params"]["model"] == "fixture-coordinator", start
assert Path(start["params"]["cwd"]) == Path.cwd()
respond(start, {"thread": {"id": "fixture-issue-thread"}})
call = request("turn/start")
assert call["params"]["effort"] == "low", call
assignment = json.loads(call["params"]["input"][0]["text"])
(root / "launched.json").write_text(json.dumps(assignment))
respond(call, {"turn": {"id": "fixture-issue-turn", "status": "inProgress", "items": []}})
deadline = time.monotonic() + 20
while not (root / "finish-issue").exists():
    assert time.monotonic() < deadline, "fixture did not release the Issue Agent"
    time.sleep(.02)
# Native Codex can emit all assistant text as item events and leave the terminal frame empty.
messages = []
for phase, text in [("commentary", "Reading the fixture."), ("final_answer", "Finished offline.")]:
    item = {"id": phase, "type": "agentMessage", "phase": phase, "text": text}
    messages.append(item)
    print(json.dumps({
        "method": "item/completed",
        "params": {"threadId": "fixture-issue-thread", "turnId": "fixture-issue-turn",
                   "item": item},
    }), flush=True)
if (root / "lose-native-completion").exists():
    (root / "issue-turn.json").write_text(json.dumps({
        "id": "fixture-issue-turn", "status": "completed", "items": messages,
    }))
    sys.exit(0)
print(json.dumps({
    "method": "turn/completed",
    "params": {
        "threadId": "fixture-issue-thread",
        "turn": {"id": "fixture-issue-turn", "status": "completed", "items": []},
    },
}), flush=True)
