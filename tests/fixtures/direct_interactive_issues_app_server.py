"""Native turn fixture for a direct Issue with no Router involvement."""

import json
from pathlib import Path
import sys
import uuid

import issue_title_app_server as app
from work_turn_input import assignment as work_assignment, context as work_context

PROMPT = "先聊聊队列重试设计\n请看示例仓库，先讨论，不改代码。"
LIVE = "正在读取示例仓库，核对队列的重试语义。"
LIVE_FIRST_ID = 'native/进展 "first"'
LIVE_NEXT = "已核对源码，正在整理两种重试策略的取舍。"
FIRST = "我查看了示例仓库。建议先保留现有退出条件，再单独决定重试预算。"
FOLLOWUP = "这对失败重试有什么影响？先不改代码。"
SECOND = "代价是暂时保留现有失败语义。可先确认边界，再把预算独立实现。"
IMPLEMENT = "按刚才的方案实施，在同一个仓库补上重试预算说明。"
FINAL = "已在同一工作区补上重试预算说明，并核对原文件。"
REPORT = "已交付重试预算说明。"
DECISION_PROMPT = "交付一份正式调查和一个可批准的候选。"
CONCLUSION = "正式调查结论：保留当前退出条件。"
REVIEW = "这份调查结论可以接受吗？"
REVIEW_CONTEXT = "保留当前退出条件可兼容旧任务。调整退出行为需要后续验证。"
REVIEW_OPTIONS = ["接受当前结论", "继续核对退出行为"]
PROPOSAL = "批准按 v1 处理预算说明？"
BACKLOG = "稍后安排这个事项。"
BACKLOG_FOLLOWUP = "在同一个工作区继续讨论。"
RETENTION = "核对 Runner 的实时进展保留窗口。"
RETENTION_FINAL = "已完成进展保留验证。"
STARTUP_ERROR = "Fixture App Server refused to start the native thread."


def notify(item, *, thread=None, turn=None):
    app.send(method="item/completed", params={
        "threadId": thread or app.thread, "turnId": turn or app.turn, "item": item,
    })


def commentary(item, text, **where):
    notify({"type": "agentMessage", "id": item, "phase": "commentary", "text": text}, **where)


