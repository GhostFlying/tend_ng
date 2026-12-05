"""Verify dormant review groups, collaborative intake, and durable reply handoff."""
import argparse
from datetime import datetime, timedelta, timezone
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import time
from urllib.request import Request, urlopen

from chat import server, wait_for
from child_windows import expire_child_window
from fixture_sql import sql
from issue_chat import free_port, prepare
from issue_feishu_groups import fixture_process_lifetime, running_runner, setup_provider

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "fixtures"))
from feishu_event_stream import publish

MR = "https://code.byted.org/lynx/template-assembler/merge_requests/17"
CHAT = "oc_review_a"
MESSAGE = "im.message.receive_v1"


def run(args, root, fds, mode):
    address = free_port()
    prepare(root, free_port())
    env, provider, _ = setup_provider(root, address)
    ledger = root / "server.sqlite"
    (root / "collaborative-replies").touch()
    (root / "review-members.json").write_text(json.dumps({CHAT: "outside"}))
    (root / "group-counts.json").write_text('{"user_count":"3"}')
    cq = root / "fixture-cq"
    cq.write_text("#!/bin/sh\nprintf '%s\\n' 'External ID: 17' 'Web URL: " + MR
                  + "' 'Submitted To Upstream: false' 'Review Groups: " + CHAT
                  + "' 'Updated Time: 2026-12-05'\n")
    cq.chmod(0o700)
    config = root / "groups.json"
    intake = {"mode": mode}
    if mode == "webhook":
        intake.update(bot_open_id="ou_tend", verification_token="fixture-token")
    config.write_text(json.dumps({"owner_open_id": "ou_owner", "profile": "fixture-user",
                                  "app_id": "cli_group", "cli": "./fixture-lark",
                                  "cq_cli": str(cq), "intake": intake}))

    def start():
        return server(args.server, root, env, listen=address, web_origin="https://tend.example",
                      feishu_groups_config=config, github_cli="/bin/false", codebase_cli="/bin/false",
                      pass_fds=fds)

    def cli(*words):
        return json.loads(subprocess.check_output([args.cli, *words], env=env, timeout=12))

    def state():
        rows = cli("issue", "feishu-group", "#1")["review_groups"]
        return rows[0] if rows else {}

    def incoming(mid, text, *, author="ou_reviewer", kind="user", mention=False,
                 omit_mentions=False, parent=None, thread=None):
        stamp = time.time_ns() // 1_000_000
        mentions = [{"id": {"open_id": "ou_tend"}, "key": "@_user_1", "name": "Tend"}] if mention else []
        with sqlite3.connect(provider) as db:
            db.execute("INSERT INTO messages VALUES(?,?,?,?,'Fixture',?,?,?)",
                       (mid, stamp, kind, author, text, parent, CHAT))
            db.execute("INSERT INTO message_meta VALUES(?,?)",
                       (mid, json.dumps({"mentions": mentions, "thread_id": thread})))
        if mode == "long_connection":
            fields = {"chat_id": CHAT, "chat_type": "group", "message_id": mid,
                      "message_type": "text", "sender_id": author, "sender_type": kind,
                      "content": text, "create_time": str(stamp), "reply_to": parent, "thread_id": thread}
            if not omit_mentions:
                fields["mentions"] = mentions
            publish(root, MESSAGE, fields)
        elif mode == "webhook":
            fields = {"chat_id": CHAT, "chat_type": "group", "message_id": mid,
                      "message_type": "text", "content": json.dumps({"text": text}),
                      "create_time": str(stamp), "parent_id": parent, "thread_id": thread}
            if not omit_mentions:
                fields["mentions"] = mentions
            body = {"schema": "2.0", "header": {"event_type": MESSAGE, "token": "fixture-token",
                    "app_id": "cli_group", "event_id": mid}, "event": {
                        "sender": {"sender_type": kind, "sender_id": {"open_id": author}},
                        "message": fields}}
            req = Request(f"http://{address}/api/v1/feishu/group-events", data=json.dumps(body).encode())
            with urlopen(req, timeout=8) as response:
                assert response.status == 200
        return stamp

    def checkpoint(stamp):
        wait_for(lambda: sql(ledger, "SELECT cursor FROM issue_group_bindings WHERE chat_id=?", CHAT),
                 lambda rows: rows and rows[0][0] > stamp // 1000, timeout=45)

    def seen(*ids):
        for mid in ids:
            wait_for(lambda: sql(ledger, "SELECT local_id FROM issue_group_inbox WHERE provider_id=?", mid),
                     bool, timeout=45 if mode == "poll" else 8)

    def posts(pattern="%"):
        return sql(provider, "SELECT id,parent,text FROM messages WHERE chat=? AND author_type='app' "
                             "AND author IN ('cli_group','ou_tend') AND text LIKE ? ORDER BY created", CHAT, pattern)

    with running_runner(args.runner, root, env, pass_fds=fds):
        with start():
            wait_for(lambda: cli("runner", "list"),
                     lambda rows: any(agent["category"] == "implementation"
                                      for row in rows for agent in row["profile"]["agents"]))
            cli("chat", "send", "main", "Deliver the formal report fixture to the bound Feishu group.")
            wait_for(lambda: (root / "owner-ready").exists(), bool)
            cli("pr", "link", "#1", MR, "review-link")
            wait_for(state, lambda r: r.get("state") == "dormant", timeout=45)
            initial_runs = sql(ledger, "SELECT count(*) FROM task_runs")
            incoming("om_card", "CQ card must not wake", author="cli_cq", kind="app")
            incoming("om_third", "Third-party mention must not activate", mention=True)
            stamp = incoming("om_unaddressed", "Plain text @Tend is not a mention", author="ou_owner")
            if mode == "poll":
                checkpoint(stamp)
            assert not sql(ledger, "SELECT 1 FROM issue_group_inbox")
            assert sql(ledger, "SELECT count(*) FROM task_runs") == initial_runs
            assert not posts()
            stamp = incoming("om_activation", "activate review", author="ou_owner",
                             mention=True, omit_mentions=True)
            seen("om_activation")
            assert state()["activated_by_message_id"] == "om_activation"
            assert state()["activated_at_ms"] == stamp
            wait_for(lambda: posts("%Review discussion activated.%"), bool, timeout=20)
            assert "CQ card must not wake" in (root / "review-source.json").read_text()
            assert not sql(ledger, "SELECT 1 FROM issue_group_inbox WHERE provider_id IN ('om_card','om_third','om_unaddressed')")
            if mode != "poll":
                print(f"PASS {mode} dormant activation and original source read")
                return
            incoming("om_batch_a", "Question one", thread="omt_a")
            incoming("om_batch_b", "Question two", author="ou_second", thread="omt_b")
            seen("om_batch_a", "om_batch_b")
            expire_child_window(root, "issue_message")
            [(mid, parent, _)] = wait_for(lambda: posts("%Combined discussion answer:%"), bool)
            assert parent is None and not sql(provider, "SELECT 1 FROM reply_requests WHERE id=?", mid)
            [(count,)] = sql(ledger, "SELECT json_array_length(user_message_ids) FROM issue_native_replies "
                                    "WHERE message_id=(SELECT id FROM issue_messages WHERE text LIKE 'Combined discussion answer:%')")
            assert count == 2
            assert sql(ledger, """SELECT 1 FROM issue_messages m
                    JOIN issue_delivery_messages d ON d.issue_id=m.issue_id AND d.message_id=m.id
                    JOIN activity_positions p ON p.issue=d.issue_id AND p.entry=d.entry_seq
                    WHERE m.text LIKE 'Combined discussion answer:%' AND p.until_version IS NULL
                      AND EXISTS(SELECT 1 FROM activity_snapshot_blocks b WHERE b.version=p.version AND b.dialogue)
                    """) == [(1,)]
            incoming("om_silent", "+1", mention=True)
            incoming("om_unauthorized", "Please edit the MR", mention=True)
            seen("om_silent", "om_unauthorized")
            wait_for(lambda: sql(ledger, """SELECT count(*) FROM issue_group_inbox f
                JOIN issue_inputs i ON i.id=f.local_id JOIN task_runs r ON r.id=i.run_id
                WHERE f.provider_id IN ('om_silent','om_unauthorized')
                AND r.observation->'phase'->>'state'='stopped'"""), lambda rows: rows == [(2,)])
            assert sql(ledger, """SELECT r.outcome FROM issue_group_inbox f
                    JOIN issue_inputs i ON i.id=f.local_id JOIN activity_runs r ON r.run=i.run_id
                    WHERE f.provider_id='om_silent' AND NOT EXISTS (
                    SELECT 1 FROM issue_native_replies n WHERE n.run_id=r.run)""") == [("completed",)]
            assert not sql(ledger, "SELECT 1 FROM issue_messages WHERE text LIKE '%<silent/>%'")
            assert len(posts()) == 2
            (root / "review-deadline").write_text((datetime.now(timezone.utc) + timedelta(minutes=3)).isoformat())
            incoming("om_handoff", "Start an authorized follow-up", author="ou_owner", mention=True)
            seen("om_handoff")
            wait_for(lambda: sql(ledger, "SELECT binding FROM issue_external_handoffs"), bool)
            assert len(posts()) == 2
        with sqlite3.connect(ledger) as db:
            db.execute("UPDATE owner_timers SET deadline_ms=0")
        with start():
            wait_for(lambda: posts("%The requested follow-up is complete.%"), bool, timeout=20)
            assert not sql(ledger, "SELECT 1 FROM issue_external_handoffs")
            cli("issue", "message", "#1", "Internal question", "internal-review-question")
            wait_for(lambda: sql(ledger, "SELECT id FROM issue_messages WHERE text='Private answer.'"), bool)
            wait_for(lambda: sql(ledger, "SELECT id FROM attentions"), bool)
            assert len(posts()) == 3
            assert not sql(ledger, "SELECT 1 FROM issue_group_progress")
            assert not sql(provider, "SELECT 1 FROM calls WHERE method='POST' AND path LIKE '%/reply'")
            assert sql(provider, "SELECT count(*) FROM calls WHERE method='POST' "
                                "AND path=? AND identity='user'",
                       f"/open-apis/im/v1/chats/{CHAT}/members") == [(1,)]
    print(f"PASS {mode} collaborative group activation and routing")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("server", "cli", "runner"):
        parser.add_argument(name, type=lambda path: Path(path).resolve())
    args = parser.parse_args()
    for mode in ("long_connection", "webhook", "poll"):
        with tempfile.TemporaryDirectory(prefix=f"tend-review-{mode}-") as directory, fixture_process_lifetime() as fds:
            run(args, Path(directory), fds, mode)
