"""Synthetic App Server that invokes withdrawal through the actual Owner tool."""
import json
from work_turn_input import assignment as work_assignment, context as work_context
import os
import sys
from pathlib import Path
import uuid

sys.dont_write_bytecode = True

import issue_title_app_server as app

WITHDRAW = "tend_withdraw_attention"
WORK = "撤回过时的指南问题"
COORDINATE = "协调另一份示例说明"
PROPOSE = "保留结构化方案"
AUTO = "同一条本人留言清除两个问题"
AUTO_FIRST = "自动清除样本甲"
AUTO_SECOND = "自动清除样本乙"
AUTO_NOTE = "这两个问题都不需要再决定。"
STOP_RACE = "撤回停妥与真实留言的时序"
STOP_PARENT = "协调撤回时序测试"
STOP_NOTE = "撤回原问题，然后结束本轮。"
FOLLOWUP = "另一个真实的 Issue 留言。"
LEGACY = "已有等待问题的旧 Owner"
LEGACY_QUESTION = "旧线程等待的确认还需要吗？"
LEGACY_NOTE = "不再等待这个确认，请撤回原问题。"
FIRST = "旧指南要保留**双栏**格式吗？"
KEEP = "是否保留命令示例？"
RACE = "是否补充中文图例？"
OTHER = "另一份说明是否分章节？"
UNPUBLISHED = "这个问题在发布前已经过时。"
PROPOSAL = "是否按第一版批准示例改动？"
NOTE = "改用同一份统一指南，旧格式不用再确认。"
SECOND_NOTE = "剩下的问题请核对是否已不必等待。"
COORDINATOR_NOTE = "另一份说明已不需要确认章节。"
PROPOSAL_NOTE = "尝试普通撤回路径不得变更结构化方案。"
REASON = "新版统一指南不再使用双栏格式。"
FINAL_REPLY = "记下了改用统一指南，其他问题按原状态保留。"
ANSWER = "  保留原答复。\n按原文交给 Owner。  "


def read(name):
    return json.loads((app.root / name).read_text())


def router():
    assert WITHDRAW not in app.tools
    if app.text in (WORK, COORDINATE, PROPOSE, LEGACY, STOP_RACE, STOP_PARENT, AUTO):
        work = {"title": app.text, "objective": app.text, "repo_ids": ["example"]}
        if app.text not in (COORDINATE, STOP_PARENT):
            work["category"] = "implementation"
        saved = app.call("tend_dispatch_issue", work)
        app.save(f"{app.text}-dispatch.json", saved)
        return
    if app.text.startswith("Tend Attention for"):
        fact = json.loads(app.text.split("\n", 1)[1])
        id = fact["attention_id"]
        question = fact["request"]["question"]
        if question == UNPUBLISHED:
            assert fact["state"] == "withdrawn"
            app.call("tend_publish_attention", {"attention_id": id, "text": question}, success=False)
        else:
            app.call("tend_publish_attention", {"attention_id": id, "text": question})
        return
    if app.text == "Quoted after withdrawal":
        id = read("work-questions.json")["first"]
        app.call("tend_answer_attention", {"attention_id": id, "answer": "must not become an answer"},
                 success=False)
        app.save("router-refused.json", id)
        return
    # Report publication has no role in choosing an Attention's outcome.
    assert app.text.startswith("Tend Issue report"), app.text


def ask(question):
    return app.call("tend_request_attention", {"question": question})["operation_id"]


def reject_followup_steer(request):
    params = request["params"]
    assert params["threadId"] == app.thread and params["expectedTurnId"] == app.turn
    message = json.loads(params["input"][0]["text"])["message"]
    assert message["text"] == FOLLOWUP and message["id"] == params["clientUserMessageId"]
    app.send(id=request["id"], error={"code": -32602, "message": "Turn is closing"})


