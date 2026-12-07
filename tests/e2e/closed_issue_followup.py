"""Exercise closed Owner follow-ups through real Server, Runner, and Codex on loopback."""

import argparse
from contextlib import ExitStack, closing
import http.client
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
from threading import Event

from chat import lose_first_response, server, wait_for
from issue_chat import TESTS, WEB, free_port, prepare
from runner_native_handoff import MODEL, PROXY, REQUEST, native_provider

SUMMARY = "The original report verified the fixture delivery against its own acceptance gate."
ORIGINAL = "The original native turn reviewed the blue acceptance marker."
ASK = "Could you check what the original blue marker meant?"
ANSWER = "It was a fixture for the original native turn."
WAIT = "Please wait for the next example CI result."
RECHECK = "Please confirm the fixture and close this Issue again."
PULL = "https://github.com/example/guide/pull/82"


def exercise(args, root):
    address = free_port()
    prepare(root, free_port())
    settings = json.loads((root / "runner.json").read_text())
    settings.pop("inspect")
    home = root / "runner-home"
    home.mkdir(mode=0o700)
    os_home = root / "os-home"
    os_home.mkdir()
    (root / "native-mode").write_text("closed-followup")
    (root / "direct-main-sha").write_text("d" * 40)
    (root / "wait-mode").write_text("pending")
    settings["workspace_root"] = str(root / "workspace")
    settings["agents"] = [{"id": "named", "category": "implementation-economy", "revision": "one",
                           "model": MODEL, "reasoning_effort": "low", "app_server": "native"}]
    launcher = root / "fixture-launcher"
    if args.launcher_unavailable:
        launcher.symlink_to(sys.executable)
    settings["app_servers"] = {"native": {"program": str(launcher) if args.launcher_unavailable else sys.executable,
        "args": [str(PROXY), str(args.codex), str(root)], "codex_home": str(home)}}
    env = {"PATH": os.environ["PATH"], "HOME": str(os_home), "NO_PROXY": "127.0.0.1,localhost",
           "TEND_URL": f"http://{address}", "TEND_TOKEN": "closed-issue-fixture",
           "TEND_FIXTURE_MODEL_KEY": "isolated-only", "CODEX_HOME": str(root / "router-home"),
           "GH_TOKEN": "fixture-read-token", "TEND_GITHUB_FIXTURE_DIR": str(root),
           "PYTHONDONTWRITEBYTECODE": "1"}

    def sql(db, statement, *params):
        with closing(sqlite3.connect(f"file:{root / (db + '.sqlite')}?mode=ro", uri=True)) as connection:
            return connection.execute(statement, params).fetchall()

    def report(_):
        [(file,)] = sql("predecessor", "SELECT id FROM local_work_operations "
                        "WHERE json_extract(operation,'$.action.kind')='submit_artifact'")
        return "tend_report_result", {"summary": SUMMARY, "artifact_ids": [file]}

    first_gate, final_gate = Event(), Event()
    close = "tend_close_issue", {"summary": "The fixture work is settled."}
    if args.wait:
        steps = [("tend_submit_artifact", {"path": "repos/example/README.md"}), report, close,
                 ORIGINAL, ("tend_waitfor", {"url": PULL, "event": "ci", "state": "success"}),
                 "I will wait for the requested CI result."]
    else:
        steps = [("tend_submit_artifact", {"path": "repos/example/README.md"}), report, close,
                 ORIGINAL, ANSWER, close, "Closed explicitly from the open follow-up.",
                 close, "Closed explicitly again after the new Run reopened this Issue."]
    gates = {4: first_gate}
    if not args.wait:
        gates[7] = final_gate

    def cli(*words):
        return json.loads(subprocess.check_output([args.cli, *words], env=env, timeout=8))

    def request(path, payload=None):
        with closing(http.client.HTTPConnection(address, timeout=8)) as client:
            client.request("GET" if payload is None else "POST", path,
                           None if payload is None else json.dumps(payload),
                           {"Authorization": f"Bearer {env['TEND_TOKEN']}", "Content-Type": "application/json"})
            response = client.getresponse()
            data = json.loads(response.read())
            assert response.status < 300, (response.status, data)
            return data

    with ExitStack() as stack:
        stack.enter_context(server(args.server, root, env, listen=address,
                                   github_cli=TESTS / "fixtures/github_cli.py",
                                   web_dir=WEB / "dist" if args.web else None))
        base_url, calls = stack.enter_context(native_provider(steps, gates))
        config = f'''model = "{MODEL}"
model_provider = "isolated"
[model_providers.isolated]
name = "Local isolated provider"
base_url = "{base_url}"
wire_api = "responses"
env_key = "TEND_FIXTURE_MODEL_KEY"
'''
        (home / "config.toml").write_text(config)
        paused = Event()
        proxy, posts = stack.enter_context(lose_first_response(
            address, drop_when=lambda _: False, block_requests=lambda _: paused.is_set()))

        def spawn(generation, profile):
            settings_file = root / f"{generation}.json"
            settings_file.write_text(json.dumps(profile))
            log = stack.enter_context((root / f"{generation}.log").open("ab"))
            process = subprocess.Popen([args.runner, "--db", root / f"{generation}.sqlite",
                "--config", settings_file, "--app-server", "/bin/false"],
                cwd=root, stderr=log, env={**env, "TEND_URL": f"http://{proxy}",
                                           "TEND_FIXTURE_GENERATION": generation})

            def cleanup():
                if process.poll() is None:
                    process.terminate()
                    try:
                        process.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait(timeout=5)
            stack.callback(cleanup)
            return process

        old = spawn("predecessor", settings)
        wait_for(lambda: cli("runner", "list"), bool)
        source = cli("chat", "send", "main", REQUEST)["message_id"]
        [issue] = wait_for(lambda: next((m.get("issue_ids") for m in cli("chat", "read", "main")["messages"]
                                        if m["id"] == source), None), bool)
        view = lambda: cli("issue", "read", issue)
        before = wait_for(view, lambda x: x["status"] == "completed" and x["issue_state"] == "closed")
        original = before["run"]
        assert "stopped_execution" not in original
        previous_task = before["task_id"]
        [(report_id, artifact_id)] = wait_for(lambda: sql("server",
            "SELECT report.id, artifact.id FROM issue_reports report JOIN report_artifacts link "
            "ON link.report_id=report.id JOIN artifacts artifact ON artifact.id=link.artifact_id "
            "WHERE report.issue_id=? AND artifact.available=1", issue), bool)
        old_thread = original["thread_id"]
        [rollout] = (home / "sessions").rglob(f"rollout-*-{old_thread}.jsonl")
        generation = "predecessor"
        writer = settings["runner_id"]
        if args.mode != "same-runner":
            generation, writer = "successor", "next-runner"
            spawn(generation, {**settings, "runner_id": writer, "standby": True})
            wait_for(lambda: cli("runner", "list"), lambda rows: len(rows) == 2)
            cli("runner", "replace", settings["runner_id"], writer)
            assert old.wait(timeout=25) == 0
            # Prove this isn't relying on the original Runner's local DB.
            (root / "predecessor.sqlite").rename(root / "retired-runner.sqlite")
        if args.mode == "missing":
            rollout.rename(root / "removed-original.jsonl")
        elif args.mode == "home-changed":
            home.rename(root / "removed-original-home")
            home.mkdir(mode=0o700)
            (home / "config.toml").write_text(config)

        def card():
            return next(row for row in request("/api/v1/issue-board")["issues"] if row["id"] == issue)

        def projection():
            [(stage, time, state)] = sql("server",
                "SELECT board_stage,board_entered_at,state FROM issues WHERE id=?", issue)
            return stage, time, state

        browser = None
        if args.web:
            browser = subprocess.Popen(["node", WEB / "tests/closed-issue-followup.mjs", root,
                                        str(before["short_number"])], env={**env, "HOME": os.environ["HOME"],
                                        "TEND_FOLLOWUP_SCREENSHOTS": str(args.web)})
            stack.callback(lambda: browser.kill() if browser.poll() is None else None)

        def board(step, stage, state, running, *, render=True):
            saved = projection()
            assert (saved[0], saved[2]) == (stage, state), (step, saved)
            for _ in range(3):
                item = card()
                assert (item["stage"], item["issue_state"], item["running"]) == (stage, state, running), item
            assert projection() == saved
            if browser and render:
                (root / f"web-{step}").write_text(stage)
                wait_for(lambda: (root / f"web-done-{step}").exists() or browser.poll() is not None,
                         bool, timeout=22)
                assert browser.poll() is None, browser.returncode
            return saved[1]

        initial_entry = board("settled", "done", "closed", 0)
        block = root / "block-followup-turn"
        block.touch()
        stack.callback(block.unlink, missing_ok=True)
        question = WAIT if args.wait else ASK
        input_run = None
        offline_launcher = root / "offline-launcher"
        if args.launcher_unavailable:
            launcher.rename(offline_launcher)
        paused.set()
        queued = cli("issue", "message", issue, question, "first-followup")
        assert view()["status"] in {"awaiting_assignment", "awaiting_receipt"}
        assert board("queued", "done", "closed", 0, render=False) == initial_entry
        paused.clear()
        if args.launcher_unavailable:
            [(input_run, assignment_id, thread, turn, pid)] = wait_for(
                lambda: sql(generation, "SELECT id,assignment_id,thread_id,turn_id,process_pid FROM local_runs "
                            "WHERE state='prepared' AND resume_retry_at > 0"),
                bool)
            assert thread is turn is pid is None
            assert len(calls) == 4
            assert sql(generation, "SELECT id FROM run_outbox WHERE assignment_id=?", assignment_id) == []
            assert sql("server", "SELECT run_id FROM issue_inputs WHERE json_extract(payload,'$.message.id')=?",
                       queued["message_id"]) == [(None,)]
            assert wait_for(view, lambda x: x["status"] == "accepted").get("run") is None
            assert board("preflight", "done", "closed", 0, render=False) == initial_entry
            offline_launcher.rename(launcher)
        wait_for((root / "before-native-start").exists, bool, timeout=25)
        accepted = wait_for(view, lambda x: x["status"] == "accepted")
        assert accepted["task_id"] != previous_task and accepted["placement"]["runner_id"] == writer
        assert accepted["issue_state"] == "closed" and accepted.get("run") is None
        assert board("accepted", "done", "closed", 0) == initial_entry
        block.unlink()
        running = wait_for(view, lambda x: x["status"] == "running", timeout=20)
        assert running["issue_state"] == "open" and running["task_id"] == accepted["task_id"]
        running_entry = board("running", "in_progress", "open", 1)
        assert running_entry > initial_entry
        wait_for(lambda: len(calls), lambda n: n == 5, timeout=20)
        followup_prompt = json.dumps(calls[4], ensure_ascii=False)
        reused = args.mode in {"same-runner", "replacement"}
        assert question in followup_prompt
        assert ("close again when settled" in followup_prompt) != reused
        assert (ORIGINAL in followup_prompt) == reused
        this_run = running["run"]
        injected = (root / f"native-input-{this_run['run_id']}.json").read_text()
        for value in (SUMMARY, report_id, artifact_id):
            assert (value in injected) != reused
            assert value in followup_prompt
        assert str(home) not in injected and "stopped_execution" not in injected and "codex_home" not in injected
        assert this_run["run_id"] != original["run_id"] and this_run["turn_id"] != original["turn_id"]
        assert (this_run["thread_id"] == old_thread) == reused
        if input_run:
            assert this_run["run_id"] == input_run
        first_gate.set()
        latest = wait_for(view, lambda x: x["status"] == ("waiting" if args.wait else "completed"))
        assert latest["issue_state"] == "open" and latest["run"]["phase"]["state"] == "stopped"
        assert board("stopped", "waiting", "open", 0) > running_entry
        if not args.wait:
            idle = card()
            assert idle["waiting_for"] == "continuation" and not idle.get("waiting_ci_urls")
        [(consumed_run,)] = sql("server", "SELECT run_id FROM issue_inputs "
            "WHERE json_extract(payload,'$.message.id')=?", queued["message_id"])
        assert consumed_run == this_run["run_id"]

        def effects():
            return [(a["previous"], a["current"], a.get("run_id")) for a in
                    cli("notification", "list", "main")["activities"]
                    if a["issue_id"] == issue and a["task_id"] is None]

        assert effects() == [("closed", "open", this_run["run_id"]), ("open", "closed", None)]
        if not args.wait:
            cli("issue", "message", issue, RECHECK, "second-followup")
            again_closed = wait_for(view, lambda x: x["status"] == "completed" and x["issue_state"] == "closed")
            assert again_closed["task_id"] != running["task_id"]
            cli("issue", "message", issue, RECHECK, "third-followup")
            last = wait_for(view, lambda x: x["status"] == "running")
            final_gate.set()
            wait_for(view, lambda x: x["status"] == "completed" and x["issue_state"] == "closed")
            reclosed_at = board("reclosed", "done", "closed", 0)
            last_run = last["run"]["run_id"]
            before_replay = effects()
            assert before_replay == [("open", "closed", None), ("closed", "open", last_run),
                                     ("open", "closed", None), ("closed", "open", this_run["run_id"]),
                                     ("open", "closed", None)]

            # Reconcile the exact same Started/Stopped and close against the
            # settled Issue through both real sync endpoints.
            profile = next(req["profile"] for req, _, _ in posts if req["profile"]["runner_id"] == writer)
            records = sql(generation, "SELECT record_kind, observation FROM run_outbox WHERE assignment_id=? "
                          "AND record_kind IN ('run','operation') ORDER BY rowid", last["placement"]["assignment_id"])
            payload = {"profile": profile, "protocol": next(req["protocol"] for req, _, _ in posts),
                       "receipts": [], "records": [{"kind": kind, "data": json.loads(raw)} for kind, raw in records]}
            for path in (f"/api/v1/runners/{writer}/sync",
                         f"/api/v1/runners/{writer}/reconcile/{last['task_id']}"):
                reply = request(path, payload)
                assert len(reply["confirmed_runs"]) == 2 and len(reply["confirmed_operations"]) == 1
                assert effects() == before_replay and projection() == ("done", reclosed_at, "closed")
            cli("issue", "reopen", issue, "Explicit fixture reopen", "explicit-reopen")
            reopened_at = board("explicit", "waiting", "open", 0)
            assert reopened_at > reclosed_at
            cli("issue", "backlog", issue, "explicit-park")
            assert board("parked", "backlog", "open", 0) > reopened_at
            assert sql("server", "SELECT issue_id FROM issue_parks WHERE issue_id = ?", issue) == [(issue,)]
            cli("issue", "cancel", issue, "Fixture cancellation", "cancel")
            board("cancelled", "cancelled", "cancelled", 0)
            assert effects()[:2] == [("open", "cancelled", None), ("closed", "open", None)]
            assert len(calls) == len(steps)
        if browser:
            assert browser.wait(timeout=15) == 0

        trace = [json.loads(line) for line in (root / "native-rpc.ndjson").read_text().splitlines()]
        starts = [e for e in trace if e["event"] == "turn/start"]
        assert starts[:2] == [
            {"generation": "predecessor", "event": "turn/start", "thread": old_thread, "client": original["run_id"]},
            {"generation": generation, "event": "turn/start", "thread": this_run["thread_id"], "client": this_run["run_id"]}]
        assert any(e["event"] == "thread/resume" and e["thread"] == old_thread for e in trace) == (
            reused or args.mode == "missing")
        assert sum(e["event"] == "thread/start" for e in trace) == (1 if reused else 2)
        if reused:
            turns = {row["payload"]["turn_id"] for line in rollout.read_text().splitlines()
                     if (row := json.loads(line))["type"] == "turn_context"}
            assert {original["turn_id"], this_run["turn_id"]} <= turns
        print(json.dumps({"mode": args.mode, "wait": args.wait, "issue": issue, "preflight_retry_run": input_run,
                          "old": [previous_task, original["run_id"], old_thread, original["turn_id"]],
                          "new": [accepted["task_id"], this_run["run_id"], this_run["thread_id"], this_run["turn_id"]],
                          "reused": reused, "report_fallback_verified": not reused, "events": trace}), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("server", "cli", "runner", "codex"):
        parser.add_argument(name, type=lambda path: Path(path).resolve())
    parser.add_argument("--mode", choices=("same-runner", "replacement", "home-changed", "missing"),
                        default="replacement")
    parser.add_argument("--wait", action="store_true")
    parser.add_argument("--launcher-unavailable", action="store_true",
                        help="hold one prepared Run while the successor's launcher is temporarily unavailable")
    parser.add_argument("--web", type=lambda path: Path(path).resolve())
    args = parser.parse_args()
    if args.wait and args.web:
        parser.error("--wait does not run the browser lifecycle")
    if args.launcher_unavailable and args.mode != "replacement":
        parser.error("--launcher-unavailable requires --mode replacement")
    with tempfile.TemporaryDirectory(prefix="tend-closed-followup-") as directory:
        root = Path(directory)
        try:
            exercise(args, root)
        except BaseException:
            for path in (*root.glob("*.log"), *root.glob("native-rpc.ndjson")):
                print(path.name, path.read_text(), file=sys.stderr)
            raise


if __name__ == "__main__":
    main()
