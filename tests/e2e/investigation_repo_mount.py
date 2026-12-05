"""Check no-repo investigation mounting against real Tend processes and Git."""

import argparse
import json
import os
from pathlib import Path
import shutil
import signal
import sqlite3
import subprocess
import sys
import tempfile
import time

from chat import server, wait_for


FIXTURE = Path(__file__).resolve().parents[1] / "fixtures/investigation_repo_mount_app_server.py"


def git(*args, **options):
    return subprocess.run(["git", *args], check=True, text=True, **options)


def prepare(root):
    source, origin, cache = (root / name for name in ("source", "origin.git", "repo-cache"))
    git("init", "--quiet", "-b", "main", source)
    (source / "AGENTS.md").write_text("Read src/retry.py to verify the retry rule.\n")
    (source / ".gitignore").write_text("ignored-notes.txt\n")
    (source / "src").mkdir()
    retry = source / "src/retry.py"
    retry.write_text("def retry(retry_budget):\n    return 'queued'\n")

    def commit():
        git("-C", source, "add", ".")
        git("-C", source, "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
            "commit", "--quiet", "-m", "fixture")

    commit()
    git("-C", source, "branch", "release")
    git("clone", "--bare", "--quiet", source, origin)
    git("clone", "--quiet", origin, cache)
    offline = root / "offline-cache"
    git("clone", "--quiet", origin, offline)
    git("-C", offline, "remote", "set-url", "origin", root / "missing-remote")
    for name in ("hook", "blocked", "crash"):
        git("clone", "--quiet", origin, root / f"{name}-cache")
    hooks = root / "hooks"
    hooks.mkdir()
    after_checkout = hooks / "post-checkout"
    after_checkout.write_text("#!/bin/sh\nexit 1\n")
    after_checkout.chmod(0o700)
    git("-C", root / "hook-cache", "config", "core.hooksPath", hooks)
    git("-C", source, "switch", "--quiet", "release")
    retry.write_text("def retry(retry_budget):\n    if retry_budget == 0:\n        return 'dropped'\n    return 'queued'\n")
    commit()
    git("-C", source, "push", "--quiet", origin, "release")
    base = git("-C", source, "rev-parse", "HEAD", capture_output=True).stdout
    assert git("-C", cache, "rev-parse", "origin/release", capture_output=True).stdout != base
    (root / "expected-base").write_text(base)
    (root / "runner.json").write_text(json.dumps({
        "runner_id": "fixture-runner", "host_id": "fixture-host", "slot_limit": 1,
        "workspace_root": str(root / "workspaces"),
        "repos": [
            {"id": "example", "path": str(cache), "default_branch": "release"},
            {"id": "missing", "path": str(root / "missing-cache")},
            {"id": "offline", "path": str(offline)},
            {"id": "hook", "path": str(root / "hook-cache")},
            {"id": "blocked", "path": str(root / "blocked-cache")},
            {"id": "crash", "path": str(root / "crash-cache")},
        ],
        "agents": [{"id": "investigator", "category": "investigation", "revision": "one",
                    "model": "fixture-investigator"},
                   {"id": "coordinator", "category": "implementation", "revision": "one",
                    "model": "fixture-coordinator"}],
    }))
    shim = root / "bin"
    shim.mkdir()
    git_wrapper = shim / "git"
    git_wrapper.write_text(
        '#!/bin/sh\n'
        'if [ "$1" = fetch ] && [ "$(pwd -P)" = "$FIXTURE_ROOT/blocked-cache" ]; then\n'
        '    sleep 120 &\n'
        '    printf "%s %s\\n" "$$" "$!" > "$FIXTURE_ROOT/blocked-pids"\n'
        '    wait\n'
        'elif [ "$1 $2" = "worktree add" ] && [ "$(pwd -P)" = "$FIXTURE_ROOT/crash-cache" ]; then\n'
        '    (while [ ! -f "$FIXTURE_ROOT/release-crash-git" ]; do sleep 0.1; done; exec "$REAL_GIT" "$@") &\n'
        '    printf "%s %s %s\\n" "$PPID" "$$" "$!" > "$FIXTURE_ROOT/crash-pids"\n'
        '    wait\n'
        'else\n'
        '    exec "$REAL_GIT" "$@"\n'
        'fi\n'
    )
    git_wrapper.chmod(0o700)


