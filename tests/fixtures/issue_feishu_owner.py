"""An Issue Owner that replies once to a batch of ordinary group messages."""
import json
import os
import subprocess
import select
import existing_issue_case
from work_turn_input import assignment as work_assignment, context as work_context, context_text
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


def call(tool, arguments, call_id=None, allow_unavailable=False, expect_error=False):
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
    assert reply["success"] != expect_error, reply
    return json.loads(reply["contentItems"][0]["text"])


def wait_file(name):
    until = time.monotonic() + 230
    while not (root / name).exists():
        assert time.monotonic() < until, name
        time.sleep(0.05)


def read_history(request):
    path = root / f"queue-history-{request['params']['threadId']}.json"
    return {"data": [json.loads(path.read_text())] if path.exists() else [], "nextCursor": None}


def async_message(id, text, *, live=True):
    item = {"id": id, "type": "agentMessage", "phase": "final_answer", "delivery": "async", "text": text}
    if live:
        send(method="item/completed", params={"threadId": thread, "turnId": turn, "item": item})
    return item


def hold_async(name):
    until = time.monotonic() + 60
    while not (root / name).exists():
        assert time.monotonic() < until, name
        if select.select([sys.stdin], [], [], 0.05)[0]:
            request = read()
            assert request["method"] == "thread/turns/list", request
            respond(request, read_history(request))


def native_reply(question):
    def complete(item):
        send(method="item/completed", params={"threadId": thread, "turnId": turn, "item": item})

    progress = {"id": "progress", "type": "agentMessage", "phase": None, "text": "Checking the fixture."}
    answer = {"id": "answer", "type": "agentMessage", "phase": None,
              "text": f"Final for {question}\n\nThe complete fixture answer."}
    async_items = []
    group_question = question == "OWNER-ANSWER group question"
    if group_question and (root / "native-reply-mode").exists():
        item = async_message("native/async:1", "  Live native update.  ")
        complete(item)
        async_items.append(item)
        answer["phase"] = "final_answer"
        hold_async("finish-async-reply")
    complete(progress)
    if group_question:
        answer["text"] = (root / "group-answer.md").read_text()
        call("tend_close_issue", {"summary": "Fixture Issue closed."})
    complete(answer)
    items = [*async_items, progress, answer]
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
    if description in {"RT dedicated follow-up", "RT member"}:
        directions = context_text(items).rsplit("\n", 1)[0]
        external = description == "RT member"
        assert ("External Collaborative Group" in directions) == external
        assert ("<silent/>" in directions) == external
        if not external:
            assert "close again when settled" not in directions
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


