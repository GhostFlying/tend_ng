"""Capture real Owner turn/start frames for an isolated staged-work fixture."""

from hashlib import sha256
import json
import os
from pathlib import Path
import stat
import sys
import uuid

import issue_title_app_server as app
from work_turn_input import assignment as work_assignment, context as work_context

TITLE = "候选切换 fixture"
INITIAL = "最初只调查，不制作候选，也不执行切换。"
CANDIDATE = "  先做候选。\n请保留对照证据，暂不切换。  "
GATE = "覆盖范围验证通过后才切换。\n在此之前保留原实现。"
FOLLOWUP = "请报告候选和覆盖范围。普通留言不代表批准方案。"
QUESTION = "是否批准这份有版本的候选方案？"
CHILD = "验证覆盖报告"
PULL = "https://github.com/example/guide/pull/82"
LARGE_GATE = GATE + "\n" + "原始覆盖记录。" * 4200


def router():
    if app.text == INITIAL:
        draft = {"category": "investigation", "title": TITLE, "objective": INITIAL, "repo_ids": ["example"]}
        if (app.root / "direct").exists():
            draft["category"] = "implementation"
        app.save("dispatch.json", app.call("tend_dispatch_issue", draft))
    elif app.text == CANDIDATE:
        issue = json.loads((app.root / "dispatch.json").read_text())["issue_id"]
        app.save("relay.json", app.call("tend_relay_issue_message", {"issue_id": issue}))
    elif app.text.startswith("Tend Attention for"):
        attention = json.loads(app.text.split("\n", 1)[1])
        app.call("tend_publish_attention", {"attention_id": attention["attention_id"], "text": QUESTION})
    else:
        raise AssertionError(app.text)


def route_turn(is_router):
    assert is_router
    rpc = app.receive("turn/start")
    app.turn = str(uuid.uuid4())
    params = rpc["params"]
    app.text = params["input"][-1]["text"]
    app.reply(rpc, {"turn": {"id": app.turn, "status": "inProgress", "items": []}})
    if app.text.startswith("Tend Issue report"):
        final = "Fixture proposal delivered."
    else:
        router()
        final = "TEND_NO_UPDATE"
    finish(params, final)


def finish(params, final=None):
    # This fixture accepts only the initial user item. A full history page
    # lets the Runner recover a concurrent, unanswered steer as queued input.
    history = {"id": app.turn, "status": "completed", "itemsView": "full", "items": [
        {"type": "userMessage", "clientId": params["clientUserMessageId"]},
    ]}
    if final is not None:
        history["items"].append({"type": "agentMessage", "phase": "final_answer", "id": app.turn + "-final", "text": final})
    app.save(f"history-{app.thread}.json", history)
    app.send(method="turn/completed", params={"threadId": app.thread, "turn": history})


def reply_history(req):
    thread = req["params"]["threadId"]
    path = app.root / f"history-{thread}.json"
    app.reply(req, {"data": [json.loads(path.read_text())] if path.exists() else [], "nextCursor": None})


def reject_steer(req):
    params = req["params"]
    assert params["threadId"] == app.thread and params["expectedTurnId"] == app.turn
    app.send(id=req["id"], error={"code": -32602, "message": "Fixture accepts input at turn start only"})


