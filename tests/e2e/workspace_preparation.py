"""Exercise preparation on a real worktree with a gated post-checkout hook."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from urllib.request import Request, urlopen

from chat import lose_first_response, server, wait_for
from direct_interactive_issues import BACKLOG, FIXTURE
from issue_chat import WEB, free_port, prepare

REPO = "florak-fixture"
AGENT = "Iris"
GATE = """#!/bin/sh
set -eu
scenario=$(cat "$FIXTURE_ROOT/scenario")
touch "$FIXTURE_ROOT/$scenario.$1.entered"
while [ ! -e "$FIXTURE_ROOT/$scenario.$1.release" ]; do sleep .05; done
"""
GIT = """#!/bin/sh
set -eu
if [ "$1" = fetch ]; then
    "$FIXTURE_ROOT/gate" fetch
fi
exec "$FIXTURE_GIT" "$@"
"""
POST_CHECKOUT = """#!/bin/sh
set -eu
"$FIXTURE_ROOT/gate" checkout
if [ "$(cat "$FIXTURE_ROOT/scenario")" = failure ]; then
    echo fixture-private-git-output >&2
    exit 42
fi
"""


def script(path, text):
    path.write_text(text)
    path.chmod(0o755)


def exercise(args, root):
    prepare(root, free_port())
    address = free_port()
    url = f"http://{address}"
    settings = json.loads((root / "runner.json").read_text())
    settings.pop("inspect")
    settings["agents"] = [{**settings["agents"][1], "id": AGENT}]
    settings["repos"][0]["id"] = REPO
    config = root / "runner.json"
    config.write_text(json.dumps(settings))
    (root / "bin").mkdir()
    script(root / "bin/git", GIT)
    script(root / "gate", GATE)
    script(root / "example/.git/hooks/post-checkout", POST_CHECKOUT)
    home = root / "fixture-home"
    home.mkdir()
    env = {**os.environ, "TEND_URL": url, "TEND_TOKEN": "preparation-fixture",
           "CODEX_HOME": str(home), "PYTHONDONTWRITEBYTECODE": "1"}
    command = [args.runner, "--config", config, "--db", root / "runner.sqlite"]

    def cli(*words):
        return json.loads(subprocess.check_output([args.cli, *words], env=env, timeout=8))

    def api(path, payload=None):
        req = Request(f"{url}/api/v1/{path}", headers={
            "Authorization": f"Bearer {env['TEND_TOKEN']}", "Content-Type": "application/json",
        }, data=json.dumps(payload).encode() if payload is not None else None)
        with urlopen(req, timeout=8) as response:
            return json.load(response)

    def page(number):
        return api(f"issues/{number}/messages?timeline=activity")

    def facts(page, kind):
        return [row for row in page["delivery_entries"]
                if row.get("event") and row["event"]["fact"].get("type") == kind]

    def board(issue, column):
        return next((row for row in api(f"issue-board/view?view=column&stage={column}")["issues"]
                     if row["id"] == issue), None)

    def prep(number, state, phase=None):
        def matching(rows):
            return len(rows) == 1 and rows[0]["event"]["fact"]["state"] == state and (
                phase is None or rows[0]["event"]["fact"]["phase"] == phase)
        [row] = wait_for(lambda: facts(page(number), "workspace_preparation"), matching)
        return row

    with ExitStack() as stack:
        stack.enter_context(server(args.server, root, env, listen=address,
                                   web_dir=WEB / "dist" if args.screenshots else None))
        proxy, posts = stack.enter_context(lose_first_response(
            address, drop_when=lambda reply: bool(reply.get("confirmed_preparations"))))
        log = stack.enter_context((root / "runner.log").open("w"))
        process = subprocess.Popen([*command, "--app-server", sys.executable, "-B", FIXTURE, root],
                                   stderr=log, env={**env, "TEND_URL": f"http://{proxy}",
                                   "PATH": f"{root / 'bin'}:{env['PATH']}",
                                   "FIXTURE_ROOT": str(root), "FIXTURE_GIT": shutil.which("git")})

        def stop():
            for scenario in ("success", "failure"):
                for phase in ("fetch", "checkout"):
                    (root / f"{scenario}.{phase}.release").touch()
            process.terminate()
            process.wait(timeout=8)

        stack.callback(stop)
        wait_for(lambda: cli("runner", "list"), bool)
        for scenario, title, expected in [
            ("success", "工作区准备验收 · 成功场景", "complete"),
            ("failure", "工作区准备验收 · 失败场景", "failed"),
        ]:
            (root / "scenario").write_text(scenario)
            issue = cli("issue", "create", BACKLOG, scenario, "--title", title, "--repo", REPO)
            number = issue["short_number"]
            issue_id = issue["issue_id"]
            wait_for((root / f"{scenario}.fetch.entered").exists, bool)
            first = prep(number, "preparing", "fetch")
            attempt = first["event"]["fact"]["attempt"]

            def observed_posts():
                return [(request, obs) for request, _, _ in list(posts)
                        for obs in request.get("workspace_preparations", [])
                        if obs["attempt"] == attempt]

            if scenario == "success":
                wait_for(observed_posts, lambda found: len(found) >= 2 and found[0][1] == found[1][1])
            first_page = page(number)
            assert not facts(first_page, "run_start") and not (root / issue_id).exists()
            card = board(issue_id, "todo")
            assert card["task_state"] == "accepted" and card["running"] == 0
            assert card["preparation"] == {"agent": AGENT, "repo_id": REPO, "phase": "fetch"}
            (root / f"{scenario}.fetch.release").touch()
            wait_for((root / f"{scenario}.checkout.entered").exists, bool)
            checkout = prep(number, "preparing", "checkout")
            assert checkout["seq"] == first["seq"] and checkout["recorded_ms"] == first["recorded_ms"]
            assert checkout["event"]["fact"]["attempt"] == attempt
            delta = api(f"issues/{number}/messages?timeline=activity&since={first_page['activity_version']}")
            changed = facts(delta, "workspace_preparation")
            assert len(changed) == 1 and changed[0]["seq"] == checkout["seq"], (delta, checkout)
            assert changed[0]["event"] == checkout["event"], (changed[0], checkout)
            assert not facts(page(number), "run_start") and not (root / issue_id).exists()
            assert board(issue_id, "todo")["preparation"]["phase"] == "checkout"

            if args.screenshots:
                subprocess.run(["node", WEB / "tests/workspace-preparation.mjs"], check=True, timeout=55,
                               env={**env, "FIXTURE_SCENARIO": scenario, "FIXTURE_ISSUE": str(number),
                                    "FIXTURE_ROOT": str(root), "TEND_SCREENSHOTS": str(args.screenshots)})
            else:
                (root / f"{scenario}.checkout.release").touch()
            final = prep(number, expected, "checkout")
            assert final["seq"] == first["seq"] and final["event"]["fact"]["attempt"] == attempt
            assert final["event"]["fact"]["elapsed_ms"] >= 0
            assert final["event"]["fact"]["repository"] == REPO
            assert "fixture-private-git-output" not in json.dumps(final)
            waiting = wait_for(lambda: board(issue_id, "waiting"), bool)
            assert waiting["running"] == 0 and "preparation" not in waiting
            if scenario == "success":
                wait_for(lambda: root.joinpath(issue_id, "run-0.json").is_file(), bool)
                assert any(msg["kind"] == "run" for msg in page(number)["messages"])
            else:
                assert not (root / issue_id).exists()
                assert not any(msg["kind"] == "run" for msg in page(number)["messages"])

            # Replay an already acknowledged full Task, then send an older
            # genuine snapshot after the terminal one. Neither changes the row.
            subprocess.run([*command, "--reconcile", issue["task_id"]], env=env, check=True, timeout=12)
            before = page(number)["activity_version"]
            request, old = observed_posts()[0]
            replay = {k: request[k] for k in ("protocol", "profile")}
            receipt = api(f"runners/{settings['runner_id']}/reconcile/{issue['task_id']}",
                          {**replay, "receipts": [], "workspace_preparations": [old]})
            assert receipt["confirmed_preparations"] == [
                {"attempt": attempt, "revision": old["revision"]}
            ]
            assert page(number)["activity_version"] == before
            assert prep(number, expected) == final and "preparation" not in board(issue_id, "waiting")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("server", "cli", "runner"):
        parser.add_argument(name, type=lambda path: Path(path).resolve())
    parser.add_argument("--screenshots", type=lambda path: Path(path).resolve())
    with tempfile.TemporaryDirectory(prefix="tend-workspace-preparation-") as temp:
        try:
            exercise(parser.parse_args(), Path(temp))
        except Exception:
            for log in Path(temp).glob("*.log"):
                print(log.read_text()[-6000:], file=sys.stderr)
            raise
    print("PASS slow checkout, success/failure, independent Run start, lost ACK and replay")
