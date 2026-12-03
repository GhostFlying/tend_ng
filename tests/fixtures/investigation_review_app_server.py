"""Deterministic investigation turns for the isolated report-review lifecycle."""

import json
from pathlib import Path

import issue_title_app_server as app
from work_turn_input import context

REQUEST = "请只读调查旋转后的两个现象，交报告为止。"
CLOSE = "只读调查并交报告，交完就关，不用等我。"
PARENT = "请汇总子调查材料，汇总后就关。"
GOAL = REQUEST + "交付报告后保持开放，等待用户评阅。"
V1 = "样本记录了尺寸更新延迟，白帧原因仍未确定。"
V2 = "补查了宿主旋转记录。白帧出现时间已定位，触发原因仍未确定。"
QUERY = "报告里能确定白帧的原因吗？"
MORE = "再核对宿主旋转的记录，更新报告。"
ACCEPT = "这版收下，调查可以结了。"
QUESTION = "收下这版调查报告，还是继续补查？"
REVISED_QUESTION = "收下补充了宿主旋转记录的修订报告吗？"


def receipt(name):
    return json.loads((app.root / name).read_text())


def router():
    text = app.text
    if text in (REQUEST, CLOSE, PARENT):
        if text == REQUEST:
            assert "waiting for user review into the persistent objective" in app.instructions
        goal = GOAL if text == REQUEST else text
        args = {"title": text, "objective": goal}
        if text != PARENT:
            args["category"] = "investigation"
        app.save(text + ".json", app.call("tend_dispatch_issue", args))
    elif text.startswith("Tend Attention for"):
        fact = json.loads(text.split("\n", 1)[1])
        app.call("tend_publish_attention", {"attention_id": fact["attention_id"],
                                           "text": fact["request"]["question"]})
    elif text == MORE:
        app.call("tend_relay_issue_message", {"issue_id": receipt(REQUEST + ".json")["issue_id"]})
    elif text == ACCEPT:
        pending = app.call("tend_read_attentions", {})
        [current] = [a for a in pending if a["request"]["question"] == REVISED_QUESTION]
        app.call("tend_answer_attention", {"attention_id": current["id"], "answer": ACCEPT})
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


def owner(assignment):
    goal = assignment["work"]["objective"]
    records = context([{"text": app.text}])
    inputs = records.get("child_inputs", [])
    if assignment.get("parent_issue_id"):
        assert "child investigation" in app.instructions
        assert "after_report_id" not in app.tools["tend_request_attention"]["inputSchema"]["properties"]
        Path("child.md").write_text(V1)
        app.call("tend_submit_artifact", {"path": "child.md"})
        app.call("tend_close_issue", {"summary": V1})
    elif goal == PARENT:
        if not inputs:
            app.call("tend_delegate_work", {"category": "investigation", "title": "核查样本", "objective": "交给父 Owner。"})
        else:
            files = [i["artifact"]["id"] for i in inputs if i["kind"] == "artifact_available"]
            if files:
                app.call("tend_report_result", {"summary": V1, "artifact_ids": files})
                app.call("tend_close_issue", {"summary": "已验收子调查。"})
    elif goal == CLOSE:
        submit(V1, "immediate")
        app.call("tend_close_issue", {"summary": V1})
    elif not inputs:
        assert goal == GOAL and "default to waiting for user review" in app.instructions
        app.call("tend_request_attention", {"report_review": True, "question": QUESTION}, success=False)
        report = submit(V1, "v1")
        first = review(report)
        assert review(report, "是否接受当前版本？", call_id="rephrased") == first
        assert review(report, "是否接受当前版本？", call_id="rephrased") == first
        app.call("tend_request_attention", {"question": "另一个问题？"}, call_id="rephrased", success=False)
        # An independent decision with the same report and even identical wording keeps its identity.
        other = app.call("tend_request_attention", {"after_report_id": report, "question": QUESTION})["operation_id"]
        assert other != first
        app.save("v1.json", {"report": report, "review": first, "other": other})
    elif inputs[0]["kind"] == "attention_answered":
        [decision] = inputs
        if decision["attention_id"] == receipt("v1.json")["other"]:
            assert decision["answer"] == "保留独立记录。"
            return
        assert decision["attention_id"] == receipt("v2.json")["review"] and decision["user_text"] == ACCEPT
        app.call("tend_close_issue", {"summary": "用户收下修订报告。"})
    else:
        [message] = [i["message"] for i in inputs if i["kind"] == "issue_message"]
        initial = receipt("v1.json")
        [prior] = [p for p in records["recovery"]["pending_owned_attentions"] if p.get("report_review")]
        assert prior["after_report_id"] == initial["report"] and prior["attention_id"] == initial["review"]
        if message["text"] == QUERY:
            assert review(prior["after_report_id"]) == prior["attention_id"]
            app.call("tend_post_issue_message", {"reply_to": message["id"], "text": V1})
        else:
            assert message["text"] == MORE
            report = submit(V2, "v2")
            current = review(report, REVISED_QUESTION)
            app.call("tend_withdraw_attention", {"attention_id": prior["attention_id"],
                                                 "reason": "修订报告替代初版验收。"})
            app.save("v2.json", {"report": report, "review": current})


if __name__ == "__main__":
    app.serve_router = router
    app.serve_worker = owner
    app.main()
