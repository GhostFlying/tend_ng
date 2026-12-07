"""Check scheduled Runs and navigation using real Tend binaries and only a synthetic Feishu group."""
import argparse
from contextlib import contextmanager
import json
from pathlib import Path
import sqlite3
import tempfile
import time

from chat import server, wait_for
from fixture_sql import sql
from issue_feishu_groups import fixture_process_lifetime, setup_provider
from issue_title import Fixture, TESTS
import issue_group_schedule_app_server as sample

PULL = "https://github.com/example/fixture/pull/348"
ORIGIN = "https://tend.example"


def exercise(args, root, fds):
    f = Fixture(args, root, TESTS / "fixtures/issue_group_schedule_app_server.py")
    f.env, provider, config = setup_provider(root, f.address)
    f.env["PYTHONDONTWRITEBYTECODE"] = "1"
    (root / "realtime-group-mode").touch()

    @contextmanager
    def start():
        with server(args.server, root, f.env, listen=f.address, web_origin=ORIGIN, router_name="Tend",
                    router_fixture=f.app_fixture, feishu_config=config, github_cli="/bin/false",
                    codebase_cli="/bin/false", pass_fds=fds):
            yield

    def nav():
        [(mid, content, pinned)] = f.sql(
            "SELECT nav_id,nav_text,pinned FROM issue_group_bindings WHERE id=?", binding)
        return mid, content, pinned

    def nav_writes():
        return (
            sql(provider, "SELECT message_id FROM navigation_pins ORDER BY rowid"),
            sql(provider, "SELECT path FROM calls WHERE method='PUT' AND path LIKE '%/messages/om_%' ORDER BY rowid"),
            sql(provider, "SELECT key,text FROM attempts WHERE text LIKE 'Tend #1 · %' ORDER BY rowid"),
        )

    def room_posts():
        return sql(provider, """SELECT m.id,m.parent,m.text FROM messages m JOIN posts p ON p.id=m.id
                   WHERE chat='oc_group2' ORDER BY m.rowid""")

    def legacy(mid, content, *, seed_eight=False):
        # Model the historical ledger without needing to replay production side effects.
        with sqlite3.connect(provider) as db:
            if seed_eight:
                for n in range(2, 10):
                    db.execute("INSERT INTO messages VALUES(?,?,'app','cli_group','Tend',?,NULL,'oc_group2')",
                               (f"om_old_{n}", int(time.time() * 1000), content))
            else:
                db.execute("UPDATE messages SET text=? WHERE id=?", (content, mid))
        with sqlite3.connect(root / "server.sqlite") as db:
            if seed_eight:
                db.executemany("INSERT INTO issue_group_navigation VALUES(?,?)",
                               ((binding, f"om_old_{n}") for n in range(2, 10)))
            db.execute("UPDATE issue_group_bindings SET nav_id=?,nav_text=?,pinned=1 WHERE id=?",
                       (mid, content, binding))

    stable = f"Tend #1 · {sample.TITLE}\n{ORIGIN}/issues/1\n{PULL}"
    old = f"Tend #1 · {sample.TITLE}\n{ORIGIN}/issues/1\n进行中\n{PULL}"
    with start(), f.run():
        f.owners_ready()
        f.settled_router(f.send(sample.TITLE))
        issue = f.read("scheduled-issue.json")
        flags = {s["id"]:s["group_notify"] for s in f.cli("issue", "schedules", issue)}
        assert flags == {sample.BRIEF: True, sample.QUIET: False}, flags
        f.cli("pr", "link", issue, PULL, "fixture-pr")
        binding = f.cli("issue", "feishu-group", issue, "create", "fixture-room")["binding_id"]
        # Inspect the durable Telegram outbox alongside the live Feishu fixture.
        with sqlite3.connect(root / "server.sqlite") as db:
            db.execute("INSERT INTO main_channel_bindings(id,platform,enabled) VALUES('tg','telegram',1)")
            db.execute("""INSERT INTO telegram_issue_topics(issue_id,channel,chat_id,thread,dedicated,create_state)
                          VALUES(?,'tg',-100,17,1,'confirmed')""", (issue,))
        first, _, _ = wait_for(nav, lambda row: row[1:] == (stable, 1), timeout=30)
        assert tuple(map(len, nav_writes())) == (1, 0, 1), nav_writes()
        wait_for(lambda: f.sql("""SELECT 1 FROM issue_group_outbox WHERE binding=?
                                  AND NOT skipped AND provider_id IS NULL""", binding), lambda rows: not rows)

    legacy("om_old_9", old, seed_eight=True)
    assert f.sql("SELECT count(*) FROM issue_group_navigation WHERE binding=?", binding) == [(9,)]
    (root / "deny-navigation-edit").write_text("om_old_9")
    with start(), f.run():
        f.owners_ready()
        current, _, _ = wait_for(nav, lambda row: row[1:] == (stable, 1), timeout=30)
        assert current not in (first, "om_old_9")
        writes = nav_writes()
        assert tuple(map(len, writes)) == (2, 1, 2), writes
        assert writes[0][-1] == (current,) and writes[1][-1][0].endswith("/om_old_9"), writes
        before = room_posts()

        def round_(case, expected, *, lose=False):
            prior = room_posts()
            f.settled_router(f.send("Run " + case))
            task = f.read(f"{case}-assignment.json")["task_id"]
            if case == "report":
                assert f.sql("SELECT state,notify FROM schedule_occurrences WHERE task_id=?", task) == [
                    ("admitted", "each")]
                f.settled_router(f.send("Notify exceptions"))
                assert f.sql("SELECT notify FROM schedule_occurrences WHERE task_id=?", task) == [
                    ("exceptions",)]
                chat_before_report = f.sql("SELECT id FROM chat_messages WHERE chat_id='main' ORDER BY seq")
                f.gate("allow-report")
            if case in ("report", "failed-report"):
                report = f.read(f"{case}-report.json")
                wait_for(lambda: f.sql("SELECT provider_id FROM issue_group_outbox WHERE source=?", report),
                         lambda rows: rows == [(None,)])
            else:
                report = None
            [(run,)] = wait_for(lambda: f.sql("SELECT id FROM task_runs WHERE task_id=?", task), bool)
            wait_for(lambda: f.sql("SELECT 1 FROM issue_run_commentary WHERE run_id=?", run), bool)
            assert room_posts() == prior, "opted-in Runs do not publish start bubbles or reports before stop"
            if lose:
                (root / "lose-report-receipt").write_text("定时运行结果")
            f.gate("finish-" + case)
            expected_outcome = "failed" if case in ("failure", "failed-report") else "completed"
            wait_for(lambda: f.sql("SELECT observation->>'$.phase.outcome' FROM task_runs WHERE id=?", run),
                     lambda rows: rows == [(expected_outcome,)])
            done = wait_for(lambda: f.sql("""SELECT skipped,provider_id FROM issue_group_outbox
                WHERE kind='scheduled_run' AND source=?""", run),
                lambda rows: rows and (rows[0][0] or rows[0][1]), timeout=30)
            if report:
                assert done == [(1, None)], done
                wait_for(lambda: f.sql("SELECT provider_id FROM issue_group_outbox WHERE source=?", report),
                         lambda rows: rows[0][0])
                assert f.sql("""SELECT kind FROM telegram_issue_outbox WHERE issue=? AND source=?""",
                             issue, report) == [("report_parts",)]
                if case == "report":
                    entries = f.cli("issue", "activity", issue)["delivery_entries"]
                    assert any(e["event"]["fact"].get("report") == report
                               and e["event"]["fact"]["summary"] == expected for e in entries if e.get("event"))
                    assert not f.sql("SELECT 1 FROM router_inputs WHERE report_id=?", report)
                    assert f.sql("SELECT id FROM chat_messages WHERE chat_id='main' ORDER BY seq") == chat_before_report
                else:
                    expected_reply = "Business report · failed-report · inline `TEND_NO_UPDATE` stays."
                    wait_for(lambda: f.sql("""SELECT m.text FROM issue_report_publications p
                                               JOIN chat_messages m ON m.id=p.message_id WHERE p.report_id=?""",
                                           report), lambda rows: rows == [(expected_reply,)])
            elif case == "native":
                assert done == [(1, None)], done
                wait_for(lambda: len(room_posts()), lambda n: n > len(prior))
            else:
                assert done[0][1] is not None and not done[0][0], done
            f.reconcile(task)
            after = room_posts()
            assert after[:len(prior)] == prior and len(after) == len(prior) + 1, after[len(prior):]
            mid, parent, text = after[-1]
            assert parent is None and expected in text, after[-1]
            if lose:
                assert len(sql(provider, "SELECT text FROM attempts WHERE key=?", mid.removeprefix("om_"))) == 2
            assert not f.sql("SELECT 1 FROM issue_group_progress WHERE run_id=?", run)
            assert nav() == (current, stable, 1) and nav_writes() == writes
            return run

        first_run = round_("silent", "本轮 Run 已结束", lose=True)
        failed_run = round_("failure", "本轮 Run 执行失败")
        round_("report", "Business report · report")
        three = room_posts()[len(before):]
        assert len(three) == 3 and first_run in three[0][2] and failed_run in three[1][2], three
        print("PASS nine old IDs, one conversion, three independent Runs, failed outcome, result reuse, and lost/replayed receipts")
        f.settled_router(f.send("Notify each"))
        assert {s["id"]: s["notify"] for s in f.cli("issue", "schedules", issue)}[sample.BRIEF] == "each"
        round_("failed-report", "本轮 Run 执行失败")
        assert "Business report · failed-report" in room_posts()[-1][2]
        round_("native", "Native scheduled result.")
        # An opt-out still uses the pre-existing native-progress rules. The
        # terminal fallback itself must never be queued for that schedule.
        f.settled_router(f.send("Run quiet"))
        quiet = f.read("quiet-assignment.json")["task_id"]
        f.gate("finish-quiet")
        wait_for(lambda: f.sql("SELECT status FROM tasks WHERE id=?", quiet), lambda rows: rows == [("completed",)])
        assert not f.sql("""SELECT 1 FROM issue_group_outbox o JOIN task_runs r ON r.id=o.source
                            WHERE o.kind='scheduled_run' AND r.task_id=?""", quiet)

    # Existing cards that are editable keep both their ID and their pin.
    legacy(current, old)
    with start():
        wait_for(nav, lambda row: row == (current, stable, 1), timeout=30)
        updated = nav_writes()
        assert updated[0] == writes[0] and updated[2] == writes[2] and len(updated[1]) == len(writes[1]) + 1
        # Delete after this process already checked ownership. Recovery must
        # work through live periodic reconciliation, not only startup.
        with sqlite3.connect(provider) as db:
            db.execute("DELETE FROM messages WHERE id=?", (current,))
        found, _, _ = wait_for(nav, lambda row: row[0] != current and row[1:] == (stable, 1), timeout=45)
        recovered = nav_writes()
        assert recovered[0] == updated[0] + [(found,)]
        assert recovered[1] == updated[1] and len(recovered[2]) == len(updated[2]) + 1
    print("PASS native and failed report reuse, opt-out, healthy in-place edit, and genuinely deleted navigation recovery")
    with start(), f.run():
        f.owners_ready()
        def question(id_):
            return f.sql("""SELECT a.question_seq FROM attentions a JOIN chat_messages m ON m.seq=a.question_seq
                            WHERE a.id=? AND m.chat_id='main'""", id_)

        f.settled_router(f.send("Notify exceptions"))
        f.settled_router(f.send("Run " + sample.QUIET_FAILURE))
        failed = f.read(f"{sample.QUIET_FAILURE}-assignment.json")["task_id"]
        [(run_id,)] = wait_for(lambda: f.sql("""SELECT id FROM task_runs
            WHERE task_id=? AND observation->>'turn_id' IS NOT NULL""", failed), bool)
        f.gate(f"finish-{sample.QUIET_FAILURE}")
        wait_for(lambda: f.sql("SELECT state,notify FROM schedule_occurrences WHERE task_id=?", failed),
                 lambda rows: rows == [("failed", "exceptions")])
        [(activity_seq,)] = f.sql("""SELECT seq FROM issue_activity
                                     WHERE issue_id=? AND task_id=? AND current='failed'""", issue, failed)
        notices = f.request("/api/v1/chats/main/notifications")["activities"]
        assert any(a["seq"] == activity_seq and a["task_id"] == failed and a["current"] == "failed"
                   for a in notices)
        wait_for(lambda: room_posts(), lambda posts: any(
            run_id in text and "本轮 Run 执行失败" in text for _, _, text in posts))

        def no_automatic_attention():
            assert not f.sql("SELECT 1 FROM attentions WHERE id=?", f"run-failed-{run_id}")
            assert not f.sql("SELECT 1 FROM router_inputs WHERE attention_id=?", f"run-failed-{run_id}")

        no_automatic_attention()

        f.settled_router(f.send("Run decisions"))
        facts = f.read("decisions.json")
        assert f.read("decisions-assignment.json")["task_id"] != failed
        no_automatic_attention()
        f.gate("finish-decisions")
        wait_for(lambda: question(facts["plain"]), bool)
        for report, attention in (facts["stage"], facts["proposal"]):
            [(question_seq,)] = wait_for(lambda: question(attention), bool)
            assert f.sql("""SELECT m.seq< ? FROM issue_report_publications p JOIN chat_messages m ON m.id=p.message_id
                            WHERE p.report_id=? AND m.chat_id='main'""", question_seq, report) == [(1,)]
            assert f.sql("""SELECT report.seq<question.seq FROM router_inputs report,router_inputs question
                            WHERE report.report_id=? AND question.attention_id=?""", report, attention) == [(1,)]
    print("PASS live notify changes, quiet room/Issue reports, and report-dependent Main Chat Attentions")


