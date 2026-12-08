"""Verify the same linked-approval wake and explicit wait on GitHub and Codebase."""

from contextlib import closing
import json
import os
from pathlib import Path
import signal
import sqlite3
import subprocess
import sys
import tempfile
from urllib.request import Request, urlopen

from chat import server, wait_for
from issue_chat import TESTS, free_port, prepare


def check_followup_priority(sql, issue, task, url, sample, poll, release, with_wait, successor_first,
                            terminal=False, historical=False):
    # Keep the real predecessor subscription and let the provider create
    # both deliveries. Only seed the stopped Task boundary and timer order.
    sql("UPDATE tasks SET status='completed' WHERE id=?", task)
    sql("""INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities,previous_task_id)
           VALUES('followup',?,'implementation',?,'[]','[]',?)""",
        issue, "completed" if terminal else "waiting", task)
    if terminal:
        sql("""INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at)
               SELECT 'fixture-completed-assignment','followup',a.runner_id,a.contract,'accepted',a.expires_at
               FROM runner_assignments a JOIN tasks t ON t.current_assignment=a.id WHERE t.id=?""", task)
        sql("UPDATE tasks SET current_assignment='fixture-completed-assignment' WHERE id='followup'")
    if historical:
        sql("INSERT INTO parked_tasks VALUES(?,NULL)", task)
    if with_wait:
        condition = json.dumps({"url": url, "event": "review", "state": "approved", "head_sha": "a" * 40})
        sql("""INSERT INTO external_watches(id,issue_id,task_id,url,condition,mode)
               VALUES('followup-wait',?,'followup',?,?,'wait')""", issue, url, condition)
    sample(["alice"], True)
    poll()
    rows = sql("""SELECT w.task_id,w.mode,w.id,d.fact_id FROM external_deliveries d
                  JOIN external_watches w ON w.id=d.watch_id""")
    expected = {(task, "optional"), ("followup", "required")}
    if with_wait:
        expected.add(("followup", "wait"))
    assert {(target, mode) for target, mode, _, _ in rows} == expected, rows
    [fact_id] = set(row[3] for row in rows)
    [winner] = [row for row in rows if row[1] == ("wait" if with_wait else "required")]
    if with_wait:
        assert sql("SELECT state FROM external_watches WHERE id=?", winner[2]) == [("matched",)]

    first, last = ("followup", task) if successor_first else (task, "followup")
    def inputs():
        return sql("""SELECT task_id,payload->>'mode',payload->>'watch_id',payload->>'fact_id'
                      FROM issue_inputs WHERE payload->'fact'->>'event'='review'""")

    for releasing in (first, last):
        release(releasing)
        wait_for(lambda: sql("SELECT 1 FROM external_batches WHERE task_id=?", releasing),
                 lambda active: not active)
        observed = inputs()
        if releasing == last or successor_first:
            recipient = "followup"
            if terminal:
                [(recipient,)] = sql("SELECT id FROM tasks WHERE previous_task_id='followup'")
            assert observed == [(recipient, winner[1], winner[2], fact_id)], (releasing, observed)
        else:
            assert not observed, (releasing, observed)
            if terminal and historical:
                assert not sql("SELECT id FROM tasks WHERE previous_task_id='followup'")


