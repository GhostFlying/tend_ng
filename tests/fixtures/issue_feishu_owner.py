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
    response = read()
    while response.get("method") == "thread/turns/list":
        respond(response, read_history(response))
        response = read()
    assert response.get("id") == request_id and "result" in response, response
    reply = response["result"]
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


def realtime_fixture(assignment, messages):
    issue = assignment["issue_id"]
    objective = assignment["work"]["objective"]
    description = messages[-1]["message"]["text"] if messages else objective
    if not description.startswith("RT "):
        return {}
    if description == "RT router":
        assert assignment["work"]["repo_ids"] == ["example"]
    elif description in {"RT single", "RT dm prompt"}:
        assert assignment["work"]["repo_ids"] == []
    if description not in {"RT single", "RT silent", "RT report", "RT deleted", "RT blocking history"}:
        return native_reply(f"RT FINAL {description}")[0]

    def progress(id, text):
        item = {"id":id, "type":"agentMessage", "phase":"commentary", "text":text}
        send(method="item/completed", params={"threadId":thread,"turnId":turn,"item":item})

    def until(name):
        until = time.monotonic() + 60
        while not (root / f"{issue}-{name}").exists():
            assert time.monotonic() < until, (name,description)
            if not select.select([sys.stdin], [], [], 0.05)[0]:
                continue
            command = read()
            if command["method"] == "thread/turns/list":
                respond(command, read_history(command))
                continue
            assert command["method"] == "turn/steer", command
            assert command["params"]["expectedTurnId"] == turn
            (root / f"{issue}-steered").write_text(command["params"]["input"][0]["text"])
            respond(command, {"turnId":turn})

    progress("progress-first", f"RT FIRST {description}")
    until("advance")
    progress("progress-second", f"RT MIDDLE {description}")
    progress("progress-last", f"RT LATEST {description}")
    until("finish")
    if description == "RT report":
        call("tend_report_result", {"summary": "\n\n".join(
            f"RT report paragraph {i} " + "evidence " * 155 for i in range(27))})
        if (root / "hold-after-live-report").exists():
            (root / f"{issue}-reported").touch()
            until("stop-after-report")
    if description in {"RT silent", "RT report"}:
        return {}
    return native_reply(f"RT FINAL {description}")[0]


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
source_schema = {}
if start["method"] == "thread/start":
    if (root / "reject-group-start").exists():
        send(id=start["id"], error={"code": -32000, "message": "Fixture group thread rejected"})
        sys.exit(0)
    assert "tend_manage_feishu_group" in {tool["name"] for tool in start["params"]["dynamicTools"]}
    source_schema = next((tool["inputSchema"]["properties"] for tool in
                          start["params"]["dynamicTools"] if tool["name"] == "tend_read_group_source"), {})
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
direct_group = (root / "verify-group-source").exists()
if direct_group and not (root / "owner-read-original").exists():
    until = time.monotonic() + 20
    while not (page := call("tend_read_group_source", {"source":"history"}, allow_unavailable=True)):
        assert time.monotonic() < until, "Server never accepted the source read"
        time.sleep(0.25)
    chunks = bytearray()
    if page.get("fragment"):
        while True:
            part = page["fragment"]
            assert len(chunks) == part["offset"]
            chunks.extend(part["text"].encode())
            if len(chunks) == part["total_bytes"]:
                resume = page["next_before"]
                page = json.loads(chunks)
                assert resume == page["next_before"]
                break
            page = call("tend_read_group_source", {"source":"history","before":page["next_before"],
                                                   "offset":page["next_offset"]})
    else:
        raise AssertionError("large page must be byte-bounded")
    by_id = {r["message_id"]:r for r in page["items"]}
    assert by_id["om_filler_0"]["body"]["content"] == "数据" * 50000
    assert by_id["om_root"]["thread_id"] == "omt_prior"
    # This is the complete predecessor tool argument set. The second page
    # must be available even when no provider token can be sent by the Runner.
    numeric = call("tend_read_group_source", {"source":"history","before":page["next_before"]})
    assert numeric["items"][0]["body"]["content"] == "exact second-page evidence"
    if "page_token" in source_schema:
        older = call("tend_read_group_source", {"source":"history","page_token":page["next_page_token"]})
        assert older == numeric
        prior = call("tend_read_group_source", {"source":"history","thread_id":"omt_prior"})
        assert prior["items"][0]["parent_id"] == "om_root"
        assert not call("tend_read_group_source", {"source":"history","thread_id":"omt_not_in_group"},
                        allow_unavailable=True)
    (root / "group-source-arguments.json").write_text(json.dumps(list(source_schema)))
    mounted = Path(call("tend_mount_repo", {"repo_id": "example"})["path"])
    assert (mounted / "README.md").read_text() == "Fixture quickstart repository.\n"
    (root / "owner-read-original").touch()
terminal = {}
native_items = []
if (root / "realtime-group-mode").exists():
    terminal = realtime_fixture(assignment, messages)
    native_items = terminal.get("items", [])
elif direct_group:
    terminal, native_items = native_reply("OWNER-NEXT-ANSWER" if messages else "OWNER-FIRST-ANSWER")
elif (root / "race-group-create").exists():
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
