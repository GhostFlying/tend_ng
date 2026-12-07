"""Deliver native async messages and finals to Issues and a simulated Feishu group."""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import time

from chat import server, wait_for
from child_windows import expire_child_window
from fixture_sql import sql
from issue_chat import REQUEST, free_port, prepare
from issue_feishu_groups import running_runner, setup_provider


def run(args, root):
    address = free_port()
    prepare(root, free_port())
    env, provider, config = setup_provider(root, address)
    ledger = root / "server.sqlite"
    (root / "native-reply-mode").touch()
    group_body = ("**检查完成**，分支为 `fixture/main`。\n\n"
                  "> 引用先前的核对结果。\n\n[查看记录](https://example.invalid/check)\nOWNER-ANSWER")
    (root / "group-answer.md").write_text(group_body)

    def start():
        return server(args.server, root, env, listen=address, web_origin="https://tend.example",
                      feishu_config=config, github_cli="/bin/false", codebase_cli="/bin/false")

    def cli(*words):
        result = subprocess.run([args.cli, *words], capture_output=True, text=True, env=env, timeout=10)
        assert result.returncode == 0, result.stderr
        return json.loads(result.stdout)

    def timeline(issue="#1"):
        return cli("issue", "messages", issue)["messages"]

    def native_answers():
        return [m for m in timeline() if m.get("native_reply")]

    def matching(text, issue="#1"):
        return [m for m in timeline(issue) if m["text"] == text]

    def run_phase(message):
        [(phase,)] = sql(ledger, "SELECT observation->'phase'->>'state' FROM task_runs WHERE id=?",
                         message["run_id"])
        return phase

    def outgoing(message):
        return sql(ledger, "SELECT kind,send_key,provider_id,skipped FROM issue_group_outbox WHERE source=?",
                   message["id"])

    def check_answer(answer, question_id, expected):
        assert answer["text"] == expected, answer
        assert answer["native_reply"]["primary"] == "native", answer
        assert answer["native_reply"]["user_message_ids"] == [question_id], answer
        assert answer["reply_to"] == question_id, answer
        assert sql(root / "runner.sqlite", """SELECT observation->>'final_reply' FROM run_outbox
                   WHERE observation->>'run_id'=? AND observation->>'final_reply' IS NOT NULL""",
                   answer["run_id"]) == [(answer["text"],)]

    with running_runner(args.runner, root, env):
        with start():
            wait_for(lambda: cli("runner", "list"), bool)
            cli("chat", "send", "main", REQUEST)
            wait_for(lambda: (root / "owner-ready").exists(), bool)
            cli("issue", "feishu-group", "#1", "bind", "oc_group", "fixture-native-bind")
        with start():
            wait_for(lambda: cli("issue", "feishu-group", "#1"), lambda g: g["state"] == "active", timeout=45)
            web = "ordinary Issue Chat question"
            question = cli("issue", "message", "#1", web, "fixture-web-question")["message_id"]
            [web_answer] = wait_for(native_answers, bool)
            check_answer(web_answer, question, f"Final for {web}\n\nThe complete fixture answer.")

            group = "OWNER-ANSWER group question"
            with sqlite3.connect(provider) as db:
                db.execute("INSERT INTO messages VALUES(?,?,'user','ou_owner','Owner',?,NULL,'oc_group')",
                           ("om_fixture_question", int(time.time() * 1000), group))
        # Let the test message enter a whole-second history window, then run the next scan.
        time.sleep(1.1)
        with start():
            group_message = wait_for(lambda: next((m for m in timeline() if m["text"] == group), None),
                                     bool, timeout=45)
            expire_child_window(root, "issue_message")
            [live] = wait_for(lambda: matching("Live native update."), bool)
            assert live["kind"] == "agent" and not live.get("reply_to") and not live.get("native_reply"), live
            [(kind, _, provider_id, skipped)] = wait_for(
                lambda: outgoing(live), lambda rows: any(row[2] for row in rows), timeout=45)
            assert (kind, skipped) == ("message_post", 0)
            [(live_body,)] = sql(provider, "SELECT text FROM messages WHERE id=? AND chat='oc_group'", provider_id)
            assert "Live native update." in live_body
            assert run_phase(live) == "started" and native_answers() == [web_answer], live
            (root / "finish-async-reply").touch()
            answers = wait_for(native_answers, lambda rows: len(rows) >= 2)
            group_answer = next(m for m in answers if m["id"] != web_answer["id"])
            check_answer(group_answer, group_message["id"], group_body)
            assert group_answer["run_id"] == live["run_id"]

        # The provider accepts the group answer but loses its first send receipt.
        with start():
            wait_for(lambda: cli("issue", "feishu-group", "#1")["last_error"],
                     lambda error: error == "send_group_message_failed", timeout=45)
        # Reconcile with the original outbox key after Server restart.
        with start():
            # An externally bound room only receives answers scoped to that room.
            assert not outgoing(web_answer)
            [(kind, key, provider_id, skipped)] = wait_for(
                lambda: outgoing(group_answer), lambda rows: any(r[2] for r in rows), timeout=45)
            assert (kind, skipped) == ("message_post", 0)
            [(text,)] = sql(provider, "SELECT text FROM messages WHERE id=? AND chat='oc_group'", provider_id)
            anchor = f"https://tend.example/issues/1#message-{group_answer['id']}"
            assert text == f"{group_answer['author']}\n{group_body}\n{anchor}"
            [(content,)] = sql(provider, "SELECT content FROM posts WHERE id=?", provider_id)
            assert json.loads(content)["zh_cn"] == {
                "title": group_answer["author"],
                "content": [[{"tag": "md", "text": group_body}], [{"tag": "a", "text": anchor, "href": anchor}]],
            }
            provider_key = sha256(key.encode()).hexdigest()[:48]
            assert sql(provider, "SELECT key FROM attempts WHERE text=?", text) == [(provider_key,)] * 2
            assert sql(provider, "SELECT count(*) FROM messages WHERE text=?", text) == [(1,)]
            rows = timeline()
            assert sorted(m["id"] for m in rows if m.get("native_reply")) == sorted([
                web_answer["id"], group_answer["id"]])
            assert not any("Checking the fixture." in m["text"] for m in rows)
            assert matching("Live native update.") == [live]
            assert sql(provider, "SELECT count(*) FROM messages WHERE text LIKE '%Live native update.%'") == [(1,)]
            assert sql(provider, "SELECT count(*) FROM attempts WHERE text LIKE '%Checking the fixture.%'") == [(0,)]
            assert sql(ledger, "SELECT count(*) FROM issue_reports") == [(0,)]
            assert sql(ledger, "SELECT state FROM issues WHERE id=?", group_answer["issue_id"]) == [("closed",)]

            cli("issue", "message", "#1", "Async failed turn fixture", "fixture-async-failed")
            [before_failure] = wait_for(lambda: matching("Update before failure."), bool)
            assert run_phase(before_failure) == "started"
            (root / "fail-async-reply").touch()
            [snapshot] = wait_for(lambda: matching("Snapshot-only update."), bool)
            assert snapshot["run_id"] == before_failure["run_id"]
            assert matching("Update before failure.") == [before_failure]
            assert sql(ledger, "SELECT observation->'phase'->>'outcome' FROM task_runs WHERE id=?",
                       snapshot["run_id"]) == [("failed",)]
            assert all(answer["run_id"] != snapshot["run_id"] for answer in native_answers())
            failed_attention = "run-failed-" + snapshot["run_id"]
            wait_for(lambda: sql(ledger, "SELECT question_seq FROM attentions WHERE id=?", failed_attention),
                     lambda rows: bool(rows and rows[0][0]), timeout=30)

            parent = cli("issue", "create", "Async parent fixture", "fixture-async-child",
                         "--category", "implementation")["issue_id"]
            [(child,)] = wait_for(lambda: sql(ledger, "SELECT id FROM issues WHERE parent_issue_id=?", parent), bool)
            [child_update] = wait_for(lambda: matching("Child native update.", child), bool)
            assert run_phase(child_update) == "started"
            [(parent_task,)] = sql(ledger, """SELECT q.task_id FROM issue_inputs q JOIN tasks t ON t.id=q.task_id
                WHERE t.issue_id=? AND q.payload->'message'->>'id'=? AND q.run_id IS NULL""", parent, child_update["id"])
            expire_child_window(root, "issue_message", task=parent_task)
            (root / "finish-async-child").touch()
            parent_receipt = root / "async-parent-received.json"
            seen = wait_for(lambda: json.loads(parent_receipt.read_text()) if parent_receipt.exists() else None, bool)
            assert seen["message"]["id"] == child_update["id"] and seen["child_issue_id"] == child, seen

            cli("issue", "message", "#1", "Async interrupt fixture", "fixture-async-interrupt")
            [ready] = wait_for(lambda: matching("Ready for Stop."), bool)
            assert run_phase(ready) == "started"
            [(task,)] = sql(ledger, "SELECT task_id FROM task_runs WHERE id=?", ready["run_id"])
            stop = cli("task", "stop", task, "fixture-stop-during-async")
            assert stop["state"] == "pending"
            wait_for(lambda: cli("control", "read", "fixture-stop-during-async"),
                     lambda control: control["state"] == "stopped")
            [interrupt_live] = matching("Live update during interrupt.")
            [interrupt_snapshot] = matching("Snapshot-only interrupt update.")
            assert {interrupt_live["run_id"], interrupt_snapshot["run_id"]} == {ready["run_id"]}
            assert all(answer["run_id"] != ready["run_id"] for answer in native_answers())
            assert sql(ledger, "SELECT observation->'phase'->>'outcome' FROM task_runs WHERE id=?",
                       ready["run_id"]) == [("cancelled",)]
            assert sql(root / "runner.sqlite", """SELECT record_kind,
                       CASE WHEN record_kind='run' THEN observation->'phase'->>'state' ELSE id END
                       FROM run_outbox WHERE observation->>'run_id'=? AND record_kind IN ('run','operation')
                       ORDER BY rowid""", ready["run_id"]) == [
                ("run", "started"), ("operation", ready["id"]), ("operation", interrupt_live["id"]),
                ("operation", interrupt_snapshot["id"]), ("run", "stopped"),
            ]

    print("PASS native async delivery while active, distinct finals, failed and interrupted turns, and child-to-parent wake")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("server", "cli", "runner"):
        parser.add_argument(name, type=lambda path: Path(path).resolve())
    with tempfile.TemporaryDirectory(prefix="tend-issue-native-final-") as directory:
        run(parser.parse_args(), Path(directory))
