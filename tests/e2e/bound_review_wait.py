"""Bound reviews get the stopped author's workspace, including in a follow-up Task."""

import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile

from chat import server, wait_for
from issue_chat import TESTS, free_port, prepare


FOLLOWUP = "Review my follow-up candidate."


def exercise(root, server_bin, cli_bin, runner_bin, scenario):
    replacement = scenario == "replacement"
    unread = scenario == "unread"
    handoff_wait = scenario in {"handoff-wait", "handoff-cancel-review"}
    cancel_review = scenario == "handoff-cancel-review"
    stale_history = scenario == "stale-history"
    address = free_port()
    prepare(root, free_port())
    config_path = root / "runner.json"
    config = json.loads(config_path.read_text())
    config.update(slot_limit=3, workspace_root=str(root / "shared"))
    config["agents"].append({"id": "reviewer", "category": "review", "revision": "one", "model": "fixture-reviewer"})
    config_path.write_text(json.dumps(config))
    env = {**os.environ, "CODEX_HOME": str(root / "fixture-codex"), "TEND_TOKEN": "bound-wait-fixture",
           "TEND_URL": f"http://{address}", "PYTHONDONTWRITEBYTECODE": "1"}
    current_db = "runner"

    def cli(*words):
        return json.loads(subprocess.check_output([cli_bin, *words], env=env, timeout=6))

    def sql(db, query, *values):
        with closing(sqlite3.connect(root / f"{db}.sqlite")) as connection, connection:
            return connection.execute(query, values).fetchall()

    def receipt(name):
        path = root / name
        return wait_for(lambda: json.loads(path.read_text()) if path.exists() and path.stat().st_size else None, bool)

    def mark(name):
        (root / name).touch()

    def gate(name):
        wait_for((root / name).exists, bool)

    def local(task, state, retained=0):
        wait_for(lambda: sql(current_db, "SELECT execution_state, retains_workspace FROM received_assignments "
                                        "WHERE task_id=?", task), lambda rows: rows == [(state, retained)])

    def runs(task):
        return sql(current_db, "SELECT r.rowid, r.state FROM local_runs r JOIN received_assignments a "
                                "ON r.assignment_id=a.id WHERE a.task_id=? ORDER BY r.rowid", task)

    def closed(issue):
        wait_for(lambda: cli("issue", "read", issue),
                 lambda view: view["status"] == "completed" and view["issue_state"] == "closed")

    def expire(timer):
        wait_for(lambda: sql("server", "SELECT state FROM owner_timers WHERE id=?", timer),
                 lambda rows: rows == [("active",)])
        sql("server", "UPDATE owner_timers SET deadline_ms=1 WHERE id=? AND state='active'", timer)
        wait_for(lambda: sql(current_db, "SELECT i.id FROM local_issue_inputs i "
                                        "WHERE i.payload->>'kind'='timer_due' AND i.payload->>'watch_id'=? "
                                        "AND i.run_id IS NULL", timer), bool)

    def launch(db, path, mode):
        return subprocess.Popen([runner_bin, "--config", path, "--db", root / f"{db}.sqlite",
                                 "--app-server", sys.executable, TESTS / "fixtures/execution_continuity_app_server.py",
                                 root, mode], env=env)

    def replace_runner(runners):
        next_config = {**config, "runner_id": "next-runner", "standby": True}
        next_config.pop("inspect")
        next_path = root / "next.json"
        next_path.write_text(json.dumps(next_config))
        runners.append(launch("next", next_path, "external-followup"))
        wait_for(lambda: cli("runner", "list"), lambda rows: len(rows) == 2)
        cli("runner", "replace", "demo-runner", "next-runner")

    def review(round_no):
        gate(f"review-running-{round_no}")
        mark(f"deliver-review-{round_no}")
        receipt(f"result-{round_no}")
        mark(f"allow-review-stop-{round_no}")

    with server(server_bin, root, env, listen=address):
        mode = "external-followup-stale" if stale_history else "external-followup-unread" if unread else "external-followup"
        predecessor = launch(current_db, config_path, mode)
        runners = [predecessor]
        try:
            wait_for(lambda: cli("runner", "list"), bool)
            issue = cli("issue", "create", "Review a fixture candidate and keep the timer.",
                        "bound-review-wait", "--category", "implementation", "--repo", "example")["issue_id"]
            first = receipt("request-1")
            first_request = first["action"]
            review_issue, review_task = first_request["issue_id"], first_request["task_id"]
            t1 = (root / "author-1").read_text()
            local(review_task, "queued")
            assert not runs(review_task)
            if stale_history:
                mark("allow-author-stop-1")
                review(1)
                receipt("author-received-1")
                closed(issue)
                cli("issue", "message", issue, FOLLOWUP)
                second = receipt("request-2")
                t2 = (root / "author-2").read_text()
                mark("allow-author-stop-2")
                gate("review-running-2")
                closed(issue)
                cli("issue", "message", issue, FOLLOWUP)
                [(t3, history)] = wait_for(lambda: sql("runner", "SELECT task_id, contract->'review_history' "
                                                     "FROM received_assignments WHERE execution_state='queued' "
                                                     "AND contract->'followup'->>'previous_task_id'=?", t2), bool)
                assert [row["review"]["request_id"] for row in json.loads(history)] == [first["operation_id"]]
                assert not runs(t3)
                review(2)
                receipt("repeat-rejected")
                third = receipt("request-3")
                assert third["action"]["candidate"] == first_request["candidate"]
                assert third["action"]["task_id"] == review_task
                mark("allow-author-stop-3")
                review(3)
                receipt("author-received-3")
                closed(issue)
                assert sql("server", "SELECT v.request_id, i.run_id IS NOT NULL FROM tend_reviews v "
                                     "JOIN issue_inputs i ON i.id=v.result_input_id ORDER BY v.rowid") == [
                                         (first["operation_id"], 1), (second["operation_id"], 0),
                                         (third["operation_id"], 1)]
                return
            if handoff_wait:
                probe = receipt("probe.json")["action"]["task_id"]
                timer = receipt("timer-1")["operation_id"]
                local(probe, "queued")
                replace_runner(runners)
                wait_for(lambda: sql("runner", "SELECT successor FROM local_drain"), bool)
                expire(timer)
                if cancel_review:
                    mark("cancel-review")
                    cli("issue", "cancel", review_issue, "Cancel the queued review during handoff.")
                mark("allow-author-stop-1")
                assert predecessor.wait(timeout=12) == 0
                current_db = "next"
                if not cancel_review:
                    gate("review-running-1")
                    assert not runs(t1) and not runs(probe)
                    mark("deliver-review-1")
                    result = receipt("result-1")["operation_id"]
                    wait_for(lambda: sql(current_db, "SELECT id FROM local_issue_inputs WHERE run_id IS NULL "
                                                     "AND payload->>'kind'='review_finished' AND payload->>'source_id'=?",
                                         result), bool)
                    mark("allow-review-stop-1")
                receipt("author-received-1")
                closed(issue)
                if cancel_review:
                    assert not runs(review_task) and not (root / "review-running-1").exists()
                else:
                    assert runs(review_task)[0][0] < runs(t1)[0][0]
                return
            if unread:
                mark("allow-author-stop-1")
                gate("review-running-1")
                local(t1, "finished")
                closed(issue)
                cli("issue", "message", issue, FOLLOWUP)
                [(queued,)] = wait_for(lambda: sql("runner", "SELECT task_id FROM received_assignments "
                                                    "WHERE contract->'followup'->>'previous_task_id'=? "
                                                    "AND execution_state='queued'", t1), bool)
                assert not runs(queued)
                mark("deliver-review-1")
                receipt("result-1")
                mark("allow-review-stop-1")
            else:
                probe = receipt("probe.json")["action"]["task_id"]
                timer1 = receipt("timer-1")["operation_id"]
                local(probe, "queued")
                assert not runs(probe)
                mark("allow-author-stop-1")
                gate("review-running-1")
                local(t1, "waiting_external", 1)
                assert not runs(probe)
                mark("deliver-review-1")
                receipt("result-1")
                local(t1, "queued", 1)
                assert sql("server", "SELECT state FROM owner_timers WHERE id=?", timer1) == [("active",)]
                expire(timer1)
                assert len(runs(t1)) == 1 and not runs(probe)
                assert runs(review_task)[-1][1] == "running"
                mark("allow-review-stop-1")
                receipt("author-received-1")
                gate("probe-ran")
                assert runs(t1)[0][0] < runs(review_task)[0][0] < runs(t1)[1][0] < runs(probe)[0][0]
                closed(issue)

            if replacement:
                replace_runner(runners)
                assert predecessor.wait(timeout=12) == 0
                current_db = "next"
                assert not runs(t1) and not runs(review_task)

            if not unread:
                cli("issue", "message", issue, FOLLOWUP)
            second_request = receipt("request-2")["action"]
            assert second_request["task_id"] == review_task and second_request["issue_id"] == review_issue
            t2 = (root / "author-2").read_text()
            assert t2 != t1
            timer2 = receipt("timer-2")["operation_id"]
            local(review_task, "queued")
            expire(timer2)
            assert len(runs(review_task)) == (0 if replacement else 1) and len(runs(t2)) == 1
            mark("allow-author-stop-2")
            gate("review-running-2")
            local(t2, "queued", 1)
            assert len(runs(t2)) == 1
            mark("deliver-review-2")
            result = receipt("result-2")["operation_id"]
            wait_for(lambda: sql(current_db, "SELECT id FROM local_issue_inputs WHERE run_id IS NULL "
                                             "AND payload->>'kind'='review_finished' AND payload->>'source_id'=?",
                                 result), bool)
            mark("allow-review-stop-2")
            receipt("author-received-2")
            wait_for(lambda: cli("issue", "read", issue),
                     lambda view: view["task_id"] == t2 and view["status"] == "completed")
            assert runs(t2)[0][0] < runs(review_task)[-1][0] < runs(t2)[1][0]
            assert sql("server", "SELECT v.author_task_id, v.review_task_id, p.task_id, p.run_id IS NOT NULL "
                                 "FROM tend_reviews v JOIN issue_inputs p ON p.id=v.result_input_id ORDER BY v.rowid") == [
                                     (t1, review_task, t1, int(not unread)), (t2, review_task, t2, 1)]
        finally:
            for runner in reversed(runners):
                if runner.poll() is None:
                    runner.terminate()
                runner.wait(timeout=8)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for binary in ("server", "cli", "runner"):
        parser.add_argument(binary, type=lambda value: Path(value).resolve())
    modes = parser.add_mutually_exclusive_group()
    for scenario in ("replacement", "unread", "stale-history", "handoff-wait", "handoff-cancel-review"):
        modes.add_argument(f"--{scenario}", action="store_const", dest="scenario", const=scenario)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="tend-bound-review-wait-") as directory:
        exercise(Path(directory), args.server, args.cli, args.runner, args.scenario)
    print(f"PASS bound review scheduling and result routing ({args.scenario or 'same Runner'})")