def telegram_fixture(assignment, inputs, messages):
    from datetime import datetime, timedelta, timezone

    issue = assignment["issue_id"]
    objective = assignment["work"]["objective"]
    description = messages[-1]["message"]["text"] if messages else objective

    def marker(name):
        return root / f"{issue}-{name}"

    def progress(key, body):
        item = {"id": key, "type": "agentMessage", "phase": "commentary", "text": body}
        send(method="item/completed", params={"threadId": thread, "turnId": turn, "item": item})

    def hold(name):
        end = time.monotonic() + 30
        while not marker(name).exists():
            assert time.monotonic() < end, name
            if not select.select([sys.stdin], [], [], .05)[0]:
                continue
            request = read()
            if request["method"] == "thread/turns/list":
                respond(request, read_history(request))
            else:
                assert request["method"] == "turn/steer", request
                marker("steered").write_text(request["params"]["input"][0]["text"])
                respond(request, {"turnId": turn})

    if description in {"TG live", "TG steer", "TG uncertain", "TG rejected", "TG unavailable", "TG long", "TG report"}:
        progress("first", f"TG FIRST {description}")
        hold("advance")
        progress("middle", f"TG LATEST {description}")
        hold("finish")
        if description == "TG long":
            final = {"id":"long-final", "type":"agentMessage", "phase":"final_answer",
                     "text":"TG LONG FINAL " + "完整 " * 1800}
            send(method="item/completed", params={"threadId":thread,"turnId":turn,"item":final})
            return {"itemsView":"summary","items":[final]}
        if description == "TG report":
            original = Path("telegram-evidence.txt")
            original.write_text("Synthetic Telegram evidence.")
            artifact = call("tend_submit_artifact", {"path": str(original)})["operation_id"]
            hold("publish-report")
            call("tend_report_result", {"summary":"TG FORMAL REPORT " + "evidence " * 1100,
                                        "artifact_ids":[artifact]})
            return {}
        return native_reply(f"TG FINAL {description}")[0]
    if not inputs and objective.startswith(("TG attention", "TG clear")):
        attention = call("tend_request_attention", {"question":"TG QUOTED DECISION"})
        marker("attention").write_text(attention.get("attention_id", attention["operation_id"]))
        return {}
    if objective.startswith("TG clear") and messages:
        for item in messages:
            message = item["message"]
            if message["text"] == "This fixture no longer needs a decision.":
                assert message["cleared_attentions"] == [
                    {"attention_id": marker("attention").read_text(), "question": "TG QUOTED DECISION"}]
            else:
                assert not message.get("cleared_attentions"), message
        return {}
    if objective in {"TG milestones", "TG wait CI", "TG wait CQ"} and not inputs and not marker("waited").exists():
        marker("running").touch()
        hold("wait")
        due = (datetime.now(timezone.utc) + timedelta(hours=1)).isoformat()
        condition = {
            "TG milestones":{"event":"timer","due_at":due,"reason":"One bounded fixture check."},
            "TG wait CI":{"event":"ci","state":"success","url":"https://github.com/example/guide/pull/83",
                          "head_sha":"d" * 40,"check":"fixture"},
            "TG wait CQ":{"event":"cq","state":"terminal","url":"https://code.byted.org/example/guide/merge_requests/82",
                          "run_id":"71"},
        }[objective]
        call("tend_waitfor", condition)
        marker("waited").touch()
        return {}
    if description in {"TG ordered close", "TG ordered silent"}:
        progress("first", f"Progress before {description}")
        hold("request-" + description)
        call("tend_close_issue", {"summary": description})
        hold("stop-" + description)
        if description == "TG ordered silent":
            return {}
        return native_reply("TG ORDERED FINAL")[0]
    if description == "TG close":
        progress("first", "TG PROGRESS BEFORE CLOSE")
        hold("close")
        call("tend_close_issue", {"summary":"TG marked complete"})
        hold("release-close")
        final = {"id":"close-final", "type":"agentMessage", "phase":"final_answer",
                 "text":"TG CLOSE FINAL " + "完整 " * 1800}
        send(method="item/completed", params={"threadId":thread,"turnId":turn,"item":final})
        return {"itemsView":"summary","items":[final]}
    if description == "TG staged owner rebind":
        marker("rebind-ready").touch()
        hold("perform-rebind")
        chat = marker("requested-binding").read_text()
        receipt = call("tend_manage_feishu_group", {"action": "bind", "chat_id": chat})
        marker("bind-operation").write_text(receipt["operation_id"])
        hold("finish")
        return {}
    if description == "TG agent rename":
        call("tend_rename_issue", {"title":"Renamed by Owner"})
        return {}
    if any(item["kind"] == "attention_answered" for item in inputs):
        return native_reply("TG DECISION RECEIVED")[0]
    if objective == "TG dm prompt" and not inputs:
        marker("running").touch()
        hold("finish")
    return native_reply(f"TG FINAL {description}")[0]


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


