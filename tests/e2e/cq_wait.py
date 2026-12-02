"""Drive one real Task through progress, user feedback, restart, retries and two CQ builds."""
import json
import os
from contextlib import ExitStack
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile

from chat import server, wait_for
from issue_chat import TESTS, WEB, free_port, prepare


def exercise(root, server_bin, cli_bin, runner_bin, screenshots):
    prepare(root, free_port())
    address = free_port()
    env = {**os.environ, "TEND_TOKEN": "cq-fixture", "TEND_URL": f"http://{address}",
           "CODEX_HOME": str(root / "home"), "TEND_CQ_FIXTURE": str(root)}
    stage = root / "cq-stage"
    stage.write_text("initial")

    def cli(*args):
        return json.loads(subprocess.check_output([cli_bin, *args], env=env, timeout=8))

    def sql(statement, *args):
        with sqlite3.connect(root / "server.sqlite") as db:
            return db.execute(statement, args).fetchall()

    def services():
        stack = ExitStack()
        stack.enter_context(server(server_bin, root, env, listen=address, cq_cli=TESTS / "fixtures/cq_cli.py",
                                   codebase_cli="/bin/false", web_dir=WEB / "dist" if screenshots else None))
        runner = subprocess.Popen([runner_bin, "--config", root / "runner.json", "--db", root / "runner.sqlite",
                                   "--app-server", sys.executable, TESTS / "fixtures/direct_owner_app_server.py", root], env=env)
        stack.callback(runner.wait, 10)
        stack.callback(runner.terminate)
        return stack

    def check(build, value):
        stage.write_text(value)
        sql("UPDATE cq_polls SET due_at=0 WHERE build=? AND due_at IS NOT NULL", build)
        wait_for(lambda: sql("SELECT due_at IS NULL OR due_at > unixepoch(), last_error FROM cq_polls WHERE build=?", build),
                 lambda rows: rows == [(1, None)])

    def turns():
        return [json.loads(line) for line in (root / "cq-turns").read_text().splitlines()]

    def wait_count(number, state="waiting"):
        wait_for(lambda: cli("issue", "read", issue), lambda view: view["status"] == state and
                 view["task_id"] == task and len(turns()) == number and
                 sql("SELECT count(*) FROM task_runs WHERE task_id=? AND observation->'phase'->>'state'='stopped'",
                     task) == [(number,)])

    with services():
        source = cli("chat", "send", "main", "Watch the two example CQ builds.")["message_id"]
        [issue] = wait_for(lambda: next((row.get("issue_ids") for row in cli("chat", "read", "main")["messages"]
                                        if row["id"] == source), None), bool)
        task = wait_for(lambda: cli("issue", "read", issue), lambda view: view["status"] == "waiting")["task_id"]
        wait_for(lambda: sql("SELECT due_at-unixepoch() FROM cq_polls"), lambda rows: rows and 570 < rows[0][0] <= 600)
        cli("pr", "link", issue, "https://code.byted.org/example/guide/merge_requests/99")
        check("71", "first")
        wait_count(2)
        assert turns()[1][1][0]["fact"]["check"] == "lint"
        cli("issue", "message", issue, "Keep observing the same build.")
        wait_count(3)
        assert turns()[2][1][0]["message"]["text"] == "Keep observing the same build."

    with services():
        check("71", "first")
        assert sql("SELECT count(*) FROM external_deliveries") == [(1,)] and len(turns()) == 3
        check("71", "later")
        wait_count(4)
        check("71", "retry")
        wait_count(5)
        if screenshots:
            subprocess.run(["node", WEB / "tests/cq-wait.mjs", issue, screenshots], env=env, check=True, timeout=45)
        check("71", "finished")
        wait_for(lambda: sql("SELECT count(*) FROM cq_polls WHERE build='72'"), lambda rows: rows == [(1,)])
        wait_count(7)
        check("72", "next-finished")
        wait_count(8)
        wait_for(lambda: sql("SELECT due_at>unixepoch() FROM cq_polls WHERE build='73'"), lambda rows: rows == [(1,)])
        stage.write_text("hold")
        sql("UPDATE cq_polls SET due_at=0 WHERE build='73'")
        wait_for(lambda: (root / "cq-in-flight").exists(), bool)
        cli("issue", "message", issue, "Stop observing this build.")
        wait_count(9, "completed")
        (root / "cq-continue").touch()
        wait_for(lambda: (root / "cq-held-read-returned").exists(), bool)
        assert not (root / "cq-last-read").exists()
        facts = [item["fact"] for _, batch in turns() for item in batch if item["kind"] == "external_fact"]
        assert [(fact["run_id"], fact["state"], (fact.get("cq_node") or {}).get("node_run_id"))
                for fact in facts] == [("71", "node_failure", 101), ("71", "node_failure", 102),
                                      ("71", "node_failure", 103), ("71", "failure", None),
                                      ("72", "node_failure", 101), ("72", "success", None)]
        assert all(fact["head_sha"] is None for fact in facts)
        assert [fact["cq_node"]["tested_sha"] for fact in facts if fact.get("cq_node")] == ["a"*40]*3 + ["b"*40]
        assert {owner for owner, _ in turns()} == {task}
        assert sql("SELECT count(*) FROM cq_polls WHERE due_at IS NOT NULL") == [(0,)]
        assert sql("SELECT count(*) FROM external_facts WHERE fact->>'run_id'='73'") == [(0,)]
        assert all(json.loads(line)[3] in {"71","72","73","example/guide"} for line in (root / "cq-reads").read_text().splitlines())
    print("PASS scoped 600s CQ polling, no unchanged wake, partial failures, user feedback, same Task across restarts, attempts and terminal results")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="tend-cq-") as directory:
        exercise(Path(directory), *(Path(binary).resolve() for binary in sys.argv[1:4]),
                 str(Path(sys.argv[4]).resolve()) if len(sys.argv) > 4 else None)
