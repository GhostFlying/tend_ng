"""Create schedules through real Chat/Runner tools in an isolated Server."""
import argparse
from pathlib import Path
import subprocess
import tempfile

from chat import wait_for
from issue_title import Fixture, TESTS, WEB
import schedule_app_server as sample


def exercise(f, web):
    with f.start_server(), f.run():
        f.owners_ready()
        for title in (sample.CI, sample.SELF, sample.PAUSED, sample.NONE):
            f.settled_router(f.send(title))
        ci, owner, paused, plain = [f.read(title + ".json") for title in
                                    (sample.CI, sample.SELF, sample.PAUSED, sample.NONE)]
        wait_for(lambda: f.cli("issue", "schedules", owner), bool)
        assert f.cli("issue", "schedules", owner)[0]["creator"] == "worker"
        assert not f.sql("SELECT id FROM tasks WHERE issue_id=?", ci)
        f.settled_router(f.send("运行一次简报"))
        run = f.read("ci-turn.json")
        f.settled_router(f.send("运行后核对"))
        pending = wait_for(lambda: f.cli("issue","schedule-history",ci,"verify-once")["items"],bool)
        assert pending[0]["result"] == "queued" and pending[0]["task_id"] != run["task_id"]
        assert not f.sql("SELECT id FROM task_runs WHERE task_id=?",pending[0]["task_id"])
        f.gate("finish-ci")
        verify = f.read("verify-turn.json")
        assert verify["task_id"] == pending[0]["task_id"]
        assert verify["followup"]["previous_task_id"] == run["task_id"]
        assert verify["placement"]["agent"] == run["placement"]["agent"]
        wait_for(lambda: f.cli("issue","schedule-history",ci,"verify-once")["items"],lambda rows:rows[0]["result"]=="completed")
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
        assert f.sql("SELECT COUNT(*) FROM router_inputs") == [(6,)]
        print("PASS direct Chat and current Owner writes, fixed work, independent Task/Run, four board states")
        if web:
            subprocess.run(["node", WEB / "tests/issue-schedules.mjs"], check=True, env=f.env, timeout=90)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("server", "cli", "runner"):
        parser.add_argument(name, type=lambda v: Path(v).resolve())
    parser.add_argument("--web", action="store_true")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="tend-issue-schedules-") as root:
        exercise(Fixture(args, Path(root), TESTS / "fixtures/schedule_app_server.py"), args.web)
