"""Deterministic investigation turns for the isolated report-review lifecycle."""

import json
import os
from datetime import datetime, timedelta, timezone
from pathlib import Path

import issue_title_app_server as app
from work_turn_input import context

REQUEST = "请只读调查旋转后的两个现象，在讨论里给结论。"
CLOSE = "只读调查并交报告，交完就关，不用等我。"
PARENT = "请汇总子调查材料，汇总后就关。"
GOAL = REQUEST + "交付报告后保持开放，等待用户评阅。"
CATEGORY = os.environ.get("TEND_FIXTURE_CATEGORY", "investigation")
USER_CLOSE = os.environ.get("TEND_FIXTURE_USER_CLOSE") == "1"
RECORD = "> [record]:\n> https://example.invalid/a"
STANDALONE_RECORD = "[record]: <https://example.invalid/a>"
V1 = "旋转后尺寸晚了一帧。[录屏 A][record] 记录了这个现象。白帧的原因仍未确定。\n\n" + RECORD
V2 = "更正：此前关于尺寸晚一帧的结论有误。[校时记录](https://example.invalid/b) 证实是录屏时钟偏移。白帧的原因仍未确定。"
DURATION = "这个现象存在多久了？"
DURATION_ANSWER = "[同期记录][record]只覆盖两周，无法确定首次出现的日期。"
QUERY = "是否仅一端发生？"
CONTINUATION = "续查使用的[补充录屏][record]也来自 Android。"
QUERY_ANSWER = "只核对了 Android 的记录，iOS 尚无样本。"
DIRECT_CLOSE = "直接调查并发布结论，交付后等我评阅。"
DIRECT_ANSWER = "请继续保留这份记录。"
DIRECT_REPLIED = "已收到这条独立答复。"
EARLY = "调查覆盖了哪些记录？"
EARLY_ANSWER = "手头有录屏 A 和一份时钟记录。"
GROUP = "核对录屏里的校时依据，并等我评阅。"
SHORT_BODY = "未确认。"
SHORT_ANSWER = "iOS 样本未确认。Android 已确认。\n\niOS 的原始日志如下。\n\n```text\n未确认。\n```"
GROUP_QUERY = "可以在这里说明校时依据吗？"
GROUP_ANSWER = "校时依据是录屏内的同一帧标记。"
DOCUMENT = "请单独给我一份可归档的文档。"
MORE = "请用新的校时记录核对，如有误请更正并修订文档。"
FORMAL_QUERY = "这个评阅里说的校时包括两端吗？"
FORMAL_ANSWER = "校时只核对了已收到的 Android 录屏。"
ACCEPT = "这版收下，调查可以结了。"
QUESTION = "收下这版调查报告，还是继续补查？"
REVISED_QUESTION = "收下补充了宿主旋转记录的修订报告吗？"


def receipt(name):
    return json.loads((app.root / name).read_text())


def router():
    text = app.text
    if text in (REQUEST, CLOSE, PARENT, GROUP):
        if text == REQUEST:
            assert "wait for user review" in app.instructions
        goal = GOAL if text == REQUEST else text
        args = {"title": text, "objective": goal}
        if text != PARENT:
            args["category"] = CATEGORY
        if USER_CLOSE and text == REQUEST:
            args["repo_ids"] = ["example"]
        app.save(text + ".json", app.call("tend_dispatch_issue", args))
    elif text.startswith("Tend Attention for"):
        fact = json.loads(text.split("\n", 1)[1])
        app.call("tend_publish_attention", {"attention_id": fact["attention_id"],
                                           "text": fact["request"]["question"]})
    elif text in (EARLY, QUERY, DOCUMENT, MORE):
        app.call("tend_relay_issue_message", {"issue_id": receipt(REQUEST + ".json")["issue_id"]})
    elif text == ACCEPT:
        pending = app.call("tend_read_attentions", {})
        [current] = [a for a in pending if a["request"]["question"] == REVISED_QUESTION]
        app.call("tend_answer_attention", {"attention_id": current["id"], "answer": ACCEPT})
    elif text == FORMAL_QUERY:
        app.call("tend_answer_attention", {"attention_id": receipt("v2.json")["other"], "answer": FORMAL_QUERY})
    else:
        assert text.startswith("Tend Issue report"), text


