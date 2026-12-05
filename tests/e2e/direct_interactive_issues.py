"""Create and continue a native Runner-backed Issue without a Router turn."""

import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import signal
import sqlite3
import subprocess
import sys
import tempfile
from threading import Event

from chat import lose_first_response, server, wait_for
from issue_chat import TESTS, free_port, prepare
from web_session import attributes, call, login, web_headers

FIXTURE = TESTS / "fixtures/direct_interactive_issues_app_server.py"
sys.path.insert(0, str(FIXTURE.parent))
from direct_interactive_issues_app_server import (  # noqa: E402
    BACKLOG, BACKLOG_FOLLOWUP, CONCLUSION, DECISION_PROMPT, FINAL, FIRST, FOLLOWUP, IMPLEMENT,
    LIVE, LIVE_FIRST_ID, LIVE_NEXT, PROMPT, REPORT, REVIEW, REVIEW_CONTEXT, REVIEW_OPTIONS,
    RETENTION, RETENTION_FINAL, SECOND, STARTUP_ERROR,
)

TOKEN = "direct-interactive-fixture"
CREATE = "/api/v1/issues"


def verify_registered_default_and_startup_failure(args, root):
    prepare(root, free_port())
    config = root / "runner.json"
    settings = json.loads(config.read_text())
    settings.pop("inspect")
    settings["workspace_root"] = str(root / "workspaces")
    config.write_text(json.dumps(settings))
    home, router_home = root / "runner-codex", root / "router-codex"
    home.mkdir()
    router_home.mkdir()
    env = {**os.environ, "TEND_TOKEN": TOKEN, "CODEX_HOME": str(home)}
    with server(args.server, root, {**env, "CODEX_HOME": str(router_home)}) as address:
        env["TEND_URL"] = f"http://{address}"
        command = [args.runner, "--config", config, "--db", root / "runner.sqlite"]
        with (root / "runner.log").open("w") as log:
            runner = subprocess.Popen([*command, "--app-server", sys.executable, "-B", FIXTURE, root],
                                      env=env, stderr=log, start_new_session=True)

        def cli(*words):
            return json.loads(subprocess.check_output([args.cli, *words], env=env, timeout=10))

        try:
            read = lambda issue: cli("issue", "read", str(issue["short_number"]))
            wait_for(lambda: cli("runner", "list"), bool)
            registered = cli("issue", "create", BACKLOG, "default-without-investigation", "--repo", "example")
            assert registered["category"] == "implementation", registered
            wait_for(lambda: read(registered), lambda view: view.get("status") == "completed")

            (root / "reject-native-start").touch()
            failed = cli("issue", "create", "Run with the unavailable fixture.", "isolated-startup-failure")
            view = wait_for(lambda: read(failed), lambda view: view.get("status") == "failed")
            observation = view["run"]
            run_id = observation["run_id"]
            assert STARTUP_ERROR in observation["phase"]["error"], observation
            assert observation["startup_retry"]["status"] == "not_retried"
            subprocess.run([*command, "--reconcile", failed["task_id"]], env=env, check=True, timeout=10)
            [notice] = [m for m in cli("issue", "messages", str(failed["short_number"]))["messages"]
                        if m["run_id"] == run_id]
            assert all(value in notice["text"] for value in (run_id, STARTUP_ERROR, "not retried")), notice
            assert cli("chat", "read", "main")["messages"] == []
            with closing(sqlite3.connect(root / "server.sqlite")) as db:
                assert db.execute("SELECT count(*) FROM router_attempts").fetchone() == (0,)
                assert db.execute("SELECT count(*) FROM router_inputs WHERE failed_start_run=?",
                                  (run_id,)).fetchone() == (0,)
            print("PASS an implementation-only Worker deployment starts directly and startup failure stays in its Issue")
        finally:
            os.killpg(runner.pid, signal.SIGTERM)
            runner.wait(timeout=5)
            print((root / "runner.log").read_text(errors="replace"), file=sys.stderr, end="")