def read_existing_issue_fixture(target):
    assert "TEND_TOKEN" not in os.environ
    old = subprocess.run([target["cli"], "issue", "read", target["ref"]], text=True, capture_output=True)
    assert old.returncode and "set TEND_TOKEN before calling Tend" in old.stderr, old
    deadline = time.monotonic() + 12
    while not (detail := call("tend_read_issue", {"issue_id":target["ref"]}, allow_unavailable=True)):
        assert time.monotonic() < deadline, "Server did not acknowledge the calling assignment"
        time.sleep(.15)
    assert detail["issue_id"] == target["id"] and detail["title"] == existing_issue_case.SOURCE, detail

    discussion = {"issue_id":target["id"], "section":"discussion", "limit":1}
    page = call("tend_read_issue", discussion)
    seen = page["messages"][:]
    while page["next_before"] is not None:
        assert len(seen) < 30
        page = call("tend_read_issue", {**discussion, "before":page["next_before"]})
        seen.extend(page["messages"])
    assert len(seen) == len({row["id"] for row in seen})
    assert any(row["text"] == existing_issue_case.DISCUSSION for row in seen), seen

    reports = {"issue_id":target["ref"], "section":"reports"}
    latest = call("tend_read_issue", {**reports, "limit":1})
    [head] = latest["reports"]
    assert head["report_id"] == target["versions"][-1] and latest["next_before"] is not None
    assert head["text"] in existing_issue_case.ORIGINALS

    page = call("tend_read_issue", reports)
    assert 1 < len(page["reports"]) < len(target["versions"]) and page["next_before"] is not None
    seen = page["reports"][:]
    while page["next_before"] is not None:
        assert len(seen) < len(target["versions"])
        page = call("tend_read_issue", {**reports, "before":page["next_before"]})
        seen.extend(page["reports"])
    assert seen[0] == head
    version_ids = [row["report_id"] for row in seen]
    assert version_ids == target["versions"][::-1]
    assert {row["text"] for row in seen} == set(existing_issue_case.ORIGINALS)
    for i, row in enumerate(seen):
        assert not row.get("history"), row["report_id"]
        assert row.get("previous_report_id") == (version_ids[i + 1] if i + 1 < len(seen) else None)
        assert row.get("superseded_by_report_id") == (version_ids[i - 1] if i > 0 else None)
    assert any(file["name"] == "evidence.txt" and file["available"]
               for report in seen for file in report["artifacts"])
    assert not call("tend_read_issue", {"issue_id":target["id"],"section":"rename"},
                    allow_unavailable=True)
    assert not call("tend_rename_issue", {"issue_id":target["id"],"title":"Wrong target"},
                    allow_unavailable=True)
    call("tend_rename_issue", {"title":"Reader renamed only itself"})
    (root / "runner-read-evidence.json").write_text(json.dumps({"issue_id":detail["issue_id"],
                                                              "reports":version_ids}))
    wait_file("finish-cross-issue-read")


def read_large_publication(target):
    assert "TEND_TOKEN" not in os.environ
    request = {"issue_id":target["ref"], "section":"reports"}
    deadline = time.monotonic() + 12
    while not (page := call("tend_read_issue", request, allow_unavailable=True)):
        assert time.monotonic() < deadline, "Server did not serve the latest publication"
        time.sleep(.15)
    assert call("tend_read_issue", {**request, "limit":1}) == page
    [latest] = page["reports"]
    assert latest["report_id"] == target["latest"]
    assert latest["text"] == existing_issue_case.LARGE_REPORT
    assert "next_text_part" not in latest and page["next_before"] is not None
    assert 0 < len(latest["artifacts"]) < len(target["artifacts"])

    # The earlier history stays reachable before finishing the latest version.
    older = call("tend_read_issue", {**request, "before":page["next_before"]})
    [previous] = older["reports"]
    assert previous["report_id"] == target["older"] and previous["text"] == existing_issue_case.SMALL_REPORT
    assert older["next_before"] is None

    assert not call("tend_read_issue", {**request, "issue_id":target["reader"],
                                      "report_part":latest["next_artifact_part"]}, allow_unavailable=True)

    def all_refs(report):
        ids = []
        while True:
            assert report["report_id"] == target["latest"]
            assert all(file["available"] for file in report["artifacts"])
            ids.extend(file["id"] for file in report["artifacts"])
            if not (cursor := report.get("next_artifact_part")):
                return ids
            assert len(ids) < len(target["artifacts"])
            continuation = call("tend_read_issue", {**request, "report_part":cursor})
            [report] = continuation["reports"]
            assert "text" not in report

    assert all_refs(latest) == target["artifacts"]
    (root / "runner-read-large-original-checked").touch()
    wait_file("runner-read-legacy-ready")
    legacy = call("tend_read_issue", {**request, "limit":1})
    [relay] = legacy["reports"]
    assert relay["message_id"] == latest["message_id"] and "report_id" not in relay
    assert relay["text"] == existing_issue_case.LARGE_RELAY
    assert relay["artifacts"][0]["id"] == target["artifacts"][1]
    old_cursor = relay["next_artifact_part"]
    (root / "runner-read-legacy-part-captured").touch()
    wait_file("runner-read-backfilled")
    stale = call("tend_read_issue", {**request, "report_part":old_cursor}, expect_error=True)
    assert "source changed" in stale["error"] and stale["restart_before"] > legacy["next_before"]
    fresh = call("tend_read_issue", {**request, "before":stale["restart_before"], "limit":1})
    [head] = fresh["reports"]
    assert head["message_id"] == latest["message_id"] and head["text"] == existing_issue_case.LARGE_REPORT
    assert all_refs(head) == target["artifacts"]
    (root / "runner-read-large-passed").touch()


