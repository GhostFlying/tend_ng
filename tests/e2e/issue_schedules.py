"""Create schedules through real Chat/Runner tools in an isolated Server."""
import argparse
from pathlib import Path
import subprocess
import tempfile

from chat import wait_for
from issue_title import Fixture, TESTS, WEB
import schedule_app_server as sample


def parked_and_waiting(f, issue):
    def card():
        return next(c for c in f.cli("issue", "list")["issues"] if c["id"] == issue)

    def history():
        return f.cli("issue", "schedule-history", issue, "verify-once")["items"]

    f.cli("issue", "backlog", issue, "park-completed-ci")
    f.settled_router(f.send("停放后核对"))
    first = wait_for(history, lambda rows: rows[0]["result"] == "queued")[0]["task_id"]
    assert card()["stage"] == "backlog"
    restart = f.cli("issue", "start", issue, "restart-ci")["task_id"]
    question = f.read("restart-question.json")
    wait_for(card, lambda row: row.get("waiting_for") == "reply" and row.get("attention"))
    f.settled_router(f.send("追加核对"))
    second = history()[0]["task_id"]
    assert second != first and history()[0]["result"] == "queued"
    waiting = card()
    assert (waiting["stage"], waiting["task_state"], waiting["waiting_for"]) == ("waiting", "waiting", "reply")
    assert not f.sql("SELECT id FROM task_runs WHERE task_id IN (?,?)", first, second)
    f.request(f"/api/v1/issues/{issue}/attentions/{question}/answer",
              {"operation_id": "continue-ci", "text": "继续核对。"})
    wait_for(history, lambda rows: rows[0]["result"] == "completed")
    assert f.sql("SELECT previous_task_id FROM tasks WHERE id=?", first) == [(restart,)]
    assert f.sql("SELECT previous_task_id FROM tasks WHERE id=?", second) == [(first,)]
    assert card()["stage"] == "backlog"
    print("PASS parked due Task survives explicit start, reply wait retains its board column, queued IDs run in order")


def exercise(f, web):
    with f.start_server(), f.run():
        f.owners_ready()
        for title in (sample.CI, sample.SELF, sample.PAUSED, sample.NONE):
            f.settled_router(f.send(title))
        ci, owner, paused, plain = [f.read(title + ".json") for title in
                                    (sample.CI, sample.SELF, sample.PAUSED, sample.NONE)]
        wait_for(lambda: f.cli("issue", "schedules", owner), bool)
        assert f.cli("issue", "schedules", owner)[0]["creator"] == "worker"
        duplicate = f.read("duplicate.json")
        def owner_facts():
            return [entry["event"]["fact"] for entry in f.cli("issue", "activity", owner)["delivery_entries"]
                    if entry.get("event")]
        facts = wait_for(owner_facts, lambda rows: any(row.get("operation") == duplicate for row in rows))
        rejection = next(row for row in facts if row.get("operation") == duplicate)
        assert rejection["state"] == "rejected" and "already has a schedule" in rejection["reason"] and rejection["schedule"] == "dependency-check"
        assert not f.sql("SELECT id FROM tasks WHERE issue_id=?", ci)
        f.settled_router(f.send("运行一次简报"))
        run = f.read("ci-turn.json")
        f.settled_router(f.send("运行后核对"))
        pending = wait_for(lambda: f.cli("issue","schedule-history",ci,"verify-once")["items"],bool)
        assert pending[0]["result"] == "queued" and pending[0]["task_id"] != run["task_id"]
        assert f.sql("SELECT status FROM tasks WHERE id=?",pending[0]["task_id"]) == [("schedule_queued",)]
        assert not f.sql("SELECT id FROM task_runs WHERE task_id=?",pending[0]["task_id"])
        assert f.cli("issue","read",ci)["task_id"] == run["task_id"]
        f.settled_router(f.send("追加核对"))
        queued = f.cli("issue", "schedule-history", ci, "verify-once")["items"][0]
        assert queued["manual"] and queued["result"] == "queued"
        stopped = f.cli("task", "stop", queued["task_id"], "stop-queued-check")
        assert stopped["state"] == "stopped"
        assert f.cli("issue", "schedule-history", ci, "verify-once")["items"][0]["result"] == "cancelled"
        assert not f.sql("SELECT id FROM task_runs WHERE task_id=?", queued["task_id"])
        assert f.cli("issue", "read", ci)["task_id"] == run["task_id"]
        f.gate("finish-ci")
        verify = f.read("verify-turn.json")
        assert verify["task_id"] == pending[0]["task_id"]
        assert verify["followup"]["previous_task_id"] == run["task_id"]
        assert verify["placement"]["agent"] == run["placement"]["agent"]
        wait_for(lambda: f.cli("issue","schedule-history",ci,"verify-once")["items"],lambda rows:any(r["task_id"] == verify["task_id"] and r["result"] == "completed" for r in rows))
        history = wait_for(lambda: f.cli("issue", "schedule-history", ci, "weekday-ci")["items"],
                           lambda rows: rows and rows[0]["result"] == "completed")
        assert len(history) == 1 and history[0]["task_id"] == run["task_id"]
        expected = {ci: 1, owner: 0, paused: 1}
        cards = f.cli("issue", "list")["issues"]
        assert all(c["stage"] == "backlog" for c in cards), cards
        for card in cards:
            if card["id"] == plain:
                assert "schedule" not in card
            else:
                assert card["schedule"]["paused"] == expected[card["id"]]
                assert (card["schedule"]["next_ms"] is None) == (card["id"] == paused)
        assert len(f.cli("schedule", "list")) == 5
        assert f.sql("SELECT COUNT(*) FROM router_inputs") == [(7,)]
        print("PASS direct Chat and current Owner writes, fixed work, independent Task/Run, four board states")
        if web:
            subprocess.run(["node", WEB / "tests/issue-schedules.mjs"], check=True, env=f.env, timeout=90)
        parked_and_waiting(f, ci)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("server", "cli", "runner"):
        parser.add_argument(name, type=lambda v: Path(v).resolve())
    parser.add_argument("--web", action="store_true")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="tend-issue-schedules-") as root:
        exercise(Fixture(args, Path(root), TESTS / "fixtures/schedule_app_server.py"), args.web)
