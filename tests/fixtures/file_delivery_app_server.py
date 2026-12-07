"""Fixed Router and Owner turns for original file delivery, without native generation."""

import base64
import json
from work_turn_input import assignment as work_assignment
from pathlib import Path
import struct
import sys
import time
import uuid
import zlib

DESIGN = "chat 里的 png 不能只提供下载，至少需要缩略图预览吧，先出个设计图我看看"
NATIVE_DESIGN = "请用原生生图做一张设计稿给我评审，先不要实施。"
NATIVE_PENDING = "当前没有同时满足调查类别和原生生图要求的 Agent，设计稿尚未交付。"
FILE = "请发我一份能下载的 checklist.txt，交付后结案。"
ALBUM = "Deliver the fixture album and its report."
DISCUSSION = "只在聊天里说说 PNG 缩略图有哪些取舍，不用出稿。"
DESIGN_TITLE = "交付 PNG 缩略图概念稿供评审"
FILE_TITLE = "交付 checklist.txt 原件"
ALBUM_TITLE = "Deliver a Telegram album fixture"
ALBUM_REPORT = "\n\n".join(
    f"**Album report section {i}.** " + "Evidence stays with the original. " * 98
    for i in range(3)
)
DESIGN_GOAL = DESIGN + "只交付 PNG 原稿，发布阶段报告后在原 Issue 等待用户评审，不实施预览。"
STAGE_REPORT = "PNG 概念稿已提交，请查看附件原稿。未实施预览。"
FILE_REPORT = "清单原件已提交。"
REPEAT_REPORT = "同一清单的补充说明。"
QUESTION = "确认这版概念稿，还是需要修改？"
DIRECT_ANSWER = "缩略图能减少下载次数，但还要处理加载失败和横竖比例。"
PNG = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAIAAAB7QOjdAAAAD0lEQVR4nGMwSDlxqUIZAAnEAspgzJTkAAAAAElFTkSuQmCC"


def tagged_png(comment):
    png = base64.b64decode(PNG)
    chunk = b"tEXtComment\0" + comment
    return png[:-12] + struct.pack(">I", len(chunk) - 4) + chunk + struct.pack(">I", zlib.crc32(chunk)) + png[-12:]


def fixture_png():
    # Keep the file larger than the HTTP parser's small-body buffer so the
    # proxy can pause the incoming stream after the Server opens its partial.
    return tagged_png(b"Tend file fixture. " * 512)


def album_originals():
    return [(f"report-{i}.png", tagged_png(f"report-{i}".encode())) for i in range(3)] + [
        ("report.txt", b"Original report notes.\n"),
    ]