respond(read(), {})
assert read()["method"] == "initialized"
start = read()
if start["method"] == "model/list":
    respond(start, {"data": [], "nextCursor": None})
    sys.exit(0)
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
    if not any((root / marker).exists() for marker in ("telegram-issue-mode", "only-read-source")):
        assert "tend_manage_feishu_group" in {tool["name"] for tool in start["params"]["dynamicTools"]}
    source_schema = next((tool["inputSchema"]["properties"] for tool in
                          start["params"]["dynamicTools"] if tool["name"] == "tend_read_group_source"), {})
    assert "tend_post_issue_message" not in {tool["name"] for tool in start["params"]["dynamicTools"]}
respond(start, {"thread": {"id": thread, "status": {"type": "idle"}}})
request = read()
if request["method"] == "thread/turns/list":
    respond(request, read_history(request))
    request = read()
assert request["method"] == "turn/start", request
turn = str(uuid.uuid4())
respond(request, {"turn": {"id": turn, "status": "inProgress", "items": []}})
items = request["params"]["input"]
assignment = work_assignment(items, thread)
inputs = work_context(items)["child_inputs"] if len(items) > 1 else []
messages = [i for i in inputs if i["kind"] == "issue_message"]
if (root / "native-reply-mode").exists():
    assert sys.argv[2:] == [
        "-c", "features.goals=false", "-c", "features.default_mode_request_user_input=false",
        "-c", "tools.experimental_request_user_input.enabled=false",
        "-c", "features.send_message_to_user_async=true",
    ], sys.argv