def navigation_probe_isolation(args, root, fds):
    root.mkdir()
    f = Fixture(args, root, TESTS / "fixtures/issue_group_schedule_app_server.py")
    f.env, provider, config = setup_provider(root, f.address)
    f.env["PYTHONDONTWRITEBYTECODE"] = "1"
    (root / "realtime-group-mode").touch()

    def start():
        return server(args.server, root, f.env, listen=f.address, web_origin=ORIGIN, router_name="Tend",
                      router_fixture=f.app_fixture, feishu_config=config, github_cli="/bin/false",
                      codebase_cli="/bin/false", pass_fds=fds)

    def create(title):
        issue = f.cli("issue", "create", title, "--backlog", "--feishu-group")["issue_id"]
        [(mid, chat)] = wait_for(lambda: f.sql("""SELECT nav_id,chat_id FROM issue_group_bindings
            WHERE issue_id=? AND pinned=1 AND synced_title LIKE ?""", issue, f"% {title} · Tend"), bool)
        return issue, mid, chat

    with start():
        _, held_nav, held_chat = create("Slow navigation fixture")
        other, _, other_chat = create("Responsive fixture")
    gate = root / f"hold-navigation-read-{held_nav}"
    reading = root / f"navigation-reading-{held_nav}"
    gate.touch()
    with start():
        try:
            started = float(wait_for(lambda: reading.read_text() if reading.exists() else "", bool))
            f.cli("issue", "rename", other, "Responsive fixture renamed")
            # This must reach the provider before the first room's 4s probe
            # can time out, while the held provider call is still waiting.
            wait_for(lambda: sql(provider, """SELECT 1 FROM title_history WHERE chat=? AND method='PUT'
                AND name LIKE '% Responsive fixture renamed · Tend'""", other_chat), bool,
                timeout=max(.05, started + 3.4 - time.monotonic()))
            delay = time.monotonic() - started
            assert delay < 3.4
        finally:
            gate.unlink()
        assert sql(provider, """SELECT p.message_id FROM navigation_pins p JOIN messages m ON m.id=p.message_id
            WHERE m.chat=?""", held_chat) == [(held_nav,)]
    print(f"PASS another dedicated room renames after {delay:.2f}s while a healthy navigation probe is held")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("server", "cli", "runner"):
        parser.add_argument(arg, type=lambda path: Path(path).resolve())
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="tend-schedule-group-") as directory:
        with fixture_process_lifetime() as pass_fds:
            navigation_probe_isolation(args, Path(directory) / "probe", pass_fds)
            exercise(args, Path(directory), pass_fds)