def owner(assignment, inputs, recovery):
    assert "TEND_TOKEN" not in os.environ
    title = assignment["work"]["title"]
    if title == STOP_PARENT:
        if not inputs:
            child = app.call("tend_delegate_work", {
                "title": STOP_RACE, "objective": STOP_RACE, "category": "implementation",
                "isolated_workspace": True,
            })["action"]
            app.save("stop-child.json", child)
        for fact in inputs:
            if fact["kind"] == "attention_requested":
                app.call("tend_escalate_attention", {"attention_id": fact["attention_id"]})
            else:
                assert fact["kind"] == "task_stopped", fact
        return
    if title == LEGACY:
        if not inputs:
            assert WITHDRAW not in app.tools
            app.call(WITHDRAW, {"attention_id": "legacy"}, success=False)
            id = ask(LEGACY_QUESTION)
            # Exercise a question beyond the bounded general receipt history.
            for n in range(34):
                app.call("tend_post_issue_message", {"text": f"Synthetic history {n}"})
            app.save("legacy-owner.json", {"contract": assignment, "thread": app.thread, "attention": id})
        else:
            original = read("legacy-owner.json")
            assert app.thread != original["thread"]
            assert WITHDRAW in app.tools
            [feedback] = inputs
            assert feedback["kind"] == "issue_message" and feedback["message"]["text"] == LEGACY_NOTE
            assert assignment["task_id"] == original["contract"]["task_id"]
            assert assignment["issue_id"] == original["contract"]["issue_id"]
            assert assignment["placement"]["agent"] == original["contract"]["placement"]["agent"]
            [pending] = recovery["pending_owned_attentions"]
            handoff = bool(assignment.get("handoff"))
            assert pending == {"attention_id": original["attention"], "question": LEGACY_QUESTION,
                               "kind": "unverified" if handoff else "ordinary"}
            if not handoff:
                assert original["attention"] not in {
                    op["operation_id"] for op in recovery["prior_receipts_recent_first"]}
            receipt = app.call(WITHDRAW, {"attention_id": pending["attention_id"],
                                         "feedback_message_id": feedback["message"]["id"]})
            app.save("legacy-withdrawn.json", {"receipt": receipt, "new_thread": app.thread,
                                                "contract": assignment})
        return
    assert WITHDRAW in app.tools
    properties = app.tools[WITHDRAW]["inputSchema"]["properties"]
    assert set(properties) == {"attention_id", "reason", "feedback_message_id"}
    if not inputs:
        if title == WORK:
            questions = {"first": ask(FIRST), "keep": ask(KEEP), "race": ask(RACE)}
            app.save("work-questions.json", questions)
        elif title == STOP_RACE:
            app.save("stop-question.json", ask(OTHER))
        elif title == AUTO:
            app.save("auto-questions.json", [ask(AUTO_FIRST), ask(AUTO_SECOND)])
        elif title == COORDINATE:
            assert assignment["placement"]["agent"]["category"] == "implementation"
            app.save("coordinator-question.json", ask(OTHER))
        elif title == PROPOSE:
            Path("proposal.md").write_text("# Synthetic proposal v1\n")
            file = app.call("tend_submit_artifact", {"path": "proposal.md"})["operation_id"]
            report = app.call("tend_report_result", {"summary": "Synthetic proposal delivered.",
                                                     "artifact_ids": [file]})["operation_id"]
            proposal = app.call("tend_propose_approval", {
                "version": 1, "title": "示例方案", "report_id": report, "artifact_id": file,
                "highlights": ["保留示例文件。"], "question": PROPOSAL, "action": "按示例方案进入实施",
            })
            app.call(WITHDRAW, {"attention_id": proposal["operation_id"]}, success=False)
            app.save("proposal-question.json", proposal["operation_id"])
        else:
            raise AssertionError(assignment)
        return

    [item] = inputs
    if item["kind"] == "attention_answered":
        assert title == WORK and item["attention_id"] == read("work-questions.json")["race"], item
        assert item["answer"] == ANSWER and "user_message_id" not in item, item
        app.save("delivered-answer.json", {"task_id": assignment["task_id"], "input": item})
        return
    assert item["kind"] == "issue_message", item
    message = item["message"]
    text = message["text"]
    if title == AUTO and text == AUTO_NOTE:
        cleared = message["cleared_attentions"]
        ids = read("auto-questions.json")
        assert cleared == [{"attention_id": id, "question": question}
                           for id, question in zip(ids, (AUTO_FIRST, AUTO_SECOND))]
        app.save("auto-cleared.json", ids)
    elif title == WORK and text == NOTE:
        ids = read("work-questions.json")
        args = {"attention_id": ids["first"], "reason": REASON, "feedback_message_id": message["id"]}
        app.call(WITHDRAW, {**args, "issue_id": assignment["issue_id"]}, success=False)
        app.call(WITHDRAW, {**args, "reason": "题" * 1366}, success=False)
        app.call(WITHDRAW, {"attention_id": read("coordinator-question.json")}, success=False)
        app.wait("call-first-withdrawal")
        receipt = app.call(WITHDRAW, args, call_id="original-withdrawal")
        assert app.call(WITHDRAW, args, call_id="original-withdrawal") == receipt
        app.call(WITHDRAW, {**args, "reason": "conflicting retry"}, call_id="original-withdrawal",
                 success=False)
        duplicate = app.call(WITHDRAW, args)
        app.save("first-operations.json", [receipt, duplicate])
        return FINAL_REPLY
    elif title == WORK and text == SECOND_NOTE:
        app.save("race-run.json", assignment)
        app.wait("call-racing-withdrawals")
        ids = read("work-questions.json")
        unpublished = ask(UNPUBLISHED)
        operations = {
            name: app.call(WITHDRAW, {"attention_id": id})
            for name, id in {**ids, "unpublished": unpublished}.items() if name != "first"
        }
        app.save("race-operations.json", operations)
    elif title == COORDINATE and text == COORDINATOR_NOTE:
        app.save("coordinator-run.json", assignment)
        app.wait("call-coordinator-withdrawal")
        app.save("coordinator-operation.json",
                 app.call(WITHDRAW, {"attention_id": read("coordinator-question.json")}))
    elif title == STOP_RACE and text == STOP_NOTE:
        app.save("stop-active.json", assignment)
        app.wait("call-stop-withdrawal")
        args = {"attention_id": read("stop-question.json")}
        if (app.root / "no-effect").exists():
            args["feedback_message_id"] = "feedback-not-in-this-issue"
        app.save("stop-withdrawal.json", app.call(WITHDRAW, args, on_steer=reject_followup_steer))
        app.wait("finish-stop-withdrawal")
    elif title == STOP_RACE and text == FOLLOWUP:
        app.save("actual-followup.json", {"task_id": assignment["task_id"], "turn_id": app.turn,
                                         "message_id": message["id"]})
    elif title == PROPOSE and text == PROPOSAL_NOTE:
        app.call(WITHDRAW, {"attention_id": read("proposal-question.json")}, success=False)
        app.save("proposal-unchanged.json", assignment)
        app.wait("finish-proposal-recheck")
    else:
        raise AssertionError((title, item))