def verify_open_reads(gateway):
    read = lambda **args: call("tend_read_group_source", args)
    fail = lambda **args: call("tend_read_group_source", args, expect_error=True)
    history = {"source": "history", "chat_id": "oc_source"}
    until = time.monotonic() + 20
    while not (page := call("tend_read_group_source", {**history, "page_size": 1}, allow_unavailable=True)):
        assert time.monotonic() < until, "Server never accepted the unbound source read"
        time.sleep(0.25)
    assert page["identity"] == "user" and page["has_more"] and page["next_page_token"] == "fixture-1", page
    assert page["items"][0]["message_id"] == "om_source_reply" and "next_before" not in page, page
    # The provider token was not issued on the Issue's bound group.
    page = read(**history, page_token="fixture-1", page_size=1)
    assert page["items"][0]["text"] == "Deployment card", page
    page = read(**history, sort_type="asc", start_time="1700000038", end_time=1700000041)
    assert [item["message_id"] for item in page["items"]] == ["om_source_bulk", "om_source_root", "om_source_reply"], page
    assert page["items"][0]["truncated"] and page["items"][0]["text"].startswith("雪")
    assert "fragment" not in page and len(json.dumps(page).encode()) < 64 * 1024

    page = read(source="history", thread_id="omt_not_in_group")
    assert page["identity"] == "user"
    assert [item["chat_id"] for item in page["items"]] == ["oc_source", "oc_source"]
    sparse = read(source="history", thread_id="omt_sparse", chat_id="oc_source")
    assert sparse["identity"] == "user"
    assert [(item["message_id"], item["chat_id"]) for item in sparse["items"]] == [
        ("om_sparse_chat", "oc_source"), ("om_sparse_missing", None), ("om_sparse_null", None)]
    assert read(source="history", thread_id="omt_empty", chat_id="oc_source")["items"] == []
    assert fail(source="history", thread_id="omt_sparse", chat_id="oc_other")["code"] == "feishu_provider_error"
    exact = read(source="messages", message_ids=["om_source_reply", "om_external", "om_missing"])
    assert exact["identity"] == "user" and exact["missing_message_ids"] == ["om_missing"]
    assert [item["message_id"] for item in exact["items"]] == ["om_source_reply", "om_external"]
    item = exact["items"][0]
    assert item["text"] == "needle source reply" and item["msg_type"] == "text"
    assert item["sender"]["sender_name"] == "Fixture Source" and item["create_time"] == "1700000040000"
    assert item["thread_id"] == "omt_not_in_group" and item["root_id"] == item["parent_id"] == "om_source_root"
    assert json.loads(item["body"]["content"])["text"] == item["text"]
    exact = read(source="messages", chat_id="oc_source", message_ids=["om_source_reply", "om_external"])
    assert [item["message_id"] for item in exact["items"]] == ["om_source_reply"]
    assert exact["missing_message_ids"] == ["om_external"]
    empty = read(source="messages", message_ids=["om_missing"])
    assert empty["identity"] == "user" and not empty["items"] and empty["missing_message_ids"] == ["om_missing"]

    search = {"source": "search", "query": "needle", "page_size": 21}
    page = read(**search)
    ids = [item["message_id"] for item in page["items"]]
    assert page["identity"] == "user" and page["has_more"] and page["next_page_token"] == "fixture-21", page
    assert ids == ["om_external", "om_source_reply", "om_source_root", *[f"om_source_{i}" for i in range(20, 2, -1)]], ids
    assert page["items"][2]["text"] == "Deployment card" and not page["missing_message_ids"]
    last = read(**search, page_token=page["next_page_token"])
    assert not last["has_more"] and last["next_page_token"] is None
    assert [item["message_id"] for item in last["items"]] == ["om_source_2", "om_source_1", "om_source_0"]
    scoped = read(source="search", query="needle", chat_id="oc_source", page_size=1)
    assert scoped["has_more"] and scoped["items"][0]["message_id"] == "om_source_reply"
    merged = read(source="search", chat_ids=["oc_external"], chat_id="oc_source",
                  start_time="2023-11-14T22:14:00+00:00", end_time=1700000051)
    assert [item["message_id"] for item in merged["items"]] == ["om_external", "om_source_reply"]
    time_only = read(source="search", end_time=1700000001)
    assert [item["message_id"] for item in time_only["items"]] == ["om_source_0"]

    for args in [{"source": "messages", "message_ids": ["oc_bad"]},
                 {"source": "history", "page_size": 51}, {"source": "search", "query": " "}]:
        assert fail(**args)["code"] == "invalid_request"
    if not gateway:
        assert fail(source="history") == {
            "code": "missing_target",
            "error": "Specify chat_id (oc_*) or thread_id (omt_*) when this Issue has no active bound Feishu group.",
        }
    else:
        fallback = read(source="history", chat_id="oc_group", thread_id="omt_denied")
        assert fallback["identity"] == "user" and fallback["items"][0]["message_id"] == "om_bound_fallback"
    denied = fail(source="history", chat_id="oc_source_denied")
    assert denied["code"] == "feishu_permission_denied" and "fixture-provider-secret" not in str(denied)
    denied = fail(source="history", chat_id="oc_scope_missing")
    assert denied["code"] == "feishu_permission_denied" and "230027" in denied["error"]
    assert "fixture-provider-secret" not in str(denied)
    provider = fail(source="history", chat_id="oc_source_failure")
    assert provider["code"] == "feishu_provider_error" and "230999" in provider["error"]
    assert "fixture-provider-secret" not in str(provider)
    token = fail(source="history", chat_id="oc_source_token")
    assert token["code"] == "feishu_user_auth_unavailable"

    expired = root / "source-user-expired"
    expired.touch()
    try:
        assert fail(**history) == token
        assert fail(source="search", query="needle") == token
        assert "tend_request_attention" in token["error"] and "reconnecting" not in token["error"]
        if gateway:
            bound = read(source="history", page_token="older")
            assert bound["identity"] == "bot" and bound["items"][0]["message_id"] == "om_prejoin"
            unbound = read(source="history", chat_id="oc_bot_visible", start_time=1700000029, end_time=1700000031)
            assert unbound["identity"] == "bot" and unbound["items"][0]["message_id"] == "om_bot"
            assert fail(source="messages", message_ids=["om_source_deleted"]) == token
            assert fail(source="messages", chat_id="oc_source", message_ids=["om_bot"]) == token
            exact = read(source="messages", chat_id="oc_bot_visible", message_ids=["om_bot", "om_source_deleted"])
            assert exact["identity"] == "bot" and exact["items"][0]["message_id"] == "om_bot"
            assert exact["missing_message_ids"] == ["om_source_deleted"]
    finally:
        expired.unlink()
    (root / "open-feishu-reads-passed").touch()


