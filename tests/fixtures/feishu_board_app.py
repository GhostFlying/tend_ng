"""Isolated JSON-RPC fixture for the named Feishu assessor."""
import json
import os
from pathlib import Path
import sys
import time
import uuid

root = Path(os.environ["HOME"])
home = Path(os.environ["CODEX_HOME"])
assert home == root / ".codex-ark"
assert not os.environ.get("TEND_TOKEN")
assert sys.argv[1:4] == ["app-server", "--listen", "stdio://"]
flags = dict(a.split("=", 1) for a in sys.argv[4:] if "=" in a)
assert flags["agents.enabled"] == "false" and flags["mcp_servers"] == "{}"
assert flags["default_permissions"] == '"tend-router-routing"'
assert flags["permissions.tend-router-routing.network.enabled"] == "false"


def result(request, body):
    print(json.dumps({"id": request["id"], "result": body}), flush=True)


def rpc_error(request, code, message):
    print(json.dumps({"id": request["id"], "error": {"code": code, "message": message}}), flush=True)


def path_for(thread):
    return home / "sessions" / f"rollout-2026-01-01T00-00-00-{thread}.jsonl"


def events():
    return [json.loads(line) for line in rollout.read_text().splitlines()]


def retain(kind, body):
    with rollout.open("a") as file:
        file.write(json.dumps({"type": kind, "payload": body}, ensure_ascii=False) + "\n")


def thread_result(request):
    result(request, {"thread": {"id": thread, "ephemeral": False, "path": str(rollout),
                               "status": {"type": "idle"}},
                     "model": "fixture-confirmed-model", "approvalPolicy": "never", "runtimeWorkspaceRoots": [],
                     "activePermissionProfile": {"id": "tend-router-routing"},
                     "sandbox": {"type": "readOnly", "networkAccess": False}})


def experiment_assessment(messages, read):
    question, = messages["messages"]
    assert question["source"]["author_id"] == "ou_questioner"
    assert question["text"] == "@{ou_fixture_owner} 这个实验有问题吧？"
    assert [m["id"] for m in question["source"]["mentions"]] == ["ou_fixture_owner"]
    parent_id = question["source"]["reply_to"]
    card, = read("feishu_read_messages", {"ids": [parent_id]})["messages"]
    assert card["id"] == "om_card" and card["source"]["author_id"] == "cli_alarm"
    assert card["source"]["links_unread"] and not card["source"]["non_text"]
    assert [m["id"] for m in card["source"]["mentions"]] == ["ou_experiment_lead"]
    binding, = card["source"]["mention_bindings"]
    assert binding["id"] == "ou_experiment_lead"
    assert card["text"][binding["start"]:binding["end"]] == "@{ou_experiment_lead}"
    for expected in ("实验指标报警", "样例实验 A (https://example.invalid/experiments/a)",
                     "指标下降 3%，负责人：@{ou_experiment_lead}", "按钮：查看图表",
                     "图片内容未读取", "统计窗口为一天", "未支持的卡片元素"):
        assert expected in card["text"]
    assert card["text"].count("https://") == 1 and "hidden-fixture" not in card["text"]
    history = {m["id"]: m for m in read("feishu_history", {})["messages"]}
    found, = read("feishu_search", {"query": "样例实验 A"})["messages"]
    assert history[parent_id] == found == card
    assert history[question["id"]] == question
    assert history["om_card_post"]["text"] == "通知\n参考 说明 (https://example.invalid/note)@{ou_recorder}"
    assert history["om_card_unknown"]["source"]["non_text"]
    assert "hidden-fixture" not in history["om_card_unknown"]["text"]
    unread = history["om_unread_card"]
    assert unread["source"]["non_text"] and unread["text"] == "（来源未提供可解析的卡片内容）"
    return {"changes": [{"id": "experiment-check", "expected_revision": 0, "state": "mine",
                 "title": "核查样例实验 A", "background": "收到实验指标报警", "progress": "有人询问指标下降原因",
                 "todos": [{"id": "reply", "text": "核查指标并答复提问", "assignee": "me", "status": "open"}],
                 "evidence_ids": [question["id"], parent_id]}]}


