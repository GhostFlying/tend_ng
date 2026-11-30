"""An Issue Owner that replies once to a batch of ordinary group messages."""
import json
from work_turn_input import assignment as work_assignment, context as work_context
from pathlib import Path
import sys
import time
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


def call(tool, arguments):
    request_id = str(uuid.uuid4())
    send(id=request_id, method="item/tool/call", params={
        "threadId": thread, "turnId": turn, "callId": request_id,
        "tool": tool, "arguments": arguments,
    })
    reply = read()["result"]
    assert reply["success"], reply
    return json.loads(reply["contentItems"][0]["text"])


def wait_file(name):
    until = time.monotonic() + 230
    while not (root / name).exists():
        assert time.monotonic() < until, name
        time.sleep(0.05)


def read_history(request):
    path = root / f"queue-history-{request['params']['threadId']}.json"
    return {"data": [json.loads(path.read_text())] if path.exists() else [], "nextCursor": None}


respond(read(), {})
assert read()["method"] == "initialized"
start = read()
if start["method"] == "thread/turns/list":
    respond(start, read_history(start))
    sys.exit(0)
assert start["method"] in {"thread/start", "thread/resume"}, start
thread = start["params"].get("threadId") or str(uuid.uuid4())
if start["method"] == "thread/start":
    assert "tend_manage_feishu_group" in {tool["name"] for tool in start["params"]["dynamicTools"]}
respond(start, {"thread": {"id": thread, "status": {"type": "idle"}}})
request = read()
if request["method"] == "thread/turns/list":
    respond(request, read_history(request))
    request = read()
assert request["method"] == "turn/start", request
turn = str(uuid.uuid4())
respond(request, {"turn": {"id": turn, "status": "inProgress", "items": []}})
items = request["params"]["input"]
assignment = work_assignment(items)
inputs = work_context(items)["child_inputs"] if len(items) > 1 else []
messages = [i for i in inputs if i["kind"] == "issue_message"]
if (root / "queue-mode").exists():
    task = assignment["task_id"]
    issue = assignment["issue_id"]
    with (root / "queue-inputs.jsonl").open("a") as output:
        output.write(json.dumps({"task": task, "issue": issue, "thread": thread,
                                 "turn": turn, "inputs": inputs}) + "\n")
    if not inputs:
        if assignment["work"]["objective"].startswith("请设计任务摘要导出"):
            wait_file("queue-ask")
            call("tend_request_attention", {"question": "Which fixture should we use?"})
            Path("queue-plan.md").write_text("# Synthetic Feishu queue plan\n")
            file = call("tend_submit_artifact", {"path": "queue-plan.md"})["operation_id"]
            report = call("tend_report_result", {"summary": "Synthetic Feishu queue plan.", "artifact_ids": [file]})["operation_id"]
            call("tend_propose_approval", {"version": 1, "title": "Queue fixture", "report_id": report,
                 "artifact_id": file, "question": "Approve the fixture?", "action": "Use the tested fixture",
                 "highlights": ["Fixture only"]})
            wait_file("queue-finish-first")
        else:
            wait_file("queue-finish-blocker")
elif messages:
    with (root / "owner-inputs.jsonl").open("a") as output:
        output.write(json.dumps({"issue": assignment["issue_id"], "inputs": messages}) + "\n")
    call = str(uuid.uuid4())
    send(id=call, method="item/tool/call", params={"threadId": thread, "turnId": turn, "callId": call,
         "tool": "tend_post_issue_message", "arguments": {"text": "OWNER-ANSWER", "reply_to": messages[-1]["message"]["id"]}})
    assert read()["result"]["success"]
else:
    (root / "owner-ready").touch()
finished = {"id": turn, "status": "completed",
            "items": [{"type": "userMessage", "clientId": request["params"]["clientUserMessageId"]}]}
(root / f"queue-history-{thread}.json").write_text(json.dumps(finished))
send(method="turn/completed", params={"threadId": thread, "turn": finished})