if (root / "only-read-source").exists() and assignment["work"]["objective"] == "Read a Feishu suggestion source":
    verify_open_reads(gateway=False)

direct_group = (root / "verify-group-source").exists() and (
    not (root / "long-group-attention").exists()
    or "Read group history and mount the fixture repository" in assignment["work"]["objective"]
)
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
        prior_args = {"source":"history","thread_id":"omt_prior"}
        if "message_ids" in source_schema:
            prior_args["chat_id"] = "oc_group"
        prior = call("tend_read_group_source", prior_args)
        assert prior["items"][0]["parent_id"] == "om_root"
    if (root / "open-feishu-reads").exists() and "message_ids" in source_schema:
        external = call("tend_read_group_source", {"source":"history","page_token":"external-token"})
        assert external["identity"] == "bot" and external["items"][0]["message_id"] == "om_prejoin"
        verify_open_reads(gateway=True)
        wait_file("legacy-feishu-read-checked")
    (root / "group-source-arguments.json").write_text(json.dumps(list(source_schema)))
    mounted = Path(call("tend_mount_repo", {"repo_id": "example"})["path"])
    assert (mounted / "README.md").read_text() == "Fixture quickstart repository.\n"
    (root / "owner-read-original").touch()
terminal = {}
native_items = []
interrupt = None
if assignment["work"]["objective"] == existing_issue_case.SOURCE:
    if not messages:
        evidence = Path("evidence.txt")
        evidence.write_text("Original evidence, retained by the source Issue.\n")
        artifact = call("tend_submit_artifact", {"path":str(evidence)})["operation_id"]
        for i, original in enumerate(existing_issue_case.ORIGINALS):
            call("tend_report_result", {"summary":original, "artifact_ids":[artifact] if i == 0 else []})
    else:
        terminal, native_items = native_reply("Source discussion recorded")
elif assignment["work"]["objective"] == existing_issue_case.READER:
    assert start["method"] == "thread/start"
    assert "tend_read_issue" in {tool["name"] for tool in start["params"]["dynamicTools"]}
    target = json.loads((root / "runner-read-target.json").read_text())
    assert assignment["issue_id"] != target["id"]
    read_existing_issue_fixture(target)
elif assignment["work"]["objective"] == existing_issue_case.ATTACHMENT_SOURCE:
    files = []
    for i in range(existing_issue_case.ATTACHMENT_COUNT):
        evidence = Path(f"evidence-{i:04d}-" + "x" * 90 + ".txt")
        evidence.write_text("Isolated evidence file.\n")
        files.append(call("tend_submit_artifact", {"path":str(evidence)})["operation_id"])
        if i == 0:
            call("tend_report_result", {"summary":existing_issue_case.SMALL_REPORT, "artifact_ids":files})
    call("tend_report_result", {"summary":existing_issue_case.LARGE_REPORT, "artifact_ids":files})
elif assignment["work"]["objective"] == existing_issue_case.ATTACHMENT_READER:
    target = json.loads((root / "runner-read-large-target.json").read_text())
    read_large_publication({**target, "reader":assignment["issue_id"]})
elif (root / "telegram-issue-mode").exists() or (
    (root / "long-group-attention").exists() and assignment["work"]["objective"] == "TG attention live connection"
):
    terminal = telegram_fixture(assignment, inputs, messages)
    native_items = terminal.get("items", [])
elif (root / "realtime-group-mode").exists():
    terminal = realtime_fixture(assignment, messages)
    native_items = terminal.get("items", [])
elif (root / "native-reply-mode").exists() and assignment["work"]["objective"] == "Async parent fixture":
    if not inputs:
        call("tend_delegate_work", {"title": "Async child fixture", "objective": "Async child fixture",
                                    "category": "implementation"})
    else:
        [child_update] = messages
        assert child_update["message"]["text"] == "Child native update.", inputs
        (root / "async-parent-received.json").write_text(json.dumps(child_update))
