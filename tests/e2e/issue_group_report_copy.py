"""Exercise a formal report and an explicitly posted copy with a separate native final."""
import argparse
import json
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import time

from chat import server, wait_for
from child_windows import expire_child_window
from fixture_sql import sql
from issue_chat import free_port, prepare
from issue_feishu_groups import fixture_process_lifetime, reply_placement, running_runner, setup_provider
from issue_feishu_reports import ORIGIN, PROMPT


def exercise(args, root, fds):
    address = free_port()
    prepare(root, free_port())
    env, provider, config = setup_provider(root, address)
    summary = "Fixture delivery: **check A** passed."
    (root / "report-mirror.txt").write_text(summary)
    (root / "lose-report-receipt").write_text("交付报告")
    ledger = root / "server.sqlite"

    def start():
        return server(args.server, root, env, listen=address, web_origin=ORIGIN, feishu_config=config,
                      github_cli="/bin/false", codebase_cli="/bin/false", pass_fds=fds)

    def cli(*words):
        return json.loads(subprocess.check_output([args.cli, *words], env=env, text=True, timeout=10))

    with running_runner(args.runner, root, env, pass_fds=fds):
        with start():
            wait_for(lambda: cli("runner", "list"), bool)
            original = cli("chat", "send", "main", PROMPT)["message_id"]
            wait_for(lambda: (root / "owner-ready").exists(), bool)
            cli("issue", "feishu-group", "#1", "bind", "oc_group", "fixture-bind")
        with start():
            wait_for(lambda: cli("issue", "feishu-group", "#1")["navigation_pinned"], bool, timeout=45)
            with sqlite3.connect(provider) as db:
                db.execute("INSERT INTO messages VALUES(?,?,'user','ou_member','Ada',?,NULL,'oc_group')",
                           ("om_question", int(time.time() * 1000), "Report on the fixture."))
        time.sleep(1.1)
        with start():
            [(question,)] = wait_for(lambda: sql(ledger, "SELECT local_id FROM issue_group_inbox"
                                                         " WHERE provider_id='om_question'"), bool, timeout=45)
            expire_child_window(root, "issue_message")
            wait_for(lambda: cli("issue", "feishu-group", "#1")["last_error"],
                     lambda error: error == "send_group_message_failed", timeout=50)
            [(progress,)] = sql(ledger, """SELECT out.provider_id FROM issue_group_outbox out
                JOIN issue_messages m ON m.id=out.source JOIN task_runs run ON run.id=m.run_id
                WHERE run.observation->>'$.phase.state'='started' AND m.reply_to=? AND m.text=?""",
                                question, "Supplement: check B also passed.")
            assert sql(provider, "SELECT count(*) FROM messages WHERE id=? AND chat='oc_group'",
                       progress) == [(1,)]
            (root / "finish-report-turn").touch()
        with start():
            [(report, copied, run, attachment)] = wait_for(lambda: sql(ledger, """
                SELECT r.id,m.id,m.run_id,file.artifact_id FROM issue_group_post_decisions d
                JOIN issue_group_outbox post ON post.seq=d.seq AND post.skipped AND post.provider_id IS NULL
                JOIN issue_group_outbox delivery ON delivery.seq=d.report_seq AND delivery.binding=post.binding
                JOIN issue_reports r ON r.id=delivery.source JOIN report_artifacts file ON file.report_id=r.id
                JOIN issue_messages m ON m.id=post.source AND m.text=r.summary
                JOIN runner_operations op ON op.id=r.id AND op.operation->>'run_id'=m.run_id
                WHERE m.reply_to IS NULL AND post.reply_id IS NULL AND delivery.reply_id IS NULL
                AND delivery.provider_id IS NOT NULL"""), bool, timeout=45)
            [(quote_id, quote_receipt)] = wait_for(lambda: sql(ledger, """SELECT m.id,o.provider_id FROM issue_messages m
                JOIN issue_group_outbox o ON o.source=m.id AND NOT o.skipped AND o.provider_id IS NOT NULL
                WHERE m.run_id=? AND m.text=? AND m.reply_to=?""", run, summary, question), bool)
            assert reply_placement(provider, quote_receipt) == [("om_question", 0, None)]
            [(native, primary)] = wait_for(lambda: sql(ledger, """SELECT f.message_id,f.explicit_message_id
                FROM issue_native_replies f JOIN issue_group_outbox o ON o.source=f.message_id
                WHERE f.run_id=? AND o.skipped AND o.provider_id IS NULL""", run), bool, timeout=45)
            assert primary == quote_id
            for unsent in (copied, native):
                assert sql(provider, "SELECT key FROM attempts WHERE instr(text,?)>0", f"#message-{unsent}") == []
            parts = sql(provider, "SELECT text,count(*),count(DISTINCT key) FROM attempts"
                                  " WHERE text LIKE '交付报告%' GROUP BY text ORDER BY min(rowid)")
            assert len(parts) == 2, parts
            body, manifest = parts
            assert summary in body[0] and body[1:] == (2, 1), body
            assert "fixture-evidence.txt" in manifest[0] and manifest[1:] == (1, 1), manifest
            group_posts = sql(provider, "SELECT text FROM messages WHERE chat='oc_group' AND author_type='app'")
            assert sum(summary in text for (text,) in group_posts) == 2
            assert any("fixture-evidence.txt" in text and "交付报告" in text for (text,) in group_posts)
            [(published,)] = wait_for(lambda: sql(ledger, "SELECT message_id FROM issue_report_publications"
                                                          " WHERE report_id=?", report), bool)
            assert sql(ledger, """SELECT m.text,m.reply_to,a.artifact_id FROM chat_messages m
                JOIN chat_artifacts a ON a.message_id=m.id WHERE m.id=? AND m.chat_id='main'""",
                       published) == [(summary, original, attachment)]
            cli("issue", "message", "#1", "Repeat without reporting.", "fixture-next-run")
            [(second,)] = wait_for(lambda: sql(ledger, """SELECT o.provider_id FROM issue_messages m
                JOIN issue_group_outbox o ON o.source=m.id WHERE m.text=? AND m.run_id!=?
                AND o.kind='message_post' AND o.provider_id IS NOT NULL""", summary, run), bool, timeout=45)
            assert summary in sql(provider, "SELECT text FROM messages WHERE chat='oc_group' AND id=?", second)[0][0]
            assert sql(ledger, "SELECT count(*) FROM issue_reports") == [(1,)]

            cli("issue", "feishu-group", "#1", "stop", "finish-manual-binding")
            dedicated = cli("issue", "feishu-group", "#1", "create", "start-dedicated")["binding_id"]
            wait_for(lambda: sql(ledger, """SELECT provider_id FROM issue_group_outbox
                WHERE binding=? AND source=? AND provider_id IS NOT NULL""", dedicated, quote_id), bool, timeout=45)
            [(history_report,)] = wait_for(lambda: sql(ledger, """SELECT provider_id FROM issue_group_outbox
                WHERE binding=? AND source=? AND provider_id IS NOT NULL""", dedicated, report), bool, timeout=45)
            assert history_report != quote_receipt
            assert sql(ledger, """SELECT p.skipped,d.source FROM issue_group_outbox p
                JOIN issue_group_post_decisions c ON c.seq=p.seq JOIN issue_group_outbox d ON d.seq=c.report_seq
                WHERE p.binding=? AND p.source=?""", dedicated, copied) == [(1, report)]
            assert sql(provider, """SELECT count(*) FROM messages m JOIN posts p ON p.id=m.id
                WHERE m.chat='oc_group2' AND instr(m.text,?)>0 AND instr(p.content,?)>0 AND m.parent IS NULL""",
                       summary, "#message-" + quote_id) == [(1,)]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("server", "cli", "runner"):
        parser.add_argument(name, type=lambda path: Path(path).resolve())
    with tempfile.TemporaryDirectory(prefix="tend-report-copy-") as directory, fixture_process_lifetime() as fds:
        exercise(parser.parse_args(), Path(directory), fds)
    print("PASS unquoted report copy dedup, preserved explicit quote, separate native final, file, additional reply, next Run, "
          "lost report receipt and original Chat publication")
