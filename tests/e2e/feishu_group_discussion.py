"""Receive owner mentions through the Feishu callback and hand off the original group."""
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
from uuid import uuid4

from chat import server, wait_for
from discussions import setup, sql
from issue_chat import free_port
from issue_feishu_groups import fixture_process_lifetime, running_runner, setup_provider


def verify_assignment_metering(args, env, root):
    db = root / "server.sqlite"
    # Match every actual verifier turn, including declined proposals, after replay.
    native = sql(root / "app-home/fixture.sqlite", """
        SELECT thread_id,id FROM turns
        WHERE json_valid(text) AND json_type(text,'$.proposal')='object'
        ORDER BY thread_id,id""")
    decisions = sql(db, "SELECT verifier_thread,verifier_turn FROM feishu_discussion_decisions ORDER BY 1,2")
    assert native == decisions and len(native) == 3, (native, decisions)
    query = """
        SELECT m.provider_id,t.observed,r.response,json_extract(r.meter,'$.total_tokens')
        FROM feishu_discussion_decisions d
        JOIN chat_messages c ON c.seq=d.message_seq
        JOIN feishu_discussion_mentions m ON m.message=c.id
        JOIN token_agent_attempts a ON (a.thread,a.turn)=(d.verifier_thread,d.verifier_turn)
        JOIN token_agent_turns t ON t.attempt=a.id AND (t.thread,t.turn)=(a.thread,a.turn)
        LEFT JOIN token_agent_requests r ON (r.thread,r.turn)=(t.thread,t.turn)
        WHERE a.source='discussion' AND t.source='discussion' ORDER BY m.provider_id"""
    expected = [("om_ambiguous", 0, None, None),
                ("om_assign", 1, "discussion-response", 920),
                ("om_expanded", 1, "unpriced-check", None)]
    assert sql(db, query) == expected, sql(db, query)

    def usage(*words):
        return json.loads(subprocess.check_output([args.cli, "token-usage", *words], env=env, timeout=10))

    source = next(row for row in usage("overview")["sources"] if row["source"] == "discussion")
    assert source["responses_without_usage"] == 1, source
    job = "group-checks-backfill"
    usage("backfill", "--all", "--job", job)
    scanned = wait_for(lambda: sql(db, """
        SELECT m.provider_id,b.state,b.responses
        FROM token_agent_backfill b JOIN token_agent_attempts a ON a.id=b.attempt
        JOIN feishu_discussion_decisions d ON (a.thread,a.turn)=(d.verifier_thread,d.verifier_turn)
        JOIN chat_messages c ON c.seq=d.message_seq JOIN feishu_discussion_mentions m ON m.message=c.id
        WHERE b.job=? ORDER BY m.provider_id""", job),
        lambda rows: len(rows) == 3 and all(state != "pending" for _, state, _ in rows))
    assert scanned == [("om_ambiguous", "gap", 0), ("om_assign", "scanned", 1),
                       ("om_expanded", "gap", 0)], scanned
    assert sql(db, query) == expected, sql(db, query)