elif (root / "native-reply-mode").exists() and assignment["work"]["objective"] == "Async child fixture":
    assert assignment["parent_issue_id"]
    native_items = [async_message("native/async:1", "Child native update.")]
    hold_async("finish-async-child")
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
        call("tend_post_issue_message", {"text": summary})
        wait_file("finish-report-turn")
    native_items = [{"id": "final", "type": "agentMessage", "phase": "final_answer",
                     "text": "I replied to the fixture question."}]
elif (inputs and (root / "collaborative-replies").exists()) or (messages and (root / "review-members.json").exists()):
    with (root / "review-inputs.jsonl").open("a") as output:
        output.write(json.dumps(inputs) + "\n")
    def final(text):
        return [{"id": "final", "type": "agentMessage", "phase": "final_answer", "text": text}]
    texts = [item["message"]["text"].strip() for item in messages]
    if any(item["kind"] == "timer_due" for item in inputs):
        assert "<silent/>" in context_text(items).rsplit("\n", 1)[0]
        native_items = final("The requested follow-up is complete.")
    elif any("activate review" in text for text in texts):
        assert "<silent/>" in context_text(items).rsplit("\n", 1)[0]
        for _ in range(6):
            page = call("tend_read_group_source", {"source": "history"}, allow_unavailable=True)
            if page is not None:
                break
            time.sleep(0.2)
        assert page is not None
        (root / "review-source.json").write_text(json.dumps(page))
        native_items = final("Review discussion activated.")
    elif texts == ["Start an authorized follow-up"]:
        assert messages[0]["message"]["owner_source"]["origin"] == "feishu_owner"
        call("tend_waitfor", {"event": "timer", "due_at": (root / "review-deadline").read_text(),
                             "reason": "One collaborative continuation."})
        native_items = final("  <silent/>  ")
    elif texts == ["Internal question"]:
        assert "<silent/>" not in context_text(items).rsplit("\n", 1)[0]
        call("tend_request_attention", {"question": "Private owner decision?"})
        native_items = final("Private answer.")
    elif texts and all(text in {"+1", "Please edit the MR"} for text in texts):
        assert all(item["message"]["owner_source"]["origin"] == "feishu_participant" for item in messages)
        assert all("Never modify code, branches, MRs" in item["summary"] for item in messages)
        native_items = final("  <silent/>  ")
    elif texts == ["review A"]:
        call("tend_report_result", {"summary": "review report A"})
    elif texts:
        native_items = final("Combined discussion answer: " + " / ".join(texts))
elif messages:
    with (root / "owner-inputs.jsonl").open("a") as output:
        output.write(json.dumps({"issue": assignment["issue_id"], "inputs": messages}) + "\n")
    if (root / "native-reply-mode").exists():
        [message] = messages
        if message["message"]["text"] == "Async failed turn fixture":
            native_items = [async_message("native/async:1", "Update before failure.")]
            hold_async("fail-async-reply")
            native_items.append(async_message("native/async:2", "Snapshot-only update.", live=False))
            terminal = {"status": "failed", "error": {"message": "Fixture turn failed"}}
        elif message["message"]["text"] == "Async interrupt fixture":
            native_items = [async_message("ready", "Ready for Stop.")]
            interrupt = read()
            while interrupt["method"] == "thread/turns/list":
                respond(interrupt, read_history(interrupt))
                interrupt = read()
            assert interrupt["method"] == "turn/interrupt", interrupt
            assert interrupt["params"] == {"threadId": thread, "turnId": turn}, interrupt
            native_items.extend([
                async_message("interrupt-live", "Live update during interrupt."),
                async_message("interrupt-snapshot", "Snapshot-only interrupt update.", live=False),
            ])
            terminal = {"status": "interrupted"}
        else:
            terminal, native_items = native_reply(message["message"]["text"])
    else:
        native_items = [{"id": "final", "type": "agentMessage", "phase": "final_answer", "text": "OWNER-ANSWER"}]
else:
    (root / "owner-ready").touch()
finished = {"id": turn, "status": "completed",
            "items": [{"type": "userMessage", "clientId": request["params"]["clientUserMessageId"]}, *native_items]}
finished.update({key: value for key, value in terminal.items() if key not in {"items", "itemsView"}})
(root / f"queue-history-{thread}.json").write_text(json.dumps(finished))
send(method="turn/completed", params={"threadId": thread, "turn": {**finished, **terminal}})
if interrupt is not None:
    respond(interrupt, {})
