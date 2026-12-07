"""Hold one native turn for steer and stop, then accept the explicitly queued text."""

import json
from work_turn_input import assignment as work_assignment, context as work_context
from pathlib import Path
import sys

root = Path(sys.argv[1])
secondary = (root / "interrupted").exists()
agent_stop = (root / "agent-stop").exists()
thread = "fixture-second-thread" if secondary else "fixture-original-thread"
turn = "fixture-second-turn" if secondary else "fixture-original-turn"


def read(method):
    value = json.loads(sys.stdin.readline())
    if value["method"] == "model/list":
        respond(value, {"data": [], "nextCursor": None})
        sys.exit(0)
    assert value["method"] == method, value
    return value


def send(payload):
    print(json.dumps(payload), flush=True)


def respond(request, result):
    send({"id": request["id"], "result": result})


respond(read("initialize"), {})
read("initialized")
respond(read("thread/start"), {"thread": {"id": thread}})
request = read("turn/start")
respond(request, {"turn": {"id": turn, "status": "inProgress", "items": []}})

if secondary:
    payload = work_context(request["params"]["input"])
    [message] = payload["child_inputs"]
    assert message["message"]["text"] == "Queue the unsent correction."
    (root / "queued-message.json").write_text(json.dumps(message))
elif agent_stop:
    assignment = work_assignment(request["params"]["input"])
    send({"id": "stop-self", "method": "item/tool/call", "params": {
        "threadId": thread, "turnId": turn, "callId": "stop-self", "tool": "tend_stop_task",
        "arguments": {"task_id": assignment["task_id"]}}})
    response = json.loads(sys.stdin.readline())
    assert response["result"]["success"], response
    receipt = json.loads(response["result"]["contentItems"][0]["text"])
    (root / "self-stop.json").write_text(json.dumps(receipt))
    stop = read("turn/interrupt")
    assert stop["params"] == {"threadId": thread, "turnId": turn}
    (root / "interrupted").touch()
    respond(stop, {})
else:
    steer = read("turn/steer")
    args = steer["params"]
    assert args["threadId"] == thread and args["expectedTurnId"] == turn
    assert args["clientUserMessageId"] == "live-steer"
    assert args["input"][0]["text"] == "Use the exact active turn."
    respond(steer, {"turnId": turn})
    stop = read("turn/interrupt")
    assert stop["params"] == {"threadId": thread, "turnId": turn}
    (root / "interrupted").touch()
    respond(stop, {})

send({"method": "turn/completed", "params": {"threadId": thread, "turn": {
    "id": turn, "status": "completed" if secondary else "interrupted", "items": [],
}}})