def worker():
    app.root = Path(sys.argv[1])
    app.reply(app.receive("initialize"), {})
    app.receive("initialized")
    req = app.receive()
    if req["method"] == "thread/turns/list":
        reply_history(req)
        return
    if req["method"] == "thread/resume":
        app.thread = req["params"]["threadId"]
        exists = (app.root / f"history-{app.thread}.json").exists()
        if exists and not (app.root / f"missing-{app.thread}").exists():
            app.reply(req, {"thread": {"id": app.thread, "status": {"type": "idle"}}})
            attempt = "resumed"
            req = app.receive()
        else:
            app.send(id=req["id"], error={"code": -32600, "message": f"no rollout found for thread id {app.thread}"})
            attempt = "missing_then_fresh"
            req = app.receive("thread/start")
    else:
        attempt = "fresh"
    if req["method"] == "thread/start":
        app.thread = str(uuid.uuid4())
        app.reply(req, {"thread": {"id": app.thread}})
        req = app.receive()
    while req["method"] == "thread/turns/list":
        reply_history(req)
        req = app.receive()
    assert req["method"] == "turn/start", req
    app.turn = str(uuid.uuid4())
    params = req["params"]
    assert params["threadId"] == app.thread
    context = work_context(params["input"])
    if (app.root / "hold-legacy-reply").exists() and any(
        item.get("message", {}).get("text") == CANDIDATE for item in context.get("child_inputs", [])
    ):
        app.save("held-legacy-run.json", params["clientUserMessageId"])
        app.wait("submit-legacy-run")
    app.reply(req, {"turn": {"id": app.turn, "status": "inProgress", "items": []}})
    assignment = work_assignment(params["input"], app.thread)
    title = assignment["work"]["title"]
    if title == CHILD:
        app.wait("emit-child-evidence")
        receipts = [app.call("tend_post_issue_message", {"text": f"覆盖证据 {n:02d}。"}) for n in range(34)]
        # Larger than the historical byte budget, but intact in this Run's input.
        receipts.append(app.call("tend_post_issue_message", {"text": "child-large:" + "Z" * (36 * 1024)}))
        app.save("child-posts.json", receipts)
        app.wait("finish-child")
    else:
        assert title == TITLE
        frame = {"attempt": attempt, "turn": app.turn, "rpc": req}
        reference = context.get("original_owner_message", {})
        if "read_only_file" in reference:
            path = Path(reference["read_only_file"])
            assert stat.S_IMODE(path.stat().st_mode) == 0o400
            assert stat.S_IMODE(path.parent.stat().st_mode) == 0o700
            assert "TEND_TOKEN" not in os.environ
            body = path.read_bytes()
            frame["original_read"] = {"input_id": reference["input_id"],
                                      "bytes": len(body), "sha256": sha256(body).hexdigest()}
        app.save(f"owner-{params['clientUserMessageId']}.json", frame)
        if "read_only_file" in reference and (app.root / "crash-original").exists():
            app.save("held-original-run.json", params["clientUserMessageId"])
            app.wait("finish-held-original")
            assert path.read_bytes() == body
            app.save("read-after-restart.json", frame["original_read"])
        if len(params["input"]) == 1:
            if "handoff" in assignment:
                raise AssertionError("handoff lost its continuation input")
            if not (app.root / "direct").exists():
                child = app.call("tend_delegate_work", {
                    "title": CHILD, "objective": "Report synthetic coverage evidence.",
                    "category": "implementation", "isolated_workspace": True,
                })
                app.save("child.json", child["action"])
                id = app.call("tend_request_attention", {"question": QUESTION})["operation_id"]
                decision = {"id": id}
            else:
                Path("proposal.md").write_text("# Synthetic proposal\n")
                file = app.call("tend_submit_artifact", {"path": "proposal.md"})["operation_id"]
                report = app.call("tend_report_result", {"summary": "Fixture proposal delivered.",
                                                         "artifact_ids": [file]})["operation_id"]
                id = app.call("tend_propose_approval", {
                    "version": 1, "title": TITLE, "report_id": report, "artifact_id": file, "question": QUESTION,
                    "action": "Use the confirmed candidate", "highlights": ["Fixture only"],
                })["operation_id"]
                decision = {"id": id, "report": report, "file": file}
            decision["watch"] = app.call("tend_waitfor", {"url": PULL, "event": "ci", "state": "success"})["operation_id"]
            app.save("proposal.json", decision)
            app.wait("finish-initial")
        elif not (app.root / "direct").exists():
            cleared = [(item["message"], attention) for item in context.get("child_inputs", [])
                       for attention in item.get("message", {}).get("cleared_attentions", [])]
            if cleared:
                [(message, attention)] = cleared
                prior = json.loads((app.root / "proposal.json").read_text())["id"]
                assert message["text"] == FOLLOWUP
                assert attention == {"attention_id": prior, "question": QUESTION}
                receipt = app.call("tend_request_attention", {"question": attention["question"]},
                                   on_steer=reject_steer)
                app.save("refreshed-attention.json", {"prior_id": prior, "message_id": message["id"],
                                                     "id": receipt["operation_id"]})
    finish(params)


if __name__ == "__main__":
    if Path(sys.argv[1]).name == "app.sqlite":
        app.run_turn = route_turn
        app.main()
    else:
        worker()