def review(report, question=QUESTION, **call_args):
    return app.call("tend_request_attention", {"after_report_id": report, "report_review": True,
                                              "question": question}, **call_args)["operation_id"]


def submit(summary, label):
    path = Path(label + ".md")
    path.write_text("# 只读调查\n\n" + summary + "\n")
    file = app.call("tend_submit_artifact", {"path": str(path)})["operation_id"]
    return app.call("tend_report_result", {"summary": summary, "artifact_ids": [file]})["operation_id"]


def receive_steer(expected):
    steer = app.receive()
    while steer["method"] == "thread/turns/list":
        app.reply(steer, {"data": [{"id": app.turn, "status": "inProgress", "itemsView": "full",
                                   "items": []}], "nextCursor": None})
        steer = app.receive()
    assert steer["method"] == "turn/steer", steer
    message = json.loads(steer["params"]["input"][0]["text"])["message"]
    assert message["text"] == expected
    app.reply(steer, {"turnId": app.turn})


def native_final(text):
    app.send(method="item/completed", params={"threadId": app.thread, "turnId": app.turn,
             "item": {"id": "final", "type": "agentMessage", "phase": "final_answer", "text": text}})


def owner(assignment):
    goal = assignment["work"]["objective"]
    records = context([{"text": app.text}])
    inputs = records.get("child_inputs", [])
    if goal == DIRECT_CLOSE:
        if inputs:
            [answer] = inputs
            stored = receipt("direct-close.json")
            assert answer["kind"] == "attention_answered"
            assert answer["attention_id"] == stored["other"] and answer["answer"] == DIRECT_ANSWER
            assert (records.get("recovery") or {}).get("pending_owned_attentions", []) == []
            app.wait("direct-reply-finished")
            native_final(DIRECT_REPLIED)
        else:
            report = app.call("tend_publish_investigation", {"text": V1})["operation_id"]
            explicit = review(report)
            other = app.call("tend_request_attention", {
                "after_report_id": report, "question": QUESTION,
            })["operation_id"]
            app.save("direct-close.json", {"report": report, "review": explicit, "other": other})
        return
    if assignment.get("parent_issue_id"):
        assert "upstream caller" in app.instructions and "tend_publish_investigation" not in app.tools
        assert "after_report_id" not in app.tools["tend_request_attention"]["inputSchema"]["properties"]
        Path("child.md").write_text(V1)
        app.call("tend_submit_artifact", {"path": "child.md"})
        app.call("tend_close_issue", {"summary": V1})
    elif goal == PARENT:
        if not inputs:
            app.call("tend_delegate_work", {"category": CATEGORY, "title": "核查样本", "objective": "交给父 Owner。"})
        else:
            files = [i["artifact"]["id"] for i in inputs if i["kind"] == "artifact_available"]
            if files:
                app.call("tend_report_result", {"summary": V1, "artifact_ids": files})
                app.call("tend_close_issue", {"summary": "已验收子调查。"})
    elif goal == GROUP:
        if inputs and inputs[0]["kind"] == "issue_message":
            assert inputs[0]["message"]["text"] == QUERY
            native_final(SHORT_BODY + "\n\n" + SHORT_ANSWER)
        elif inputs:
            [decision] = inputs
            assert decision["attention_id"] == receipt("group-review.json")["id"] and decision["answer"] == GROUP_QUERY
            app.call("tend_post_issue_message", {"reply_to": decision["input_id"], "text": GROUP_ANSWER})
        else:
            app.wait("group-bound")
            report = app.call("tend_publish_investigation", {"text": SHORT_BODY})["operation_id"]
            app.save("group-review.json", {"id": review(report)})
            receive_steer(DURATION)
            native_final("调查结论：" + SHORT_BODY + "\n\n" + SHORT_ANSWER)
    elif goal == CLOSE:
        submit(V1, "immediate")
        app.call("tend_close_issue", {"summary": V1})
    elif not inputs:
        assert goal == GOAL and "For an investigation, plan or stage requiring review" in app.instructions
        app.call("tend_request_attention", {"report_review": True, "question": QUESTION}, success=False)
        app.call("tend_waitfor", {"event": "timer", "due_at": (datetime.now(timezone.utc) + timedelta(hours=1)).isoformat(),
                                  "reason": "等候后续样本后核对。"})
        app.save("initial-ready.json", {"issue": assignment["issue_id"]})
        app.wait("initial-ended")
    elif inputs[0].get("message", {}).get("text") == EARLY:
        app.call("tend_clear_waits", {})
        app.call("tend_post_issue_message", {"text": EARLY_ANSWER, "reply_to": inputs[0]["message"]["id"]})
        app.wait("publish-now")
        report = app.call("tend_publish_investigation", {"text": V1})["operation_id"]
        assert app.call("tend_publish_investigation", {"text": V1})["operation_id"] == report
        first = review(report)
        assert review(report, "是否接受当前版本？", call_id="rephrased") == first
        assert review(report, "是否接受当前版本？", call_id="rephrased") == first
        app.call("tend_request_attention", {"question": "另一个问题？"}, call_id="rephrased", success=False)
        # An independent decision with the same report and even identical wording keeps its identity.
        other = app.call("tend_request_attention", {"after_report_id": report, "question": QUESTION})["operation_id"]
        assert other != first
        app.save("v1.json", {"report": report, "review": first, "other": other})
        receive_steer(DURATION)
        if USER_CLOSE:
            for note in (
                "已整理两端样本的录制信息，区分已确认与待验证项。",
                "Android 现场记录可打开，iOS 暂没有同口径样本。",
                "对照录屏时间戳，补充报告中的最小验证方法。",
            ):
                app.call("tend_post_issue_message", {"text": note})
        native_final("调查结论：" + V1 + "\n\n" + DURATION_ANSWER)
    elif inputs[0]["kind"] == "attention_answered":
        [decision] = inputs
        if decision["attention_id"] == receipt("v2.json")["other"]:
            assert decision["user_text"] == FORMAL_QUERY
            app.call("tend_post_issue_message", {"reply_to": decision["user_message_id"], "text": FORMAL_ANSWER})
            return
        assert decision["attention_id"] == receipt("v2.json")["review"] and decision["user_text"] == ACCEPT
        app.call("tend_close_issue", {"summary": "用户收下修订报告。"})
    else:
        [message] = [i["message"] for i in inputs if i["kind"] == "issue_message"]
        initial = receipt("v1.json")
        if USER_CLOSE:
            assert message["text"] == QUERY
            assert message["cleared_attentions"] == [{"attention_id": initial["other"], "question": QUESTION}]
            assert (records.get("recovery") or {}).get("pending_owned_attentions", []) == []
            native_final(QUERY_ANSWER)
            return
        [prior] = [p for p in records["recovery"]["pending_owned_attentions"] if p.get("report_review")]
        assert prior["after_report_id"] == initial["report"] and prior["attention_id"] == initial["review"]
        if message["text"] == QUERY:
            assert message["cleared_attentions"] == [{"attention_id": initial["other"], "question": QUESTION}]
            assert records["recovery"]["pending_owned_attentions"] == [prior]
            assert review(prior["after_report_id"]) == prior["attention_id"]
            app.call("tend_post_issue_message", {"reply_to": message["id"], "text": QUERY_ANSWER})
            native_final(V1 + "\n\n" + CONTINUATION)
        elif message["text"] == DOCUMENT:
            assert app.call("tend_publish_investigation", {"text": V1})["operation_id"] == initial["report"]
            link = f"/issues/{assignment['issue_id']}#message-{initial['report']}"
            Path("evidence.md").write_text(f"# 独立材料\n\n{V1}\n\n[原结论]({link})\n")
            file = app.call("tend_submit_artifact", {"path": "evidence.md"})["operation_id"]
            app.call("tend_report_result", {"summary": f"独立材料关联[原结论]({link})。", "artifact_ids": [file]})
        else:
            assert message["text"] == MORE
            Path("evidence-revised.md").write_text(V2)
            file = app.call("tend_submit_artifact", {"path": "evidence-revised.md"})["operation_id"]
            report = app.call("tend_publish_investigation", {"text": V2, "corrects": initial["report"],
                                                              "artifact_ids": [file]})["operation_id"]
            current = review(report, REVISED_QUESTION)
            other = app.call("tend_request_attention", {
                "after_report_id": report, "question": QUESTION})["operation_id"]
            app.call("tend_withdraw_attention", {"attention_id": prior["attention_id"],
                                                 "reason": "修订报告替代初版验收。"})
            app.save("v2.json", {"report": report, "review": current, "other": other})


if __name__ == "__main__":
    app.serve_router = router
    app.serve_worker = owner
    app.main()
