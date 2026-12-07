"""Replay group inbox discovery, task continuity and fresh-session reads through the public CLI."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
import selectors
import signal
from pathlib import Path
import subprocess
import sys
import tempfile
import time

from chat import server, wait_for
from fixture_sql import sql
from feishu_board_scan import run as scan_replay
from issue_chat import TESTS, WEB, free_port
from web_session import call as http


def board_fixture(root, screenshots=None):
    group = "oc_capacity"
    owner = "ou_fixture_owner"
    address = free_port()
    db = root / "server.sqlite"
    env = {**os.environ, "CODEX_HOME": str(root / "router-home"), "TEND_TOKEN": "fixture-inbox",
           "TEND_URL": f"http://{address}", "PATH": f"{root}:{os.environ['PATH']}"}
    for folder in ("router-home", "assessor-home", "assessor-cwd"):
        (root / folder).mkdir()
    for command, fixture in (("lark-cli", "feishu_board_cli.py"), ("codex-ark", "feishu_board_app.py")):
        path = root / command
        path.write_text(f"#!{sys.executable}\n" + (TESTS / "fixtures" / fixture).read_text())
        path.chmod(0o700)
    config = root / "inbox.json"
    config.write_text(json.dumps({"owner_open_id": owner, "profile": "fixture-user",
                                 "agent": {"id": "FeishuFixture", "home": "./assessor-home",
                                           "cwd": "./assessor-cwd", "timeout_seconds": 15}}))
    options = dict(listen=address, feishu_config=config, web_dir=WEB / "dist" if screenshots else None)
    return group, db, env, options


def verify_peer_dm_discovery(binary, cli, root):
    _, db, env, options = board_fixture(root)
    owner = "ou_fixture_owner"
    with server(binary, root, env):
        sql(db, "UPDATE feishu_board_epoch SET cutover=unixepoch()-86400")
        sql(db, "INSERT INTO feishu_chat_rules(owner,chat_id,ignored_at_ms,version) VALUES(?,?,?,1)",
            owner, "oc_dm_ignored", int(time.time() * 1000))
        # A group-name rule must not require a DM to have a group name.
        sql(db, "INSERT INTO feishu_name_rules(owner,kind,pattern) VALUES(?,'literal','同事')", owner)

    def publish(state):
        (root / "feishu-scenario.json").write_text(json.dumps(state, ensure_ascii=False))

    def use(*words):
        return json.loads(subprocess.check_output([cli, "feishu-suggestions", *words], env=env, timeout=6))

    # Start with no P2P authorization. The existing global @ checkpoint can
    # finish, and the new independent floor is durable even without a success.
    publish({"dm_permission_denied": True})
    initialized_at = int(time.time())
    with server(binary, root, env, **options):
        scan = wait_for(lambda: use("list")["scan"],
                        lambda s: s["phase"] == "idle" and s.get("peer_dm", {}).get("gap") == "permission_denied")
        floor = scan["peer_dm"]["start_at"]
        assert initialized_at <= floor <= int(time.time())
        assert scan["peer_dm"]["checkpoint_at"] is None and scan["checkpoint_at"] is not None
        assert not sql(db, "SELECT 1 FROM feishu_boards")

    gap = "SELECT token,gap FROM feishu_board_scan_pages WHERE scope='peer_dm'"
    rewind_retry = "UPDATE feishu_board_scan_pages SET retry_at=0 WHERE scope='peer_dm'"
    inputs = "SELECT message_id,cause FROM feishu_board_inputs ORDER BY message_id"
    inbox = "无需你处理，仅同步样例状态。"

    def row(suffix, chat, at=floor, **extra):
        return {"id": f"om_dm_{suffix}", "chat": f"oc_dm_{chat}", "at": at, "text": inbox, **extra}

    state = {
        "missing_dm": "om_dm_request",
        "dm_page_boundary": 2,
        "peer_dm": {f"oc_dm_{suffix}": ["user", "ou_peer"]
                    for suffix in ("no_action", "request", "owner", "late", "ignored")},
        "rows": [
            row("old", "no_action", floor - 1),
            row("no_action", "no_action"),
            row("request", "request", text="这份样例清单，请你核对编号。"),
            row("owner", "owner", sender=owner),
            row("bot_owner", "bot", sender=owner),
            row("bot_app", "bot", sender="cli_fixture", sender_type="app"),
            row("group", "group"),
            row("ignored", "ignored"),
            row("withdrawn", "no_action", deleted=True),
            row("future", "no_action", floor + 3600),
        ],
    }
    state["peer_dm"].update({"oc_dm_bot": ["app", "cli_fixture"], "oc_dm_group": ["", ""]})
    publish(state)
    sql(db, rewind_retry)
    with server(binary, root, env, **options):
        wait_for(lambda: sql(db, gap), lambda v: v == [("dm-next", "incomplete_search")])
        assert sql(db, inputs) == [("om_dm_no_action", "peer_dm")]
        assert use("list")["scan"]["peer_dm"]["checkpoint_at"] is None
        [(fixed_through,)] = sql(db, "SELECT through_at FROM feishu_board_scan_pages WHERE scope='peer_dm'")

    del state["missing_dm"]
    publish(state)
    sql(db, rewind_retry)
    expected = [("om_dm_no_action", "peer_dm"), ("om_dm_request", "peer_dm")]
    with server(binary, root, env, **options):
        peer_scan = wait_for(lambda: use("list")["scan"]["peer_dm"],
                             lambda s: s["checkpoint_at"] is not None and s["gap"] is None)
        assert peer_scan["start_at"] == floor
        assert sql(db, inputs) == expected
        windows = [json.loads(line) for line in (root / "dm-search-windows.jsonl").read_text().splitlines()]
        assert windows[:3] == [[floor, fixed_through + 1, token] for token in (None, "dm-next", "dm-next")]
        assert not sql(db, "SELECT 1 FROM feishu_personal_todos")
        sql(db, "UPDATE feishu_board_inputs SET due_at=0")
        wait_for(lambda: sql(db, "SELECT state FROM feishu_board_runs ORDER BY rowid"),
                 lambda v: v == [("done",), ("done",)], timeout=30)
        assert use("read", "oc_dm_no_action")["items"] == []
        assert [b["chat_id"] for b in use("list")["boards"]] == ["oc_dm_request"]
        todo, = use("item", "oc_dm_request", "dm-check")["todos"]
        assert todo["tracking"] == "mine" and todo["assignment_source"] == "om_dm_request"

    # A late index hit at the old boundary is recovered by the overlap. Seen
    # messages remain deduplicated even when the source now has a different version.
    state["rows"][1]["edited_at"] = floor + 1
    state["rows"][1]["text"] = "仍无需你处理。"
    state["rows"].append(row("late", "late"))
    publish(state)
    with server(binary, root, env, **options):
        wait_for(lambda: sql(db, "SELECT message_id FROM feishu_board_inputs WHERE state='queued'"),
                 lambda v: v == [("om_dm_late",)])
        wait_for(lambda: sql(db, gap), lambda v: not v)
        sql(db, "UPDATE feishu_board_inputs SET due_at=0")
        wait_for(lambda: sql(db, "SELECT state FROM feishu_board_runs ORDER BY rowid"),
                 lambda v: v == [("done",)] * 3, timeout=30)
        assert sql(db, inputs) == [("om_dm_late", "peer_dm"), *expected]
    # The message disappears from search. A missing exact response retains the
    # old responsibility and records a gap, not an inferred withdrawal.
    state["unindexed_dm"] = ["om_dm_request"]
    state["missing_dm"] = "om_dm_request"
    publish(state)
    with server(binary, root, env, **options):
        gaps = "SELECT message_id,gap FROM feishu_board_evidence_gaps WHERE chat_id='oc_dm_request'"
        wait_for(lambda: sql(db, gaps), lambda v: v == [("om_dm_request", "incomplete_search")])
        assert use("item", "oc_dm_request", "dm-check")["revision"] == 1
        assert sql(db, inputs) == [("om_dm_late", "peer_dm"), *expected]

    # The exact read now gives a withdrawal without a separate edit timestamp.
    # The same open item is revised from that observed proof, not a new arrival.
    del state["missing_dm"]
    state["rows"][2]["deleted"] = True
    publish(state)
    with server(binary, root, env, **options):
        changes = "SELECT message_id,cause FROM feishu_board_inputs WHERE state='queued'"
        wait_for(lambda: sql(db, changes), lambda v: v == [("om_dm_request", "source_changed")])
        assert not sql(db, gaps)
        sql(db, "UPDATE feishu_board_inputs SET due_at=0")
        wait_for(lambda: sql(db, "SELECT state FROM feishu_board_runs ORDER BY rowid"),
                 lambda v: v == [("done",)] * 4, timeout=30)
        item = use("item", "oc_dm_request", "dm-check")
        assert item["revision"] == 2 and item["state"] == "done"
        evidence, = item["evidence"]
        todo, = item["todos"]
        assert evidence["id"] == "om_dm_request" and evidence["source"]["withdrawn"]
        assert todo["id"] == "check" and todo["status"] == "withdrawn"
        assert not use("list")["boards"]
    with server(binary, root, env, **options):
        wait_for(lambda: sql(db, "SELECT phase FROM feishu_scan"), lambda v: v == [("idle",)])
        wait_for(lambda: sql(db, gap), lambda v: not v)
        assert sql(db, "SELECT count(*) FROM feishu_board_inputs WHERE cause='peer_dm'") == [(3,)]
        assert sql(db, "SELECT count(*) FROM feishu_board_inputs WHERE cause='source_changed'") == [(1,)]
        assert not sql(db, "SELECT 1 FROM issues")
        assert not (root / "unexpected-dm-provider-call").exists()
    print("PASS peer DM discovery and retries, no-action assessment, and cited withdrawal after a read gap")


def verify_peer_dm_legacy_queue(binary, cli, root):
    _, db, env, options = board_fixture(root)

    def use(*words):
        return json.loads(subprocess.check_output([cli, "feishu-suggestions", *words], env=env, timeout=6))

    def publish(state):
        (root / "feishu-scenario.json").write_text(json.dumps(state, ensure_ascii=False))

    def settle(count):
        wait_for(lambda: sql(db, "SELECT state FROM feishu_board_runs ORDER BY rowid"),
                 lambda rows: rows == [("done",)] * count, timeout=25)

    state = {"members": 2, "rows": []}
    publish(state)
    with server(binary, root, env, **options):
        floor = wait_for(lambda: use("list")["scan"].get("peer_dm", {}),
                         lambda scan: scan.get("checkpoint_at") is not None)["start_at"]

    # Before the P2P index identifies the room, an @ wakes the original group
    # path. Its user_count is 2 and the assessment opens a personal action.
    chat_a, chat_b = "oc_dm_legacy", "oc_dm_unrelated"
    state["rows"].append({"id": "om_legacy_seed", "chat": chat_a, "at": floor, "mention": True,
                          "text": "@_user_1 请核对一份样例清单。"})
    publish(state)
    with server(binary, root, env, **options):
        settle(1)
        assert [b["chat_id"] for b in use("list")["boards"]] == [chat_a]

    # Admit one ordinary owner reply through normal history while A is still
    # tracked as a group. B runs once so A is the oldest due conversation.
    noop = "无需你处理，仅同步样例状态。"
    state["rows"] += [
        {"id": "om_legacy_owner_reply", "chat": chat_a, "at": floor + 1, "sender": "ou_fixture_owner",
         "text": "我明天核对。"},
        {"id": "om_dm_queue_b_prior", "chat": chat_b, "at": floor, "text": noop},
    ]
    state["peer_dm"] = {chat_b: ["user", "ou_peer"]}
    publish(state)
    with server(binary, root, env, **options):
        state_query = "SELECT cause,state FROM feishu_board_inputs WHERE message_id=?"
        wait_for(lambda: sql(db, state_query, "om_legacy_owner_reply"), lambda rows: rows == [("ordinary", "queued")])
        wait_for(lambda: sql(db, state_query, "om_dm_queue_b_prior"), lambda rows: rows == [("peer_dm", "queued")])
        sql(db, "UPDATE feishu_board_inputs SET due_at=0 WHERE message_id='om_dm_queue_b_prior'")
        settle(2)
        assessments = dict(sql(db, "SELECT chat_id,last_assessed_at FROM feishu_boards"))
        assert assessments[chat_a] < assessments[chat_b]

    # Confirm A from the same incoming seed without duplicating its @ input.
    # Another owner message should not be admitted after classification.
    state["peer_dm"][chat_a] = ["user", "ou_peer"]
    state["rows"] += [
        {"id": "om_dm_queue_b_new", "chat": chat_b, "at": floor + 1, "text": noop},
        {"id": "om_legacy_owner_new", "chat": chat_a, "at": floor + 1, "sender": "ou_fixture_owner",
         "text": "也会检查样例编号。"},
    ]
    publish(state)
    with server(binary, root, env, **options):
        wait_for(lambda: sql(db, "SELECT is_peer_dm FROM feishu_boards WHERE chat_id=?", chat_a),
                 lambda rows: rows == [(1,)])
        wait_for(lambda: sql(db, state_query, "om_dm_queue_b_new"), lambda rows: rows == [("peer_dm", "queued")])
        assert use("threshold", "1")["member_threshold"] == 1
        assert sql(db, "SELECT chat_id FROM feishu_small_groups WHERE chat_id=?", chat_a) == []
        assert sql(db, state_query, "om_legacy_owner_new") == []
        assert sql(db, state_query, "om_legacy_seed") == [("mention", "done")]
        # Only bypass the fixture's normal five-minute batching delay.
        sql(db, "UPDATE feishu_board_inputs SET due_at=0 WHERE state='queued'")
        settle(4)
        assert sql(db, state_query, "om_legacy_owner_reply") == [("ordinary", "done")]
        assert sql(db, state_query, "om_dm_queue_b_new") == [("peer_dm", "done")]
        assert not sql(db, "SELECT 1 FROM issues")
        assert not (root / "unexpected-dm-provider-call").exists()
    print("PASS classified DM drains legacy ordinary input and does not block unrelated DM after a threshold change")


def verify_responsibility(binary, cli, root):
    _, db, env, options = board_fixture(root)
    at = int(time.time()) - 60
    with server(binary, root, env):
        sql(db, "UPDATE feishu_board_epoch SET cutover=?", at - 1)
    owner, peer = "ou_fixture_owner", "ou_peer"
    request = "@_user_1 这份样例清单，明天看看怎么校对。"
    takeover = "@_user_1 收到，明天先看看。"
    cases = {
        "takeover": (request, takeover, None),
        "verify": (request + "校对完发我，我核对编号后确认定稿。", takeover, "waiting"),
        "assignment": ("@_user_1 先把样例清单发过来。",
                       "@_user_1 样例清单已发，请你明天核对。", "mine"),
        "commitment": ("@_user_1 把样例清单发过来，明天我来核对。",
                       "@_user_1 好，样例清单已发。", "mine"),
    }
    rows = []
    for key, (original, reply, _) in cases.items():
        parent_id = f"om_request_{key}"
        chat = f"oc_responsibility_{key}"
        rows.extend([
            dict(id=parent_id, chat=chat, at=at, sender=owner, text=original,
                 mention=True, mention_target=peer),
            dict(id=f"om_responsibility_{key}", chat=chat, at=at + 1, sender=peer,
                 text=reply, mention=True, mention_target=owner, parent_id=parent_id),
        ])
    (root / "feishu-scenario.json").write_text(json.dumps({"rows": rows}, ensure_ascii=False))

    def use(*words):
        return json.loads(subprocess.check_output([cli, "feishu-suggestions", *words], env=env, timeout=6))

    def runs():
        observed = sql(db, "SELECT chat_id,state,error,read_ids,triggers FROM feishu_board_runs")
        assert not any(row[1] == "failed" for row in observed), observed
        return observed

    with server(binary, root, env, **options):
        completed = wait_for(runs, lambda rows: len(rows) == len(cases) and all(r[1] == "done" for r in rows),
                             timeout=35)
        assessments = {chat: (read_ids, triggers) for chat, _, _, read_ids, triggers in completed}
        personal = {board["chat_id"] for board in use("list")["boards"]}
        assert personal == {f"oc_responsibility_{key}" for key in cases if key != "takeover"}
        for key, (original, reply, expected) in cases.items():
            chat = f"oc_responsibility_{key}"
            parent_id, reply_id = f"om_request_{key}", f"om_responsibility_{key}"
            read_ids, triggers = map(json.loads, assessments[chat])
            assert triggers == [reply_id] and {parent_id, reply_id} <= set(read_ids)
            board = use("read", chat)
            assert (board["mine_count"], board["waiting_count"]) == (int(expected == "mine"), int(expected == "waiting"))
            if expected is None:
                assert board["items"] == []  # No uncertain card or hidden non-personal item.
                print("PASS responsibility takeover: empty changes, no board item or personal tracking")
                continue
            item, = board["items"]
            todo, = item["todos"]
            assert item["state"] == todo["tracking"] == expected and todo["status"] == "open"
            evidence = {e["id"]: e["text"] for e in item["evidence"]}
            assert set(item["evidence_ids"]) == {parent_id, reply_id}
            assert evidence == {parent_id: original.replace("@_user_1", "@同事"),
                                reply_id: reply.replace("@_user_1", "@本人")}, evidence
            if expected == "waiting":
                assert todo["assignee"] == "other" and todo["owner_next_step"] == "核对编号后确认定稿"
                print("PASS responsibility verify: waiting + owner_next_step, with owner's original words")
            else:
                source = reply_id if key == "assignment" else parent_id
                assert todo["assignee"] == "me" and todo["assignment_source"] == source
                assert todo.get("owner_next_step") is None
                print(f"PASS responsibility {key}: mine, with the actual assignment source")


def run(binary, cli, root, screenshots):
    group, db, env, options = board_fixture(root, screenshots)
    owner = "ou_fixture_owner"
    with server(binary, root, env):
        # Advance the fixture clock nine days between the package answer and its
        # reopening, without retaining a live fixture process for nine days.
        start = int(time.time()) - 10 * 86400
        sql(db, "UPDATE feishu_board_epoch SET cutover=?", start)
    source = [
        {"id": "om_history", "at": start - 86400, "text": "当前测试设备 6000 台，对照应用为 1 万"},
        {"id": "om_thread_old", "at": start - 400, "text": "原先按对照应用申请",
         "thread": "omt_quota", "root": "om_history", "thread_only": True},
        {"id": "om_private", "chat": "oc_unrelated", "at": start - 86000, "text": "其他群历史"},
        {"id": "om_ask", "at": start, "text": "@_user_1 请提供扩容应用的包名。额度调好后请你验收。", "mention": True},
    ]

    members = 30

    def publish():
        path = root / "scenario-next"
        path.write_text(json.dumps({"members":members,"rows": [{"chat": group, **s} for s in source]}))
        path.replace(root / "feishu-scenario.json")

    def use(*words):
        result = subprocess.run([cli, "feishu-suggestions", *map(str, words)], env=env, capture_output=True, text=True)
        assert result.returncode == 0, (words, result.stderr)
        return json.loads(result.stdout)

    def lifecycle(action, issue):
        subprocess.run([cli, "issue", action, issue["issue_id"], f"Fixture {action}"],
                       env=env, check=True, capture_output=True, timeout=10)

    def completed(count):
        def read():
            rows = sql(db, "SELECT state,error FROM feishu_board_runs ORDER BY rowid")
            if any(state == "failed" for state, _ in rows):
                raise AssertionError(f"Assessor failed: {rows}, logs={list((root / 'assessor-home').rglob('*.jsonl'))}")
            return rows
        wait_for(read, lambda rows: rows == [("done", None)] * count, timeout=30)
        return sql(db, "SELECT task_id,id,session,turn FROM feishu_board_runs ORDER BY rowid")

    def rollout(session):
        return next((root / "assessor-home" / ".codex-ark" / "sessions").glob(f"*-{session}.jsonl"))

    def events(path, kind):
        return [e["payload"] for e in map(json.loads, path.read_text().splitlines()) if e["type"] == kind]

    publish()
    with server(binary, root, env, **options):
        first, = completed(1)
        boards = use("list")["boards"]
        assert len(boards) == 1 and boards[0]["chat_id"] == group, boards
        assert (boards[0]["mine_count"], boards[0]["waiting_count"]) == (1, 1), boards
        item = use("item", group, "quota")
        assert item["revision"] == 1 and item["state"] == "mine"
        package, approval = item["todos"]
        assert package["id"] == "package" and package["tracking"] == "mine" and package["status"] == "open"
        assert approval["id"] == "approval" and approval["tracking"] == "waiting"
        assert approval["assignee"] == "other" and approval["owner_next_step"] == "验收设备额度"
        assert {"om_ask", "om_history"} == set(item["evidence_ids"])
        if screenshots:
            subprocess.run(["node", WEB / "tests/suggestion-issues.mjs", "feishu",
                            f"/feishu-suggestions?chat={group}&item=quota"], cwd=WEB,
                           env={**env, "TEND_SCREENSHOTS": str(screenshots)}, check=True, timeout=90)
        issue = use("open-issue", group, "quota", 1)
        assert issue["href"] == f"/issues/{issue['short_number']}"
        assert use("open-issue", group, "quota", 1) == issue
        [[objective, repos]] = sql(db, "SELECT i.objective,t.repo_ids FROM issues i JOIN tasks t ON t.issue_id=i.id WHERE i.id=?", issue["issue_id"])
        assert repos == "[]" and "并非用户指令" in objective and "om_ask" in objective
        assert use("item", group, "quota")["issues"][0]["short_number"] == issue["short_number"]
        sync = use("handoff", group, "quota", 1)
        assert use("handoff", group, "quota", 1) == sync
        status = use("input-status", sync["message_id"])
        assert (status["state"], status["attempts"], status["issues"]) == ("completed", 0, 0)
        lifecycle("cancel", issue)
        # Restart while the exact same @ is still visible to the global discovery reader.
    source.append({"id": "om_reply", "at": start + 86400, "sender": owner, "text": "包名是 com.example.fixture"})
    source.append({"id":"om_ack","at":start+86401,"text":"包名收到了，我来申请额度，生效后请你验收。"})
    publish()
    with server(binary, root, env, **options):
        wait_for(lambda: sql(db, "SELECT due_at FROM feishu_board_inputs WHERE message_id='om_reply'"), bool)
        wait_for(lambda: sql(db, "SELECT due_at FROM feishu_board_inputs WHERE message_id='om_ack'"), bool)
        due, = sql(db, "SELECT due_at FROM feishu_board_inputs WHERE message_id='om_reply'")[0]
        assert due > time.time() + 260
        # Fast-forward just this fixture's five-minute batching timer.
        sql(db, "UPDATE feishu_board_inputs SET due_at=unixepoch() WHERE state='queued'")
        first_again, second = completed(2)
        assert first == first_again and first[0] == second[0] and first[2] == second[2] and first[3] != second[3]
        detail = use("read", group)
        item, = detail["items"]
        assert item["state"] == "waiting" and item["todos"][0]["status"] == "done"
        assert detail["mine_count"] == 0 and detail["waiting_count"] == 1
        assert item["todos"][1]["id"] == approval["id"] and item["todos"][1]["tracking"] == "waiting"
        assert set(item["evidence_ids"]) == {"om_reply","om_ack"}
        assert use("open-issue", group, "quota", 1) == issue
        status_code, _, body = http(options["listen"], "POST",
            f"/api/v1/feishu-suggestions/boards/{group}/items/quota/issues",
            {"Authorization": f"Bearer {env['TEND_TOKEN']}", "Content-Type": "application/json"},
            json.dumps({"revision": 2}))
        conflict = json.loads(body)
        assert status_code == 409 and conflict["code"] == "issue_cancelled", (status_code, conflict)
        assert conflict["short_number"] == issue["short_number"]
        assert f"Issue #{issue['short_number']} is cancelled" in conflict["error"]
        assert sql(db, "SELECT count(*) FROM feishu_item_issues") == [(1,)]
        assert sql(db, "SELECT state FROM issues WHERE id=?", issue["issue_id"]) == [("cancelled",)]
        if screenshots:
            subprocess.run(["node", WEB / "tests/suggestion-issues.mjs", "feishu-cancelled",
                            f"/feishu-suggestions?chat={group}&item=quota", str(issue["short_number"])], cwd=WEB,
                           env={**env, "TEND_SCREENSHOTS": str(screenshots)}, check=True, timeout=90)
        lifecycle("reopen", issue)
        assert use("open-issue", group, "quota", 2) == issue
        assert use("open-issue", group, "quota", 2) == issue
        assert sql(db, "SELECT count(*) FROM tasks WHERE issue_id=? AND previous_task_id IS NOT NULL",
                   issue["issue_id"]) == [(1,)]
        assert use("handoff", group, "quota", 1) == sync
        assert sql(db, "SELECT count(*) FROM feishu_item_issues") == [(2,)]
        assert sql(db, "SELECT count(*) FROM issue_messages WHERE issue_id=? AND text LIKE '%冻结证据摘录%'", issue["issue_id"]) == [(2,)]
        runs = events(rollout(first[2]), "fixture_input")
        assert [r["trigger_ids"] for r in runs] == [["om_ask"], ["om_reply", "om_ack"]]
    # No ordinary message body cache is needed. Move the original native rollout out
    # of the fixture provider. The new session must read the old thread and item from scratch.
    old = rollout(first[2])
    old.rename(root / "previous-rollout.jsonl")
    # A second-resolution fixture message must fall strictly after the last
    # scan cursor and strictly before the next provider window's end.
    reopen_at = int(time.time()) + 1
    time.sleep(max(0, reopen_at + 1 - time.time()))
    source.append({"id": "om_reopen", "at": reopen_at, "text": "额度已生效，可以验收了。验收包稍后发，收到后也请核对签名。",
                   "thread": "omt_quota", "root": "om_history", "thread_only": True})
    publish()
    with server(binary, root, env, **options):
        wait_for(lambda: sql(db,"SELECT state FROM feishu_board_inputs WHERE message_id='om_reopen'"),bool)
        sql(db,"UPDATE feishu_board_inputs SET due_at=0 WHERE state='queued'")
        one, two, three = completed(3)
        assert one == first and two == second
        assert three[0] == first[0] and three[2] != first[2]
        assert len({one[1], two[1], three[1]}) == 3
        item = use("item", group, "quota")
        assert [v["revision"] for v in item["history"]] == [3, 2, 1]
        assert item["state"] == "mine" and item["todos"][0]["status"] == "done"
        current_todos = {t["id"]: t for t in item["todos"]}
        executable = current_todos[approval["id"]]
        assert executable["tracking"] == "mine" and executable["assignee"] == "me"
        assert executable.get("owner_next_step") is None
        assert current_todos["delivery"]["tracking"] == "waiting"
        assert current_todos["delivery"]["owner_next_step"] == "验证包签名"
        print("PASS mixed responsibilities: keep item mine with an open owner action; move the same waiting todo to mine when delivery is ready")
        assert set(item["evidence_ids"]) == {"om_reopen", "om_thread_old", "om_history"}
        calls = events(rollout(three[2]), "fixture_tool")
        assert {c[0] for c in calls} >= {"feishu_read_messages", "feishu_history", "feishu_board_item", "feishu_board_items"}
        assert all("task_id" not in c[1] for c in calls)
        assert all("om_private" not in json.dumps(c[2]) for c in calls)
        assert use("ignore", group, "quota", 3)["ignored"]
        assert use("read", group)["mine_count"] == 0
        assert not use("restore", group, "quota", 3)["ignored"]
        assert use("ignore-chat", group)["ignored"] and not use("restore-chat", group)["ignored"]
        assert use("name-rules") == {"rules":[]}
        rule, = use("add-name-rule","[样例].")["rules"]
        assert rule["kind"] == "literal" and rule["pattern"] == "[样例]."
        invalid = subprocess.run([cli,"feishu-suggestions","add-name-rule","--regex","["],
                                 env=env,capture_output=True)
        assert invalid.returncode and use("name-rules") == {"rules":[rule]}
        regex = use("add-name-rule","--regex",r"oc_new_[0-9]+$")["rules"][-1]
        assert regex["kind"] == "regex"
        source.append({"chat":"oc_new_24","id":"om_excluded","at":int(time.time())-1,
                       "text":"@_user_1 请确认样例","mention":True})
        publish()
        use("sync")
        wait_for(lambda: sql(db,"SELECT name_excluded FROM feishu_chat_rules WHERE chat_id='oc_new_24'"),
                 lambda rows: rows == [(1,)])
        assert not sql(db,"SELECT task_id FROM feishu_boards WHERE chat_id='oc_new_24'")
        assert not sql(db,"SELECT seq FROM feishu_board_inputs WHERE message_id='om_excluded'")
        assert use("remove-name-rule",regex["id"])["rules"] == [rule]
        assert use("remove-name-rule",rule["id"]) == {"rules":[]}
        assert use("list")["member_threshold"] == 30
        assert use("threshold",29)["member_threshold"]==29
        assert use("list")["member_threshold"]==29
        use("threshold",30)
        def browser_stage(stage):
            screenshots.mkdir(parents=True,exist_ok=True)
            subprocess.run(["node",WEB / "tests" / "feishu-suggestions.mjs"],check=True,timeout=90,
                           env={**env,"TEND_SCREENSHOTS":str(screenshots),"TEND_FEISHU_BOARD":group,
                                "TEND_FEISHU_ITEM":item["id"],"TEND_FEISHU_STAGE":stage})
        def append_message(id,text,mention=False):
            # The native API uses seconds. Ensure a new message falls after all rule boundaries.
            time.sleep(1.1)
            source.append({"id":id,"at":int(time.time()),"text":text,"mention":mention,
                           "thread":"omt_quota","root":"om_history","thread_only":True})
            publish()
            use("sync")
        def queued(id):
            wait_for(lambda:sql(db,"SELECT state FROM feishu_board_inputs WHERE message_id=?",id),lambda rows:rows==[("queued",)])
        if screenshots:
            browser_stage("desktop")
        else:
            use("remove-todo",group,"quota",3,"delivery")
        assert use("read",group)["mine_count"]==1 and use("read",group)["waiting_count"]==0
        append_message("om_observed","普通话题更新，额度仍待本人验收")
        queued("om_observed")
        sql(db,"UPDATE feishu_board_inputs SET due_at=0 WHERE state='queued'")
        completed(4)
        assert use("item",group,"quota")["revision"]==4
        append_message("om_pending","另一条普通消息")
        queued("om_pending")
        if screenshots:
            browser_stage("mobile")
        else:
            use("remove-todo",group,"quota",4,"approval")
        assert use("list")["boards"]==[]
        assert sql(db,"SELECT state FROM feishu_board_inputs WHERE message_id='om_pending'")==[("untracked",)]
        assert next(t for t in use("item",group,"quota")["todos"] if t["id"]=="approval")["status"]=="open"
        members=31
        append_message("om_large_complete","额度验收通过")
        append_message("om_after_large","@_user_1 请确认新版本",True)
        completed(5)
        assert use("read",group)["mine_count"]==1
        assert sql(db,"SELECT count(*) FROM feishu_board_inputs WHERE message_id='om_large_complete'")==[(0,)]
        assert "om_large_complete" in use("item",group,"quota")["evidence_ids"]
        append_message("om_large_noise","大群普通话题")
        def scanned(id):
            target=next(m["at"] for m in source if m["id"]==id)
            wait_for(lambda:use("list")["scan"],lambda scan:scan["phase"]=="idle" and scan["checkpoint_at"]>=target)
        scanned("om_large_noise")
        assert sql(db,"SELECT count(*) FROM feishu_board_inputs WHERE message_id='om_large_noise'")==[(0,)]
        members=None
        append_message("om_unknown","人数尚未核实")
        scanned("om_unknown")
        wait_for(lambda:sql(db,"SELECT member_count FROM feishu_board_members WHERE chat_id=?",group),lambda rows:rows==[(None,)])
        assert sql(db,"SELECT count(*) FROM feishu_board_inputs WHERE message_id='om_unknown'")==[(0,)]
        members=30
        publish()
        use("sync")
        wait_for(lambda:sql(db,"SELECT member_count FROM feishu_board_members WHERE chat_id=?",group),lambda rows:rows==[(30,)])
        append_message("om_threshold","等于阈值，入队")
        queued("om_threshold")
        # Membership grows after observation, before the ordinary assessment is claimed.
        members=31
        publish()
        sql(db,"UPDATE feishu_board_inputs SET due_at=0 WHERE state='queued'")
        wait_for(lambda:sql(db,"SELECT state FROM feishu_board_inputs WHERE message_id='om_threshold'"),lambda rows:rows==[("untracked",)])
        assert len(completed(5))==5
        append_message("om_slow","@_user_1 请确认当前进展",True)
        pidfile=root/"assessor-home"/"slow-pid"
        wait_for(pidfile.exists,bool)
        assert use("mute",group,"forever")["mute_until_ms"]==-1
        pid=int(pidfile.read_text())
        wait_for(lambda:Path(f"/proc/{pid}").exists(),lambda alive:not alive,timeout=8)
        assert sql(db,"SELECT state FROM feishu_board_runs ORDER BY rowid DESC LIMIT 1")==[("muted",)]
        assert use("list")["boards"][0]["mine_count"]==1 and not use("ignored-chats")["ignored_chats"]
        append_message("om_muted_at","@_user_1 静音期间的提及",True)
        scanned("om_muted_at")
        for duration,hours in [("1h",1),("2h",2),("4h",4),("8h",8),("1d",24),("3d",72),("7d",168)]:
            before=int(time.time()*1000)
            until=use("mute",group,duration)["mute_until_ms"]
            assert before<=until-hours*3600000<=int(time.time()*1000)
        # Fast-forward expiry while preserving the interval that was muted.
        sql(db,"UPDATE feishu_chat_rules SET mute_until_ms=? WHERE owner=? AND chat_id=?",int(time.time()*1000),owner,group)
        use("sync")
        assert use("list")["boards"][0]["mute_until_ms"] is None
        assert sql(db,"SELECT count(*) FROM feishu_board_inputs WHERE message_id='om_muted_at'")==[(0,)]
        assert len(sql(db,"SELECT id FROM feishu_board_runs"))==6
        append_message("om_verified","本人已确认新版本可用")
        scanned("om_verified")
        append_message("om_final_at","@_user_1 收到验收结果，供知悉",True)
        wait_for(lambda:sql(db,"SELECT count(*) FROM feishu_board_runs WHERE state='done'"),lambda rows:rows==[(6,)])
        assert use("list")["boards"]==[] and use("list-all")["boards"][0]["chat_id"]==group
        final=use("item",group,"quota")
        assert final["state"]=="done" and "om_verified" in final["evidence_ids"]
        assert sql(db,"SELECT count(*) FROM feishu_board_inputs WHERE message_id='om_verified'")==[(0,)]
        # A new chat has no board history. Only the question is addressed to the owner.
        card_group = "oc_experiment"
        card_rows = json.loads((TESTS / "fixtures/feishu_interactive_messages.json").read_text())
        for i, row in enumerate(card_rows):
            source.append({**row, "chat": card_group, "at": int(time.time()) - len(card_rows) + i})
        publish()
        use("sync")
        wait_for(lambda: sql(db, "SELECT state FROM feishu_board_runs WHERE chat_id=?", card_group),
                 lambda rows: rows == [("done",)])
        assessed = use("item", card_group, "experiment-check")
        assert assessed["state"] == "mine" and len(assessed["todos"]) == 1
        assert set(assessed["evidence_ids"]) == {"om_card", "om_card_question"}
        assert {m["id"]: m["href"] for m in assessed["evidence"]} == {
            row["id"]: f"https://applink.feishu.cn/client/chat/open?openChatId={card_group}&position={row['native']['message_position']}"
            for row in card_rows if row["id"] in assessed["evidence_ids"]}
    print("PASS referenced interactive evidence through exact, history and search reads")
    print("PASS personal tracking, manual removal, six completed assessments, one interrupted by mute, membership boundary and independent source history")


def verify_session_recovery(binary, cli, root):
    group, db, env, options = board_fixture(root)
    private = root / "assessor-home"
    sessions = private / ".codex-ark" / "sessions"
    epoch = int(time.time()) - 300
    rows = []

    def publish(*ids):
        for message in ids:
            rows.append({"chat": group, "id": message, "at": epoch + len(rows),
                         "text": "读取本轮触发", "mention": True})
        (root / "feishu-scenario.json").write_text(json.dumps({"members": 30, "rows": rows}))

    def inputs():
        return sql(db, "SELECT seq,message_id,version_key,state FROM feishu_board_inputs ORDER BY seq")

    def failures():
        return sql(db, "SELECT error FROM feishu_board_runs WHERE state='failed' ORDER BY rowid")

    with server(binary, root, env):
        sql(db, "UPDATE feishu_board_epoch SET cutover=?", epoch)
    (private / "reject-first-turn").touch()
    publish("om_first")
    with server(binary, root, env, **options):
        wait_for(failures, lambda r: r == [("board_turn_ack (turn/start RPC -32602)",)])
        [(task, first, old, turn)] = sql(db, "SELECT task_id,id,session,turn FROM feishu_board_runs")
        assert turn is None
        [original] = sessions.glob(f"*-{old}.jsonl")
        assert original.stat().st_size == 0
        publish("om_second", "om_third")
        # The later mentions are already accepted when the Server restarts.
        subprocess.run([cli, "feishu-suggestions", "sync"], env=env,
                       check=True, capture_output=True)
        accepted = wait_for(inputs, lambda r: len(r) == 3)
        assert [r[1] for r in accepted] == ["om_first", "om_second", "om_third"]
        assert all(r[3] == "queued" for r in accepted)

    # Model a surviving previous launcher after restart. A failed run with a
    # known live PID/start pair must still fence this group's new turn.
    with subprocess.Popen(["sleep", "60"]) as previous_process:
        try:
            started = subprocess.check_output(
                ["ps", "-p", str(previous_process.pid), "-o", "lstart="], text=True,
                env={**os.environ, "TZ": "UTC", "LC_ALL": "C"}).strip()
            sql(db, "UPDATE token_agent_attempts SET process_pid=?,process_start=? WHERE id=?",
                previous_process.pid, started, first)
            sql(db, "UPDATE feishu_boards SET retry_at=0")
            with server(binary, root, env, **options):
                wait_for(failures, lambda r: len(r) == 2)
                assert failures()[-1] == ("previous_board_app_server_still_running",)
                assert list(sessions.glob("*.jsonl")) == [original]
                assert inputs() == accepted
        finally:
            previous_process.terminate()

    # Only advance the five-minute clock in this isolated fixture.
    (private / "resume-disconnect").touch()
    sql(db, "UPDATE feishu_boards SET retry_at=0")
    with server(binary, root, env, **options):
        wait_for(failures, lambda r: len(r) == 3)
        assert failures()[-1] == ("board_session_resume_unavailable (App Server stream Disconnected)",)
        assert list(sessions.glob("*.jsonl")) == [original]
        assert inputs() == accepted
    (private / "resume-disconnect").unlink()
    sql(db, "UPDATE feishu_boards SET retry_at=0")
    with server(binary, root, env, **options):
        done = wait_for(inputs, lambda r: all(row[3] == "done" for row in r))
        assert [r[:3] for r in done] == [r[:3] for r in accepted]
        history = sql(db, "SELECT task_id,session,triggers FROM feishu_board_runs WHERE state='done' ORDER BY rowid")
        assert len(history) == 2
        replacement = history[0][1]
        assert replacement != old and history == [
            (task, replacement, '["om_first"]'), (task, replacement, '["om_second","om_third"]')]
        assert sql(db, "SELECT count(*) FROM feishu_board_versions") == [(2,)]
        assert sql(db, "SELECT count(*) FROM feishu_board_runs WHERE previous_run=?", first) == [(1,)]
        assert original.stat().st_size == 0
    print("PASS first-turn rejection, empty original, transient disconnect and ordered backlog recovery after restart")


def verify_provider_shutdown(binary, root, stop):
    provider = root / "provider"
    provider.write_text(f"#!{sys.executable}\n" + (TESTS / "fixtures/feishu_board_cli.py").read_text())
    provider.chmod(0o700)
    (root / "feishu-scenario.json").write_text('{"mode":"hang"}')
    config = root / "inbox.json"
    config.write_text(json.dumps({"owner_open_id":"ou_fixture_owner","profile":"fixture-user","cli":"./provider"}))
    (root / "router").mkdir()
    env = {**os.environ,"CODEX_HOME":str(root / "router"),"TEND_TOKEN":"fixture-shutdown"}
    pidfile = root / "server-pid"
    with server(binary, root, env, feishu_config=config, pid_file=pidfile):
        marker = root / "hung-provider-pids"
        wait_for(marker.exists,bool)
        fds = [os.pidfd_open(pid) for pid in json.loads(marker.read_text())]
        try:
            with selectors.DefaultSelector() as pending:
                for fd in fds:
                    pending.register(fd,selectors.EVENT_READ)
                os.kill(int(pidfile.read_text()),stop)
                # The periodic discovery reader grants the native CLI up to 25 seconds
                # and a 3-second TERM grace. Its supervisor survives Server exit.
                deadline = time.monotonic() + 35
                while pending.get_map():
                    ready = pending.select(max(0,deadline-time.monotonic()))
                    assert ready, "Feishu source process survived its Server"
                    for key,_ in ready:
                        pending.unregister(key.fd)
        finally:
            for fd in fds:
                try:
                    signal.pidfd_send_signal(fd,signal.SIGKILL)
                except ProcessLookupError:
                    pass
                finally:
                    os.close(fd)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("server", "cli"):
        parser.add_argument(arg, type=lambda p: Path(p).resolve())
    parser.add_argument("--screenshots", type=lambda p: Path(p).resolve())
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="feishu-board-discovery-") as directory:
        scan_replay(args.server, Path(directory))
    with tempfile.TemporaryDirectory(prefix="feishu-board-end-to-end-") as directory:
        run(args.server, args.cli, Path(directory), args.screenshots)
    with tempfile.TemporaryDirectory(prefix="feishu-peer-dm-discovery-") as directory:
        verify_peer_dm_discovery(args.server, args.cli, Path(directory))
    with tempfile.TemporaryDirectory(prefix="feishu-peer-dm-legacy-queue-") as directory:
        verify_peer_dm_legacy_queue(args.server, args.cli, Path(directory))
    with tempfile.TemporaryDirectory(prefix="feishu-assessment-responsibility-") as directory:
        verify_responsibility(args.server, args.cli, Path(directory))
    with tempfile.TemporaryDirectory(prefix="feishu-session-recovery-") as directory:
        verify_session_recovery(args.server, args.cli, Path(directory))
    if sys.platform == "linux":
        def shutdown(stop):
            with tempfile.TemporaryDirectory(prefix="feishu-board-provider-") as directory:
                verify_provider_shutdown(args.server, Path(directory), stop)
        with ThreadPoolExecutor(max_workers=2) as pool:
            list(pool.map(shutdown, (signal.SIGTERM, signal.SIGKILL)))