def exercise(bins, root, codebase, subscribe_only, followup=None):
    server_bin, cli_bin, runner_bin = bins
    provider = "codebase" if codebase else "github"
    url = ("https://code.byted.org/example/guide/merge_requests/204" if codebase
           else "https://github.com/example/guide/pull/73")
    prepare(root, free_port())
    config = root / "runner.json"
    settings = json.loads(config.read_text())
    settings["agents"] = settings["agents"][1:]
    config.write_text(json.dumps(settings))
    (root / "recorded-branch").write_text("fixture/review")
    env = {**os.environ, "CODEX_HOME": str(root / "fixture-codex"), "TEND_TOKEN": "pull-review-fixture"}
    server_env = {**env, "GH_TOKEN": "fixture-read-token",
                  "TEND_CODEBASE_FIXTURE_DIR": str(root), "TEND_GITHUB_FIXTURE_DIR": str(root)}

    def sql(query, *params):
        with closing(sqlite3.connect(root / "server.sqlite")) as db, db:
            return db.execute(query, params).fetchall()

    def cli(*words):
        return json.loads(subprocess.check_output([cli_bin, *words], env=env, timeout=10))

    def sample(names, passed, *, verified=True, aggregate_pending=False):
        if codebase:
            path = root / "mr-review-204.json"
            data = {"repository": {"id": "201", "path": "example/guide"},
                    "merge_request": {"id": "801204", "number": 204, "status": "open",
                                      "source_commit_id": "a" * 40},
                    "mergeability": {"checks": [{"name": "checkReviewPassed", "passed": passed}]},
                    "review": {"status": "passed" if passed and not aggregate_pending else "pending",
                               "approved_by": names, "disapproved_by": []}}
            if not verified:
                del data["merge_request"]["id"]
        else:
            path = root / "pr-review-73.json"
            data = {"reviewDecision": None if not names else "APPROVED" if passed else "REVIEW_REQUIRED",
                    "latestOpinionatedReviews": {"nodes": [
                        {"state": "APPROVED", "author": {"login": name}} for name in names]}}
            if not verified:
                data = {}
        temp = path.with_suffix(".tmp")
        temp.write_text(json.dumps(data))
        temp.replace(path)

    def release(task):
        sql("UPDATE external_batches SET due_at=0 WHERE task_id=?", task)

    def poll():
        sql("UPDATE pulls SET due_at=0 WHERE url=?", url)
        wait_for(lambda: sql("SELECT due_at>unixepoch() FROM pulls WHERE url=?", url),
                 lambda rows: rows == [(1,)])

    def input_facts(task):
        return sql("""SELECT payload->>'fact_id',payload->>'mode' FROM issue_inputs
            WHERE task_id=? AND payload->'fact'->>'event'='review' ORDER BY rowid""", task)

    def latest_fact():
        return sql("SELECT fact_id FROM external_latest WHERE url=? AND stream LIKE 'review:%'", url)

    sample([], True)
    with server(server_bin, root, server_env,
                codebase_cli=TESTS / "fixtures/codebase_cli.py",
                github_cli=TESTS / "fixtures/github_cli.py") as address:
        env["TEND_URL"] = f"http://{address}"
        with (root / "runner.log").open("w") as log:
            runner = subprocess.Popen([
                runner_bin, "--config", config, "--db", root / "runner.sqlite",
                "--app-server", sys.executable, "-B", TESTS / "fixtures/pull_review_app_server.py", root,
            ], env=env, stderr=log, start_new_session=True)
        try:
            wait_for(lambda: cli("runner", "list"), bool)
            created = cli("issue", "create", url)
            issue, task = created["issue_id"], created["task_id"]

            def phase():
                return (cli("issue", "read", issue).get("run") or {}).get("phase", {})

            wait_for(phase, lambda p: p.get("waiting_for_attention"))
            wait_for(lambda: sql("SELECT baseline_ready FROM pull_review_links WHERE issue_id=?", issue),
                     lambda rows: rows == [(1,)])
            [link] = cli("pr", "list", issue)
            assert "review" not in link["facts"] and "approved_by" not in link["facts"], link
            assert not sql("SELECT id FROM external_deliveries")

            if followup is not None:
                with_wait, successor_first, terminal, historical = followup
                check_followup_priority(sql, issue, task, url, sample, poll, release, *followup)
                print(f"PASS {provider} cross-batch review precedence {with_wait=} {successor_first=} "
                      f"{terminal=} {historical=}")
                return

            if subscribe_only:
                # The approval already exists before a second Issue links.
                # An earlier verified global snapshot must not seed that link.
                sample(["alice"], True)
                second = cli("issue", "create", "Separate backlog Issue", "--backlog")["issue_id"]
                cli("pr", "link", second, url)
                wait_for(lambda: sql("SELECT baseline_ready,approved_by FROM pull_review_links WHERE issue_id=?",
                                     second), lambda rows: rows == [(1, '["alice"]')])
                assert not sql("SELECT fact_id FROM pull_review_pending WHERE issue_id=?", second)
                release(task)
                wait_for((root / "required.json").is_file, bool)
                [seen] = input_facts(task)
                assert seen[1] == "required"
                assert latest_fact() == [(seen[0],)]

                sample(["alice"], True, verified=False)
                poll()
                assert "review" not in cli("pr", "list", issue)[0]["facts"]
                assert latest_fact() == [(seen[0],)]
                sample(["alice"], True)
                poll()
                assert latest_fact() == [(seen[0],)] and input_facts(task) == [seen]
                assert not sql("SELECT due_at FROM external_batches WHERE task_id=?", task)
                print(f"PASS {provider} fresh link baseline, subscription precedence, and recovery deduplication")
                return

            if codebase:
                (root / "denied-checks-204").touch()
            sample(["alice"], False)
            sql("UPDATE pulls SET due_at=0 WHERE url=?", url)
            wait_for(lambda: sql("SELECT due_at FROM external_batches WHERE task_id=?", task), bool)
            assert not (root / "required.json").exists()
            release(task)
            wait_for((root / "review-wait.json").is_file, bool)
            required = json.loads((root / "required.json").read_text())
            assert required["task"] == task
            item = required["input"]
            assert item["fact"]["state"] == "review_required"
            assert item["fact"]["approved_by"] == ["alice"] and item["fact"]["review_passed"] is False
            assert "not new user authorization" in item["summary"]
            if codebase:
                [link] = cli("pr", "list", issue)
                assert link["observation_error"] == "not_accessible"
                assert link["facts"]["ci"] is None and link["facts"]["review"] == "review_required"
            wait_id = json.loads((root / "review-wait.json").read_text())["operation_id"]
            wait_for(phase, lambda p: p.get("waiting_for_external"))
            wait_for(lambda: sql("SELECT state FROM external_watches WHERE id=?", wait_id),
                     lambda rows: rows == [("active",)])

            if codebase:
                sample(["alice"], True, verified=False)
                poll()
                assert sql("SELECT state FROM external_watches WHERE id=?", wait_id) == [("active",)]

            # The same approver now clears the gate. On Codebase the named
            # check is authoritative even when the aggregate is still pending.
            sample(["alice"], True, aggregate_pending=codebase)
            sql("UPDATE pulls SET due_at=0 WHERE url=?", url)
            wait_for(lambda: sql("SELECT state FROM external_watches WHERE id=?", wait_id),
                     lambda rows: rows == [("matched",)])
            release(task)
            wait_for((root / "wait.json").is_file, bool)
            complete = json.loads((root / "wait.json").read_text())
            assert complete["task"] == task and complete["input"]["watch_id"] == wait_id
            fact = complete["input"]["fact"]
            assert fact["state"] == "approved" and fact["review_passed"] is True
            assert fact["head_sha"] == "a" * 40 and fact["approved_by"] == ["alice"]
            assert [mode for _, mode in input_facts(task)] == ["required", "wait"]
            request = Request(f"http://{address}/api/v1/issues/{issue}/messages?timeline=deliveries",
                              headers={"Authorization": f"Bearer {env['TEND_TOKEN']}"})
            with urlopen(request, timeout=5) as response:
                page = json.load(response)
            observed = [entry["event"]["fact"]["fact"] for entry in page["delivery_entries"]
                        if entry["event"] and entry["event"]["kind"] == "external_fact"
                        and entry["event"]["fact"].get("fact", {}).get("event") == "review"]
            assert sorted((row["state"], row["approved_by"], row["review_passed"]) for row in observed) == [
                ("approved", ["alice"], True), ("review_required", ["alice"], False)]
            print(f"PASS {provider} partial approval wakes Attention, then the gate clears the exact wait once")
        finally:
            os.killpg(runner.pid, signal.SIGTERM)
            runner.wait(timeout=5)
            print((root / "runner.log").read_text(errors="replace"), file=sys.stderr, end="")


if __name__ == "__main__":
    bins = [Path(arg).resolve() for arg in sys.argv[1:4]]
    for codebase in (False, True):
        for subscribe_only in (False, True):
            with tempfile.TemporaryDirectory(prefix="tend-pull-review-") as tmp:
                exercise(bins, Path(tmp), codebase, subscribe_only)
        for with_wait in (False, True):
            for successor_first in (False, True):
                with tempfile.TemporaryDirectory(prefix="tend-pull-followup-") as tmp:
                    exercise(bins, Path(tmp), codebase, False, (with_wait, successor_first, False, False))
        for historical in (False, True):
            for successor_first in (False, True):
                with tempfile.TemporaryDirectory(prefix="tend-pull-terminal-followup-") as tmp:
                    exercise(bins, Path(tmp), codebase, False, (False, successor_first, True, historical))