def exercise(args, root):
    prepare(root, free_port())
    config = root / "runner.json"
    settings = json.loads(config.read_text())
    settings.pop("inspect")
    settings["workspace_root"] = str(root / "workspaces")
    settings["agents"].append({"id": "investigator", "category": "investigation",
                               "revision": "one", "model": "fixture-investigator"})
    config.write_text(json.dumps(settings))
    home = root / "isolated-fixture-codex"
    home.mkdir()
    env = {**os.environ, "TEND_TOKEN": TOKEN, "CODEX_HOME": str(home)}
    router_home = root / "isolated-router-codex"
    router_home.mkdir()
    server_env = {**env, "CODEX_HOME": str(router_home)}

    def cli(*words, error=None, address=None):
        target = {**env, "TEND_URL": f"http://{address}"} if address else env
        result = subprocess.run([args.cli, *words], env=target, capture_output=True,
                                text=True, timeout=10)
        if error:
            assert result.returncode and error in result.stderr, result.stderr
            return result.stderr
        assert result.returncode == 0, result.stderr
        return json.loads(result.stdout)

    def sql(database, query, *values):
        with closing(sqlite3.connect(root / f"{database}.sqlite")) as db:
            return db.execute(query, values).fetchall()

    def state(number, expected):
        return wait_for(lambda: cli("issue", "read", number),
                        lambda view: view.get("status") == expected, timeout=20)

    def page(number):
        return cli("issue", "messages", number)

    def visible(number, text):
        return wait_for(lambda: page(number),
                        lambda result: any(m["text"] == text for m in result["messages"]))

    withhold_commentary = Event()

    def commentary_reply(reply):
        if withhold_commentary.is_set():
            reply.pop("confirmed_commentary", None)
        return reply

    with server(args.server, root, server_env, web_dir=args.web) as address, \
            lose_first_response(address, drop_when=lambda reply: bool(reply.get("confirmed_commentary")),
                                rewrite_reply=commentary_reply) as (runner_address, exchanges):
        env["TEND_URL"] = f"http://{address}"
        origin = web_headers(env["TEND_URL"])
        status, headers, _ = login(address, origin, False, token=TOKEN)
        assert status == 204
        cookie = {"Cookie": attributes(headers)[0]}
        browser = {**cookie, **origin, "Content-Type": "application/json"}
        bearer = {"Authorization": f"Bearer {TOKEN}"}

        def api(method, path, payload=None, *, expect=200, headers=browser):
            status, _, body = call(address, method, path, headers,
                                   None if payload is None else json.dumps(payload))
            assert status == expect, (method, path, status, body)
            return json.loads(body) if body else None

        def overview(number):
            return api("GET", f"{CREATE}/{number}/overview")

        with (root / "runner.log").open("w") as log:
            runner = subprocess.Popen([
                args.runner, "--config", config, "--db", root / "runner.sqlite",
                "--app-server", sys.executable, "-B", FIXTURE, root,
            ], env={**env, "TEND_URL": f"http://{runner_address}"}, stderr=log, start_new_session=True)
        try:
            wait_for(lambda: cli("runner", "list"), bool)
            for explicit in ([], ["direct-truncated"]):
                with lose_first_response(
                    address, after_headers=True, drop_when=lambda reply: bool(reply.get("recorded"))
                ) as (truncated, posted):
                    words = ["issue", "create", "Preserve this backlog receipt.", *explicit, "--backlog"]
                    error = cli(*words, address=truncated, error="Replay tend issue create")
                    [(sent, code, original)] = posted
                    assert code == 200 and sent["operation_id"] in error
                    assert cli("issue", "create", words[2], sent["operation_id"], "--backlog") == original
                    assert sql("server", "SELECT count(*) FROM direct_issue_admissions WHERE operation_id=?",
                               sent["operation_id"]) == [(1,)]
            receipt = cli("issue", "create", f"  {PROMPT}  ", "direct-talk")
            issue, number = receipt["issue_id"], str(receipt["short_number"])
            task = receipt["task_id"]
            assert receipt == {
                "issue_id": issue, "short_number": int(number), "task_id": task,
                "title": PROMPT.splitlines()[0], "category": "implementation", "repo_ids": [],
                "recorded": False,
            }, receipt
            assert receipt == cli("issue", "create", PROMPT, "direct-talk", "--title", " ")
            cli("issue", "create", "different", "direct-talk", error="HTTP 409")
            cli("issue", "create", "known repos only", "--repo", "nonexistent", error="HTTP 400")
            cli("issue", "create", "bad title", "--title", "a\nb", error="HTTP 400")
            activity = api("GET", f"{CREATE}/{number}/messages?timeline=activity")
            assert activity["direct_origin"]
            assert activity["chat_id"] == f"issue-origin-{issue}"
            assert sql("server", "SELECT count(*) FROM router_inputs WHERE chat_id=?", activity["chat_id"]) == [(0,)]
            assert api("GET", CREATE, headers=bearer)["issues"]

            first = state(number, "running")
            live = wait_for(lambda: page(number), lambda p: p.get("commentary"))
            [item] = live["commentary"]
            assert item["text"] == LIVE and item["run_id"] == first["run"]["run_id"], live
            assert live["active_commentary"] == item
            source = next(m for m in live["messages"] if m["kind"] == "user")
            assert source["text"] == PROMPT and source["id"] == first["source_message_id"]
            assert not any(m["text"] == FIRST for m in live["messages"])
            # The server writes the first item before the proxy drops its ACK.
            wait_for(lambda: sql("runner", "SELECT confirmed,text FROM local_run_commentary WHERE item_id=?",
                                 LIVE_FIRST_ID), lambda rows: rows == [(1, "")])
            assert sum(
                any(item["item_id"] == LIVE_FIRST_ID for item in req.get("commentary", []))
                for req, _, _ in exchanges
            ) >= 2

            (root / issue / "advance").touch()
            live = wait_for(lambda: page(number), lambda p: len(p.get("commentary", [])) == 2)
            assert [item["text"] for item in live["commentary"]] == [LIVE, LIVE_NEXT]
            assert visible(number, "已挂载示例仓库，未修改文件。")
            assert state(number, "running")["run"]["run_id"] == first["run"]["run_id"]
            (root / issue / "finish").touch()
            visible(number, FIRST)

            cli("issue", "message", number, FOLLOWUP, "direct-followup")
            visible(number, SECOND)
            assert overview(number)["stage"] != "done"
            assert not overview(number).get("decisions")
            cli("issue", "message", number, IMPLEMENT, "direct-implementation")
            settled = visible(number, FINAL)
            done = state(number, "completed")
            assert done["issue_state"] == "closed"
            assert [item["text"] for item in settled["commentary"]] == [LIVE, LIVE_NEXT]
            assert "active_commentary" not in settled
            evidence = [json.loads((root / issue / f"run-{n}.json").read_text()) for n in range(3)]
            assert evidence[0]["task"] == task and evidence[-1]["task"] == done["task_id"]
            assert len({row["turn"] for row in evidence}) == 3
            assert len({(row["thread"], row["cwd"]) for row in evidence}) == 1
            assert (Path(evidence[-1]["cwd"]) / "repos/example/retry-budget.md").read_text() == "Retry budget notes.\n"
            wait_for(lambda: overview(number), lambda result: any(
                r["text"] == REPORT for r in result.get("reports", [])))
            print("PASS CLI creation and replay, wake-on-write commentary with lost ACK, and three native turns in one workspace")

            retention = cli("issue", "create", RETENTION, "direct-retention")
            retention_issue = retention["issue_id"]
            retention_number = str(retention["short_number"])
            active = state(retention_number, "running")
            retention_run = active["run"]["run_id"]
            pending_count = "SELECT count(*) FROM local_run_commentary WHERE run_id=? AND text<>''"
            wait_for(lambda: sql("runner", "SELECT count(*) FROM local_run_commentary WHERE run_id=? AND confirmed=1",
                                 retention_run), lambda rows: rows == [(8,)])
            withhold_commentary.set()
            (root / retention_issue / "more-commentary").touch()
            wait_for(lambda: sql("runner", "SELECT count(*) FROM local_run_commentary WHERE run_id=?",
                                 retention_run), lambda rows: rows == [(32,)])
            assert sql("runner", pending_count, retention_run) == [(12,)]
            # An unacknowledged batch is retried before the last few pending
            # items. Restore the link before asserting full catch-up.
            withhold_commentary.clear()
            kept = wait_for(lambda: page(retention_number), lambda result:
                            [c["text"] for c in result.get("commentary", [])] ==
                            [f"Progress {index:02d}" for index in range(20, 32)])
            assert kept["active_commentary"]["text"] == "Progress 31"
            assert sql("server", "SELECT count(*) FROM issue_run_commentary WHERE run_id=? AND text<>''",
                       retention_run) == [(12,)]
            req, old = next((req, item) for req, _, _ in exchanges for item in req.get("commentary", [])
                            if item["run_id"] == retention_run and item["item_id"] == "progress/00")
            ack = api("POST", f"/api/v1/runners/demo-runner/reconcile/{retention['task_id']}", {
                "protocol": req["protocol"], "profile": req["profile"], "receipts": [],
                "commentary": [{**old, "text": "Do not revive a pruned projection."}],
            }, headers=bearer)
            assert ack["confirmed_commentary"]
            assert sql("server", "SELECT text FROM issue_run_commentary WHERE run_id=? AND item_id='progress/00'",
                       retention_run) == [("",)]
            wait_for(lambda: sql("runner", pending_count, retention_run), lambda rows: rows == [(0,)])
            (root / retention_issue / "finish").touch()
            visible(retention_number, RETENTION_FINAL)
            print("PASS 12-body Runner and Server retention, opaque keys, and replay across the prune boundary")

            web_payload = {"operation_id": "direct-web", "prompt": DECISION_PROMPT}
            api("POST", CREATE, web_payload, headers=cookie, expect=403)
            api("POST", CREATE, web_payload, headers={**browser, "Origin": "http://other.invalid"}, expect=403)
            web = api("POST", CREATE, web_payload)
            assert web["repo_ids"] == [] and web.get("task_id")
            assert api("POST", CREATE, {**web_payload, "title": "   "}) == web
            api("POST", CREATE, {**web_payload, "title": "A changed title"}, expect=409)
            view = wait_for(lambda: overview(web["short_number"]), lambda result:
                            any(d.get("reply") for d in result.get("decisions", []))
                            and any(p["status"]["can_approve"] for p in result.get("proposals", [])))
            ids = json.loads((root / web["issue_id"] / "decisions.json").read_text())
            assert view["direct_origin"] and not view.get("proposal_requires_chat")
            [question] = [d for d in view["decisions"] if d.get("reply", {}).get("attention_id") == ids["review"]]
            assert (question["text"], question["context"], question["options"]) == (REVIEW, REVIEW_CONTEXT, REVIEW_OPTIONS)
            assert any(r["report_id"] == ids["report"] and r["text"] == CONCLUSION
                       for r in view["reports"])
            proposal = view["proposals"][0]
            assert proposal["attention_id"] == ids["proposal"]
            state(str(web["short_number"]), "waiting")
            decision = cli("attention", "approve", view["chat_id"], ids["proposal"], "1", "--from-issue")
            assert decision["version"] == 1
            answer_path = f"{CREATE}/{web['short_number']}/attentions/{ids['review']}/answer"
            answer = api("POST", answer_path, {"operation_id": "direct-review-answer", "text": "接受报告。"})
            assert answer["attention_id"] == ids["review"]
            history = api("GET", f"{CREATE}/{web['short_number']}/attention-replies")
            assert any(d["message_id"] == question["message_id"] and d["context"] == REVIEW_CONTEXT
                       and d["options"] == REVIEW_OPTIONS for d in history["decisions"])
            visible(str(web["short_number"]), "收到原决定。")
            state(str(web["short_number"]), "completed")
            print("PASS same-origin Web creation, private formal report, ordinary answer, and exact proposal approval")

            backlog = cli("issue", "create", BACKLOG, "direct-backlog", "--repo", "example",
                          "--repo", "example", "--category", "implementation", "--backlog")
            backlog_number = str(backlog["short_number"])
            assert backlog["recorded"] and "task_id" not in backlog and backlog["repo_ids"] == ["example"]
            assert page(backlog_number)["awaiting_start"]
            assert sql("server", "SELECT count(*) FROM tasks WHERE issue_id=?", backlog["issue_id"]) == [(0,)]
            cli("issue", "start", backlog_number)
            visible(backlog_number, "已启动待安排事项。")
            cli("issue", "message", backlog_number, BACKLOG_FOLLOWUP, "direct-backlog-followup")
            visible(backlog_number, "协调负责人已在原线程继续。")
            first_coord, second_coord = [
                json.loads((root / backlog["issue_id"] / f"run-{n}.json").read_text())
                for n in range(2)
            ]
            assert (first_coord["cwd"], first_coord["thread"]) == (second_coord["cwd"], second_coord["thread"])
            assert cli("issue", "create", BACKLOG, "direct-backlog", "--repo", "example",
                       "--category", "implementation", "--backlog") == backlog
            assert cli("chat", "read", "main")["messages"] == []
            assert sql("server", "SELECT count(*) FROM router_attempts") == [(0,)]
            print("PASS backlog start keeps the original receipt and direct activity never enters main Chat or a Router turn")

            if args.screenshots:
                subprocess.run(["node", TESTS.parent / "web/tests/direct-interactive-issues.mjs",
                                env["TEND_URL"], TOKEN, root, args.screenshots], check=True, timeout=100)
        finally:
            os.killpg(runner.pid, signal.SIGTERM)
            try:
                runner.wait(timeout=5)
            except subprocess.TimeoutExpired:
                os.killpg(runner.pid, signal.SIGKILL)
                runner.wait(timeout=5)
            print((root / "runner.log").read_text(errors="replace"), file=sys.stderr, end="")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("server", "cli", "runner"):
        parser.add_argument(name, type=lambda value: Path(value).resolve())
    parser.add_argument("--web", type=Path)
    parser.add_argument("--screenshots", type=Path)
    args = parser.parse_args()
    if args.screenshots and not args.web:
        parser.error("--screenshots requires --web")
    with tempfile.TemporaryDirectory(prefix="tend-direct-admission-") as directory:
        verify_registered_default_and_startup_failure(args, Path(directory))
    with tempfile.TemporaryDirectory(prefix="tend-direct-interactive-") as directory:
        exercise(args, Path(directory))


if __name__ == "__main__":
    main()
