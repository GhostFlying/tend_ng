"""A single-slot, offline TTP stand-in. Only the resumed Owner reads its status."""
from contextlib import ExitStack, closing, contextmanager
from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile

from chat import lose_first_response, server, wait_for
from issue_chat import TESTS, free_port, prepare


def cached_guidance(path, version):
    if not path.exists():
        return []
    with closing(sqlite3.connect(path)) as connection:
        # The Runner opens the file before creating the schema.
        if not connection.execute("SELECT 1 FROM sqlite_schema WHERE type='table' AND name='edits'").fetchone():
            return []
        return connection.execute("SELECT guidance FROM edits WHERE repo='example' AND version=?", (version,)).fetchall()


def exercise(root, server_bin, cli_bin, runner_bin):
    prepare(root, free_port())
    address = free_port()
    env = {**os.environ, "TEND_TOKEN": "timer-fixture", "TEND_URL": f"http://{address}",
           "CODEX_HOME": str(root / "home"), "TEND_AGENT_CONFIG_RELOAD_SECONDS": "1"}
    config = json.loads((root / "runner.json").read_text())
    config["repos"].append({"id": "late", "path": "late"})
    subprocess.run(["git", "clone", "--quiet", root / "source", root / "late"], check=True)
    guidance = root / "server.repo-guidance.json"
    config["workspace_root"] = str(root / "runner.runs")
    (root / "runner.json").write_text(json.dumps(config))
    successor = {**config, "runner_id": "next-runner", "standby": True}
    successor.pop("inspect")
    (root / "next.json").write_text(json.dumps(successor))
    deadline = datetime.now(timezone(timedelta(hours=8))).replace(microsecond=0) + timedelta(days=7)
    (root / "deadline").write_text(deadline.isoformat())
    (root / "ttp-status").write_text("pending")

    def serve(**options):
        return server(server_bin, root, env, listen=address, **options)

    @contextmanager
    def runner(name, url=None):
        process = subprocess.Popen([runner_bin, "--config", root / f"{name}.json",
                                    "--db", root / f"{name}.sqlite", "--app-server",
                                    sys.executable, TESTS / "fixtures/timer_app_server.py", root],
                                   env={**env, "TEND_URL": url or env["TEND_URL"]})
        try:
            yield process
        finally:
            process.terminate()
            process.wait(10)

    def cli(*args):
        return json.loads(subprocess.check_output([cli_bin, *args], env=env, timeout=8))

    def sql(db, query, *args):
        with sqlite3.connect(root / f"{db}.sqlite") as connection:
            return connection.execute(query, args).fetchall()

    def dispatch(text):
        source = cli("chat", "send", "main", text)["message_id"]
        [issue] = wait_for(lambda: next((row.get("issue_ids") for row in cli("chat", "read", "main")["messages"]
                                        if row["id"] == source), None), bool)
        return issue

    def board(issue):
        return next(card for card in cli("issue", "list", "--scope=roots")["issues"] if card["id"] == issue)

    def turns():
        return [json.loads(line) for line in (root / "timer-turns").read_text().splitlines()]

    def waiting(count):
        def stopped_turn(view):
            if view["status"] != "waiting" or len(turns()) != count:
                return False
            run = view["run"]
            if not run["phase"].get("waiting_for_external"):
                return False
            # The Issue read may still describe the previous waiting Run.
            runs = sql("server", "SELECT id FROM task_runs WHERE task_id=? ORDER BY rowid", task)
            return len(runs) == count and runs[-1] == (run["run_id"],)

        wait_for(lambda: cli("issue", "read", issue), stopped_turn)

    def timer_states():
        return sql("server", "SELECT state FROM owner_timers WHERE task_id=? ORDER BY rowid", task)

    def registration_ack(reply):
        ids = reply.get("confirmed_operations", [])
        return bool(ids and sql("server", "SELECT 1 FROM owner_timers WHERE id IN (SELECT value FROM json_each(?))",
                                json.dumps(ids)))

    def queue_without_steer(reply):
        for item in reply.get("inputs", []):
            if item.get("message", {}).get("text") == "Finish the cancellation record.":
                item.pop("steer_run_id", None)
        return reply

    # Restore a consistent Server snapshot while retaining the real Host cache.
    def backup(source, destination):
        with closing(sqlite3.connect(root / source)) as src, closing(sqlite3.connect(root / destination)) as dst:
            src.backup(dst)

    with serve():
        backup("server.sqlite", "before-guidance.sqlite")
    guidance.write_text(json.dumps({"repositories": {"example": "Abandoned fixture note"}}))
    with serve(), runner("runner"):
        [(abandoned,)] = wait_for(lambda: sql("server", "SELECT id FROM repo_guidance_snapshots WHERE seq=1"), bool)
        cache = root / "runner.runs/.tend-host/demo-host/repo-guidance.sqlite"
        wait_for(lambda: cached_guidance(cache, abandoned), lambda rows: rows == [("Abandoned fixture note",)])
    backup("before-guidance.sqlite", "server.sqlite")
    guidance.write_text(json.dumps({"repositories": {"example": "First fixture note", "late": "Old late note"}}))
    with serve(), ExitStack() as runners:
        proxy, registrations = runners.enter_context(lose_first_response(
            address, registration_ack, rewrite_reply=queue_without_steer))
        [(restored,)] = sql("server", "SELECT id FROM repo_guidance_snapshots WHERE seq=1")
        assert restored != abandoned
        (root / "original-guidance-version").write_text(restored)
        first = runners.enter_context(runner("runner", f"http://{proxy}"))
        issue = dispatch("Schedule a bounded check of the fixture TTP review.")
        wait_for(lambda: (root / "timer-receipt").exists(), bool)
        watch = (root / "timer-receipt").read_text()
        task = cli("issue", "read", issue)["task_id"]
        wait_for(lambda: sql("server", "SELECT deadline_ms FROM owner_timers WHERE id=?", watch),
                 lambda rows: rows == [(int(deadline.timestamp()) * 1000,)])
        assert board(issue)["stage"] == "in_progress"
        (root / "end-registration").touch()
        waiting(1)
        assert sum(watch in reply.get("confirmed_operations", []) for _, _, reply in registrations) >= 2
        cli("issue", "message", issue, "Keep the scheduled check.")
        waiting(2)
        assert [item["kind"] for item in turns()[1][3]] == ["issue_message"]
        assert timer_states() == [("active",)]
        guidance.write_text(json.dumps({"repositories": {"example": "Second fixture note", "late": "New late note"}}))
        [(updated,)] = wait_for(lambda: sql("server", "SELECT id FROM repo_guidance_snapshots WHERE seq=2"), bool)
        (root / "updated-guidance-version").write_text(updated)
        probe = dispatch("Use the slot while the fixture TTP review waits.")
        wait_for(lambda: (root / "slot-started").exists(), bool)
        probe_task = cli("issue", "read", probe)["task_id"]
        wait_for(lambda: sql("runner", "SELECT count(*) FROM local_issue_inputs WHERE child_issue_id=? AND "
                             "run_id IS NULL AND payload->>'kind'='timer_due'", probe), lambda rows: rows == [(1,)])
        card = board(issue)
        assert (card["stage"], card["running"], card["waiting_for"]) == ("waiting", 0, "external")
        wait_for(lambda: board(probe)["stage"], lambda stage: stage == "in_progress")
        assert sql("runner", "SELECT execution_state,retains_workspace FROM received_assignments WHERE task_id=?",
                   task) == [("waiting_external", 1)]
        note = cli("issue", "message", probe, "Finish the cancellation record.")["message_id"]
        wait_for(lambda: sql("runner", "SELECT run_id FROM local_issue_inputs WHERE id=?", note),
                 lambda rows: rows == [(None,)])
        cli("issue", "message", issue, "Keep this note through handoff.")
        wait_for(lambda: sql("runner", "SELECT execution_state FROM received_assignments WHERE task_id=?", task),
                 lambda rows: rows == [("queued",)])
        proxy, _ = runners.enter_context(lose_first_response(
            address, lambda _: False, rewrite_reply=lambda reply: {**reply, "inputs": [
                item for item in reply.get("inputs", []) if item["input_id"] == note]}))
        runners.enter_context(runner("next", f"http://{proxy}"))
        wait_for(lambda: cli("runner", "list"), lambda rows: len(rows) == 2)
        cli("runner", "replace", "demo-runner", "next-runner")
        wait_for(lambda: sql("runner", "SELECT execution_state FROM received_assignments WHERE task_id=?", task),
                 lambda rows: rows == [("handed_off",)])
        (root / "release-slot").touch()
        wait_for(lambda: board(probe)["stage"], lambda stage: stage == "cancelled")
        wait_for(lambda: cli("issue", "read", issue), lambda view: view["status"] == "waiting"
                 and view["placement"]["runner_id"] == "next-runner")
        assert first.wait(10) == 0
        cancelled = cli("pr", "watches", probe)
        assert [row["state"] for row in cancelled] == ["withdrawn", "withdrawn"]
        assert sum(row["fired_at_ms"] is not None for row in cancelled) == 1
        wait_for(lambda: (root / "cancelled-continuation").exists(), bool)
        wait_for(lambda: sql("next", "SELECT execution_state,retains_workspace FROM received_assignments WHERE task_id=?",
                             probe_task), lambda rows: rows == [("finished", 0)])
        wait_for(lambda: sql("server", "SELECT count(*) FROM task_runs WHERE task_id=? AND "
                             "observation->'phase'->>'state'='stopped'", probe_task), lambda rows: rows == [(2,)])
        assert not cli("issue", "read", probe)["run"]["phase"].get("waiting_for_external")
        assert sql("next", "SELECT execution_state,retains_workspace FROM received_assignments WHERE task_id=?",
                   task) == [("waiting_external", 1)]

    # Advance only the indexed deadline in the stopped fixture database.
    # There is no live Server, Runner, Owner process, platform watcher or system timer.
    sql("server", "UPDATE owner_timers SET deadline_ms=0 WHERE id=?", watch)
    with serve():
        wait_for(timer_states, lambda rows: rows == [("fired",)])
        assert board(issue)["stage"] == "todo"
        cli("issue", "message", issue, "Handle the due check and my message.")
        assert len(turns()) == 2

    def timer_reply(reply):
        return any(item["input_id"] == watch for item in reply.get("inputs", []))

    with serve(), lose_first_response(address, timer_reply) as (proxy, posted), runner("next", f"http://{proxy}"):
        waiting(3)
        assert sum(timer_reply(reply) for _, _, reply in posted) >= 2
        current = turns()[2][3]
        assert [item["kind"] for item in current] == ["issue_message", "timer_due", "issue_message"], current
        assert current[0]["message"]["text"] == "Keep this note through handoff."
        assert current[1]["input_id"] == current[1]["watch_id"] == watch
        assert current[1]["due_at"] == deadline.isoformat() and current[1]["reason"].startswith("Read the isolated")
        assert all(record[0:2] == turns()[0][0:2] for record in turns())
        assert [record[2] for record in turns()] == ["demo-runner", "demo-runner", "next-runner"]
        assert len({record[4] for record in turns()}) == 1
        assert sql("server", "SELECT count(*) FROM issue_inputs WHERE id=? AND task_id=? AND run_id IS NOT NULL",
                   watch, task) == [(1,)]
        rearmed = (root / "next-timer-receipt").read_text()
        assert sql("server", "SELECT id,state FROM owner_timers WHERE task_id=? ORDER BY rowid",
                   task) == [(watch, "fired"), (rearmed, "active")]

        sql("server", "UPDATE owner_timers SET deadline_ms=0 WHERE task_id=? AND state='active'", task)
        waiting(4)
        assert [item["kind"] for item in turns()[3][3]] == ["timer_due"]
        assert turns()[3][0:3] == turns()[2][0:3] and turns()[3][4] == turns()[2][4]

        cli("issue", "message", issue, "Replace the check.")
        wait_for(lambda: (root / "replacing").exists(), bool)
        sql("server", "UPDATE owner_timers SET deadline_ms=0 WHERE state='active'")
        wait_for(lambda: sql("next", "SELECT count(*) FROM local_issue_inputs WHERE run_id IS NULL AND "
                                     "payload->>'kind'='timer_due'"), lambda rows: rows == [(1,)])
        (root / "finish-replacement").touch()
        waiting(5)
        assert timer_states() == [("fired",), ("fired",), ("withdrawn",), ("active",)]
        assert board(issue)["stage"] == "waiting"
        cli("task", "stop", task, "stop-timer")
        wait_for(lambda: cli("control", "read", "stop-timer"), lambda result: result["state"] == "stopped")
        assert timer_states() == [("fired",), ("fired",), ("withdrawn",), ("withdrawn",)]
        assert sql("next", "SELECT retains_workspace FROM received_assignments WHERE task_id=?", task) == [(0,)]
    # The last restart must finish its Router and Runner startup before the
    # fixture directory is removed. Both App Servers can still be opening it.
    restart_log = root / "restart.log"
    with (
        serve(log_file=restart_log),
        lose_first_response(address, drop_when=lambda _: False) as (proxy, posted),
        runner("next", f"http://{proxy}"),
    ):
        wait_for(restart_log.read_text, lambda log: "Main Router configuration reloaded" in log)
        wait_for(lambda: posted, lambda replies: any(status == 200 for _, status, _ in replies))
        assert len(cli("pr", "watches", issue)) == 4
        assert sql("server", "SELECT count(*) FROM task_runs WHERE task_id=?", task) == [(5,)]
        assert len(turns()) == 5
    print("PASS one-shot TTP check: released slot, scoped board, original Owner/workspace after replacement, "
          "offline expiry, lost reply, concurrent messages, withdrawal and stop")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="tend-timer-") as directory:
        exercise(Path(directory), *(Path(binary).resolve() for binary in sys.argv[1:4]))
