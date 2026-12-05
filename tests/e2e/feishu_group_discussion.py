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


def run(args, root, pass_fds):
    address = free_port()
    prepare(root, free_port())
    env, provider, groups = setup_provider(root, address)
    groups.write_text(json.dumps({**json.loads(groups.read_text()), "app_id": "cli_group",
        "intake": {"bot_open_id": "ou_tend", "verification_token": "fixture-token"}}))
    (root / "verify-group-source").touch()
    db = root / "server.sqlite"

    def start():
        return server(args.server, root, env, listen=address, feishu_groups_config=groups,
                      web_origin="https://tend.example", pass_fds=pass_fds)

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
            assert {"before", "offset"} <= set(tools)
            expected = ["oc_group", "oc_group"]
            if "page_token" in tools:
                expected += ["oc_group", "omt_prior"]
            assert [json.loads(line)["container_id"] for line in
                    (root / "bot-history-requests").read_text().splitlines()] == expected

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


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    for name in ("server", "cli", "runner"):
        parser.add_argument(name, type=lambda p: Path(p).resolve())
    with tempfile.TemporaryDirectory() as temp, fixture_process_lifetime() as pass_fds:
        run(parser.parse_args(), Path(temp), pass_fds)
