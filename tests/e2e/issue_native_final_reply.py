"""Send the native final once to a real Issue and its simulated bound Feishu group."""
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
from discussions import sql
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

    def timeline():
        return cli("issue", "messages", "#1")["messages"]

    def native_answers():
        return [m for m in timeline() if m.get("native_reply")]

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
            answers = wait_for(native_answers, lambda rows: len(rows) >= 2)
            group_answer = next(m for m in answers if m["id"] != web_answer["id"])
            check_answer(group_answer, group_message["id"], group_body)

        # The provider accepts the group answer but loses its first send receipt.
        with start():
            wait_for(lambda: cli("issue", "feishu-group", "#1")["last_error"],
                     lambda error: error == "send_group_message_failed", timeout=45)
        # Reconcile with the original outbox key after Server restart.
        with start():
            def outgoing(answer):
                return sql(ledger, "SELECT kind,send_key,provider_id,skipped FROM issue_group_outbox WHERE source=?",
                           answer["id"])

            for answer, retries in ((web_answer, 1), (group_answer, 2)):
                [(kind, key, provider_id, skipped)] = wait_for(
                    lambda: outgoing(answer), lambda rows: any(r[2] for r in rows), timeout=45)
                assert (kind, skipped) == ("message_post", 0)
                [(text,)] = sql(provider, "SELECT text FROM messages WHERE id=? AND chat='oc_group'", provider_id)
                assert text == f"{answer['author']}\n{answer['text']}\nhttps://tend.example/issues/1#message-{answer['id']}"
                [(content,)] = sql(provider, "SELECT content FROM posts WHERE id=?", provider_id)
                anchor = f"https://tend.example/issues/1#message-{answer['id']}"
                node = ({"tag": "md", "text": group_body} if answer == group_answer else
                        {"tag": "text", "text": answer["text"], "un_escape": False})
                assert json.loads(content)["zh_cn"] == {
                    "title": answer["author"], "content": [[node], [{"tag": "a", "text": anchor, "href": anchor}]]}
                provider_key = sha256(key.encode()).hexdigest()[:48]
                assert sql(provider, "SELECT key FROM attempts WHERE text=?", text) == [(provider_key,)] * retries
                assert sql(provider, "SELECT count(*) FROM messages WHERE text=?", text) == [(1,)]
            rows = timeline()
            assert sorted(m["id"] for m in rows if m.get("native_reply")) == sorted([
                web_answer["id"], group_answer["id"]])
            assert not any("Checking the fixture." in m["text"] for m in rows)
            assert sql(provider, "SELECT count(*) FROM attempts WHERE text LIKE '%Checking the fixture.%'") == [(0,)]
            assert sql(ledger, "SELECT count(*) FROM issue_reports") == [(0,)]
            assert sql(ledger, "SELECT state FROM issues WHERE id=?", group_answer["issue_id"]) == [("closed",)]

    print("PASS native finals: ordinary Issue Chat and Feishu input, complete body once in Issue and group, no report")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("server", "cli", "runner"):
        parser.add_argument(name, type=lambda path: Path(path).resolve())
    with tempfile.TemporaryDirectory(prefix="tend-issue-native-final-") as directory:
        run(parser.parse_args(), Path(directory))
