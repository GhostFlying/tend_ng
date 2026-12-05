"""Verify real Runner report tool delivery to a simulated Feishu group."""
import argparse
import hashlib
import json
from pathlib import Path
import sqlite3
import subprocess
import tempfile
from threading import Event
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from chat import lose_first_response, server, wait_for
from fixture_sql import sql
from issue_chat import free_port, prepare
from issue_feishu_groups import runner_command, running_runner, setup_provider

ORIGIN = "https://tend.example"
PROMPT = "Deliver the formal report fixture to the bound Feishu group."
MARKDOWN = "**已核对** `fixture/main` [命名链接](https://example.invalid/result)\n\n> 引用上一条记录。"
CASE = {
    "before": "The baseline report preceded binding.",
    "short": "  A short report.\n第二行 ✅\n",
    "short_rich": MARKDOWN + '\n\n保留文字 <at user_id="all">全部</at>',
    "long": "".join(f"{i:04} **核对** `版本` [详情](https://example.invalid/report) 🧪\n" for i in range(660)),
    "original": "Immutable original, with a non-ASCII line.\n交付验收\n",
    "interrupted": "Will stop this report before the second part.\n" + "跨多段🚦\n" * 5000,
    "after": "This report was accepted after Stop.",
}


def exercise(args, root):
    address = free_port()
    prepare(root, free_port())
    env, provider, config = setup_provider(root, address)
    db = root / "server.sqlite"
    (root / "report-case.json").write_text(json.dumps(CASE))
    (root / "group-counts.json").write_text('{"user_count": "2"}')

    def start():
        return server(args.server, root, env, listen=address, web_origin=ORIGIN,
                      feishu_config=config, github_cli="/bin/false", codebase_cli="/bin/false")

    def cli(*words):
        reply = subprocess.run([args.cli, *words], capture_output=True, text=True, env=env, timeout=10)
        assert reply.returncode == 0, reply.stderr
        return json.loads(reply.stdout)

    def group(*words):
        return cli("issue", "feishu-group", "#1", *words)

    def wait_id(name):
        path = root / f"{name}-receipt"
        return wait_for(lambda: path.read_text() if path.exists() else "", bool)

    def wait_report(name):
        op = wait_id(name)
        wait_for(lambda: sql(db, "SELECT summary FROM issue_reports WHERE id=?", op),
                 lambda rows: rows == [(CASE[name],)])
        return op

    def group_reports():
        return sql(provider, "SELECT chat,text FROM messages WHERE text LIKE '交付报告%' AND instr(text,?)=0 ORDER BY rowid", CASE["before"])

    def quotes():
        messages = cli("issue", "messages", "#1")["messages"]
        return [m for m in messages if m["text"].startswith("Quote ")]

    def raw_quote_inputs():
        return sql(db, "SELECT i.id,i.payload,i.task_id,i.wake_at,i.run_id FROM issue_inputs i"
                       " JOIN issue_group_inbox f ON f.local_id=i.id WHERE f.provider_id LIKE 'om_quote_part_%'"
                       " ORDER BY f.provider_id")

    def download(file, status, logged_in=True):
        headers = {"Authorization": "Bearer " + env["TEND_TOKEN"]} if logged_in else {}
        try:
            with urlopen(Request(f"http://{address}/api/v1/artifacts/{file}", headers=headers), timeout=5) as res:
                assert res.status == status
                return res.read()
        except HTTPError as error:
            assert error.code == status, (error.code, status)
            error.close()

    def receipts(report):
        return sql(db, "SELECT p.part,p.provider_id FROM issue_group_outbox o"
                       " JOIN issue_group_report_parts p ON p.seq=o.seq WHERE o.source=? ORDER BY p.part", report)

    def lose_part(part):
        # Arm the next multipart failure before releasing its tool call.
        # Delivery can start as soon as that operation commits.
        (root / "lose-report-part").write_text(str(part))

    block_upload = Event()
    with lose_first_response(address, drop_when=lambda _: False,
                             block_upload=block_upload.is_set) as (proxy, _):
        runner_env = {**env, "TEND_URL": f"http://{proxy}"}
        with running_runner(args.runner, root, runner_env):
            with start():
                wait_for(lambda: cli("runner", "list"), bool)
                cli("chat", "send", "main", PROMPT)
                before = wait_report("before")
                first = group("create", "formal-report-create")["binding_id"]
                wait_for(group, lambda g: g["navigation_pinned"] and g["chat_id"] == "oc_group2", timeout=45)
                wait_for(lambda: receipts(before), lambda rows: rows and all(pid for _,pid in rows))
                (root / "report-bound").touch()
                short = wait_report("short")
                short_rich = wait_report("short_rich")
                good = wait_id("available")
                wait_for(lambda: sql(db, "SELECT available FROM artifacts WHERE id=?", good),
                         lambda rows: rows == [(1,)])
                block_upload.set()
                [(since,)] = sql(db, "SELECT since_time FROM issue_group_bindings WHERE id=?", first)
                wait_for(lambda: int(time.time()), lambda second: second > since)
                lose_part(2)
                (root / "quote-lost-report").touch()
                (root / "report-has-original").touch()
                long = wait_report("long")
                missing = wait_id("missing")
                assert sql(db, "SELECT available FROM artifacts WHERE id=?", missing) == [(0,)]
                wait_for(group, lambda g: g["last_error"] == "send_group_message_failed", timeout=45)
                initial = group_reports()
                assert len(initial) == 4, initial
                assert initial[0] == ("oc_group2", f"交付报告\n{CASE['short']}\n{ORIGIN}/issues/1")
                assert initial[1] == ("oc_group2", f"交付报告\n{MARKDOWN}\n\n保留文字 全部\n{ORIGIN}/issues/1")
                assert all(chat == "oc_group2" for chat, _ in initial)
                assert initial[-1][1].startswith(f"交付报告 · {long} · 正文 2/")
                short_receipts = receipts(short) + receipts(short_rich)
                assert [part for part, _ in short_receipts] == [1, 1] and all(pid for _, pid in short_receipts)
                for (_, receipt), node in zip(short_receipts, (
                        {"tag": "text", "text": CASE["short"], "un_escape": False},
                        {"tag": "md", "text": MARKDOWN + "\n\n保留文字 全部"}), strict=True):
                    [(content,)] = sql(provider, "SELECT content FROM posts WHERE id=?", receipt)
                    link = ORIGIN + "/issues/1"
                    assert json.loads(content)["zh_cn"] == {
                        "title": "交付报告", "content": [[node], [{"tag": "a", "text": link, "href": link}]]}
                pending = receipts(long)
                assert len(pending) > 2 and pending[0][1] and all(pid is None for _, pid in pending[1:])
            # Restart after the provider has committed the part. Close the
            # previous whole-second window before the new history scan so its
            # checkpoint cannot hide the late-indexed quotes in that window.
            stopped_second = int(time.time())
            wait_for(lambda: int(time.time()), lambda second: second > stopped_second)
            with start():
                before_quotes = wait_for(quotes, lambda rows: len(rows) == 2)
                raw_inputs = raw_quote_inputs()
                assert len(raw_inputs) == 2 and all(row[3] and row[4] is None for row in raw_inputs)
                for m in before_quotes:
                    if m["text"] == "Quote confirmed report part":
                        assert m["feishu_report_quote"] == {
                            "report_id": long, "part": 1, "provider_message_id": pending[0][1]}
                    else:
                        assert "feishu_report_quote" not in m
                wait_for(lambda: receipts(long), lambda rows: rows and all(pid for _, pid in rows), timeout=45)
                confirmed = receipts(long)
                deliveries = group_reports()
                assert deliveries[:len(initial)] == initial and all(chat == "oc_group2" for chat, _ in deliveries)
                for (_, receipt), delivery in zip(short_receipts + confirmed, deliveries, strict=True):
                    assert sql(provider, "SELECT chat,text FROM messages WHERE id=?", receipt) == [delivery]
                assert sql(provider, "SELECT count(*) FROM posts JOIN messages USING(id) WHERE text LIKE '交付报告%'") == [
                    (len(deliveries) + len(receipts(before)),)]
                after_quotes = quotes()
                assert len(after_quotes) == 2
                by_id = {m["id"]: m for m in before_quotes}
                for m in after_quotes:
                    restored = m.pop("feishu_report_quote")
                    previous = by_id[m["id"]].copy()
                    previous.pop("feishu_report_quote", None)
                    part = 1 if m["text"] == "Quote confirmed report part" else 2
                    assert m == previous
                    assert restored == {"report_id": long, "part": part, "provider_message_id": receipts(long)[part - 1][1]}
                assert raw_quote_inputs() == raw_inputs  # No rewrite, reroute, or replacement input.
                entries = [text for _, text in deliveries[2:]]
                *summary, manifest = entries
                chunks = []
                for i, entry in enumerate(summary, start=1):
                    heading, chunk = entry.split("\n", 1)
                    assert heading == f"交付报告 · {long} · 正文 {i}/{len(summary)}"
                    [(content,)] = sql(provider, "SELECT content FROM posts WHERE id=?", confirmed[i - 1][1])
                    assert json.loads(content)["zh_cn"]["content"] == [[{"tag": "md", "text": chunk}]]
                    chunks.append(chunk)
                original = "".join(chunks).encode("utf-8")
                assert original == CASE["long"].encode("utf-8") and len(original) > 15_000
                for token in ("**核对**", "`版本`", "[详情](https://example.invalid/report)"):
                    assert sum(chunk.count(token) for chunk in chunks) == CASE["long"].count(token)
                assert ORIGIN + f"/api/v1/artifacts/{good}" in manifest
                assert '"available.txt" · 原件可用，仅限已有 Tend 下载权限' in manifest
                assert '"missing.txt" · 原件当前不可用' in manifest and missing not in manifest
                assert download(good, 200) == CASE["original"].encode("utf-8")
                download(good, 401, logged_in=False)
                download(missing, 409)
                attempts = sql(provider, "SELECT count(*),count(DISTINCT key) FROM attempts WHERE text LIKE '交付报告%' AND instr(text,?)=0", CASE["before"])
                assert attempts == [(len(deliveries) + 1, len(deliveries))]
                assert sql(provider, "SELECT key,count(*) FROM attempts WHERE text=? GROUP BY key", initial[-1][1])[0][1] == 2
                block_upload.clear()
                wait_for(lambda: sql(db, "SELECT available FROM artifacts WHERE id=?", missing),
                         lambda rows: rows == [(1,)])
                lose_part(1)
                (root / "report-send-interrupted").touch()
                interrupted = wait_report("interrupted")
                wait_for(group, lambda g: g["last_error"] == "send_group_message_failed", timeout=45)
                assert group_reports()[:-1] == deliveries
                assert group_reports()[-1][1].startswith(f"交付报告 · {interrupted} · 正文 1/")
                assert all(pid is None for _, pid in receipts(interrupted))
                assert group("stop", "formal-report-stop")["state"] == "stopped"
                (root / "report-stopped").touch()
                after = wait_report("after")
                assert not sql(db, "SELECT 1 FROM issue_group_outbox WHERE source=?", after)
                quote_log = root / "report-quotes.jsonl"
                wait_for(quote_log.exists, bool)
                task = wait_for(lambda: cli("issue", "read", "#1"), lambda v: v["status"] == "completed")["task_id"]
                [turn] = [json.loads(line) for line in quote_log.read_text().splitlines()]
                assert {input["input_id"] for input in turn} == {row[0] for row in raw_inputs}
                assert len(turn) == 2
                for input in turn:
                    message = input["message"]
                    part = 1 if message["text"] == "Quote confirmed report part" else 2
                    assert message["owner_source"]["origin"] == "feishu_participant"
                    assert message["owner_source"]["message_id"] == f"om_quote_part_{part}"
                    assert message["feishu_report_quote"] == {
                        "report_id": long, "part": part, "provider_message_id": receipts(long)[part - 1][1]}
                stopped_messages = group_reports()
                stopped_attempts = sql(provider, "SELECT key FROM attempts WHERE text LIKE '交付报告%' ORDER BY rowid")

        with start():
            subprocess.run(runner_command(args.runner, root, "--reconcile", task), check=True,
                           env=runner_env, timeout=15)
            assert group()["state"] == "stopped"
            rebound = group("bind", "oc_group", "formal-report-rebind")
            assert rebound["binding_id"] != first
        with start():
            wait_for(group, lambda g: g["state"] == "active" and g["chat_id"] == "oc_group" and not g["navigation_pinned"], timeout=45)
            assert group_reports() == stopped_messages
            assert sql(provider, "SELECT key FROM attempts WHERE text LIKE '交付报告%' ORDER BY rowid") == stopped_attempts
            assert sql(db, "SELECT source FROM issue_group_outbox WHERE kind='report_parts' ORDER BY seq") == [
                (before,), (short,), (short_rich,), (long,), (interrupted,)]
            assert sql(db, "SELECT count(*) FROM issue_reports") == [(6,)]
            assert sql(db, "SELECT provider_id FROM issue_group_inbox ORDER BY provider_id") == [
                ("om_quote_part_1",), ("om_quote_part_2",)]
    print(f"PASS formal Feishu reports: one message per short report, native Markdown and plain text, {len(summary)} full UTF-8 segments"
          f" ({len(original)} bytes, SHA-256 {hashlib.sha256(original).hexdigest()}),"
          " authenticated original and pending attachment, one retry of part 2 after Server restart,"
          " late quote projection without another wake, local tool replay, Runner full reconcile,"
          " stop and rebind without backfill")