def send_history(request):
    assert request["params"]["itemsView"] == "full"
    tail = Path(os.environ["CODEX_HOME"]) / f"{request['params']['threadId']}-tail.json"
    rows = [json.loads(tail.read_text())] if tail.is_file() else []
    app.reply(request, {"data": rows, "nextCursor": None})


def turn(router_session):
    request = app.receive()
    while not router_session and request["method"] == "thread/turns/list":
        send_history(request)
        request = app.receive()
    assert request["method"] == "turn/start", request
    app.turn = str(uuid.uuid4())
    params = request["params"]
    texts = [item["text"] for item in params["input"]]
    app.reply(request, {"turn": {"id": app.turn, "status": "inProgress", "items": []}})
    incoming = {"type": "userMessage", "clientId": params["clientUserMessageId"], "content": []}
    items = [incoming]
    failed = False
    if router_session:
        app.text = texts[-1]
        app.send(method="item/started", params={"threadId": app.thread, "turnId": app.turn, "item": incoming})
        router()
    else:
        context = work_context(params["input"])
        inputs = context.get("child_inputs", [])
        final = owner(work_assignment(params["input"], app.thread), inputs, context.get("recovery"))
        failed = (app.root / "failed-stop").exists() and any(
            item.get("message", {}).get("text") == STOP_NOTE for item in inputs)
        if final:
            items.append({"type": "agentMessage", "phase": "final_answer", "id": app.turn + "-final",
                          "text": final})
    finished = {"id": app.turn, "status": "failed" if failed else "completed", "itemsView": "full", "items": items}
    if failed:
        finished["error"] = {"message": "Synthetic provider failure after withdrawal"}
    if not router_session:
        tail = Path(os.environ["CODEX_HOME"]) / f"{app.thread}-tail.json"
        tail.write_text(json.dumps(finished))
    app.send(method="turn/completed", params={"threadId": app.thread, "turn": finished})


if __name__ == "__main__":
    first = Path(sys.argv[1])
    if first.name == "app.sqlite":
        app.run_turn = turn
        app.main()
    else:
        app.root = first
        app.reply(app.receive("initialize"), {})
        app.receive("initialized")
        request = app.receive()
        home = Path(os.environ["CODEX_HOME"])
        if request["method"] == "thread/turns/list":
            send_history(request)
            sys.exit(0)
        if request["method"] == "thread/resume":
            # A viable idle thread can resume, but keeps its saved tool catalogue.
            params = request["params"]
            assert "dynamicTools" not in params
            app.thread = params["threadId"]
            app.tools = json.loads((home / f"{app.thread}-tools.json").read_text())
            app.save(f"resumed-{app.thread}.json", list(app.tools))
            app.reply(request, {"thread": {"id": app.thread, "status": {"type": "idle"}}})
        else:
            assert request["method"] == "thread/start", request
            app.thread = str(uuid.uuid4())
            app.tools = {entry["name"]: entry for entry in request["params"]["dynamicTools"]}
            (home / f"{app.thread}-tools.json").write_text(json.dumps(app.tools))
            app.reply(request, {"thread": {"id": app.thread}})
        turn(False)
