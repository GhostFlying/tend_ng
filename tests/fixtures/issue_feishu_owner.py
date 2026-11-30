"""An Issue Owner that replies once to a batch of ordinary group messages."""
import json
from work_turn_input import assignment as work_assignment, context as work_context
from pathlib import Path
import sys
import uuid

root = Path(sys.argv[1])


def read():
    line = sys.stdin.readline()
    if not line:
        sys.exit(0)
    return json.loads(line)


def send(**value):
    print(json.dumps(value), flush=True)


def respond(request, result):
    send(id=request["id"], result=result)


respond(read(), {})
assert read()["method"] == "initialized"
start = read()
assert start["method"] in {"thread/start", "thread/resume"}, start
thread = start["params"].get("threadId") or str(uuid.uuid4())
if start["method"] == "thread/start":
    assert "tend_manage_feishu_group" in {tool["name"] for tool in start["params"]["dynamicTools"]}
respond(start, {"thread": {"id": thread}})
request = read()
assert request["method"] == "turn/start", request
turn = str(uuid.uuid4())
respond(request, {"turn": {"id": turn, "status": "inProgress", "items": []}})
items = request["params"]["input"]
assignment = work_assignment(items)
inputs = work_context(items)["child_inputs"] if len(items) > 1 else []
messages = [i for i in inputs if i["kind"] == "issue_message"]
if messages:
    with (root / "owner-inputs.jsonl").open("a") as output:
        output.write(json.dumps({"issue": assignment["issue_id"], "inputs": messages}) + "\n")
    call = str(uuid.uuid4())
    send(id=call, method="item/tool/call", params={"threadId": thread, "turnId": turn, "callId": call,
         "tool": "tend_post_issue_message", "arguments": {"text": "OWNER-ANSWER", "reply_to": messages[-1]["message"]["id"]}})
    assert read()["result"]["success"]
else:
    (root / "owner-ready").touch()
send(method="turn/completed", params={"threadId": thread, "turn": {"id": turn, "status": "completed",
     "items": [{"type": "userMessage", "clientId": request["params"]["clientUserMessageId"]}]}})