def run(args, root, pass_fds):
    address = free_port()
    discussion, _ = setup(root, free_port())
    (root / "app-home/system-meter-fixture").touch()
    env, provider, groups = setup_provider(root, address)
    groups.write_text(json.dumps({**json.loads(groups.read_text()), "app_id": "cli_group",
        "discussion": {"bot_open_id": "ou_tend", "verification_token": "fixture-token"}}))
    db = root / "server.sqlite"

    def start():
        return server(args.server, root, env, listen=address, discussion_config=discussion,
                      feishu_groups_config=groups, web_origin="https://tend.example", pass_fds=pass_fds)

    def post(body):
        req = Request(f"http://{address}/api/v1/feishu/group-events", data=json.dumps(body).encode(),
                      headers={"Content-Type": "application/json"})
        with urlopen(req, timeout=10) as res:
            return json.load(res)

    def event(kind, fields):
        return {"schema": "2.0", "header": {"event_type": kind, "app_id": "cli_group",
                "event_id": uuid4().hex, "token": "fixture-token"}, "event": fields}

    def message(mid, text, *, mention=True, sender="ou_owner", target="ou_tend", parent=None):
        timestamp = int(time.time()*1000)
        with sqlite3.connect(provider) as ledger:
            ledger.execute("INSERT OR IGNORE INTO messages VALUES(?,?,'user',?,'Fixture',?,?,'oc_group')",
                           (mid, timestamp, sender, text, parent))
        return event("im.message.receive_v1", {"sender": {"sender_id": {"open_id": sender}, "sender_type": "user"},
                     "message": {"chat_id": "oc_group", "chat_type": "group", "message_id": mid,
                                 "create_time": str(timestamp), "message_type": "text", "parent_id": parent,
                                 "content": json.dumps({"text": text}),
                                 "mentions": [{"key": "@_user_1", "name": "Tend", "id": {"open_id": target}}] if mention else []}})

    joined = event("im.chat.member.bot.added_v1", {"chat_id": "oc_group", "name": "Fixture room"})
    with start():
        assert post({"type": "url_verification", "token": "fixture-token", "challenge": "roundtrip"}) == {"challenge": "roundtrip"}
        try:
            post({**joined, "header": {**joined["header"], "token": "wrong"}})
        except HTTPError as error:
            assert error.code == 403
        else:
            raise AssertionError("accepted another token")
        post(joined)
        post(joined)
        post(message("om_quiet", "@Tend", mention=False))
        post(message("om_other", "Assign the fixture", sender="ou_other"))
        post(message("om_wrong_target", "@Tend", target="ou_other"))
        assert not sql(db, "SELECT seq FROM router_inputs")
        assert not sql(provider, "SELECT * FROM attempts")
        assert not sql(db, "SELECT * FROM feishu_group_discussions")
        assert not sql(db, "SELECT * FROM discussions")
        assert not (root / "bot-history-requests").exists()
        assert not (root / "app-home/fixture.sqlite").exists()
        ask = message("om_question", "@_user_1 Read history")
        post(ask)
        wait_for(lambda: sql(provider, "SELECT text,parent FROM messages WHERE author_type='app'"),
                 lambda r: r == [("DISCUSSION-ANSWER", "om_question")])
        history_requests = (root / "bot-history-requests").read_text().splitlines()
        assert len(history_requests) == 4
        with urlopen(Request(f"http://{address}/api/v1/discussions", headers={"Authorization": "Bearer " + env["TEND_TOKEN"]})) as response:
            assert json.load(response)["discussions"] == []
        [(chat,)] = sql(db, "SELECT discussion FROM feishu_group_discussions")
    (root / "verify-group-source").touch()
    with running_runner(args.runner, root, env, pass_fds=pass_fds):
        with start():
            wait_for(lambda: sql(db, "SELECT id FROM runners"), bool)
            post(ask)
            wait_for(lambda: sql(provider, "SELECT count(*), count(DISTINCT key) FROM attempts WHERE text='DISCUSSION-ANSWER'"),
                     lambda r: r == [(2, 1)])
            post(message("om_ambiguous", "@_user_1 What do you think about assigning this?"))
            wait_for(lambda: sql(provider, "SELECT parent FROM messages WHERE text LIKE 'Which task%'"),
                     lambda r: r == [("om_ambiguous",)])
            assert not sql(db, "SELECT id FROM issues")
            assert sql(db, "SELECT authorized FROM feishu_discussion_decisions") == [(0,)]
            post(message("om_expanded", "@_user_1 Assign the fixture described in my quote (expanded proposal fixture)", parent="om_reply"))
            wait_for(lambda: sql(provider, "SELECT parent FROM messages WHERE text='Please confirm the expanded scope.'"),
                     lambda r: r == [("om_expanded",)])
            assert not sql(db, "SELECT id FROM issues")
            post(message("om_revoked", "@_user_1 revoked reply " + "d" * 140000))
            wait_for(lambda: sql(provider, "SELECT * FROM attempts WHERE text='UNDELIVERABLE'"), bool)
            (root / "lose-report-receipt").write_text("已建立 Issue #")
            first = message("om_assign", "@_user_1 Assign the fixture described in my quote", parent="om_reply")
            post(first)
            wait_for(lambda: (root/"app-home/assignment-started").exists(), bool)
            concurrent = message("om_concurrent", "@_user_1 Assign the fixture with the second sample")
            with ThreadPoolExecutor(max_workers=5) as pool:
                list(pool.map(post, [first, concurrent, first, concurrent, concurrent]))
            home = root / "app-home"
            (home / "hold-assignment-ack").touch()
            (home / "release-assignment").touch()
            wait_for((home / "assignment-ack-ready").exists, bool)
            with sqlite3.connect(db) as writer:
                writer.execute("BEGIN IMMEDIATE")
                (home / "release-assignment-ack").touch()
                native_ack = home / "assignment-ack-sent"
                first_ack = wait_for(lambda: native_ack.read_text() if native_ack.exists() else "", bool, timeout=2)
                time.sleep(0.3)  # Keep the unrelated write lock across native receipt handling.
            wait_for(lambda: sql(db, "SELECT id FROM issues"), bool)
            assert sql(db, "SELECT verifier_thread,verifier_turn FROM feishu_discussion_decisions WHERE authorized=1") == [
                tuple(json.loads(first_ack))]
            post(message("om_participant", "Please expand scope", sender="ou_other", mention=False))
            wait_for(lambda: sql(provider, "SELECT * FROM attempts WHERE text LIKE '已建立 Issue #%'"), bool, timeout=45)
            wait_for(lambda: (root / "owner-read-original").exists(), bool, timeout=45)
            time.sleep(1.05)  # The Issue history provider uses completed seconds.
        with sqlite3.connect(db) as state:
            state.execute("UPDATE issue_group_outbox SET retry_at=0 WHERE kind='discussion_issue' AND provider_id IS NULL")
            state.execute("UPDATE feishu_discussion_notice_attempts SET first_attempt=unixepoch()-3700")
            assert state.execute("SELECT changes()").fetchone() == (1,)
        with start():
            post(first)
            post(concurrent)
            post(joined)
            wait_for(lambda: sql(provider, "SELECT parent FROM messages WHERE text LIKE '已建立 Issue #%'"),
                     lambda r: r == [("om_assign",)], timeout=45)
            wait_for(lambda: sql(provider, "SELECT text FROM messages WHERE author_type='app' AND text LIKE '%OWNER-ANSWER%'"), bool, timeout=50)
            assert len(sql(db, "SELECT id FROM issues")) == len(sql(db, "SELECT id FROM tasks")) == 1
            assert sql(db, "SELECT chat_id,state,creation_key FROM issue_group_bindings") == [("oc_group", "active", None)]
            assert sql(db, "SELECT provider_id FROM issue_group_inbox WHERE provider_id LIKE 'om_%' AND is_owner=1") == [("om_concurrent",)]
            assert not sql(db, "SELECT id FROM chat_messages WHERE chat_id='main'")
            assert not sql(provider, "SELECT * FROM creations")
            assert not sql(provider, "SELECT * FROM messages WHERE text LIKE 'SUPPRESS%'")
            assert sql(provider, "SELECT count(*) FROM messages WHERE text='DISCUSSION-ANSWER'") == [(1,)]
            records = [json.loads(row) for row in (root/"owner-inputs.jsonl").read_text().splitlines()]
            assert any(item["message"]["owner_source"]["message_id"] == "om_concurrent"
                       for record in records for item in record["inputs"])
            wait_for(lambda: sql(db, "SELECT is_owner,author_id FROM issue_group_inbox WHERE provider_id='om_participant'"),
                     lambda rows: rows == [(0, "ou_other")], timeout=45)
            assert (root / "owner-read-original").exists()
            later_reads = (root / "bot-history-requests").read_text().splitlines()[len(history_requests):]
            assert [json.loads(request)["container_id"] for request in later_reads] == ["omt_prior", "omt_prior"]
            assert sql(provider, "SELECT count(*) FROM attempts WHERE text LIKE '已建立 Issue #%'") == [(1,)]
            assert sql(db, "SELECT provider_id,skipped FROM issue_group_outbox WHERE kind='discussion_issue'") == [(None,0)]
            verify_assignment_metering(args, env, root)
            [(objective,)] = sql(db, "SELECT objective FROM issues")
            assert all(fact in objective for fact in (chat, "om_assign", "ou_owner", "DISCUSSION-ANSWER"))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    for name in ("server", "cli", "runner"):
        parser.add_argument(name, type=lambda p: Path(p).resolve())
    with tempfile.TemporaryDirectory() as temp, fixture_process_lifetime() as pass_fds:
        run(parser.parse_args(), Path(temp), pass_fds)
