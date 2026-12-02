"""A resumable fixture Owner. The simulated TTP service is a local status file."""
import json
from pathlib import Path
import sys
import uuid

import issue_title_app_server as app
from work_turn_input import assignment as dispatch, context


def check(assignment, inputs):
    root = app.root
    task = assignment["task_id"]
    assert Path.cwd() == root / "runner.runs" / "workspaces" / assignment["issue_id"]
    args = {"event": "timer", "due_at": (root / "deadline").read_text(),
            "reason": "Read the isolated TTP review status once."}
    if not inputs:
        assert not Path("owner-marker").exists(), "spurious empty continuation"
        Path("owner-marker").write_text(task)
        for invalid in ({**args, "due_at": "10:30"}, {**args, "reason": " "}, {**args, "url": "extra"}):
            app.call("tend_waitfor", invalid, success=False)
        receipt = app.call("tend_waitfor", args, call_id="timer-registration")
        assert app.call("tend_waitfor", args, call_id="timer-registration") == receipt
        (root / "timer-receipt").write_text(receipt["operation_id"])
        app.wait("end-registration")
    else:
        assert Path("owner-marker").read_text() == task
        if any(item["kind"] == "timer_due" for item in inputs):
            last = root / "next-timer-receipt"
            assert [item["watch_id"] for item in inputs if item["kind"] == "timer_due"] == [
                (last if last.exists() else root / "timer-receipt").read_text()]
            assert (root / "ttp-status").read_text() == "pending"
            receipt = app.call("tend_waitfor", {**args, "reason": "Recheck the pending fixture review."})
            last.write_text(receipt["operation_id"])
        elif any(item.get("message", {}).get("text") == "Replace the check." for item in inputs):
            (root / "replacing").touch()
            app.wait("finish-replacement")
            app.call("tend_clear_waits", {})
            app.call("tend_waitfor", {**args, "reason": "Replacement check."})
    placement = assignment["placement"]
    with (root / "timer-turns").open("a") as log:
        print(json.dumps([task, placement["agent"], placement["runner_id"], inputs, app.thread]), file=log)


def main():
    app.root = Path(sys.argv[1])
    app.reply(app.receive("initialize"), {})
    app.receive("initialized")
    request = app.receive()
    if request["method"] == "thread/start":
        app.thread = str(uuid.uuid4())
        tools = {entry["name"]: entry["inputSchema"]["properties"] for entry in request["params"]["dynamicTools"]}
        assert "timer" in tools["tend_waitfor"]["event"]["enum"]
        assert {"due_at", "reason"} <= tools["tend_waitfor"].keys()
        assert "timer" not in tools["tend_subscribe"]["event"]["enum"]
        assert "one bounded authorized observation" in request["params"]["developerInstructions"]
        app.reply(request, {"thread": {"id": app.thread}})
    else:
        assert request["method"] == "thread/resume", request
        app.thread = request["params"]["threadId"]
        tail = json.loads((app.root / app.thread).read_text())
        app.reply(request, {"thread": {"id": app.thread, "status": {"type": "idle"}}})
    request = app.receive()
    if request["method"] == "thread/turns/list":
        app.reply(request, {"data": [tail], "nextCursor": None})
        request = app.receive()
    assert request["method"] == "turn/start", request
    items = request["params"]["input"]
    assignment = dispatch(items)
    app.turn = str(uuid.uuid4())
    app.reply(request, {"turn": {"id": app.turn, "status": "inProgress", "items": []}})
    if assignment["work"]["title"] == "timer-slot":
        args = {"event": "timer", "due_at": (app.root / "deadline").read_text(), "reason": "Unused check."}
        if (app.root / "slot-started").exists():
            [note] = context(items)["child_inputs"]
            assert note["message"]["text"] == "Finish the cancellation record."
            app.call("tend_waitfor", args, success=False)
            (app.root / "cancelled-continuation").touch()
        else:
            app.call("tend_waitfor", args)
            app.call("tend_waitfor", {**args, "due_at": "2000-01-01T00:00:00Z"})
            (app.root / "slot-started").touch()
            app.wait("release-slot")
            app.call("tend_set_issue_state", {"state": "cancelled", "reason": "Independent check no longer needed."})
            app.call("tend_waitfor", args, success=False)
    else:
        check(assignment, context(items).get("child_inputs", []))
    tail = {"id": app.turn, "status": "completed", "itemsView": "full",
            "items": [{"type": "userMessage", "clientId": request["params"]["clientUserMessageId"]}]}
    app.save(app.thread, tail)
    app.send(method="turn/completed", params={"threadId": app.thread, "turn": tail})


if __name__ == "__main__":
    main()
