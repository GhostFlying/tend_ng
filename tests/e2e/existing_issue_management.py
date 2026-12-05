"""Regression for existing-Issue Telegram management and Runner cross-Issue reads."""
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Event
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import Request, urlopen
import json
import sqlite3

from telegram_issue_topics import Scenario, args_for_test, fixture_process_lifetime, server, sql, telegram, wait_for

import existing_issue_case as fixture


def router_topic(s, tg):
    marker = s.root / "existing-topic-expected"

    def tool_result(line, expected):
        def read_receipt():
            return sql(s.root / "app.sqlite", "SELECT receipt FROM dispatch_receipts WHERE input=?", line)

        prior = read_receipt() if (s.root / "app.sqlite").exists() else []
        marker.write_text(expected)
        sent = s.cli("chat", "send", "main", line)
        receipt = wait_for(read_receipt, lambda rows: bool(rows) and rows != prior)
        result = json.loads(receipt[0][0])
        wait_for(lambda: s.cli("chat", "read", "main")["messages"],
                 lambda rows: any(row.get("reply_to") == sent["message_id"]
                                  and row["text"] == (result.get("topic_url") or result.get("error") or result["state"])
                                  for row in rows))
        return result

    def counts():
        return tuple(sql(s.db, f"SELECT count(*) FROM {table}")[0][0] for table in ("issues", "tasks"))

    with s.start():
        # Record existing history under the CLI's direct origin, not the
        # Router's original Chat. The explicit reference is the target.
        original = s.cli("issue", "create", "Existing Issue with its own history", "--backlog")
        number, issue = original["short_number"], original["issue_id"]
        history = s.cli("issue", "messages", issue)["messages"]
        assert history and any(m["text"] == original["title"] for m in history), history
        before = counts()
        missing = tool_result(f"给 #{number} 单独开 TG 话题", "unavailable")
        assert missing["issue_id"] == issue and missing["state"] == "unbound"
        assert missing["creation_enabled"] is False and "forum_chat_id" in missing["error"]
        assert counts() == before and not tg.topics

    channels = json.loads(s.channels.read_text())
    channels["telegram"]["forum_chat_id"] = tg.forum
    s.channels.write_text(json.dumps(channels))
    release = Event()
    tg.topic_create_gate = release
    with s.start():
        try:
            pending = tool_result(f"给 {issue} 单独开 TG 话题", "in-flight")
            assert pending["issue_id"] == issue and pending["topic_url"] is None
            assert pending["state"] in {"pending", "uncertain"}, pending
            assert sql(s.db, "SELECT count(*) FROM telegram_topic_operations WHERE issue_id=?", issue) == [(1,)]
        finally:
            release.set()
        active = s.topic(f"#{number}")
        assert active["dedicated"] is True and active["topic_url"].startswith("https://t.me/c/")
        # Navigation and title can finish syncing independently of confirmation.
        def binding(row):
            return tuple(row[k] for k in ("issue_id", "state", "dedicated", "message_thread_id", "topic_url"))

        assert binding(tool_result(f"查 #{number} 的 TG 话题", "active")) == binding(active)
        # A separate user message and another reference still use the same topic.
        assert binding(tool_result(f"给 #{number} 单独开 TG 话题", "active")) == binding(active)
        assert binding(s.cli("issue", "telegram-topic", f"#{number}", "create")) == binding(active)
        assert len([c for c in tg.topic_calls if c[0] == "createForumTopic"]) == 1
        assert counts() == before
        assert s.cli("issue", "messages", issue)["messages"] == history
        assert not sql(s.db, "SELECT id FROM tasks WHERE issue_id=?", issue)
    print("PASS Router attaches one Telegram topic to an existing Issue by number or ID, "
          "including unavailable and pending states, with history and Issue/Task counts unchanged")


