"""Native Issue Owner waiting on a human approval without modifying the pull."""

import json
from pathlib import Path
import sys
import uuid

import issue_title_app_server as app
from work_turn_input import assignment, context


def run_turn(request):
    app.turn = uuid.uuid4().hex
    params = request["params"]
    work = assignment(params["input"], app.thread)
    url = work["work"]["objective"]
    inputs = context(params["input"]).get("child_inputs", [])
    app.reply(request, {"turn": {"id": app.turn, "status": "inProgress", "items": []}})
    facts = [item for item in inputs if item["kind"] == "external_fact"]
    if not facts:
        app.call("tend_link_pull_request", {"url": url})
        app.call("tend_subscribe", {"url": url, "event": "review", "state": "approved"})
        app.call("tend_request_attention", {"question": "What release note title should I use?"})
    else:
        [item] = facts
        assert item["fact"]["url"] == url
        app.save(f"{item['mode']}.json", {"task": work["task_id"], "input": item})
        if item["mode"] == "required" and item["fact"]["state"] == "review_required":
            receipt = app.call("tend_waitfor", {"url": url, "event": "review", "state": "approved",
                                               "head_sha": "a" * 40})
            app.save("review-wait.json", receipt)
    result = {"id": app.turn, "status": "completed", "itemsView": "full",
              "items": [{"type": "userMessage", "clientId": params["clientUserMessageId"]}]}
    app.save(f"history-{app.thread}.json", result)
    app.send(method="turn/completed", params={"threadId": app.thread, "turn": result})


if __name__ == "__main__":
    app.root = Path(sys.argv[1])
    app.reply(app.receive("initialize"), {})
    app.receive("initialized")
    while True:
        request = app.receive()
        method = request["method"]
        if method == "thread/start":
            specs = {spec["name"]: spec for spec in request["params"]["dynamicTools"]}
            for name in ("tend_waitfor", "tend_subscribe"):
                assert "review" in specs[name]["inputSchema"]["properties"]["event"]["enum"]
            app.thread = uuid.uuid4().hex
            app.reply(request, {"thread": {"id": app.thread}})
        elif method == "thread/resume":
            app.thread = request["params"]["threadId"]
            app.reply(request, {"thread": {"id": app.thread, "status": {"type": "idle"}}})
        elif method == "thread/turns/list":
            path = app.root / f"history-{request['params']['threadId']}.json"
            app.reply(request, {"data": [json.loads(path.read_text())] if path.exists() else [],
                                "nextCursor": None})
        elif method == "turn/start":
            run_turn(request)
        elif method == "model/list":
            app.reply(request, {"data": [], "nextCursor": None})
        else:
            raise AssertionError(request)