def serve():
    worker = sys.argv[2:3] == ["owner"]
    root = Path(sys.argv[1]) if worker else Path(sys.argv[1]).parent
    flags = sys.argv[3:] if worker else sys.argv[2:]
    runner_flags = [
        "-c", "features.goals=false",
        "-c", "features.default_mode_request_user_input=false",
        "-c", "tools.experimental_request_user_input.enabled=false",
        "-c", "features.send_message_to_user_async=true",
    ]

    def receive():
        return json.loads(sys.stdin.readline())

    def send(**value):
        print(json.dumps(value), flush=True)

    def tool(name, *, success=True, **arguments):
        assert name in tools, name
        call = str(uuid.uuid4())
        send(id=call, method="item/tool/call", params={
            "threadId": thread, "turnId": turn, "callId": call,
            "tool": name, "arguments": arguments,
        })
        response = receive()
        assert response["id"] == call and response["result"]["success"] is success, response
        return json.loads(response["result"]["contentItems"][0]["text"])

    tools = {}
    for line in sys.stdin:
        request = json.loads(line)
        # The standalone worker catalog probe has no execution-only overrides.
        catalog_probe = worker and not flags and request["method"] in {"initialize", "initialized", "model/list"}
        if not catalog_probe:
            assert flags == (runner_flags if worker else ["-c", "features.image_generation=false"]), flags
        params = request.get("params", {})
        match request["method"]:
            case "initialize":
                send(id=request["id"], result={})
            case "initialized":
                pass
            case "model/list":
                send(id=request["id"], result={"data": [], "nextCursor": None})
            case "config/read":
                send(id=request["id"], result={"config": {"model": "fixture-model", "model_provider": "fixture", "model_reasoning_effort": "low"}})
            case "thread/start":
                instructions = params["developerInstructions"]
                rules = (("tend_submit_artifact", "tend_report_result", "after_report_id") if worker else (
                    "production of deliverable files", "image_gen", "available originals", "wait for user review",
                ))
                assert all(rule in instructions for rule in rules), instructions
                tools = {entry["name"] for entry in params["dynamicTools"]}
                thread = str(uuid.uuid4())
                send(id=request["id"], result={"thread": {"id": thread}})
            case "thread/resume":
                send(id=request["id"], error={"code": -32600,
                     "message": f"no rollout found for thread id {params['threadId']}"})
            case "turn/start":
                turn = str(uuid.uuid4())
                send(id=request["id"], result={"turn": {"id": turn, "status": "inProgress", "items": []}})
                text = params["input"][-1]["text"]
                answer = "TEND_NO_UPDATE"
                if worker:
                    assignment = work_assignment(params["input"], thread)
                    assert "parent_issue_id" not in assignment, assignment
                    stage = assignment["work"]["title"] == DESIGN_TITLE
                    album = assignment["work"]["title"] == ALBUM_TITLE
                    assert assignment["work"]["objective"] == (DESIGN_GOAL if stage else ALBUM if album else FILE)
                    owner = assignment["placement"]["agent"]
                    assert owner["id"] == ("investigator" if stage else "writer"), owner
                    if stage:
                        summary, originals = STAGE_REPORT, [("concept.png", fixture_png())]
                    elif album:
                        summary, originals = ALBUM_REPORT, album_originals()
                    else:
                        summary, originals = FILE_REPORT, [("checklist.txt", b"one\ntwo\n")]
                    file_ids = []
                    for name, content in originals:
                        path = Path(name)
                        path.write_bytes(content)
                        file_ids.append(tool("tend_submit_artifact", path=name)["operation_id"])
                        path.write_bytes(b"edited after immutable submission")
                    if album:
                        file_ids.insert(2, file_ids[0])  # Preserve first occurrence rather than sorting.
                    report = tool("tend_report_result", summary=summary, artifact_ids=file_ids)
                    if stage:
                        tool("tend_request_attention", question=QUESTION, after_report_id=report["operation_id"],
                             options=["确认这版", "需要修改"])
                    else:
                        if not album:
                            tool("tend_report_result", summary=REPEAT_REPORT, artifact_ids=file_ids)
                        tool("tend_close_issue", summary=summary)
                    answer = summary
                elif text == DESIGN:
                    rejected = tool("tend_dispatch_issue", title=DESIGN_TITLE, objective=DESIGN_GOAL,
                                    category="investigation", required_capabilities=["rendering"], success=False)
                    assert rejected["code"] == "unknown_capability"
                    tool("tend_dispatch_issue", title=DESIGN_TITLE, objective=DESIGN_GOAL,
                         category="investigation")
                    deadline = time.monotonic() + 20
                    while not (root / "release-dispatch").exists():
                        assert time.monotonic() < deadline, "test did not release the dispatch"
                        time.sleep(0.02)
                elif text == NATIVE_DESIGN:
                    receipt = tool("tend_dispatch_issue", title="原生生图设计稿待评审", objective=NATIVE_DESIGN,
                                   category="investigation", required_capabilities=["image_gen"], success=False)
                    assert receipt["code"] == "no_matching_configuration", receipt
                    answer = NATIVE_PENDING
                elif text == FILE:
                    tool("tend_dispatch_issue", title=FILE_TITLE, objective=FILE, category="implementation-economy")
                elif text == ALBUM:
                    tool("tend_dispatch_issue", title=ALBUM_TITLE, objective=ALBUM, category="implementation-economy")
                elif text == DISCUSSION:
                    answer = DIRECT_ANSWER
                elif text.startswith("Tend Issue report for the user's original topic.\n"):
                    report = json.loads(text.split("\n", 1)[1])
                    if report["original_request"] == DESIGN:
                        assert report["summary"] == STAGE_REPORT
                        assert [f["name"] for f in report["artifacts"]] == ["concept.png"]
                        answer = STAGE_REPORT
                    elif report["original_request"] == ALBUM:
                        assert report["summary"] == ALBUM_REPORT
                        assert [f["name"] for f in report["artifacts"]] == [
                            name for name, _ in album_originals()
                        ], report["artifacts"]
                        answer = ALBUM_REPORT
                    else:
                        # A suppressed answer must not swallow a new original.
                        assert report["original_request"] == FILE
                        expected = ["checklist.txt"] if report["summary"] == FILE_REPORT else []
                        assert [f["name"] for f in report["artifacts"]] == expected, report
                elif text.startswith("Tend Attention for the user's original topic.\n"):
                    attention = json.loads(text.split("\n", 1)[1])
                    assert attention["original_request"] == DESIGN and attention["request"]["question"] == QUESTION
                    tool("tend_publish_attention", attention_id=attention["attention_id"], text=QUESTION)
                else:
                    raise AssertionError(text)
                send(method="turn/completed", params={"threadId": thread, "turn": {
                    "id": turn, "status": "completed", "items": [{
                        "type": "agentMessage", "phase": "final_answer", "id": turn, "text": answer,
                    }],
                }})
            case _:
                raise AssertionError(request)


if __name__ == "__main__":
    serve()