def runner_reads(s):
    ready = s.root / "runner-read-evidence.json"
    release = s.root / "finish-cross-issue-read"
    with s.start(), s.runner():
        wait_for(lambda: sql(s.db, "SELECT id FROM runners WHERE id='demo-runner'"), bool)
        s.cli("chat", "send", "main", fixture.SOURCE)
        number, source = s.number(fixture.SOURCE)
        ref = f"#{number}"
        published = wait_for(lambda: s.cli("issue", "read", ref).get("reports", []),
                             lambda rows: len(rows) == len(fixture.ORIGINALS), timeout=25)
        assert all(report["text"] == fixture.RELAY for report in published)
        assert sum(len(text.encode()) for text in fixture.ORIGINALS) > 1024 * 1024
        versions = [report["report_id"] for report in published]
        for old, new in zip(versions, versions[1:]):
            assert s.cli("report", "backfill", old, new)["created"]
        [head] = s.cli("issue", "read", ref)["reports"]
        assert head["report_id"] == versions[-1] and len(head["history"]) == len(versions) - 1
        assert not sql(s.db, "SELECT issue_id FROM telegram_issue_topics WHERE issue_id=?", source)
        s.cli("issue", "message", ref, fixture.DISCUSSION)
        wait_for(lambda: s.cli("issue", "messages", ref)["messages"],
                 lambda rows: any(r["text"] == "Final for Source discussion recorded\n\nThe complete fixture answer."
                                  for r in rows))
        before = s.cli("issue", "messages", ref)["messages"]
        (s.root / "runner-read-target.json").write_text(json.dumps(
            {"ref":ref, "id":source, "cli":str(s.args.cli), "versions":versions}))
        reader = s.cli("issue", "create", fixture.READER, "--category", "implementation")["issue_id"]
        try:
            observed = wait_for(lambda: json.loads(ready.read_text()) if ready.exists() else None, bool)
            assert observed["issue_id"] == source
            assert set(observed["reports"]) == {r["report_id"] for r in published}
            wait_for(lambda: s.cli("issue", "read", reader), lambda row: row["title"] == "Reader renamed only itself")
            assert s.cli("issue", "read", ref)["title"] == fixture.SOURCE
            assert s.cli("issue", "messages", ref)["messages"] == before
            [(assignment,)] = sql(s.db, "SELECT current_assignment FROM tasks WHERE issue_id=?", reader)

            def rejected(runner, method, authenticated, status):
                query = urlencode({"issue_id":ref,"section":"reports"})
                url = f"http://{s.address}/api/v1/runners/{runner}/issue-read/{assignment}?{query}"
                headers = {"Authorization":"Bearer " + s.env["TEND_TOKEN"]} if authenticated else {}
                try:
                    with urlopen(Request(url, headers=headers, method=method), timeout=5) as response:
                        raise AssertionError(f"unexpected {response.status}")
                except HTTPError as error:
                    assert error.code == status, error.read()

            rejected("demo-runner", "GET", False, 401)
            rejected("demo-runner", "POST", True, 405)
            rejected("other-runner", "GET", True, 409)
        finally:
            release.touch()
    print("PASS real Runner dynamic call reads another Issue's detail, paged discussion and authored reports "
          "including a revision chain over 1 MiB without exposing TEND_TOKEN or gaining target writes")


def runner_reads_large_publication(s):
    with server(s.args.server, s.root, s.env, listen=s.address, pass_fds=s.pass_fds), s.runner():
        wait_for(lambda: sql(s.db, "SELECT id FROM runners WHERE id='demo-runner'"), bool)
        s.cli("chat", "send", "main", fixture.ATTACHMENT_SOURCE)
        number, _ = s.number(fixture.ATTACHMENT_TITLE)
        ref = f"#{number}"
        earlier, latest = wait_for(lambda: s.cli("issue", "read", ref).get("reports", []),
                                  lambda rows: len(rows) == 2 and bool(rows[1]["artifacts"]), timeout=120)
        assert latest["text"] == fixture.LARGE_RELAY and earlier["text"] == fixture.RELAY
        assert len(latest["artifacts"]) == fixture.ATTACHMENT_COUNT
        assert all(file["available"] for file in latest["artifacts"])
        assert len(json.dumps({**latest, "text":fixture.LARGE_REPORT}, separators=(",", ":")).encode()) > 1024 * 1024
        (s.root / "runner-read-large-target.json").write_text(json.dumps(
            {"ref":ref, "latest":latest["report_id"], "older":earlier["report_id"],
             "artifacts":[file["id"] for file in latest["artifacts"]]}))
        reader = s.cli("issue", "create", fixture.ATTACHMENT_READER, "--category", "implementation")["issue_id"]
        wait_for((s.root / "runner-read-large-original-checked").exists, bool, timeout=35)
        # The relay already omits the shared first artifact, since that was
        # delivered on the same topic by the older report. Remove only the exact
        # mapping to model retained pre-mapping data on this isolated Server.
        with sqlite3.connect(s.db) as db:
            message = latest["message_id"]
            [count] = db.execute("SELECT count(*) FROM chat_artifacts WHERE message_id=?", (message,)).fetchone()
            assert count == fixture.ATTACHMENT_COUNT - 1, count
            assert db.execute("DELETE FROM issue_report_publications WHERE message_id=?", (message,)).rowcount == 1
        (s.root / "runner-read-legacy-ready").touch()
        wait_for((s.root / "runner-read-legacy-part-captured").exists, bool)
        receipt = s.cli("report", "backfill", earlier["report_id"], latest["report_id"],
                        "--new-message", latest["message_id"])
        assert receipt["created"]
        (s.root / "runner-read-backfilled").touch()
        wait_for((s.root / "runner-read-large-passed").exists, bool, timeout=35)
        wait_for(lambda: s.cli("issue", "read", reader)["status"], lambda status: status == "completed")
    print("PASS Runner resumes an oversized report, reads older publications independently, and rejects a stale continuation after legacy backfill")


def main():
    args = args_for_test(__doc__)
    with TemporaryDirectory(prefix="tend-existing-topic-") as tmp, telegram() as tg, fixture_process_lifetime() as fds:
        router_topic(Scenario(args, Path(tmp), tg, fds, forum=False), tg)
    with TemporaryDirectory(prefix="tend-runner-read-") as tmp, telegram() as tg, fixture_process_lifetime() as fds:
        runner_reads(Scenario(args, Path(tmp), tg, fds))
    with TemporaryDirectory(prefix="tend-runner-report-parts-") as tmp, telegram() as tg, fixture_process_lifetime() as fds:
        runner_reads_large_publication(Scenario(args, Path(tmp), tg, fds))


if __name__ == "__main__":
    main()
