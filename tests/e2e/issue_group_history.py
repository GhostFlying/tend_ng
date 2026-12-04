"""First dedicated group backfills through the real Server and a private provider ledger."""
import argparse
import json
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import time

from chat import server, wait_for
from fixture_sql import sql
from issue_chat import free_port
from issue_feishu_groups import fixture_process_lifetime, setup_provider


def exercise(args, root, fds):
    address = free_port()
    env, provider, config = setup_provider(root, address)
    ledger = root / "server.sqlite"
    (root / "realtime-group-mode").touch()

    def start(origin="https://tend.example"):
        return server(args.server, root, env, listen=address, web_origin=origin,
                      feishu_config=config, github_cli="/bin/false", codebase_cli="/bin/false", pass_fds=fds)

    def cli(*args_):
        return json.loads(subprocess.check_output([args.cli, *args_], env=env, timeout=12))

    def group(action, operation):
        return cli("issue", "feishu-group", "#1", action, operation)["binding_id"]

    def message(text, operation):
        return cli("issue", "message", "#1", text, operation)["message_id"]

    def posts():
        return [json.loads(p)["zh_cn"] for (p,) in sql(provider, """
            SELECT p.content FROM messages m JOIN posts p ON p.id=m.id WHERE chat='oc_group2' ORDER BY m.rowid""")]

    def delivered(source):
        return sql(ledger, "SELECT provider_id FROM issue_group_outbox WHERE source=? AND provider_id IS NOT NULL", source)

    long = "历史和实时分片保留相同的换行和引号。🧪\n" * 650
    with start():
        cli("issue", "create", "Original assignment", "direct-history")
        old = message(long, "old")
        (root / "hold-create-receipt").touch()
        binding = group("create", "first")
        assert binding == group("create", "first") == group("create", "different-click")
        wait_for(lambda: sql(provider, "SELECT key FROM creations"), bool)
        assert not posts()
        pending = message("During group creation", "pending")
    (root / "hold-create-receipt").unlink()
    (root / "lose-report-receipt").write_text("Issue 留言 · 2/")
    with start():
        wait_for(lambda: cli("issue", "feishu-group", "#1"), lambda g: g["last_error"] == "send_group_message_failed")
        live = message(long, "concurrent-live")
        assert [p["title"] for p in posts()][:3] == ["Issue 留言", "Issue 留言 · 1/3", "Issue 留言 · 2/3"]
        assert len(posts()) == 3 and not delivered(old) and not delivered(pending) and not delivered(live)

    def expire_second(source):
        # Move the unconfirmed attempt and the matching provider message back
        # together. Any extra POST after restart fails the attempts assertion.
        with sqlite3.connect(ledger) as db:
            seq, attempt = db.execute("""SELECT p.seq,p.attempted_at FROM issue_group_report_parts p
                JOIN issue_group_outbox o ON o.seq=p.seq WHERE source=? AND p.part=2
                AND p.provider_id IS NULL""", (source,)).fetchone()
            assert attempt is not None
            db.execute("UPDATE issue_group_report_parts SET attempted_at=? WHERE seq=? AND part=2", (attempt-7200, seq))
            db.execute("UPDATE issue_group_outbox SET retry_at=0 WHERE seq=?", (seq,))
        with sqlite3.connect(provider) as db:
            row = db.execute("""SELECT p.id FROM posts p JOIN messages m ON m.id=p.id
                WHERE m.text LIKE 'Issue 留言 · 2/%' AND instr(p.content,?)>0""", ("#message-" + source,)).fetchone()
            db.execute("UPDATE messages SET created=created-7200000 WHERE id=?", row)

    expire_second(old)
    (root / "lose-report-receipt").write_text("Issue 留言 · 2/")
    with start():
        wait_for(lambda: delivered(pending), bool, timeout=45)
        wait_for(lambda: sql(ledger, """SELECT 1 FROM issue_group_outbox WHERE source=?
            AND retry_at>0 AND provider_id IS NULL""", live), bool)
        assert len(posts()) == 7
    expire_second(live)
    with start():
        wait_for(lambda: delivered(live), bool, timeout=45)
        assert group("create", "again") == binding
        wire = posts()
        bodies = [p["content"][0][0]["text"] for p in wire]
        assert bodies[0] == "Original assignment" and bodies[4] == "During group creation", bodies[::4]
        assert "".join(bodies[1:4]) == "".join(bodies[5:]) == long
        assert bodies[1:4] == bodies[5:] and len(wire) == 8
        for records, source in ((wire[1:4], old), (wire[5:], live)):
            for record in records:
                assert any(row[0].get("href", "").endswith("#message-" + source) for row in record["content"])
        assert sql(provider, "SELECT count(*) FROM attempts WHERE text LIKE 'Issue 留言 · 2/%'") == [(2,)]
        assert sql(provider, "SELECT count(*) FROM creations") == [(1,)]
        with sqlite3.connect(provider) as db:
            stamp = int(time.time() * 1000)
            db.execute("INSERT INTO messages VALUES(?,?,'user','ou_owner','Owner',?,NULL,'oc_group2')",
                       ("om_topic_root", stamp, "Reply inside this topic."))
            db.execute("INSERT INTO message_meta VALUES(?,?)",
                       ("om_topic_root", json.dumps({"thread_id": "omt_case"})))
    wait_for(lambda: int(time.time()), lambda sec: sec > stamp // 1000)
    with start():
        [(parent,)] = wait_for(lambda: sql(ledger, """SELECT local_id FROM issue_group_inbox
            WHERE provider_id='om_topic_root'"""), bool, timeout=45)
        (root / "lose-report-receipt").write_text("Issue 留言 · 2/")
        quoted = cli("issue", "message", "#1", long, "live-topic", "--reply-to", parent)["message_id"]
        wait_for(lambda: sql(ledger, """SELECT 1 FROM issue_group_outbox WHERE source=?
            AND retry_at>0 AND provider_id IS NULL""", quoted), bool, timeout=45)
    expire_second(quoted)
    with start():
        wait_for(lambda: delivered(quoted), bool, timeout=45)
        assert sql(provider, """SELECT count(*) FROM messages m JOIN posts p ON p.id=m.id
            WHERE m.parent='om_topic_root' AND instr(p.content,?)>0""", "#message-" + quoted) == [(3,)]
        assert sql(provider, "SELECT count(*) FROM attempts WHERE text LIKE 'Issue 留言 · 2/%'") == [(3,)]
        scans = [json.loads(line) for line in (root / "bot-history-requests").read_text().splitlines()]
        assert any(p["container_id_type"] == "thread" and p["container_id"] == "omt_case" for p in scans)
    # The same text fits in one post at the short origin and two at the
    # long origin. Lose an acknowledgement on each side of that boundary.
    boundary = "x" * 14_899
    long_origin = "https://" + "a" * 60 + "." + "b" * 60 + ".example"
    with start(long_origin):
        (root / "lose-report-receipt").write_text("Issue 留言 · 2/")
        split = message(boundary, "origin-split")
        wait_for(lambda: sql(ledger, """SELECT 1 FROM issue_group_outbox WHERE source=?
            AND retry_at>0 AND provider_id IS NULL""", split), bool)
        parts = sql(provider, """SELECT p.id FROM posts p JOIN messages m ON m.id=p.id
            WHERE instr(p.content,?)>0 AND instr(p.content,?)>0 ORDER BY m.rowid""", split, long_origin)
        assert len(parts) == 2
    expire_second(split)
    with start():
        assert wait_for(lambda: delivered(split), bool) == [parts[1]]
        assert sql(ledger, """SELECT p.provider_id FROM issue_group_outbox o
            JOIN issue_group_report_parts p ON p.seq=o.seq WHERE source=? ORDER BY p.part""", split) == parts
        assert len(posts()) == 13
        assert sql(provider, "SELECT count(*) FROM attempts WHERE text LIKE 'Issue 留言 · 2/%'") == [(4,)]

        (root / "lose-report-receipt").write_text("Issue 留言\n")
        single = message(boundary, "origin-single")
        wait_for(lambda: sql(ledger, """SELECT 1 FROM issue_group_outbox WHERE source=?
            AND retry_at>0 AND provider_id IS NULL""", single), bool)
        [(original,)] = sql(provider, "SELECT id FROM posts WHERE instr(content,?)>0", single)
    with start(long_origin):
        assert wait_for(lambda: delivered(single), bool, timeout=45) == [(original,)]
        assert sql(provider, "SELECT count(*),count(DISTINCT key) FROM attempts WHERE instr(text,?)>0", single) == [(2, 1)]
        assert sql(ledger, """SELECT count(*) FROM issue_group_report_parts p JOIN issue_group_outbox o
            ON o.seq=p.seq WHERE source=?""", single) == [(0,)]
        group("stop", "stop")
        message("While stopped", "stopped-note")
        restored = group("create", "resume")
        assert restored != binding
        wait_for(lambda: cli("issue", "feishu-group", "#1"), lambda g: g["state"] == "active")
        assert not sql(ledger, "SELECT 1 FROM issue_group_outbox WHERE binding=?", restored)
        assert len(posts()) == 14


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("server", "cli"):
        parser.add_argument(name, type=lambda p: Path(p).resolve())
    with tempfile.TemporaryDirectory(prefix="tend-group-history-") as directory, fixture_process_lifetime() as fds:
        exercise(parser.parse_args(), Path(directory), fds)
    print("PASS dedicated group history, receipts, restart, order, complete live and historical posts")
