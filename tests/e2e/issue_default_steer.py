"""Check native receipt, ordered fallback and replay against two isolated stores."""
import argparse
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
from urllib.request import Request, urlopen

from chat import lose_first_response, server, wait_for
from issue_chat import TESTS, WEB, free_port, prepare


def exercise(args, mode):
    with tempfile.TemporaryDirectory(prefix="issue-steer-") as temp:
        root = Path(temp)
        prepare(root, free_port())
        address = free_port()
        token = "isolated-issue-steer"
        env = {**os.environ, "CODEX_HOME": str(root / "fixture-codex"), "TEND_TOKEN": token,
               "TEND_URL": f"http://{address}"}

        def cli(*words):
            return json.loads(subprocess.check_output([args.cli, *words], env=env, timeout=6))

        def trace():
            return [json.loads(line) for line in (root / "native.jsonl").read_text().splitlines()]

        def receipt(key):
            req = Request(f"http://{address}/api/v1/issues/{issue}/messages?timeline=deliveries",
                          headers={"Authorization": f"Bearer {token}"})
            with urlopen(req, timeout=5) as result:
                timeline = json.load(result)
            [entry] = [e for e in timeline["delivery_entries"] if e["message_id"] == key]
            [item] = entry["receipts"]["receipts"]
            assert item["id"] == item["message_id"] == key
            return item

        text = "验证命令也适用于离线环境吗？"
        with server(args.server, root, env, listen=address, web_dir=WEB / "dist" if args.screenshot else None,
                    github_cli="/bin/false", codebase_cli="/bin/false"), lose_first_response(
                address, drop_when=lambda reply: bool(reply.get("confirmed_operations")),
                rewrite_reply=lambda reply: {**reply, "inputs": []} if mode == "boundary"
                    and not (root / "allow-queue").exists() else reply) as (proxy, posted):
            def start_runner():
                return subprocess.Popen([args.runner, "--config", root / "runner.json", "--db", root / "runner.sqlite",
                                         "--app-server", sys.executable, TESTS / "fixtures/issue_steer_app_server.py",
                                         root, mode], env={**env, "TEND_URL": f"http://{proxy}"})
            runner = start_runner()
            try:
                wait_for(lambda: cli("runner", "list"), bool)
                cli("chat", "send", "main", "Dispatch from Chat.")
                [issue] = wait_for(lambda: cli("chat", "read", "main")["messages"][0].get("issue_ids"), bool)
                def view():
                    return cli("issue", "read", issue)
                active = wait_for(view, lambda item: item["status"] == "running")
                run = active["run"]["run_id"]
                def send(operation):
                    key = cli("issue", "message", issue, text, operation)["message_id"]
                    assert cli("issue", "message", issue, text, operation)["message_id"] == key
                    return key
                key = send("question")
                if mode.startswith("lost-"):
                    wait_for(lambda: (root / "native-stored").exists(), bool)
                    runner.kill()
                    runner.wait(timeout=8)
                    with sqlite3.connect(root / "runner.sqlite") as db:
                        assert db.execute("SELECT state FROM local_issue_steers WHERE input_id=?", (key,)).fetchone() == ("sending",)
                    (root / "writer-stopped").touch()
                    runner = start_runner()
                if mode == "lost-after":
                    wait_for(lambda: (root / "summary-history").exists(), bool)
                    assert receipt(key)["state"] != "received"
                    assert [value for kind, value in trace() if kind == "start"] == [[]]
                    (root / "show-full").touch()
                if mode == "boundary":
                    assert receipt(key)["state"] == "queued"
                    (root / "finish").touch()
                    wait_for(view, lambda item: item["task_id"] != active["task_id"])
                    (root / "allow-queue").touch()
                result = wait_for(lambda: receipt(key), lambda item: item["state"] == "received", timeout=45)
                if mode in ("live", "lost-after"):
                    assert result["mode"] == "steer" and result["run_id"] == run, result
                    def acks():
                        return [record["data"] for request, _, _ in posted for record in request.get("records", [])
                                if record["kind"] == "issue_steered"]
                    repeated = wait_for(acks, lambda items: len(items) >= 2)
                    assert all(ack == repeated[0] for ack in repeated)
                    assert result["received_ms"] == repeated[0]["received_ms"]
                else:
                    assert result["mode"] is None and result["run_id"] != run, result
                if mode == "live" and args.screenshot:
                    subprocess.run(["node", WEB / "tests/issue-default-steer.mjs"], check=True, env={
                        **env, "TEND_SCREENSHOT": str(args.screenshot), "TEND_MESSAGE": key,
                        "TEND_ISSUE": issue}, timeout=40)
                (root / "finish").touch()
                wait_for(view, lambda item: item["status"] == "completed")
                with sqlite3.connect(root / "runner.sqlite") as db:
                    (stop_ms,) = db.execute(
                        "SELECT observation->>'stopped_ms' FROM run_outbox WHERE record_kind='run' "
                        "AND observation->>'run_id'=? AND observation->'phase'->>'state'='stopped'", (run,)
                    ).fetchone()
                assert isinstance(stop_ms, int)
                card = next(row for row in cli("issue", "activity", issue)["delivery_entries"]
                            if row["message_id"] == run)
                assert card["sort_ms"] == card["run_clock"]["stop_ms"] == stop_ms
                assert card["run_clock"]["stop_server_clock"] == 0
                idle = send("same-words-new-id")
                assert idle != key
                later = wait_for(lambda: receipt(idle), lambda item: item["state"] == "received")
                assert later["mode"] is None and later["run_id"] != run
                with sqlite3.connect(root / "runner.sqlite") as db:
                    seconds, milliseconds = db.execute(
                        "SELECT observation->>'started_at',observation->>'started_ms' FROM run_outbox "
                        "WHERE record_kind='run' AND observation->>'run_id'=? "
                        "AND observation->'phase'->>'state'='started'", (later["run_id"],)
                    ).fetchone()
                assert later["received_ms"] == milliseconds
                assert milliseconds // 1000 == seconds
                queue_facts = [row for row in cli("issue", "activity", issue)["delivery_entries"]
                               if ((row.get("event") or {}).get("fact") or {}).get("input") == idle]
                assert [row["event"]["fact"]["type"] for row in queue_facts] == ["message_enqueued", "received"]
                assert queue_facts[-1]["recorded_ms"] == queue_facts[-1]["sort_ms"] == milliseconds
                assert [value for kind, value in trace() if kind == "attempt"] == ([] if mode == "boundary" else [key])
                assert [value for kind, value in trace() if kind == "start"] == (
                    [[], [key], [idle]] if mode in ("lost-before", "boundary", "rejected") else [[], [idle]])
                with sqlite3.connect(root / "runner.sqlite") as db:
                    assert db.execute("SELECT run_id FROM local_issue_inputs WHERE id=?", (key,)).fetchone() == (result["run_id"],)
            finally:
                runner.terminate()
                runner.wait(timeout=8)
        print(f"PASS {mode}: original message, native binding, receipt and idle wake", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for binary in ("server", "cli", "runner"):
        parser.add_argument(binary, type=lambda value: Path(value).resolve())
    parser.add_argument("--screenshot", type=lambda value: Path(value).resolve())
    modes = ["live", "lost-after", "lost-before", "boundary", "rejected"]
    parser.add_argument("--mode", choices=modes)
    args = parser.parse_args()
    for case in [args.mode] if args.mode else modes:
        exercise(args, case)
