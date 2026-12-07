"""Direct Router setup and deterministic scheduled turns for an isolated work group."""
import json
from pathlib import Path

import issue_title_app_server as app
from schedule_app_server import TOOL, create

TITLE = "Scheduled group fixture"
BRIEF = "brief"
QUIET = "quiet"
QUIET_FAILURE = "quiet-failure"


def router_reply(text):
    original = app.send

    def send(**message):
        if message.get("method") == "turn/completed":
            message["params"]["turn"]["items"].append({
                "id": app.turn + "-final", "type": "agentMessage", "phase": "final_answer", "text": text,
            })
            app.send = original
        original(**message)

    app.send = send


def router():
    assert "set_notify" in app.tools[TOOL]["inputSchema"]["properties"]["action"]["enum"]
    if app.text == TITLE:
        issue = app.call("tend_record_issue", {
            "title": TITLE, "objective": TITLE, "category": "implementation",
        })["issue_id"]
        create(BRIEF, "daily", "Run the scheduled fixture", issue_id=issue, notify="each")
        create(QUIET, "daily", QUIET, issue_id=issue)
        app.call(TOOL, {"issue_id": issue, "action": "set_group_notify", "schedule_id": BRIEF,
                        "group_notify": True})
        app.save("scheduled-issue.json", issue)
    elif app.text.startswith("Tend Issue report for "):
        report = json.loads(app.text.split("\n", 1)[1])
        assert report["summary"].startswith("Business report")
        router_reply(report["summary"] + " · inline `TEND_NO_UPDATE` stays.\n \tTEND_NO_UPDATE  \n")
    elif app.text.startswith("Tend Attention for "):
        fact = json.loads(app.text.split("\n", 1)[1])
        assert not fact["attention_id"].startswith("run-failed-"), fact
        app.call("tend_publish_attention", {"attention_id": fact["attention_id"],
                                             "text": fact["request"]["question"]})
    elif app.text.startswith("Notify "):
        issue = json.loads((app.root / "scheduled-issue.json").read_text())
        receipt = app.call(TOOL, {"issue_id": issue, "schedule_id": BRIEF, "action": "set_notify",
                                 "notify": app.text.removeprefix("Notify ")})
        assert receipt["updated"] == 1, receipt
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
    assert "set_notify" not in app.tools[TOOL]["inputSchema"]["properties"]["action"]["enum"]
    app.send(method="item/completed", params={"threadId": app.thread, "turnId": app.turn, "item": {
        "id": "commentary", "type": "agentMessage", "phase": "commentary", "text": "Wait for fixture gate",
    }})
    app.save(f"{case}-assignment.json", assignment)
    if case == "report":
        rejected = app.call(TOOL, {"action": "set_notify", "schedule_id": BRIEF, "notify": "each"},
                            success=False)
        assert "direct main Chat request" in rejected["error"], rejected
        app.wait("allow-report")
    if case in ("report", "failed-report"):
        receipt = app.call("tend_report_result", {"summary": f"Business report · {case}"})
        app.save(f"{case}-report.json", receipt["operation_id"])
    if case == "decisions":
        def op(tool, args):
            return app.call(tool, args)["operation_id"]

        plain = op("tend_request_attention", {"question": "Approve the regular check follow-up?"})
        stage_report = op("tend_report_result", {"summary": "Business report · decision evidence"})
        stage = op("tend_request_attention", {"question": "Accept this stage?",
                                              "after_report_id": stage_report})
        Path("plan.md").write_text("# Proposal\nConfirm the next check.\n")
        artifact = op("tend_submit_artifact", {"path": "plan.md"})
        proposal_report = op("tend_report_result", {"summary": "Business report · proposed check",
                                                   "artifact_ids": [artifact]})
        proposal = op("tend_propose_approval", {"question": "Approve the proposed check?",
            "report_id": proposal_report, "artifact_id": artifact, "version": 1,
            "title": "Scheduled check", "highlights": ["Confirm the next check."], "action": "Approve"})
        app.save("decisions.json", {"plain": plain, "stage": [stage_report, stage],
                                    "proposal": [proposal_report, proposal]})
    app.wait(f"finish-{case}")
    original = app.send

    def send(**message):
        if message.get("method") == "turn/completed":
            terminal = message["params"]["turn"]
            if case in ("failure", "failed-report", QUIET_FAILURE):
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
    app.serve_router = router
    app.serve_worker = worker
    app.main()
