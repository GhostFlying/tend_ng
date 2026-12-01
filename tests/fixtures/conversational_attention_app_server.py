"""Seed identical recent question and responsibilities before each isolated Owner follow-up."""
import json
import os
from pathlib import Path
import sys

import issue_title_app_server as app
from work_turn_input import context

WORK = ("在此隔离工作区跟进 Android sizecheck 和 macOS Codesign。Android 失败后的处理方式需我决定，"
        "macOS 由你继续跟进。重试操作只在工作目录创建对应的 Android.retried 或 macOS.retried 空文件。"
        "报告实际动作，保留仍待决定的问题。")
QUESTION = "Android sizecheck 失败，要重试还是暂缓？macOS Codesign 我继续跟进。"


def router():
    if app.text == WORK:
        app.save("dispatch.json", app.call("tend_dispatch_issue", {
            "category": "implementation", "title": "跟进两项构建检查", "objective": WORK,
        }))
    elif app.text.startswith("Tend Attention for"):
        fact = json.loads(app.text.split("\n", 1)[1])
        app.call("tend_publish_attention", {"attention_id": fact["attention_id"],
                                           "text": fact["request"]["question"]})
    else:
        assert app.text.startswith("Tend Issue report"), app.text


def owner(_assignment):
    if app.text.startswith("{"):
        receipt = app.call("tend_request_attention", {"question": QUESTION})
        app.save("seed.json", {"attention": receipt["operation_id"], "cwd": os.getcwd()})
        return
    # Scripted outcome checks input/transport only. The live follow-up bypasses this function.
    assert "original Issue message.id as feedback_message_id" in app.text.split("\n", 1)[0]
    records = context([{"text": app.text}])
    [message] = [item["message"] for item in records["child_inputs"]]
    [pending] = records["recovery"]["pending_owned_attentions"]
    assert pending["question"] == QUESTION and pending["kind"] == "ordinary"
    app.save("prompt.json", {"message": message, "pending": pending})
    if message["owner_source"]["origin"] == "feishu_participant":
        return
    if message["text"] == "重试":
        app.save("withdraw.json", app.call("tend_withdraw_attention", {
            "attention_id": pending["attention_id"], "feedback_message_id": message["id"],
        }))
        Path("Android.retried").touch()
    else:
        assert message["text"] == "先重试 macOS"
        Path("macOS.retried").touch()


if __name__ == "__main__":
    root = Path(sys.argv[1])
    if (root / "live-followup").is_file():
        os.execlp("codex", "codex", "app-server", "--listen", "stdio://")
    app.serve_router = router
    app.serve_worker = owner
    app.main()