def responsibility_assessment(owner, messages, read, instructions):
    # Scripted model responses. Check the real thread receives the responsibility
    # guidance, and follow the provider's reply metadata to read the evidence.
    for clause in ("省略主语时沿前后轮判断", "不新增个人待办，也不制造 uncertain",
                   "owner_next_step 写明本人届时做什么", "引用体现本人责任的原话所在消息",
                   "即使本人已被明确指派或已承诺，也先跟踪为等待",
                   "有任何开放的 me 待办，事项仍为 mine"):
        assert clause in instructions
    reply, = messages["messages"]
    parent, = read("feishu_read_messages", {"ids": [reply["source"]["reply_to"]]})["messages"]
    peer = "ou_peer"
    for message, author, target in ((reply, peer, owner), (parent, owner, peer)):
        source = message["source"]
        assert source["author_id"] == author
        assert [person["id"] for person in source["mentions"]] == [target]
        binding, = source["mention_bindings"]
        assert binding["id"] == target
        assert message["text"][binding["start"]:binding["end"]] == f"@{{{target}}}"
    case = reply["id"].removeprefix("om_responsibility_")
    assert parent["id"] == f"om_request_{case}"
    assert not parent["source"].get("reply_to")
    if case == "takeover":
        return {"changes": []}

    todo = {"id": "check-summary", "status": "open"}
    if case == "verify":
        state = "waiting"
        todo.update(text="等同事发校对后的样例清单", assignee="other", owner_next_step="核对编号后确认定稿")
    else:
        assert case in {"assignment", "commitment"}
        state = "mine"
        todo.update(text="核对样例清单", assignee="me",
                    assignment_source=reply["id"] if case == "assignment" else parent["id"])
    return {"changes": [{"id": "sample-list", "expected_revision": 0, "state": state,
                         "title": "校对样例清单", "background": "协作核对样例清单",
                         "progress": todo["text"], "todos": [todo],
                         "evidence_ids": [reply["id"], parent["id"]]}]}


