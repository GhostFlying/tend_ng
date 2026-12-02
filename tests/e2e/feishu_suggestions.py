"""Replay group inbox discovery, task continuity and fresh-session reads through the public CLI."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
import selectors
import signal
from pathlib import Path
import subprocess
import sys
import tempfile
import time

from chat import server, wait_for
from discussions import sql
from feishu_board_scan import run as scan_replay
from issue_chat import TESTS, WEB, free_port


def run(binary, cli, root, screenshots):
    group = "oc_capacity"
    owner = "ou_fixture_owner"
    address = free_port()
    db = root / "server.sqlite"
    env = {**os.environ, "CODEX_HOME": str(root / "router-home"), "TEND_TOKEN": "fixture-inbox",
           "TEND_URL": f"http://{address}", "PATH": f"{root}:{os.environ['PATH']}"}
    for folder in ("router-home", "assessor-home", "assessor-cwd"):
        (root / folder).mkdir()
    for command, fixture in (("lark-cli", "feishu_board_cli.py"), ("codex-ark", "feishu_board_app.py")):
        path = root / command
        path.write_text(f"#!{sys.executable}\n" + (TESTS / "fixtures" / fixture).read_text())
        path.chmod(0o700)
    config = root / "inbox.json"
    config.write_text(json.dumps({"owner_open_id": owner, "profile": "fixture-user",
                                 "agent": {"id": "FeishuFixture", "home": "./assessor-home",
                                           "cwd": "./assessor-cwd", "timeout_seconds": 15}}))
    options = dict(listen=address, feishu_config=config, web_dir=WEB / "dist" if screenshots else None)
    with server(binary, root, env):
        # Advance the fixture clock nine days between the package answer and its
        # reopening, without retaining a live fixture process for nine days.
        start = int(time.time()) - 10 * 86400
        sql(db, "UPDATE feishu_board_epoch SET cutover=?", start)
    source = [
        {"id": "om_history", "at": start - 86400, "text": "当前测试设备 6000 台，对照应用为 1 万"},
        {"id": "om_thread_old", "at": start - 400, "text": "原先按对照应用申请",
         "thread": "omt_quota", "root": "om_history", "thread_only": True},
        {"id": "om_private", "chat": "oc_unrelated", "at": start - 86000, "text": "其他群历史"},
        {"id": "om_ask", "at": start, "text": "@_user_1 请提供扩容应用的包名", "mention": True},
    ]

    def publish():
        path = root / "scenario-next"
        path.write_text(json.dumps({"rows": [{"chat": group, **s} for s in source]}))
        path.replace(root / "feishu-scenario.json")

    def use(*words):
        result = subprocess.run([cli, "feishu-suggestions", *map(str, words)], env=env, capture_output=True, text=True)
        assert result.returncode == 0, (words, result.stderr)
        return json.loads(result.stdout)

    def completed(count):
        def read():
            rows = sql(db, "SELECT state,error FROM feishu_board_runs ORDER BY rowid")
            if any(state == "failed" for state, _ in rows):
                raise AssertionError(f"Assessor failed: {rows}, logs={list((root / 'assessor-home').rglob('*.jsonl'))}")
            return rows
        wait_for(read, lambda rows: rows == [("done", None)] * count, timeout=30)
        return sql(db, "SELECT task_id,id,session,turn FROM feishu_board_runs ORDER BY rowid")

    def rollout(session):
        return next((root / "assessor-home" / ".codex-ark" / "sessions").glob(f"*-{session}.jsonl"))

    def events(path, kind):
        return [e["payload"] for e in map(json.loads, path.read_text().splitlines()) if e["type"] == kind]

    publish()
    with server(binary, root, env, **options):
        first, = completed(1)
        boards = use("list")["boards"]
        assert len(boards) == 1 and boards[0]["chat_id"] == group and boards[0]["mine_count"] == 1, boards
        item = use("item", group, "quota")
        assert item["revision"] == 1 and item["state"] == "mine" and len(item["todos"]) == 1
        assert {"om_ask", "om_history"} == set(item["evidence_ids"])
        # Restart while the exact same @ is still visible to the global discovery reader.
    source.append({"id": "om_reply", "at": start + 86400, "sender": owner, "text": "包名是 com.example.fixture"})
    publish()
    with server(binary, root, env, **options):
        wait_for(lambda: sql(db, "SELECT due_at FROM feishu_board_inputs WHERE message_id='om_reply'"), bool)
        due, = sql(db, "SELECT due_at FROM feishu_board_inputs WHERE message_id='om_reply'")[0]
        assert due > time.time() + 260
        # Fast-forward just this fixture's five-minute batching timer.
        sql(db, "UPDATE feishu_board_inputs SET due_at=unixepoch() WHERE state='queued'")
        first_again, second = completed(2)
        assert first == first_again and first[0] == second[0] and first[2] == second[2] and first[3] != second[3]
        detail = use("read", group)
        item, = detail["items"]
        assert item["state"] == "waiting" and item["todos"][0]["status"] == "done"
        assert detail["mine_count"] == 0 and detail["open_count"] == 1
        runs = events(rollout(first[2]), "fixture_input")
        assert [r["trigger_ids"] for r in runs] == [["om_ask"], ["om_reply"]]
    # No ordinary message body cache is needed. Move the original native rollout out
    # of the fixture provider. The new session must read the old thread and item from scratch.
    old = rollout(first[2])
    old.rename(root / "previous-rollout.jsonl")
    source.append({"id": "om_reopen", "at": int(time.time()) - 1, "text": "@_user_1 复核包名",
                   "thread": "omt_quota", "root": "om_history", "mention": True})
    publish()
    with server(binary, root, env, **options):
        one, two, three = completed(3)
        assert one == first and two == second
        assert three[0] == first[0] and three[2] != first[2]
        assert len({one[1], two[1], three[1]}) == 3
        item = use("item", group, "quota")
        assert [v["revision"] for v in item["history"]] == [3, 2, 1]
        assert item["state"] == "mine" and item["todos"][0]["status"] == "open"
        assert set(item["evidence_ids"]) == {"om_reopen", "om_thread_old", "om_history"}
        calls = events(rollout(three[2]), "fixture_tool")
        assert {c[0] for c in calls} >= {"feishu_read_messages", "feishu_history", "feishu_board_item", "feishu_board_items"}
        assert all("task_id" not in c[1] for c in calls)
        assert all("om_private" not in json.dumps(c[2]) for c in calls)
        assert use("ignore", group, "quota", 3)["ignored"]
        assert use("read", group)["mine_count"] == 0
        assert not use("restore", group, "quota", 3)["ignored"]
        assert use("ignore-chat", group)["ignored"] and not use("restore-chat", group)["ignored"]
        if screenshots:
            screenshots.mkdir(parents=True, exist_ok=True)
            subprocess.run(["node", WEB / "tests" / "feishu-suggestions.mjs"], check=True,
                           env={**env, "TEND_SCREENSHOTS": str(screenshots), "TEND_FEISHU_BOARD": group,
                                "TEND_FEISHU_ITEM": item["id"]})
    print("PASS same group and task, three distinct runs, session reuse and replacement, readback of old sources and todo")


def verify_provider_shutdown(binary, root, stop):
    provider = root / "provider"
    provider.write_text(f"#!{sys.executable}\n" + (TESTS / "fixtures/feishu_board_cli.py").read_text())
    provider.chmod(0o700)
    (root / "feishu-scenario.json").write_text('{"mode":"hang"}')
    config = root / "inbox.json"
    config.write_text(json.dumps({"owner_open_id":"ou_fixture_owner","profile":"fixture-user","cli":"./provider"}))
    (root / "router").mkdir()
    env = {**os.environ,"CODEX_HOME":str(root / "router"),"TEND_TOKEN":"fixture-shutdown"}
    pidfile = root / "server-pid"
    with server(binary, root, env, feishu_config=config, pid_file=pidfile):
        marker = root / "hung-provider-pids"
        wait_for(marker.exists,bool)
        fds = [os.pidfd_open(pid) for pid in json.loads(marker.read_text())]
        try:
            with selectors.DefaultSelector() as pending:
                for fd in fds:
                    pending.register(fd,selectors.EVENT_READ)
                os.kill(int(pidfile.read_text()),stop)
                # The periodic discovery reader grants the native CLI up to 25 seconds
                # and a 3-second TERM grace. Its supervisor survives Server exit.
                deadline = time.monotonic() + 35
                while pending.get_map():
                    ready = pending.select(max(0,deadline-time.monotonic()))
                    assert ready, "Feishu source process survived its Server"
                    for key,_ in ready:
                        pending.unregister(key.fd)
        finally:
            for fd in fds:
                try:
                    signal.pidfd_send_signal(fd,signal.SIGKILL)
                except ProcessLookupError:
                    pass
                finally:
                    os.close(fd)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("server", "cli"):
        parser.add_argument(arg, type=lambda p: Path(p).resolve())
    parser.add_argument("--screenshots", type=lambda p: Path(p).resolve())
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="feishu-board-discovery-") as directory:
        scan_replay(args.server, Path(directory))
    with tempfile.TemporaryDirectory(prefix="feishu-board-end-to-end-") as directory:
        run(args.server, args.cli, Path(directory), args.screenshots)
    if sys.platform == "linux":
        def shutdown(stop):
            with tempfile.TemporaryDirectory(prefix="feishu-board-provider-") as directory:
                verify_provider_shutdown(args.server, Path(directory), stop)
        with ThreadPoolExecutor(max_workers=2) as pool:
            list(pool.map(shutdown, (signal.SIGTERM, signal.SIGKILL)))
