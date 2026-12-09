"""Exercise shared Git refs and pre-turn stop delivery using isolated Runners and a local origin."""
import argparse
from contextlib import ExitStack, closing
import fcntl
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile

from chat import lose_first_response, server, wait_for
from direct_owner import CI, MERGE, MULTI
from issue_chat import TESTS, free_port, prepare
from main_chat_channels import Channels, eventually, telegram


# Installed only on the two fixture Runners' PATH. The real Git still resolves
# the common dir, creates linked worktrees, fetches objects and checks out.
GIT = """#!/bin/sh
set -eu
if [ "$1" = fetch ]; then
    echo "$PWD" >> "$FIXTURE_ROOT/fetches"
    mode=$(cat "$FIXTURE_ROOT/fetch-mode")
    echo "$mode" >> "$FIXTURE_ROOT/modes"
    case "$mode" in
        hold) while [ ! -f "$FIXTURE_ROOT/release-fetch" ]; do sleep .02; done ;;
        once|always|interrupt)
            count=$(wc -l < "$FIXTURE_ROOT/fetches")
            if [ "$mode" = interrupt ] && [ "$count" -gt 1 ]; then
                while [ ! -f "$FIXTURE_ROOT/release-retry" ]; do sleep .02; done
            fi
            if [ "$mode" = always ] || [ "$count" -eq 1 ]; then
                if [ "$mode" = always ]; then
                    awk 'BEGIN {for(i=0;i<3500;i++) print " * [new branch] refs/heads/topic-"i" -> origin/topic-"i}' >&2
                fi
                echo "error: cannot lock ref 'refs/remotes/origin/main': is at $(printf '%040x' "$count") but expected $(printf '%040x' 0)" >&2
                if [ "$mode" = always ]; then
                    awk 'BEGIN {for(i=0;i<3500;i++) print " * [new branch] refs/heads/tag-"i" -> origin/tag-"i}' >&2
                fi
                exit 1
            fi ;;
        permission) echo 'fatal: cannot update ref: Permission denied' >&2; exit 1 ;;
    esac
fi
exec "$FIXTURE_GIT" "$@"
"""