def run_turn(request):
    params = request["params"]
    assert params["threadId"] == app.thread, params
    app.turn = uuid.uuid4().hex
    assignment = work_assignment(params["input"], app.thread)
    objective = assignment["work"]["objective"]
    issue = assignment["issue_id"]
    folder = app.root / issue
    folder.mkdir(exist_ok=True)
    history = list(folder.glob("run-*.json"))
    seen = len(history)
    run = params["clientUserMessageId"]
    context = work_context(params["input"])
    messages = [item["message"]["text"] for item in context.get("child_inputs", [])
                if item["kind"] == "issue_message"]
    assert not seen or resumed, "continuation forked the native thread"
    app.reply(request, {"turn": {"id": app.turn, "status": "inProgress", "items": []}})
    app.save(f"{issue}/run-{seen}.json", {
        "cwd": str(Path.cwd()), "task": assignment["task_id"],
        "thread": app.thread, "turn": app.turn, "run": run, "messages": messages,
    })

    items = [{"type": "userMessage", "clientId": run}]
    if objective == PROMPT:
        assert assignment["work"]["repo_ids"] == [], assignment
        if seen == 0:
            assert not list((Path.cwd() / "repos").iterdir())
            commentary(LIVE_FIRST_ID, LIVE)
            commentary(LIVE_FIRST_ID, "Do not replace the first saved item.")
            commentary("wrong-thread", "Do not show child commentary.", thread="child-thread")
            commentary("wrong-turn", "Do not show a different turn.", turn="other-turn")
            commentary("blank", "  \n  ")
            commentary("", "Do not show an empty identity.")
            commentary("界" * 86, "Do not show an oversized identity.")
            app.wait(f"{issue}/advance")
            path = Path(app.call("tend_mount_repo", {"repo_id": "example"})["path"])
            assert path == Path.cwd() / "repos/example"
            assert (path / "README.md").read_text() == "Fixture quickstart repository.\n"
            app.call("tend_post_issue_message", {"text": "已挂载示例仓库，未修改文件。"})
            commentary("live-second", LIVE_NEXT)
            items += [
                {"type": "agentMessage", "id": id, "phase": "commentary", "text": text}
                for id, text in [(LIVE_FIRST_ID, LIVE), ("live-second", LIVE_NEXT)]
            ]
            app.wait(f"{issue}/finish")
            text = FIRST
        elif messages == [FOLLOWUP]:
            assert (Path.cwd() / "repos/example/README.md").is_file()
            assert not (Path.cwd() / "repos/example/retry-budget.md").exists()
            text = SECOND
        else:
            assert messages == [IMPLEMENT], messages
            mount = Path(app.call("tend_mount_repo", {"repo_id": "example"})["path"])
            assert (mount / "README.md").is_file()
            (mount / "retry-budget.md").write_text("Retry budget notes.\n")
            app.call("tend_report_result", {"summary": REPORT})
            app.call("tend_close_issue", {"summary": FINAL})
            text = FINAL
    elif objective == RETENTION:
        for index in range(8):
            commentary(f"progress/{index:02d}", f"Progress {index:02d}")
        app.wait(f"{issue}/more-commentary")
        for index in range(8, 32):
            commentary(f"progress/{index:02d}", f"Progress {index:02d}")
        commentary("progress/00", "Do not revive the acknowledged item.")
        commentary("progress/08", "Do not revive the discarded item.")
        app.wait(f"{issue}/finish")
        text = RETENTION_FINAL
    elif objective == DECISION_PROMPT:
        if seen == 0:
            report = app.call("tend_publish_investigation", {"text": CONCLUSION})["operation_id"]
            review = app.call("tend_request_attention", {
                "question": REVIEW, "after_report_id": report, "report_review": True,
                "context": REVIEW_CONTEXT, "options": REVIEW_OPTIONS,
            })["operation_id"]
            Path("plan.md").write_text("# Retry budget candidate\n")
            artifact = app.call("tend_submit_artifact", {"path": "plan.md"})["operation_id"]
            candidate = app.call("tend_report_result", {
                "summary": "可批准的候选。", "artifact_ids": [artifact],
            })["operation_id"]
            proposal = app.call("tend_propose_approval", {
                "version": 1, "title": "预算说明候选", "report_id": candidate, "artifact_id": artifact,
                "question": PROPOSAL, "action": "批准预算说明", "highlights": ["沿用原退出条件"],
            })["operation_id"]
            app.save(f"{issue}/decisions.json", {"review": review, "proposal": proposal, "report": report})
            text = "调查和候选均已提交。"
        else:
            answers = [x for x in context.get("child_inputs", []) if x["kind"] == "attention_answered"]
            assert answers, context
            text = "收到原决定。"
    else:
        assert objective == BACKLOG, objective
        if seen:
            assert messages == [BACKLOG_FOLLOWUP], messages
            text = "协调负责人已在原线程继续。"
        else:
            text = "已启动待安排事项。"

    final = {"type": "agentMessage", "phase": "final_answer", "id": app.turn + "-final", "text": text}
    notify(final)
    items.append(final)
    result = {"id": app.turn, "status": "completed", "items": items, "itemsView": "full"}
    app.save(f"history-{app.thread}.json", result)
    app.send(method="turn/completed", params={"threadId": app.thread, "turn": result})


if __name__ == "__main__":
    app.root = Path(sys.argv[1])
    resumed = False
    app.reply(app.receive("initialize"), {})
    app.receive("initialized")
    while True:
        request = app.receive()
        method = request["method"]
        if method == "thread/start":
            if (app.root / "reject-native-start").exists():
                app.send(id=request["id"], error={"code": -32000, "message": STARTUP_ERROR})
                sys.exit(0)
            app.thread = uuid.uuid4().hex
            assert "tend_mount_repo" in {spec["name"] for spec in request["params"]["dynamicTools"]}
            app.reply(request, {"thread": {"id": app.thread}})
        elif method == "thread/resume":
            app.thread = request["params"]["threadId"]
            assert (app.root / f"history-{app.thread}.json").exists()
            resumed = True
            app.reply(request, {"thread": {"id": app.thread, "status": {"type": "idle"}}})
        elif method == "thread/turns/list":
            path = app.root / f"history-{request['params']['threadId']}.json"
            app.reply(request, {"data": [json.loads(path.read_text())] if path.exists() else [],
                                "nextCursor": None})
        elif method == "turn/start":
            run_turn(request)
        else:
            raise AssertionError(request)
