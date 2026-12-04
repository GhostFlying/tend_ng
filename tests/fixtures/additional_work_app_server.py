"""Capture native routing/continuation and emit explicit supplemental delegations."""

import json
from pathlib import Path
import subprocess
import sys
import uuid

import issue_title_app_server as app
from owner_continuation_app_server import finish
from work_turn_input import assignment, context

OLD = "整理工作区清理记录"
NEW = "核对跨代接续的清理归属"
SMALL = "同一份记录补上时间戳"
ADDED = "另外处理共享工作区在 Runner 换代时的删除一致性"
COMPLEX = "implementation-complex"
PARTNER = "partner-specialist"
UNCLAIMED = "implementation-pending"
LEGACY_ROUTER = "719e11c1-8e34-4a6b-a2b6-7e2f9f368b1f"
PRIOR_MESSAGE = "这里是 Router 升级前已经保存的对话。"
CHILDREN = {
    "raised": ("补齐共享工作区的删除对账", COMPLEX),
    "unknown": ("核对旁路存储的清理回执", PARTNER),
    "unclaimed": ("补测外部清理链路", UNCLAIMED),
    "ordinary": ("补录清理命令样例", "implementation"),
}


def router_receive(method=None):
    request = native_receive(method)
    if request.get("method") == "thread/start":
        app.save("router-launch.json", request["params"])
    elif request.get("method") == "thread/resume" and request["params"]["threadId"] == LEGACY_ROUTER:
        app.save("legacy-router-resumed.json", request["params"])
    return request


native_receive = app.receive


def router(is_router):
    assert is_router
    req = app.receive("turn/start")
    app.turn = str(uuid.uuid4())
    p = req["params"]
    title = p["input"][-1]["text"]
    app.reply(req, {"turn": {"id": app.turn, "status": "inProgress", "items": []}})
    body = next(item["text"] for item in p["input"] if "enabled top-level category IDs" in item["text"])
    decision = body.split("Tend decision context for this input", 1)[1]
    _, choices, guidance = decision.split("\n", 2)
    app.save(f"router-{title}.json", {"choices": json.loads(choices)["categories"], "thread": p["threadId"],
                                     "input_id": p["clientUserMessageId"], "guidance": guidance,
                                     "prior_message": any(PRIOR_MESSAGE in item["text"] for item in p["input"])})
    app.save(f"dispatch-{title}.json", app.call("tend_dispatch_issue", {
        "title": title, "objective": title, "repo_ids": ["example"],
        "category": "implementation-economy" if title == OLD else COMPLEX,
    }))
    finish(p, "TEND_NO_UPDATE")


def worker():
    app.root = Path(sys.argv[1])
    app.reply(app.receive("initialize"), {})
    app.receive("initialized")
    req = app.receive()
    if req["method"] in ("thread/resume", "thread/turns/list"):
        app.thread = req["params"]["threadId"]
        if req["method"] == "thread/resume":
            app.reply(req, {"thread": {"id": app.thread, "status": {"type": "idle"}}})
            req = app.receive()
        if req["method"] == "thread/turns/list":
            tail = json.loads((app.root / f"history-{app.thread}.json").read_text())
            app.reply(req, {"data": [tail], "nextCursor": None})
            req = app.receive()
    if req["method"] == "thread/start":
        app.thread = str(uuid.uuid4())
        app.save(f"start-{app.thread}.json", req["params"])
        app.reply(req, {"thread": {"id": app.thread}})
        req = app.receive("turn/start")
    assert req["method"] == "turn/start", req
    app.turn = str(uuid.uuid4())
    p = req["params"]
    owner = assignment(p["input"])
    current = context(p["input"]).get("child_inputs", [])
    title = owner["work"]["title"]
    app.reply(req, {"turn": {"id": app.turn, "status": "inProgress", "items": []}})
    app.save(f"work-{p['clientUserMessageId']}.json", {"assignment": owner, "thread": app.thread})
    notes = [entry.get("message", {}).get("text") for entry in current]
    if title == OLD and not current:
        app.wait("finish-old-first")
    elif title == OLD and SMALL in notes:
        app.wait("finish-old-small")
    elif title == OLD and ADDED in notes:
        for label, (child, category) in CHILDREN.items():
            args = {"title": child, "objective": f"Deliver {child} with a separate acceptance check.",
                    "category": category, "isolated_workspace": True}
            if label != "ordinary":
                args["additional_work_reason"] = "Cross-runner deletion ownership. Verify no shared path is removed before the successor acknowledges it."
            op = app.call("tend_delegate_work", args, call_id=f"decision-{label}", success=label != "unclaimed")
            assert app.call("tend_delegate_work", args, call_id=f"decision-{label}", success=label != "unclaimed") == op
            app.save(f"delegated-{label}.json", op)
        sha = subprocess.check_output(["git", "-C", "repos/example", "rev-parse", "HEAD"], text=True).strip()
        app.save("review.json", app.call("tend_request_review", {
            "candidate": sha, "scope": "Verify the unchanged fixture commit.",
            "base_refs": {"example": sha},
        }))
    elif owner["placement"]["agent"]["category"] == "review":
        app.call("tend_deliver_review", {"conclusion": "Fixture commit checked.", "evidence": "Read the fixed candidate."})
    elif "parent_issue_id" in owner:
        assert "delegation_decision" not in owner
        assert "parent Owner" in owner["additional_work_guidance"]
        app.call("tend_post_issue_message", {"text": "新增难点：先核对非原任务的共享资源边界。"})
        app.call("tend_close_issue", {"summary": f"{title}已完成。"})
    finish(p)


if __name__ == "__main__":
    if Path(sys.argv[1]).name == "app.sqlite":
        app.receive = router_receive
        app.run_turn = router
        app.main()
    else:
        worker()
