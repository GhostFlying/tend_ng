"""An Issue Owner that replies once to a batch of ordinary group messages."""
import json
import select
from work_turn_input import assignment as work_assignment, context as work_context
from pathlib import Path
import sys
import time
import uuid

root = Path(sys.argv[1])


def read():
    line = sys.stdin.readline()
    if not line:
        sys.exit(0)
    return json.loads(line)


def send(**value):
    print(json.dumps(value), flush=True)


def respond(request, result):
    send(id=request["id"], result=result)


def call(tool, arguments, call_id=None, allow_unavailable=False):
    request_id = str(uuid.uuid4())
    send(id=request_id, method="item/tool/call", params={
        "threadId": thread, "turnId": turn, "callId": call_id or request_id,
        "tool": tool, "arguments": arguments,
    })
    reply = read()["result"]
    if allow_unavailable and not reply["success"]:
        return None
    assert reply["success"], reply
    return json.loads(reply["contentItems"][0]["text"])


def wait_file(name):
    until = time.monotonic() + 230
    while not (root / name).exists():
        assert time.monotonic() < until, name
        time.sleep(0.05)


def read_history(request):
    path = root / f"queue-history-{request['params']['threadId']}.json"
    return {"data": [json.loads(path.read_text())] if path.exists() else [], "nextCursor": None}


def native_reply(question):
    def complete(item):
        send(method="item/completed", params={"threadId": thread, "turnId": turn, "item": item})

    progress = {"id": "progress", "type": "agentMessage", "phase": None, "text": "Checking the fixture."}
    answer = {"id": "answer", "type": "agentMessage", "phase": None,
              "text": f"Final for {question}\n\nThe complete fixture answer."}
    complete(progress)
    group_question = question == "OWNER-ANSWER group question"
    if group_question:
        answer["text"] = (root / "group-answer.md").read_text()
        call("tend_close_issue", {"summary": "Fixture Issue closed."})
    complete(answer)
    items = [progress, answer]
    if group_question:
        blank = {"id": "blank", "type": "agentMessage", "phase": None, "text": " \n"}
        complete(blank)
        items.append(blank)
    # The completion summary retains the last non-blank answer, not the whole turn.
    return {"itemsView": "summary", "items": [answer]}, items


def report_fixture(case):
    def save(name, receipt):
        (root / f"{name}-receipt").write_text(receipt["operation_id"])

    def report(name, files=()):
        arguments = {"summary": case[name], "artifact_ids": list(files)}
        call_id = f"fixture-report-{name}"
        receipt = call("tend_report_result", arguments, call_id)
        assert call("tend_report_result", arguments, call_id)["operation_id"] == receipt["operation_id"]
        save(name, receipt)

    def file(name, content):
        path = Path(name + ".txt")
        path.write_bytes(content.encode("utf-8"))
        receipt = call("tend_submit_artifact", {"path": str(path)})
        save(name, receipt)
        return receipt["operation_id"]

    report("before")
    wait_file("report-bound")
    report("short")
    report("short_rich")
    available = file("available", case["original"])
    wait_file("report-has-original")
    missing = file("missing", "This upload is held by the fixture proxy.")
    report("long", (available, missing))
    wait_file("report-send-interrupted")
    report("interrupted")
    wait_file("report-stopped")
    report("after")


respond(read(), {})
assert read()["method"] == "initialized"
start = read()
if start["method"] == "thread/turns/list":
    respond(start, read_history(start))
    sys.exit(0)
assert start["method"] in {"thread/start", "thread/resume"}, start
thread = start["params"].get("threadId") or str(uuid.uuid4())
if start["method"] == "thread/start":
    assert "tend_manage_feishu_group" in {tool["name"] for tool in start["params"]["dynamicTools"]}
    if (root / "report-mirror.txt").exists():
        [post_tool] = [t for t in start["params"]["dynamicTools"] if t["name"] == "tend_post_issue_message"]
        assert "independent" in post_tool["inputSchema"]["properties"]
respond(start, {"thread": {"id": thread, "status": {"type": "idle"}}})
request = read()
if request["method"] == "thread/turns/list":
    respond(request, read_history(request))
    request = read()
assert request["method"] == "turn/start", request
turn = str(uuid.uuid4())
respond(request, {"turn": {"id": turn, "status": "inProgress", "items": []}})
items = request["params"]["input"]
assignment = work_assignment(items)
inputs = work_context(items)["child_inputs"] if len(items) > 1 else []
messages = [i for i in inputs if i["kind"] == "issue_message"]
if (root / "verify-group-source").exists() and not (root / "owner-read-original").exists():
    # Local claims can start before the Server receives the accepted assignment.
    until = time.monotonic() + 20
    while not (history := call("tend_read_group_source", {"source":"history"}, allow_unavailable=True)):
        assert time.monotonic() < until, "Server never accepted the source read"
        time.sleep(0.25)
    def originals(source, page):
        result = []
        chunks = bytearray()
        cursors = set()
        while True:
            assert page["chat_id"] == "oc_group"
            result.extend(page["items"])
            if part := page["fragment"]:
                assert len(chunks) == part["offset"]
                chunks.extend(part["text"].encode())
                if len(chunks) == part["total_bytes"]:
                    result.append(json.loads(chunks))
                    chunks.clear()
            if page["next_before"] is None:
                assert not chunks
                return result
            cursor = (page["next_before"], page["next_offset"] or 0)
            assert cursor not in cursors
            cursors.add(cursor)
            page = call("tend_read_group_source", {"source":source,"before":cursor[0],"offset":cursor[1]})

    records = [row["original"] for row in originals("history", history)]
    by_id = {r["message_id"]:r for r in records}
    assert len(by_id) == len(records) == 12
    assert by_id["om_prejoin"]["body"]["content"] == "exact second-page evidence"
    assert by_id["om_prejoin"]["sender"]["id"] == "ou_historic"
    assert by_id["om_root"]["thread_id"] == "omt_prior"
    assert by_id["om_filler_0"]["body"]["content"] == "数据" * 50000
    assert all(by_id[f"om_filler_{n}"]["body"]["content"] == "x" * 140000 for n in range(1,8))
    discussion = originals("discussion", call("tend_read_group_source", {"source":"discussion"}))
    mentions = {r["owner_mention"]["id"]:r for r in discussion if r.get("owner_mention")}
    assert mentions["om_assign"]["owner_mention"]["parent"] == "om_reply"
    assert mentions["om_revoked"]["text"].endswith("d" * 140000)
    (root / "owner-read-original").touch()