def exercise(args, root):
    address = free_port()
    prepare(root, free_port())
    config = json.loads((root / "runner.json").read_text())
    config.pop("inspect")
    config["workspace_root"] = str(root / "runner.runs")
    git = shutil.which("git")
    subprocess.run([git, "-C", root / "example", "worktree", "add", "--quiet", "--detach",
                    root / "linked"], check=True)
    wrapper = root / "bin/git"
    wrapper.parent.mkdir()
    wrapper.write_text(GIT)
    wrapper.chmod(0o755)
    (root / "fetch-scenario").touch()
    mode = root / "fetch-mode"
    fetches = root / "fetches"
    mode.write_text("hold")
    env = {**os.environ, "TEND_URL": f"http://{address}", "TEND_TOKEN": "isolated-fetch",
           "CODEX_HOME": str(root / "codex"), "PYTHONDONTWRITEBYTECODE": "1"}
    Path(env["CODEX_HOME"]).mkdir()

    def cli(*words):
        return json.loads(subprocess.check_output([args.cli, *words], env=env, timeout=6))

    def sql(db, statement, *params):
        with closing(sqlite3.connect(root / f"{db}.sqlite")) as conn:
            return conn.execute(statement, params).fetchall()

    def dispatch(prompt):
        message = cli("chat", "send", "main", prompt)["message_id"]
        return wait_for(lambda: next((m["issue_ids"][0] for m in cli("chat", "read", "main")["messages"]
                                      if m["id"] == message and m.get("issue_ids")), None), bool)

    def state(issue, expected):
        return wait_for(lambda: cli("issue", "read", issue), lambda view: view["status"] == expected)

    def reset(value):
        fetches.write_text("")
        mode.write_text(value)

    def fetched():
        return fetches.read_text().splitlines() if fetches.exists() else []

    def stop(process):
        process.terminate()
        process.wait(timeout=8)

    with ExitStack() as stack:
        tg = stack.enter_context(telegram())
        bridge = Channels(root, tg)
        origin = "https://tend.example"
        stack.enter_context(server(args.server, root, env, listen=address, web_origin=origin,
                                   main_channels_config=bridge.file))
        # Lose the first failed stop's acknowledgement; capture its real retry.
        def failed_stop(post):
            return [r["data"] for r in post.get("records", [])
                    if r["kind"] == "run" and r["data"]["phase"].get("outcome") == "failed"]

        lost_ack = set()

        def drop_stop_once(post, reply):
            for event in failed_stop(post):
                if event["event_id"] in reply.get("confirmed_runs", []) and not lost_ack:
                    lost_ack.add(event["event_id"])
                    return True
            return False

        proxy, posts = stack.enter_context(lose_first_response(
            address, drop_when=lambda reply: False, hold_response=drop_stop_once))
        processes = {}

        def start(runner):
            log = stack.enter_context((root / f"{runner}.log").open("a"))
            process = subprocess.Popen([args.runner, "--config", root / f"{runner}.json", "--db", root / f"{runner}.sqlite",
                                        "--app-server", sys.executable, TESTS / "fixtures/direct_owner_app_server.py",
                                        root], stderr=log, env={**env, "TEND_URL": f"http://{proxy}",
                                        "PATH": f"{wrapper.parent}:{env['PATH']}", "FIXTURE_GIT": git,
                                        "FIXTURE_ROOT": str(root)})
            stack.callback(stop, process)
            processes[runner] = process

        for runner, registration, agents in [
            ("first", "example", config["agents"]),
            ("second", "linked", [{"id": "economy", "category": "implementation-economy",
                                    "revision": "one", "model": "fixture-worker"}]),
        ]:
            path = root / f"{runner}.json"
            path.write_text(json.dumps({**config, "runner_id": runner, "agents": agents,
                                        "repos": [{"id": "example", "path": registration}]}))
            start(runner)
        wait_for(lambda: cli("runner", "list"), lambda rows: len(rows) == 2)
        turns = root / "hold-turns"
        turns.touch()
        first = dispatch(MERGE)
        wait_for(fetched, lambda rows: len(rows) == 1)
        second = dispatch(CI)
        wait_for(lambda: sql("second", "SELECT state FROM local_runs"), lambda rows: rows == [("prepared",)])
        # Another process opening the actual common dir observes the same lock.
        fd = os.open(root / "example/.git", os.O_RDONLY)
        try:
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                pass
            else:
                raise AssertionError("fetch did not lock the shared common dir")
        finally:
            os.close(fd)
        assert fetched() == [str(root / "example")]
        # While both registered paths contend, a fetch against an independent
        # common directory must finish through the same supervised mount entry.
        source = root / "source"
        subprocess.run([git, "-C", source, "remote", "add", "origin", root / "example"], check=True)
        proof = json.dumps({"path": str(source), "device": source.stat().st_dev, "inode": source.stat().st_ino})
        independent = subprocess.Popen([args.runner, "--run-mount-git", proof, "fetch", "origin"],
                                       cwd=source, stdin=subprocess.PIPE)
        try:
            assert independent.wait(timeout=5) == 0
        finally:
            independent.stdin.close()
            independent.wait(timeout=5)
        (root / "release-fetch").touch()
        state(first, "running")
        state(second, "running")
        assert fetched() == [str(root / "example"), str(root / "linked")]
        turns.unlink()
        state(first, "completed")
        state(second, "completed")

        reset("once")
        transient = state(dispatch("Start the transient fetch fixture."), "completed")
        assert len(fetched()) == 2
        assert sql("first", "SELECT first_error FROM local_fetch_retries WHERE run_id=?",
                   transient["run"]["run_id"])[0][0].count("but expected") == 1
        reset("always")
        (root / "app.fail-startup-relay").touch()
        persistent = "Start the persistent fetch fixture."
        failed = dispatch(persistent)
        failed_view = state(failed, "failed")
        failed_run = failed_view["run"]
        assert len(fetched()) == 2 and not failed_run.get("turn_id")
        assert "selected diagnostics" in failed_run["phase"]["error"]
        assert failed_run["startup_retry"]["status"] == "retried"
        assert "0001 but expected" in failed_run["startup_retry"]["first_error"]
        assert "0002 but expected" in failed_run["phase"]["error"]
        run = failed_run["run_id"]
        [(outcome, router_error, source)] = wait_for(lambda: sql("server", """
            SELECT r.outcome,r.error,m.id FROM router_inputs r JOIN chat_messages m ON m.seq=r.message_seq
            WHERE r.failed_start_run=? AND r.outcome IS NOT NULL""", run), bool)
        assert outcome == "failed" and "429" in router_error
        (root / "app.fail-startup-relay").unlink()
        wait_for(lambda: [event for post, _, _ in posts for event in failed_stop(post)
                          if event["run_id"] == run], lambda rows: len(rows) >= 2)
        payloads = sql("app", "SELECT input FROM start_requests WHERE input LIKE 'Tend Runner startup failure.%'")
        [payload] = [json.loads(text.split("\n", 1)[1]) for text, in payloads]
        assert payload["issue_id"] == failed and payload["fetch_retry"] == failed_run["startup_retry"]
        assert payload["reason"] == failed_run["phase"]["error"] and payload["run_id"] == run
        notices = [m for m in cli("chat", "read", "main")["messages"]
                   if m.get("reply_to") == source and "Runner startup failed before the model turn" in m["text"]]
        [notice] = notices
        number = failed_view["short_number"]
        for part in (f"[#{number}](/issues/{number})", run, payload["reason"], "retried once",
                     failed_run["startup_retry"]["first_error"], "leave a message on the Issue"):
            assert part in notice["text"], part
        # Provider receipts, not just the Web transcript, must preserve the usable link and original quote.
        headline = "Runner startup failed before the model turn for Issue"
        location = f"[#{number}]({origin}/issues/{number})"
        feishu_source = eventually(lambda: bridge.feishu_text(persistent))
        feishu_notice = eventually(lambda: bridge.feishu_text(headline))
        feishu_body = json.loads(feishu_notice["body"]["content"])["zh_cn"]["content"]
        assert any(location in part.get("text", "") for line in feishu_body for part in line), feishu_body
        assert feishu_notice["parent_id"] == feishu_source["message_id"]
        tg_source, _ = eventually(lambda: bridge.telegram_text(persistent))
        _, tg_notice = eventually(lambda: bridge.telegram_text(headline))
        assert location in tg_notice["rich_message"]["markdown"], tg_notice
        assert tg_notice["reply_parameters"]["message_id"] == tg_source["message_id"]
        assert sql("server", "SELECT count(*) FROM attentions") == [(0,)]
        reset("ok")
        cli("issue", "message", failed, "Repository repaired. Continue the original work.", "recover")
        recovered = state(failed, "completed")
        assert recovered["run"]["run_id"] != run and len(fetched()) == 1

        reset("hold")
        (root / "release-fetch").unlink()
        cancelled = dispatch("Start the cancelled fetch fixture.")
        wait_for(fetched, bool)
        task = cli("issue", "read", cancelled)["task_id"]
        cli("task", "stop", task, "stop-during-fetch")
        state(cancelled, "cancelled")
        assert sql("first", "SELECT count(*) FROM local_runs WHERE state!='stopped'") == [(0,)]

        reset("ok")
        parent = dispatch(MULTI)
        wait_for(lambda: (root / "parent-received").exists(), bool)
        [failure] = [item for item in json.loads((root / "parent-received").read_text())
                     if item["kind"] == "task_stopped"]
        child_run = cli("issue", "read", failure["child_issue_id"])["run"]
        assert child_run["startup_retry"]["status"] == "not_retried"
        assert "Permission denied" in failure["summary"], failure
        assert (root / "modes").read_text().splitlines().count("permission") == 1
        assert state(parent, "completed")
        assert sql("server", "SELECT failed_start_run FROM router_inputs WHERE failed_start_run IS NOT NULL") == [(run,)]

        reset("interrupt")
        interrupted = dispatch("Start the interrupted fetch fixture.")
        wait_for(fetched, lambda rows: len(rows) == 2)
        runner = cli("issue", "read", interrupted)["placement"]["runner_id"]
        [(original_run,)] = sql(runner, "SELECT id FROM local_runs WHERE state='prepared'")
        processes[runner].kill()
        processes[runner].wait(timeout=5)
        start(runner)
        ended = state(interrupted, "failed")["run"]
        assert ended["run_id"] == original_run and len(fetched()) == 2
        assert ended["startup_retry"]["status"] == "interrupted" and not ended.get("turn_id")
        assert "reserved fetch retry result" in ended["phase"]["error"]
        assert "but expected" in ended["startup_retry"]["first_error"]
        wait_for(lambda: sql("server", "SELECT outcome FROM router_inputs WHERE failed_start_run=?", original_run),
                 lambda rows: rows == [("completed",)])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("server", "cli", "runner"):
        parser.add_argument(name, type=lambda path: Path(path).resolve())
    with tempfile.TemporaryDirectory(prefix="tend-workspace-fetch-") as temp:
        try:
            exercise(parser.parse_args(), Path(temp))
        except Exception:
            for log in Path(temp).glob("*.log"):
                print(log.read_text()[-4000:], file=sys.stderr)
            raise
    print("PASS shared fetch, concurrent turns, bounded retry, replay, recovery, cancellation and child route")
