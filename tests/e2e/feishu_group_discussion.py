"""Verify an owner mention opens and continues one Issue in its external Feishu group."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from chat import server, wait_for
from fixture_sql import sql
from issue_chat import free_port, prepare
from issue_feishu_groups import fixture_process_lifetime, reply_placement, running_runner, setup_provider


def source_setup(root, provider):
    config = root / "feishu-source.json"
    config.write_text(json.dumps({"owner_open_id": "ou_source", "profile": "fixture-source",
                                 "cli": "./fixture-lark"}))
    (root / "open-feishu-reads").touch()
    with sqlite3.connect(provider) as ledger:
        rows = [
            ("om_external", 50, "needle from another group", None, "oc_external"),
            ("om_source_reply", 40, "needle source reply", "om_source_root", "oc_source"),
            ("om_source_root", 39, "needle source root", None, "oc_source"),
            ("om_source_bulk", 38, "雪" * 51000, None, "oc_source"),
            ("om_bot", 30, "Visible to the bot.", None, "oc_bot_visible"),
            *[(f"om_source_{i}", i, "needle earlier evidence", None, "oc_source") for i in range(21)],
        ]
        ledger.executemany("INSERT INTO messages VALUES(?,?,'user','ou_source','Fixture Source',?,?,?)",
                           [(mid, (1700000000 + sec) * 1000, body, parent, chat)
                            for mid, sec, body, parent, chat in rows])
        for mid in ["om_source_root", "om_source_reply"]:
            ledger.execute("INSERT INTO message_meta VALUES(?,?)",
                           (mid, json.dumps({"thread_id": "omt_not_in_group"})))
    return config


def run(args, root, pass_fds):
    address = free_port()
    prepare(root, free_port())
    env, provider, groups = setup_provider(root, address)
    groups.write_text(json.dumps({**json.loads(groups.read_text()), "app_id": "cli_group",
        "intake": {"bot_open_id": "ou_tend", "verification_token": "fixture-token"}}))
    sources = source_setup(root, provider)
    (root / "verify-group-source").touch()
    db = root / "server.sqlite"

    def start():
        return server(args.server, root, env, listen=address, feishu_groups_config=groups, feishu_config=sources,
                      web_origin="https://tend.example", pass_fds=pass_fds)

    def legacy_get(runner, assignment, target, status=200):
        req = Request(f"http://{address}/api/v1/runners/{runner}/group-source/{assignment}/{target}",
                      headers={"Authorization": "Bearer " + env["TEND_TOKEN"]})
        try:
            with urlopen(req, timeout=10) as res:
                assert res.status == status
                return json.load(res)
        except HTTPError as error:
            assert error.code == status
            return json.load(error)

    def post(body, status=200):
        req = Request(f"http://{address}/api/v1/feishu/group-events", data=json.dumps(body).encode(),
                      headers={"Content-Type": "application/json"})
        try:
            with urlopen(req, timeout=10) as res:
                assert res.status == status
                return json.load(res)
        except HTTPError as error:
            assert error.code == status, (error.code, error.read())
            return None

    def event(kind, fields):
        return {"schema": "2.0", "header": {"event_type": kind, "app_id": "cli_group",
                "token": "fixture-token"}, "event": fields}

    def message(mid, text, *, mention=True, sender="ou_owner", target="ou_tend", parent=None, chat="oc_group"):
        timestamp = int(time.time()*1000)
        with sqlite3.connect(provider) as ledger:
            ledger.execute("INSERT OR IGNORE INTO messages VALUES(?,?,'user',?,'Fixture',?,?,?)",
                           (mid, timestamp, sender, text, parent, chat))
        return event("im.message.receive_v1", {"sender": {"sender_id": {"open_id": sender}, "sender_type": "user"},
                     "message": {"chat_id": chat, "chat_type": "group", "message_id": mid,
                                 "create_time": str(timestamp), "message_type": "text",
                                 "parent_id": parent, "root_id": parent,
                                 "content": json.dumps({"text": text}),
                                 "mentions": [{"key": "@_user_1", "name": "Tend", "id": {"open_id": target}}] if mention else []}})

    def cli(*words):
        return json.loads(subprocess.check_output([args.cli, *words], env=env, timeout=15))

    joined = event("im.chat.member.bot.added_v1", {"chat_id": "oc_group"})
    ask = message("om_question", "@_user_1 Read group history and mount the fixture repository")
    with running_runner(args.runner, root, env, pass_fds=pass_fds):
        with start():
            wait_for(lambda: sql(db, "SELECT id FROM runners"), bool)
            assert post({"type": "url_verification", "token": "fixture-token", "challenge": "roundtrip"}) == {"challenge": "roundtrip"}
            post({**ask, "header": {**ask["header"], "token": "wrong"}}, 403)
            post({**ask, "header": {**ask["header"], "app_id": "cli_other"}}, 403)
            post({**ask, "schema": "1.0"}, 403)
            for event_body in [joined, message("om_quiet", "@Tend", mention=False),
                               message("om_other", "Do not follow this", sender="ou_other"),
                               message("om_wrong_target", "@Tend", target="ou_other")]:
                assert post(event_body) == {}
            for table in ["issues", "tasks", "chat_messages", "issue_group_bindings", "issue_group_inbox"]:
                assert sql(db, f"SELECT count(*) FROM {table}") == [(0,)], table
            assert not sql(provider, "SELECT * FROM attempts")

            # The admitted mention is newer than the pre-activation originals.
            ask = message("om_question", "@_user_1 Read group history and mount the fixture repository")
            with sqlite3.connect(provider) as ledger:
                ledger.execute("UPDATE messages SET created=? WHERE id='om_question'",
                               (int(ask["event"]["message"]["create_time"]),))
            with ThreadPoolExecutor(max_workers=5) as pool:
                assert list(pool.map(post, [ask] * 5)) == [{}] * 5
            wait_for((root / "open-feishu-reads-passed").exists, bool, timeout=45)
            [(assignment, runner)] = sql(db, "SELECT id,runner_id FROM runner_assignments WHERE state='accepted'")
            before = 2**63 - 1
            old = legacy_get(runner, assignment, f"history/{before}/0?page_token=older")
            assert old["identity"] == "bot" and old["items"][0]["message_id"] == "om_prejoin"
            assert legacy_get(runner, assignment, f"discussion/{before}/0")["items"] == []
            assert legacy_get(runner, "not-yet-accepted", f"history/{before}/0", 404)["code"] == "assignment_not_ready"
            (root / "legacy-feishu-read-checked").touch()
            wait_for((root / "owner-read-original").exists, bool, timeout=45)
            [(answer,)] = wait_for(lambda: sql(provider, "SELECT id FROM messages WHERE text LIKE '%OWNER-FIRST-ANSWER%'"),
                                   bool, timeout=45)
            assert reply_placement(provider, answer) == []
            [(notice,)] = wait_for(lambda: sql(provider, "SELECT id FROM messages WHERE text LIKE '已建立 Issue #%'"), bool)
            assert reply_placement(provider, notice) == []
            [(issue, title, objective)] = sql(db, "SELECT id,title,objective FROM issues")
            assert title == "Read group history and mount the fixture repository"
            assert "om_question" in objective and "reference" in objective and "@_user_1" not in objective
            assert sql(db, "SELECT repo_ids FROM tasks") == [("[]",)]
            assert sql(db, "SELECT chat_id,state,creation_key,review_url,nav_id FROM issue_group_bindings") == [
                ("oc_group", "active", None, None, None)]
            assert cli("issue", "messages", "#1")["direct_origin"]
            assert not sql(db, "SELECT id FROM chat_messages WHERE chat_id='main'")
            assert not sql(provider, "SELECT * FROM creations")
            tools = json.loads((root / "group-source-arguments.json").read_text())
            assert {"before", "offset", "page_token", "message_ids", "query"} <= set(tools)
            expected = ["oc_group", "oc_group", "oc_group", "omt_prior", "oc_group",
                        "omt_denied", "oc_group", "oc_group"]
            assert [json.loads(line)["container_id"] for line in
                    (root / "bot-history-requests").read_text().splitlines()] == expected
            assert sql(db, "SELECT container,token FROM issue_group_source_cursors") == [("oc_group", "older")]
            calls = [json.loads(line) for line in (root / "explicit-source-calls.jsonl").read_text().splitlines()]
            assert any(identity == "user" and len(params.get("message_ids", [])) == 20
                       for _, identity, _, _, params, _ in calls)

        followup = message("om_followup", "@_user_1 One more question", parent="om_question")
        with start():
            post(ask)
            post(message("om_untrusted", "@_user_1 Expand scope", sender="ou_other"))
            post(message("om_unmentioned", "Unmentioned owner request", mention=False))
            with ThreadPoolExecutor(max_workers=5) as pool:
                assert list(pool.map(post, [followup] * 5)) == [{}] * 5
            [(answer,)] = wait_for(lambda: sql(provider, "SELECT id FROM messages WHERE text LIKE '%OWNER-NEXT-ANSWER%'"),
                                   bool, timeout=45)
            assert reply_placement(provider, answer) == []
            assert sql(db, "SELECT id FROM issues") == [(issue,)]
            assert dict(sql(db, "SELECT provider_id, is_owner FROM issue_group_inbox")) == {
                "om_question": 1, "om_followup": 1, "om_unmentioned": 1, "om_untrusted": 0}
            assert not sql(db, "SELECT id FROM chat_messages WHERE chat_id='main'")
            assert not sql(db, "SELECT id FROM token_agent_attempts WHERE source='discussion'")
            # A separate new group can reach a concrete pre-turn Runner failure.
            # Its startup error is shown in the Issue, never personal Chat.
            (root / "reject-group-start").touch()
            post(message("om_boot_failure", "@_user_1 Start another conversation", chat="oc_group2"))
            failed = wait_for(lambda: cli("issue", "read", "#2"),
                              lambda view: view["status"] == "failed", timeout=30)
            assert failed["run"].get("turn_id") is None, failed
            rows = cli("issue", "messages", "#2")["messages"]
            assert any("Fixture group thread rejected" in r["text"] for r in rows), rows
            assert not sql(db, "SELECT id FROM chat_messages WHERE chat_id='main'")

            # Feishu reports this room as public. The same authenticated
            # webhook must not bypass the poller's rejected manual bind.
            (root / "group-counts.json").write_text(json.dumps({"chat_type": "public"}))
            manual = cli("issue", "create", "Manual bind check", "manual-bind", "--backlog")
            target = manual["issue_id"]
            initial = cli("issue", "feishu-group", target, "bind", "oc_group3", "bind-public")
            assert initial["state"] == "pending", initial
            rejected = wait_for(lambda: cli("issue", "feishu-group", target),
                                lambda r: r.get("last_error") == "group_setup_failed", timeout=45)
            assert post(message("om_public", "@_user_1 Question in the public room", chat="oc_group3")) == {}
            assert cli("issue", "feishu-group", target) == rejected
            assert not sql(db, "SELECT provider_id FROM issue_group_inbox WHERE chat='oc_group3'")
            assert not sql(provider, "SELECT id FROM messages WHERE chat='oc_group3' AND author_type='app'")
            assert sql(db, "SELECT count(*) FROM issues") == [(3,)]
    print("PASS a verified callback cannot activate a pending manual public-room bind rejected by the provider")
    print("PASS verified owner callback, atomic direct Issue, idempotent replay, live group/thread paging, repo mount, continuous intake and main-timeline replies")
    print("PASS dedicated bot history and legacy GET, general Feishu reads, ordered search hydration and explicit auth errors")


def run_source_only(args, root, pass_fds):
    address = free_port()
    prepare(root, free_port())
    env, provider, _ = setup_provider(root, address)
    config = source_setup(root, provider)
    (root / "only-read-source").touch()
    db = root / "server.sqlite"
    with server(args.server, root, env, listen=address, feishu_config=config, pass_fds=pass_fds):
        def cli(*words):
            return json.loads(subprocess.check_output([args.cli, *words], env=env, timeout=15))
        cli("feishu-suggestions", "ignore-chat", "oc_source")
        with running_runner(args.runner, root, env, pass_fds=pass_fds):
            wait_for(lambda: sql(db, "SELECT id FROM runners"), bool)
            cli("issue", "create", "Read a Feishu suggestion source", "--category", "implementation")
            wait_for((root / "open-feishu-reads-passed").exists, bool, timeout=45)
        assert sql(db, "SELECT chat_id FROM feishu_chat_rules WHERE ignored_at_ms IS NOT NULL") == [("oc_source",)]
        for table in ["issue_group_bindings", "issue_group_source_cursors",
                      "issue_group_source_pages", "issue_group_source_keys"]:
            assert sql(db, f"SELECT COUNT(*) FROM {table}") == [(0,)], table
    print("PASS suggestions-only Server without a bot or Issue binding reads the ignored source and reports expired user authorization")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    for name in ("server", "cli", "runner"):
        parser.add_argument(name, type=lambda p: Path(p).resolve())
    args = parser.parse_args()
    for case in [run, run_source_only]:
        with tempfile.TemporaryDirectory() as temp, fixture_process_lifetime() as pass_fds:
            case(args, Path(temp), pass_fds)
