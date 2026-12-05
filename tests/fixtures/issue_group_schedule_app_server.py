"""Direct Router setup and deterministic scheduled turns for an isolated work group."""
import json

import issue_title_app_server as app
from schedule_app_server import TOOL, create

TITLE = "Scheduled group fixture"
BRIEF = "brief"
QUIET = "quiet"


def receive(method=None):
    while True:
        request = original_receive()
        if request.get("method") == "model/list":
            app.reply(request, {"data": []})
        else:
            assert method is None or request["method"] == method, request
            return request


original_receive = app.receive


def router():
    if app.text == TITLE:
        issue = app.call("tend_record_issue", {
            "title": TITLE, "objective": TITLE, "category": "implementation",
        })["issue_id"]
        create(BRIEF, "daily", "Run the scheduled fixture", issue_id=issue)
        create(QUIET, "daily", QUIET, issue_id=issue)
        app.call(TOOL, {"issue_id": issue, "action": "set_group_notify", "schedule_id": BRIEF,
                        "group_notify": True})
        app.save("scheduled-issue.json", issue)
    elif app.text.startswith("Tend Issue report for "):
        report = json.loads(app.text.split("\n", 1)[1])
        assert report["summary"].startswith("Business report")
    elif app.text.startswith("Run "):
        case = app.text.removeprefix("Run ")
        schedule = QUIET if case == QUIET else BRIEF
        app.save("active-case.json", case)
        issue = json.loads((app.root / "scheduled-issue.json").read_text())
        app.call(TOOL, {"issue_id": issue, "schedule_id": schedule, "action": "run_now"})
    else:
        raise AssertionError(app.text)


def worker(assignment):
    case = json.loads((app.root / "active-case.json").read_text())
    assert assignment["scheduled"]["schedule_id"] == (QUIET if case == QUIET else BRIEF)
    assert "group_notify" not in app.tools[TOOL]["inputSchema"]["properties"]
    app.send(method="item/completed", params={"threadId": app.thread, "turnId": app.turn, "item": {
        "id": "commentary", "type": "agentMessage", "phase": "commentary", "text": "Wait for fixture gate",
    }})
    if case in ("report", "failed-report"):
        receipt = app.call("tend_report_result", {"summary": f"Business report · {case}"})
        app.save(f"{case}-report.json", receipt["operation_id"])
    app.save(f"{case}-assignment.json", assignment)
    app.wait(f"finish-{case}")
    original = app.send

    def send(**message):
        if message.get("method") == "turn/completed":
            terminal = message["params"]["turn"]
            if case in ("failure", "failed-report"):
                terminal.update(status="failed", error={"message": "Synthetic execution failure"})
            else:
                answer = {"report": "Business report · report", "native": "Native scheduled result."}.get(
                    case, "  <silent/>  ")
                terminal["items"].append({
                    "id": "final", "type": "agentMessage", "phase": "final_answer", "text": answer,
                })
        original(**message)

    app.send = send


if __name__ == "__main__":
    app.receive = receive
    app.serve_router = router
    app.serve_worker = worker
    app.main()