def external_scope(args, root):
    address = free_port()
    prepare(root, free_port())
    env, provider, config = setup_provider(root, address)
    config.write_text(json.dumps({**json.loads(config.read_text()), "app_id": "cli_group",
        "intake": {"mode": "webhook", "bot_open_id": "ou_tend", "verification_token": "test-token"}}))
    (root / "collaborative-replies").touch()
    ledger = root / "server.sqlite"

    def cli(*words):
        return json.loads(subprocess.check_output([args.cli, *words], env=env, timeout=15))

    def mention(mid):
        stamp = time.time_ns() // 1_000_000
        with sqlite3.connect(provider) as db:
            db.execute("INSERT INTO messages VALUES(?,?,'user','ou_owner','Owner','review A',NULL,'oc_group')", (mid, stamp))
        event = {"schema": "2.0", "header": {"event_id": mid, "app_id": "cli_group",
                  "token": "test-token", "event_type": "im.message.receive_v1"},
                 "event": {"sender": {"sender_type": "user", "sender_id": {"open_id": "ou_owner"}},
                           "message": {"message_type": "text", "chat_type": "group", "chat_id": "oc_group",
                                       "message_id": mid, "create_time": str(stamp),
                                       "content": '{"text":"review A"}',
                                       "mentions": [{"id": {"open_id": "ou_tend"}}]}}}
        with urlopen(Request(f"http://{address}/api/v1/feishu/group-events", data=json.dumps(event).encode()), timeout=8) as resp:
            assert resp.status == 200

    with server(args.server, root, env, listen=address, web_origin=ORIGIN, feishu_groups_config=config,
                github_cli="/bin/false", codebase_cli="/bin/false"), running_runner(args.runner, root, env):
        wait_for(lambda: cli("runner", "list"),
                 lambda rows: any(agent["category"] == "implementation"
                                  for row in rows for agent in row["profile"]["agents"]))
        issue = cli("issue", "create", "Source-scoped report fixture")["issue_id"]
        wait_for((root / "owner-ready").exists, bool)
        cli("issue", "feishu-group", issue, "bind", "oc_group")
        wait_for(lambda: cli("issue", "feishu-group", issue), lambda row: row["state"] == "active")
        mention("om_external_report")
        posted = lambda: sql(provider, "SELECT parent,chat FROM messages WHERE author_type='app' AND instr(text,'review report A')>0")
        assert wait_for(posted, bool) == [(None, "oc_group")]
        cli("issue", "message", issue, "review A")
        wait_for(lambda: sql(ledger, """SELECT count(*) FROM issue_reports
                    WHERE issue_id=? AND summary='review report A'""", issue), lambda rows: rows == [(2,)])
        assert posted() == [(None, "oc_group")]
        assert sql(ledger, "SELECT count(*) FROM issue_group_outbox WHERE kind='report_parts'") == [(1,)]
        # Prepared v117 replies are the sole exception to plain new sends.
        with sqlite3.connect(ledger) as db:
            db.execute("""INSERT INTO issue_messages(id,issue_id,kind,author,text)
                VALUES('prepared-v115',?,'agent','Fixture','Legacy prepared single')""", (issue,))
            db.execute("""INSERT INTO issue_group_outbox(binding,kind,source,reply_id,single_content,legacy_reply)
                SELECT id,'message','prepared-v115','om_external_report','Legacy prepared single',1
                FROM issue_group_bindings WHERE issue_id=? AND chat_id='oc_group'""", (issue,))
        # Use a normal Issue write to wake the separate sender after fixture setup.
        cli("issue", "message", issue, "Private wake with no group output")
        assert wait_for(lambda: sql(provider, """SELECT m.parent,r.in_thread FROM messages m
                     JOIN reply_requests r USING(id) WHERE m.text='Legacy prepared single'"""), bool) == [
            ("om_external_report", 0)]
        parent = "om_provider_topic"
        text = "Legacy topic single"
        part = "Legacy topic report part"
        with sqlite3.connect(provider) as db:
            db.execute("INSERT INTO messages VALUES(?,?,'user','ou_owner','Owner','Previous topic',NULL,'oc_group')",
                       (parent, time.time_ns() // 1_000_000 - 3_600_000))
            db.execute("INSERT INTO message_meta VALUES(?,?)",
                       (parent, json.dumps({"thread_id": "omt_only_on_provider"})))
        hidden = root / f"hide-location-{parent}"
        hidden.touch()
        with sqlite3.connect(ledger) as db:
            db.execute("""INSERT INTO issue_group_outbox(binding,kind,source,reply_id,reply_thread,single_content,legacy_reply)
                SELECT id,'message','prepared-topic-single',?,?,?,1 FROM issue_group_bindings
                WHERE issue_id=? AND chat_id='oc_group'""", (parent, parent, text, issue))
            db.execute("""INSERT INTO issue_group_outbox(binding,kind,source,reply_id,reply_thread,legacy_reply)
                SELECT id,'report_parts','prepared-topic-report',?,?,1 FROM issue_group_bindings
                WHERE issue_id=? AND chat_id='oc_group'""", (parent, parent, issue))
            wire = json.dumps({"zh_cn": {"title": part, "content": []}})
            db.execute("""INSERT INTO issue_group_report_parts(seq,part,content)
                          SELECT seq,1,? FROM issue_group_outbox WHERE source='prepared-topic-report'""", (wire,))
        cli("issue", "message", issue, "Private wake for legacy topic retry")
        wait_for(lambda: sql(ledger, """SELECT 1 FROM issue_group_outbox
                                        WHERE source='prepared-topic-single' AND retry_at IS NOT NULL"""), bool)
        assert not sql(provider, "SELECT 1 FROM messages WHERE parent=?", parent)
        hidden.unlink()
        cli("issue", "message", issue, "Private wake after parent lookup recovered")
        assert wait_for(lambda: sql(provider, """SELECT m.text,r.in_thread FROM messages m
                        JOIN reply_requests r USING(id) WHERE m.parent=? ORDER BY m.text""", parent),
                        lambda rows: len(rows) == 2, timeout=25) == [(part, 1), (text, 1)]
        assert cli("issue", "feishu-group", issue, "stop", "oc_group")["state"] == "stopped"
        mention("om_after_stop")
        assert not sql(ledger,"SELECT 1 FROM issue_group_inbox WHERE provider_id='om_after_stop'")
    print("PASS source-scoped plain external report and prepared single/multipart legacy topic retries")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("server", "cli", "runner"):
        parser.add_argument(name, type=lambda path: Path(path).resolve())
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="tend-formal-feishu-report-") as directory:
        exercise(args, Path(directory))
    with tempfile.TemporaryDirectory(prefix="tend-external-feishu-report-") as directory:
        external_scope(args, Path(directory))