def exercise(args, root):
    prepare(root)
    codex = root / "fixture-codex"
    codex.mkdir()
    env = {**os.environ, "TEND_TOKEN": "investigation-repo-fixture", "CODEX_HOME": str(codex),
           "TEND_AGENT_CONFIG_RELOAD_SECONDS": "1"}

    def cli(*words):
        return json.loads(subprocess.check_output([args.cli, *words], env=env, timeout=5))

    def sql(db, query, *values):
        with sqlite3.connect(root / f"{db}.sqlite") as connection:
            return connection.execute(query, values).fetchall()

    def dispatch(text):
        message = cli("chat", "send", "main", text)["message_id"]
        row = wait_for(
            lambda: next((m for m in cli("chat", "read", "main")["messages"] if m["id"] == message), {}),
            lambda m: bool(m.get("issue_ids")), timeout=25,
        )
        [issue] = row["issue_ids"]
        return message, issue

    def state(issue, status, *, closed=False):
        return wait_for(lambda: cli("issue", "read", issue),
                        lambda i: i["status"] == status and (i["issue_state"] == "closed") == closed,
                        timeout=25)

    def evidence(issue):
        return [json.loads(line) for line in (root / f"{issue}.jsonl").read_text().splitlines()]

    def check_single_task(issue, task):
        assert sql("server", "SELECT id, repo_ids FROM tasks WHERE issue_id=?", issue) == [(task, "[]")]
        assert sql("server", "SELECT id FROM issues WHERE parent_issue_id=?", issue) == []

    def reclaim(issue, operation):
        cli("workspace", "reclaim", issue, operation)
        return wait_for(lambda: cli("workspace", "status", operation),
                        lambda row: row["state"] != "pending")

    def process_is_stopped(pid):
        process = subprocess.run(["ps", "-p", str(pid), "-o", "stat="], capture_output=True, text=True)
        return process.returncode == 1 or process.stdout.strip().startswith("Z")

    def check_stalled_git(issue):
        active = state(issue, "running")
        wait_for((root / "blocked-pids").is_file, bool)
        task, run = active["task_id"], active["run"]["run_id"]
        cli("run", "steer", run, "Continue in the same turn.", "mount-steer")
        wait_for(lambda: cli("control", "read", "mount-steer"), lambda row: row["state"] == "delivered")
        cli("task", "stop", task, "mount-stop")
        stop = wait_for(lambda: cli("control", "read", "mount-stop"),
                        lambda row: row["state"] == "stopped", timeout=8)
        assert stop["task_id"] == task and (root / "mount-interrupted").exists()
        assert state(issue, "cancelled")["run"]["run_id"] == run
        pids = (root / "blocked-pids").read_text().split()
        assert len(pids) == 2
        assert all(process_is_stopped(pid) for pid in pids), pids
        assert json.loads((root / "workspaces/workspaces" / issue / "mounts.json").read_text()) == []

    def start_runner(log):
        # Give the Runner its own session so a test harness that adopts
        # orphans cannot accidentally keep its process groups non-orphaned.
        return subprocess.Popen([
            args.runner, "--config", root / "runner.json", "--db", root / "runner.sqlite",
            "--app-server", sys.executable, FIXTURE, root, "work",
        ], env={**env, "FIXTURE_ROOT": str(root), "REAL_GIT": shutil.which("git"),
                "PATH": f"{root / 'bin'}:{env['PATH']}"}, stderr=log, start_new_session=True)

    with server(args.server, root, env, router_fixture=FIXTURE) as address:
        env["TEND_URL"] = f"http://{address}"
        with (root / "runner.log").open("w+") as log:
            runner = start_runner(log)
            try:
                wait_for(lambda: cli("runner", "list"), bool)
                _, enough = dispatch("飞书群线索（材料已足够）。请在原调查里复述确认的现象。")
                enough_run = state(enough, "completed", closed=True)
                check_single_task(enough, enough_run["task_id"])
                assert not list((root / "workspaces/workspaces" / enough / "repos").iterdir())
                _, coordinator = dispatch("飞书群线索 [coordinator]，请 Owner 核对源码。")
                done = state(coordinator, "completed", closed=True)
                check_single_task(coordinator, done["task_id"])
                task_root = root / "workspaces/workspaces" / done["issue_id"]
                assert (task_root / "repos/example/src/retry.py").is_file()
                assert reclaim(coordinator, "coordinator-mount")["state"] == "reclaimed"
                assert sql("runner", "SELECT json_extract(command, '$.keys[0]') "
                           "FROM local_workspace_reclaims WHERE id='coordinator-mount'") == [(coordinator,)]
                assert not task_root.exists()
                _, custom_guide = dispatch("飞书群线索 [coordinator-guide]，请 Owner 核对源码。")
                done = state(custom_guide, "completed", closed=True)
                task_root = root / "workspaces/workspaces" / done["issue_id"]
                guide = task_root / "AGENTS.md"
                before = guide.read_bytes()
                refused = reclaim(custom_guide, "coordinator-guide-mount")
                assert refused["state"] == "failed" and "AGENTS.md" in refused["result"]["error"]
                assert guide.read_bytes() == before and b"Keep these notes." in before
                assert (task_root / "repos/example/src/retry.py").is_file()
                guidance = {"repositories": {"example": "Fixture mount note", "hook": "Unused hook note",
                                              "offline": "Unused offline note", "missing": "Unused missing note",
                                              "outside": "Other Runner note"}}
                (root / "server.repo-guidance.json").write_text(json.dumps(guidance))
                [(version,)] = wait_for(lambda: sql("server", "SELECT id FROM repo_guidance_snapshots WHERE seq=1"), bool)
                (root / "guidance-version").write_text(version)
                _, foreign = dispatch("飞书群线索 [foreign-worktree]。")
                state(foreign, "completed", closed=True)
                refused = reclaim(foreign, "foreign-mount")
                assert refused["state"] == "failed" and "unregistered mount" in refused["result"]["error"]
                foreign_worktree = root / "workspaces/workspaces" / foreign / "repos/example"
                assert (foreign_worktree / "ignored-notes.txt").read_text() == "not Tend's worktree\n"
                _, failed = dispatch("飞书群线索 [failed-checkout]。")
                state(failed, "completed", closed=True)
                assert reclaim(failed, "partial-mount")["state"] == "reclaimed"
                assert not (root / "workspaces/workspaces" / failed).exists()
                _, stalled = dispatch("飞书群线索 [blocked-git]。")
                check_stalled_git(stalled)
                _, crashed = dispatch("飞书群线索 [crash-git]。")
                active = state(crashed, "running")
                crash_pids = root / "crash-pids"
                supervisor, leader, helper = wait_for(
                    lambda: list(map(int, crash_pids.read_text().split())) if crash_pids.exists() else [],
                    lambda pids: len(pids) == 3,
                )
                crash_workspace = root / "workspaces/workspaces" / crashed
                assert json.loads((crash_workspace / "mounts.json").read_text())[0]["preparing"]
                # Hold the watchdog open through restart so the test proves
                # the recovered Run cannot report stopped based on Codex alone.
                os.kill(supervisor, signal.SIGSTOP)
                try:
                    wait_for(lambda: subprocess.check_output(
                        ["ps", "-p", str(supervisor), "-o", "stat="], text=True
                    ).strip(), lambda status: status.startswith("T"))
                    runner.kill()
                    runner.wait(timeout=5)
                    cli("task", "stop", active["task_id"], "crashed-mount-stop")
                    runner = start_runner(log)
                    # Wait for the new Runner to receive the stop locally.
                    wait_for(lambda: sql("runner", "SELECT id FROM local_controls WHERE id='crashed-mount-stop'"), bool)
                    time.sleep(0.6)
                    assert cli("control", "read", "crashed-mount-stop")["state"] != "stopped"
                    assert not process_is_stopped(leader) and not process_is_stopped(helper)
                    assert crash_workspace.is_dir()
                finally:
                    os.kill(supervisor, signal.SIGCONT)
                wait_for(lambda: cli("control", "read", "crashed-mount-stop"),
                         lambda row: row["state"] == "stopped")
                assert state(crashed, "cancelled")["run"]["run_id"] == active["run"]["run_id"]
                assert all(process_is_stopped(pid) for pid in (leader, helper)), (leader, helper)
                cli("issue", "cancel", crashed, "fixture stop settled")
                assert reclaim(crashed, "crashed-mount-reclaim")["state"] == "reclaimed"
                (root / "release-crash-git").touch()
                assert not crash_workspace.exists()
                original, issue = dispatch(
                    "飞书群线索（脱敏样例）。example 服务的任务在预算为 0 时消失，请只读调查原因。"
                )
                first = state(issue, "running")
                records = root / f"{issue}.jsonl"
                [initial] = wait_for(lambda: evidence(issue) if records.exists() else [], bool)
                assert initial["source"] == "src/retry.py" and initial["task"] == first["task_id"]
                assert initial["run"] == first["run"]["run_id"] and not initial["resumed"]
                assert initial["thread"] == first["run"]["thread_id"]
                (root / "finish-first-turn").touch()
                waiting = state(issue, "waiting")
                assert waiting["task_id"] == initial["task"]
                question = wait_for(lambda: next((row for row in cli("chat", "read", "main")["messages"]
                                                 if row.get("reply_to") == original and row.get("attention")),
                                                None), bool)
                cli("issue", "answer", issue, question["attention"]["id"], "请再核对原源码，沿原调查报告。")
                final = state(issue, "completed", closed=True)
                [initial, followup] = evidence(issue)
                assert final["task_id"] == followup["task"] == initial["task"]
                assert followup["resumed"] and followup["thread"] == initial["thread"]
                assert followup["turn"] != initial["turn"] and followup["run"] == final["run"]["run_id"]
                check_single_task(issue, final["task_id"])
                assert sql("runner", "SELECT r.id, r.thread_id, r.turn_id FROM local_runs r "
                           "JOIN received_assignments a ON a.id=r.assignment_id "
                           "WHERE a.task_id=? ORDER BY r.rowid", final["task_id"]) == [
                    (row["run"], row["thread"], row["turn"]) for row in (initial, followup)
                ]
                wait_for(lambda: cli("chat", "read", "main")["messages"],
                         lambda rows: any(row.get("reply_to") == original
                                          and "源码 src/retry.py 证实" in row["text"] for row in rows))
                assert not sql("workspaces/.tend-host/fixture-host/repo-guidance", "SELECT 1 FROM edits WHERE repo='outside'")
                repo = Path(initial["mount"]["path"])
                original_guide = repo.parent.parent / "AGENTS.md"
                prior = original_guide.read_text()
                assert "Keep this workspace note.\n" in prior
                original_guide.write_text(prior.replace("Keep this workspace note.\n", ""))
                dirty = reclaim(issue, "dirty-mount")
                assert dirty["state"] == "failed" and "uncommitted changes" in dirty["result"]["error"]
                git("-C", repo, "restore", "--source=HEAD", "--staged", "--worktree", "src/retry.py")
                (repo / "scratch.txt").unlink()
                ignored = repo / "ignored-notes.txt"
                ignored.write_text("preserve ignored notes\n")
                assert reclaim(issue, "ignored-mount")["state"] == "failed"
                assert ignored.read_text() == "preserve ignored notes\n"
                ignored.unlink()
                assert reclaim(issue, "clean-mount")["state"] == "reclaimed"
                assert not repo.parent.parent.exists()
            finally:
                if runner.poll() is None:
                    runner.terminate()
                    runner.wait(timeout=5)
                log.seek(0)
                if output := log.read():
                    print(output, file=sys.stderr, end="")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for binary in ("server", "cli", "runner"):
        parser.add_argument(binary, type=lambda path: Path(path).resolve())
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="tend-investigation-repo-") as temp:
        exercise(args, Path(temp))
    print("PASS source read in original turn, dirty worktree and native session reuse, "
          "clear mount failures, materials-only investigation, original Chat report and reclaim")
    print("PASS unowned and ignored files preserved, coordinator fallback and failed checkout reclaimed, "
          "Steer and Stop delivered during blocked Git")
    print("PASS Runner crash fences Git until original group exits, coordinator guide preserved")


if __name__ == "__main__":
    main()