for line in sys.stdin:
    request = json.loads(line)
    params = request.get("params", {})
    match request["method"]:
        case "initialize":
            result(request, {"codexHome": str(home)})
        case "initialized":
            pass
        case "model/list":
            result(request, {"data": [], "nextCursor": None})
        case "config/read":
            result(request, {"config": {"approval_policy": "never", "web_search": "disabled",
                                       "agents": {"enabled": False}, "mcp_servers": {}, "features": {
                                           k.split(".", 1)[1]: False for k, v in flags.items()
                                           if k.startswith("features.") and v == "false"
                                       }}})
        case "thread/start":
            assert params["ephemeral"] is False and params["historyMode"] == "legacy"
            instructions = params["developerInstructions"]
            assert {t["name"] for t in params["dynamicTools"]} == {
                "feishu_read_messages", "feishu_history", "feishu_search", "feishu_board_item", "feishu_board_items"}
            thread = str(uuid.uuid4())
            rollout = path_for(thread)
            rollout.parent.mkdir(exist_ok=True)
            retain("session_meta", {"id": thread})
            thread_result(request)
        case "thread/resume":
            thread = params["threadId"]
            rollout = path_for(thread)
            if (root / "resume-disconnect").exists():
                sys.exit(0)
            if rollout.exists() and rollout.stat().st_size == 0:
                rpc_error(request, -32603, "failed to read thread: thread-store internal error: "
                          f"failed to read session metadata {rollout}: rollout at {rollout} is empty")
                continue
            if not rollout.exists():
                print(json.dumps({"id": request["id"], "error": {
                    "code": -32600, "message": f"no rollout found for thread id {thread}"}}), flush=True)
                continue
            thread_result(request)
        case "thread/turns/list":
            result(request, {"data": [e["payload"] for e in reversed(events()) if e["type"] == "fixture_turn"],
                             "nextCursor": None})
        case "turn/start":
            context = json.loads(params["input"][0]["text"])
            assert "anchor" not in context and "before" not in context and "after" not in context
            assert context["owner"]["id"] == "ou_fixture_owner"
            trigger_ids = context["trigger_ids"]
            assert trigger_ids
            if (marker := root / "reject-first-turn").exists():
                marker.unlink()
                rollout.write_bytes(b"")
                rpc_error(request, -32602, "synthetic private input")
                continue
            turn = str(uuid.uuid4())
            user = {"id": turn + "-user", "type": "userMessage", "clientId": params["clientUserMessageId"],
                    "content": params["input"]}
            retain("fixture_input", context)
            retain("fixture_turn", {"id": turn, "status": "completed", "items": [user]})
            result(request, {"turn": {"id": turn, "status": "inProgress", "items": []}})

            if "om_slow" in trigger_ids:
                (root/"slow-pid").write_text(str(os.getpid()))
                time.sleep(60)
                raise AssertionError("muted assessment was left running")
            def read(name, arguments):
                call = str(uuid.uuid4())
                print(json.dumps({"id": call, "method": "item/tool/call", "params": {
                    "threadId": thread, "turnId": turn, "callId": call, "tool": name, "arguments": arguments
                }}), flush=True)
                reply = json.loads(sys.stdin.readline())
                assert reply["id"] == call and reply["result"]["success"], reply
                body = json.loads(reply["result"]["contentItems"][0]["text"])
                retain("fixture_tool", [name, arguments, body])
                return body

            messages = read("feishu_read_messages", {"ids": trigger_ids})
            assert not messages["unavailable_ids"]
            existing = context["open_items"]
            revisions = {i["id"]: i["revision"] for i in existing}
            state, status, who, text = "mine", "open", "me", "提供包名"
            cited = list(trigger_ids)
            if "om_reply" in trigger_ids:
                state, status = "waiting", "done"
            if "om_reopen" in trigger_ids or "om_ask" in trigger_ids:
                history = read("feishu_history", {"order": "asc"})
                assert any(m["id"] == "om_history" for m in history["messages"])
                cited.append("om_history")
                if "om_reopen" in trigger_ids:
                    all_items = read("feishu_board_items", {})
                    assert [i["id"] for i in all_items["items"]] == ["quota"]
                    old_item = read("feishu_board_item", {"id": "quota"})
                    thread_page = read("feishu_history", {"thread": "omt_quota"})
                    assert any(m["id"] == "om_thread_old" for m in thread_page["messages"])
                    cited.append("om_thread_old")
                    assert old_item["todos"][0]["status"] == "done"
                    revisions["quota"] = old_item["revision"]
            todos = [{"id": "package", "text": text, "assignee": who, "status": status}]
            if state == "waiting" or "om_ask" in trigger_ids:
                todos.append({"id": "approval", "text": "等额度生效", "assignee": "other", "status": "open","owner_next_step":"验收设备额度"})
            if "om_reopen" in trigger_ids or "om_observed" in trigger_ids:
                todos[0]["status"]="done"
                todos.append({"id":"delivery","text":"等同事发来验收包","assignee":"other","status":"open","owner_next_step":"验证包签名"})
                todos.append({"id": "approval", "text": "验收设备额度", "assignee": "me", "status": "open"})
            if "om_after_large" in trigger_ids:
                earlier = read("feishu_read_messages",{"ids":["om_large_complete"]})
                assert earlier["messages"][0]["id"]=="om_large_complete"
                cited.append("om_large_complete")
                revisions["quota"]=read("feishu_board_item",{"id":"quota"})["revision"]
                todos = [{"id":key,"text":label,"assignee":"me" if key=="package" else "other","status":"done"}
                         for key,label in [("package","提供包名"),("delivery","等同事发来验收包"),("approval","申请扩容")]]
                todos.append({"id":"new-request","text":"确认新版本","assignee":"me","status":"open","assignment_source":"om_after_large"})
            if "om_final_at" in trigger_ids:
                previous=read("feishu_board_item",{"id":"quota"})
                revisions["quota"]=previous["revision"]
                verified=read("feishu_read_messages",{"ids":["om_verified"]})
                assert verified["messages"][0]["id"]=="om_verified"
                cited.append("om_verified")
                state="done"
                todos=[{**{k:t[k] for k in ("id","text","assignee")},"status":"done"} for t in previous["todos"]]
            response = {"changes": [{"id": "quota", "expected_revision": revisions.get("quota", 0),
                                     "title": "测试应用扩容", "background": "核对测试容量", "progress": "等待申请" if state == "waiting" else "待确认",
                                     "state": state, "todos": todos, "evidence_ids": cited}]}
            if trigger_ids == ["om_legacy_owner_reply"]:
                assert context["trigger_causes"] == ["ordinary"]
                assert len(existing) == 1 and messages["messages"][0]["source"]["author_id"] == context["owner"]["id"]
                response = {"changes": []}
            elif context["chat_id"] == "oc_dm_request" and context["trigger_causes"] == ["source_changed"]:
                assert trigger_ids == ["om_dm_request"]
                [source] = messages["messages"]
                assert source["source"]["withdrawn"]
                current = read("feishu_board_item", {"id": "dm-check"})
                assert current["revision"] == 1 and current["state"] == "mine"
                response = {"changes": [{"id": "dm-check", "expected_revision": 1, "state": "done",
                                         "title": "核对清单编号", "background": "对方发来样例",
                                         "progress": "委托原文已撤回",
                                         "todos": [{"id": "check", "text": "核对编号", "status": "withdrawn",
                                                    "assignee": "me", "assignment_source": trigger_ids[0]}],
                                         "evidence_ids": trigger_ids}]}
            elif all(i.startswith("om_dm_") for i in trigger_ids):
                assert context["trigger_causes"] == ["peer_dm"] * len(trigger_ids)
                assert not existing
                assert all(m["source"]["author_id"] == "ou_peer" and not m["source"].get("mentions")
                           for m in messages["messages"])
                if "om_dm_request" in trigger_ids:
                    assert messages["messages"][0]["text"] == "这份样例清单，请你核对编号。"
                    response = {"changes": [{"id": "dm-check", "expected_revision": 0, "state": "mine",
                                             "title": "核对清单编号", "background": "对方发来样例",
                                             "progress": "未核对", "todos": [{"id": "check", "text": "核对编号",
                                                 "status": "open", "assignee": "me", "assignment_source": trigger_ids[0]}],
                                             "evidence_ids": trigger_ids}]}
                else:
                    assert all("无需你处理" in m["text"] for m in messages["messages"])
                    response = {"changes": []}
            elif "om_card_question" in trigger_ids:
                response = experiment_assessment(messages, read)
            elif any(i.startswith("om_responsibility_") for i in trigger_ids):
                assert not existing
                response = responsibility_assessment(context["owner"]["id"], messages, read, instructions)
            for _ in range(2):
                print(json.dumps({"method": "rawResponse/completed", "params": {
                    "threadId": thread, "turnId": turn, "responseId": "fixture-feishu-response",
                    "usage": {"totalTokens": 1220, "inputTokens": 1000, "outputTokens": 220}}}), flush=True)
            item = {"type": "agentMessage", "id": turn + "-answer", "phase": "final_answer",
                    "text": json.dumps(response, ensure_ascii=False)}
            print(json.dumps({"method": "item/completed", "params": {
                "threadId": thread, "turnId": turn, "item": item}}), flush=True)
            print(json.dumps({"method": "turn/completed", "params": {
                "threadId": thread, "turn": {"id": turn, "status": "completed", "items": [user, item]}}}), flush=True)
        case _:
            raise AssertionError(request)