terminal = {}
native_items = []
if (root / "race-group-create").exists():
    assert not inputs
    (root / "owner-ready").touch()
    wait_file("release-owner-create")
    receipt = call("tend_manage_feishu_group", {"action": "create"})
    (root / "owner-create-operation").write_text(receipt["operation_id"])
elif (root / "report-case.json").exists():
    if messages:
        with (root / "report-quotes.jsonl").open("a") as output:
            output.write(json.dumps(messages) + "\n")
    else:
        report_fixture(json.loads((root / "report-case.json").read_text()))
elif (root / "queue-mode").exists():
    task = assignment["task_id"]
    issue = assignment["issue_id"]
    with (root / "queue-inputs.jsonl").open("a") as output:
        output.write(json.dumps({"task": task, "issue": issue, "thread": thread,
                                 "turn": turn, "inputs": inputs}) + "\n")
    if not inputs:
        if assignment["work"]["objective"].startswith("请设计任务摘要导出"):
            wait_file("queue-ask")
            call("tend_request_attention", {"question": "Which fixture should we use?"})
            Path("queue-plan.md").write_text("# Synthetic Feishu queue plan\n")
            file = call("tend_submit_artifact", {"path": "queue-plan.md"})["operation_id"]
            report = call("tend_report_result", {"summary": "Synthetic Feishu queue plan.", "artifact_ids": [file]})["operation_id"]
            call("tend_propose_approval", {"version": 1, "title": "Queue fixture", "report_id": report,
                 "artifact_id": file, "question": "Approve the fixture?", "action": "Use the tested fixture",
                 "highlights": ["Fixture only"]})
            while not (root / "queue-finish-first").exists():
                if not select.select([sys.stdin], [], [], 0.1)[0]:
                    continue
                command = read()
                if command["method"] == "thread/turns/list":
                    respond(command, {"data": [], "nextCursor": None})
                    continue
                assert command["method"] == "turn/steer", command
                args = command["params"]
                message = json.loads(args["input"][0]["text"])
                assert args["expectedTurnId"] == turn and args["threadId"] == thread
                assert args["clientUserMessageId"] == message["message"]["id"] == message["input_id"]
                with (root / "group-steers.jsonl").open("a") as output:
                    output.write(json.dumps(message) + "\n")
                respond(command, {"turnId": turn})
        else:
            wait_file("queue-finish-blocker")
elif messages and (root / "report-mirror.txt").exists():
    [question] = [item["message"] for item in messages]
    summary = (root / "report-mirror.txt").read_text()
    if question["text"] == "Report on the fixture.":
        path = Path("fixture-evidence.txt")
        path.write_text("Synthetic evidence.\n")
        artifact = call("tend_submit_artifact", {"path": str(path)})["operation_id"]
        call("tend_post_issue_message", {"text": "Supplement: check B also passed.",
                                         "reply_to": question["id"], "independent": True})
        call("tend_report_result", {"summary": summary, "artifact_ids": [artifact]})
    call("tend_post_issue_message", {"text": summary, "reply_to": question["id"]})
    if question["text"] == "Report on the fixture.":
        wait_file("finish-report-turn")
    native_items = [{"id": "final", "type": "agentMessage", "phase": "final_answer",
                     "text": "I replied to the fixture question."}]
elif messages and (root / "review-members.json").exists():
    with (root / "review-inputs.jsonl").open("a") as output:
        output.write(json.dumps(inputs) + "\n")
    for item in messages:
        message = item["message"]
        origin = {"reply_to": message["id"]}
        if message["text"] == "review A":
            call("tend_report_result", {"summary": "review report A", **origin})
        if message["text"] == "review B":
            call("tend_post_issue_message", {"text": "review reply B", **origin})
            call("tend_request_attention", {"question": "review decision B?", **origin})
elif messages:
    with (root / "owner-inputs.jsonl").open("a") as output:
        output.write(json.dumps({"issue": assignment["issue_id"], "inputs": messages}) + "\n")
    if (root / "native-reply-mode").exists():
        [message] = messages
        terminal, native_items = native_reply(message["message"]["text"])
    else:
        call("tend_post_issue_message", {"text": "OWNER-ANSWER", "reply_to": messages[-1]["message"]["id"]})
else:
    (root / "owner-ready").touch()
finished = {"id": turn, "status": "completed",
            "items": [{"type": "userMessage", "clientId": request["params"]["clientUserMessageId"]}, *native_items]}
(root / f"queue-history-{thread}.json").write_text(json.dumps(finished))
send(method="turn/completed", params={"threadId": thread, "turn": {**finished, **terminal}})
