"""Verify external conditions, fixed-window deduplication, and original Task resume."""

import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile

from chat import server, wait_for
from issue_chat import TESTS, WEB, free_port, prepare

PULL = "https://github.com/example/guide/pull/82"


def main():
    server_bin, cli_bin, runner_bin = (Path(value).resolve() for value in sys.argv[1:4])
    screenshots = os.environ.get("TEND_CI_WAIT_SCREENSHOTS")
    cancelling = "--cancel" in sys.argv[4:]
    handoff = "--handoff" in sys.argv[4:]
    backlog = "--backlog" in sys.argv[4:]
    with tempfile.TemporaryDirectory(prefix="tend-wait-") as directory:
        root = Path(directory)
        addr = free_port()
        prepare(root, free_port(), "A fixed repository.\n")
        config = json.loads((root / "runner.json").read_text())
        config["agents"][0]["reasoning_effort"] = "low"
        if handoff:
            config["workspace_root"] = str(root / "runner.runs")
        (root / "runner.json").write_text(json.dumps(config))
        mode = root / "wait-mode"
        mode.write_text("pending")
        (root / "delegate-now").touch()
        if backlog:
            (root / "backlog-fixture").touch()
        association = "--association" in sys.argv[4:]
        if association:
            (root / "association-fixture").touch()
        if association or "--attempt" in sys.argv[4:]:
            (root / "attempt-fixture").touch()
        env = {**os.environ, "CODEX_HOME": str(root / "fixture-codex"), "TEND_TOKEN": "wait-fixture", "TEND_URL": f"http://{addr}"}
        server_env = {**env, "GH_TOKEN": "fixture-read-token", "TEND_GITHUB_FIXTURE_DIR": str(root)}

        def cli(*words):
            return json.loads(subprocess.check_output([cli_bin, *words], env=env, timeout=5))

        def sql(db_name, statement, *values):
            with sqlite3.connect(root / f"{db_name}.sqlite") as db:
                return db.execute(statement, values).fetchall()

        def reschedule(observe):
            log = root / "github-reads"
            before = len(log.read_text().splitlines()) if log.exists() else 0
            mode.write_text(observe)
            sql("server", "UPDATE pulls SET due_at = 0 WHERE url = ?", PULL)
            wait_for(lambda: len(log.read_text().splitlines()), lambda count: count > before)
            wait_for(lambda: sql("server", "SELECT due_at > unixepoch() FROM pulls WHERE url = ?", PULL),
                     lambda rows: rows == [(1,)])

        with server(server_bin, root, server_env, listen=addr, github_cli=TESTS / "fixtures/github_cli.py",
                    web_dir=WEB / "dist" if screenshots else None):
            runner = subprocess.Popen([
                runner_bin, "--config", root / "runner.json", "--db", root / "runner.sqlite",
                "--app-server", sys.executable, TESTS / "fixtures/coordination_app_server.py",
                root, "external-wait",
            ], env=env)
            successor = None
            try:
                wait_for(lambda: cli("runner", "list"), bool)
                cli("chat", "send", "main", "Dispatch from Chat.")
                wait_for(lambda: (root / "wait-registration.json").exists(), bool)
                work = json.loads((root / "delegation.json").read_text())["action"]
                issue, task = work["issue_id"], work["task_id"]
                waiting = wait_for(lambda: cli("issue", "read", issue), lambda result: result["status"] == "waiting")
                assert waiting["run"]["phase"]["waiting_for_external"]
                assert sql("runner", "SELECT execution_state, retains_workspace FROM received_assignments WHERE task_id = ?", task) == [
                    ("waiting_external", 1)]
                wait_for(lambda: (root / "isolated-ran").exists(), bool)
                assert not (root / "shared-ran").exists()
                shared = json.loads((root / "siblings.json").read_text())["shared"]["action"]["task_id"]
                assert sql("runner", "SELECT execution_state FROM received_assignments WHERE task_id = ?", shared) == [
                    ("queued",)]
                [root_card] = wait_for(lambda: cli("issue", "list", "--scope=roots")["issues"],
                                       lambda rows: len(rows) == 1 and rows[0]["stage"] == "waiting")
                assert root_card["running"] == 0 and root_card["waiting_for"] == "external"
                wait_for(lambda: cli("pr", "watches", issue), lambda rows: len(rows) == 3)
                # The root card can link a pull that its child Task is waiting on.
                cli("pr", "link", root_card["id"], PULL)
                other_pull = "https://github.com/example/guide/pull/73"
                cli("pr", "link", issue, other_pull)
                [linked] = cli("issue", "list", "--scope=roots")["issues"]
                assert {link["url"] for link in linked["pulls"]} == {PULL, other_pull}
                assert linked["waiting_ci_urls"] == [PULL], linked
                if screenshots:
                    subprocess.run(["node", WEB / "tests/board-ci-wait.mjs"], env=env, check=True, timeout=35)
                [(due,)] = wait_for(lambda: sql("server", "SELECT due_at FROM external_batches WHERE task_id = ?", task), bool)
                assert sql("server", "SELECT count(*) FROM external_deliveries") == [(1,)]

                reschedule("stale")
                assert {watch["state"] for watch in cli("pr", "watches", issue)} == {"active"}
                assert sql("server", "SELECT count(*) FROM external_deliveries") == [(1,)]
                if association:
                    reschedule("association-missing")
                    reschedule("association-missing")
                    sql("server", "UPDATE external_batches SET due_at=0 WHERE task_id=?", task)
                    wait_for(lambda: (root / "association-diagnostic.json").is_file(), bool)
                    wait_for(lambda: cli("issue", "read", issue), lambda row:
                             row["status"] == "waiting" and row["run"]["run_id"] != waiting["run"]["run_id"]
                             and row["run"]["phase"]["waiting_for_external"])
                    assert all(w["state"] == "active" for w in cli("pr", "watches", issue))
                    reschedule("matching")
                    sql("server", "UPDATE external_batches SET due_at=0 WHERE task_id=?", task)
                    wait_for(lambda: (root / "resumed-wait.json").is_file(), bool)
                    ended = wait_for(lambda: cli("issue", "read", issue), lambda row: row["status"] == "completed")
                    assert ended["task_id"] == task
                    assert sql("server", "SELECT count(*) FROM issue_inputs WHERE task_id=? AND payload->>'mode'='wait'", task) == [(2,)]
                    sibling = json.loads((root / "siblings.json").read_text())["shared"]["action"]["issue_id"]
                    wait_for(lambda: cli("issue", "read", sibling), lambda row: row["status"] == "completed")
                    print("PASS original Task receives one missing-association diagnostic and the verified attempt outcome")
                    return
                reschedule("matching")
                [matched] = cli("issue", "list", "--scope=roots")["issues"]
                assert not matched.get("waiting_ci_urls"), matched
                assert sql("server", "SELECT due_at FROM external_batches WHERE task_id = ?", task) == [(due,)]
                assert sql("server", "SELECT count(*) FROM external_deliveries") == [(3,)]
                reschedule("matching")
                assert sql("server", "SELECT count(*) FROM external_deliveries") == [(3,)]
                assert not (root / "resumed-wait.json").exists()
                if backlog:
                    root_issue = root_card["id"]
                    cli("issue", "backlog", root_issue, "park-waiting-tree")
                    wait_for(lambda: sql("server", "SELECT count(*) FROM task_controls WHERE state='pending'"),
                             lambda rows: rows == [(0,)])
                    assert sql("runner", "SELECT execution_state, retains_workspace FROM received_assignments "
                               "WHERE task_id IN (?, ?) ORDER BY task_id", task, shared) == [("cancelled", 0)] * 2
                    assert sql("server", "SELECT count(*) FROM external_batches WHERE task_id = ?", task) == [(0,)]
                    assert sql("server", "SELECT count(*) FROM external_deliveries WHERE released_at IS NOT NULL") == [(3,)]
                    assert sql("server", "SELECT count(*) FROM external_watches "
                               "WHERE task_id = ? AND mode = 'wait' AND state = 'withdrawn'", task) == [(1,)]
                    assert sql("server", "SELECT count(*) FROM task_runs WHERE task_id = ?", task) == [(1,)]
                    file_id = json.loads((root / "fixture-delivery.json").read_text())["operation_id"]
                    assert subprocess.check_output([cli_bin, "artifact", "download", file_id], env=env, timeout=5) == b"A fixture guide.\n"
                    assert (root / "runner.runs" / "workspaces" / root_issue / "repos" / "example" / "guide.txt").is_file()
                    assert not (root / "resumed-wait.json").exists() and not (root / "shared-ran").exists()
                    cli("issue", "message", issue, "Retain this while the tree is parked.", "parked-child-message")
                    assert sql("server", "SELECT count(*) FROM tasks WHERE issue_id = ?", issue) == [(1,)]
                    assert all(card["stage"] == "backlog" for card in cli("issue", "list")["issues"]
                               if card["id"] in (root_issue, issue))
                    print("PASS parking a subtree stops a wait and a queued sibling, releases the retained directory, "
                          "and keeps external evidence and late messages without a new Run")
                    return
                active_db = "runner"
                if handoff:
                    next_config = {**config, "runner_id": "next-runner", "standby": True}
                    next_config.pop("inspect", None)
                    (root / "next.json").write_text(json.dumps(next_config))
                    successor = subprocess.Popen([
                        runner_bin, "--config", root / "next.json", "--db", root / "next.sqlite",
                        "--app-server", sys.executable, TESTS / "fixtures/coordination_app_server.py",
                        root, "external-wait",
                    ], env=env)
                    visible = wait_for(lambda: cli("runner", "list"), lambda records: len(records) == 2)
                    assert {record["profile"]["host_id"] for record in visible} == {"demo-host"}
                    assert cli("server", "upgrade-check", "2")["allowed"]
                    assert len(cli("server", "upgrade-check", "4")["blockers"]) == 2
                    cli("runner", "replace", "demo-runner", "next-runner")
                    moved = wait_for(lambda: cli("issue", "read", issue),
                                     lambda view: view["status"] == "waiting" and
                                     view.get("placement", {}).get("runner_id") == "next-runner")
                    assert moved["task_id"] == task
                    assert runner.wait(timeout=10) == 0
                    assert cli("runner", "retire", "demo-runner")["state"] == "retired"
                    assert [entry["runner_id"] for entry in cli("server", "upgrade-check", "4")["blockers"]] == ["next-runner"]
                    assert sql("runner", "SELECT execution_state FROM received_assignments WHERE task_id = ?", task) == [("handed_off",)]
                    assert sql("next", "SELECT execution_state, retains_workspace FROM received_assignments WHERE task_id = ?", task) == [
                        ("waiting_external", 1)]
                    assert not (root / "shared-ran").exists()
                    active_db = "next"
                    (root / "handoff-happened").touch()

                if cancelling:
                    (root / "cancelled-wait").touch()
                    cli("task", "stop", task, "stop-wait")
                    wait_for(lambda: cli("control", "read", "stop-wait"),
                             lambda command: command["state"] == "stopped")
                    wait_for(lambda: cli("issue", "read", issue), lambda result: result["status"] == "cancelled")
                    sql("server", "UPDATE external_batches SET due_at = 0 WHERE task_id = ?", task)
                    wait_for(lambda: sql("server", "SELECT COUNT(*) FROM external_batches"),
                             lambda rows: rows == [(0,)])
                    wait_for(lambda: (root / "shared-ran").exists(), bool)
                    assert not (root / "resumed-wait.json").exists()
                    assert sql("runner", "SELECT retains_workspace FROM received_assignments WHERE task_id = ?", task) == [(0,)]
                    print("PASS cancelled wait releases the workspace and preserves the stopped Run")
                    return
                sql("server", "UPDATE external_batches SET due_at = 0 WHERE task_id = ?", task)
                wait_for(lambda: (root / "resumed-wait.json").exists(), bool)
                ended = wait_for(lambda: cli("issue", "read", issue), lambda result: result["status"] == "completed")
                assert ended["task_id"] == task and ended["run"]["run_id"] != waiting["run"]["run_id"]
                assert sql(active_db, "SELECT retains_workspace FROM received_assignments WHERE task_id = ?", task) == [(0,)]
                assert sql("server", "SELECT count(DISTINCT run_id) FROM issue_inputs WHERE task_id = ?", task) == [(1,)]
                assert sql("server", "SELECT count(*) FROM issue_inputs WHERE task_id = ?", task) == [(3,)]
                wait_for(lambda: (root / "shared-ran").exists(), bool)
                if handoff:
                    assert ended["placement"]["runner_id"] == "next-runner"
                    prior_runner = sql("server", "SELECT a.runner_id FROM task_runs r JOIN runner_assignments a "
                                       "ON a.id = r.assignment_id WHERE r.id = ?", waiting["run"]["run_id"])
                    assert prior_runner == [("demo-runner",)]
            finally:
                if runner.poll() is None:
                    runner.terminate()
                    runner.wait(timeout=7)
                if successor is not None:
                    successor.terminate()
                    successor.wait(timeout=7)
    print("PASS GitHub waits, old-head rejection, durable coalescing, and original Task resume")


if __name__ == "__main__":
    main()
