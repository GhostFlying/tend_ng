"""Mixed-version live ingestion and frozen native paging across process restarts."""
import argparse
from contextlib import contextmanager
from datetime import datetime
import hashlib
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import threading
import urllib.request

from chat import server, wait_for
from issue_chat import TESTS, free_port, prepare
from issue_token_usage import runner_process


@contextmanager
def first_page_only(address):
    class Gate(BaseHTTPRequestHandler):
        def do_POST(self):
            body = self.rfile.read(int(self.headers["Content-Length"]))
            page = (json.loads(body).get("token_backfill") or {}).get("page")
            if page and page["offset"] >= 32:
                self.send_error(503, "fixture only allows the first historical page")
                return
            with_conn = http.client.HTTPConnection(address, timeout=6)
            try:
                with_conn.request("POST", self.path, body, {
                    "Authorization": self.headers["Authorization"], "Content-Type": "application/json",
                })
                response = with_conn.getresponse()
                reply = response.read()
                self.send_response(response.status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", len(reply))
                self.end_headers()
                self.wfile.write(reply)
            finally:
                with_conn.close()

        def log_message(self, *_):
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Gate) as listener:
        worker = threading.Thread(target=listener.serve_forever)
        worker.start()
        try:
            yield f"http://127.0.0.1:{listener.server_port}"
        finally:
            listener.shutdown()
            worker.join()


def run(args, root, mode):
    prepare(root, free_port())
    address = free_port()
    home = root / "codex"
    home.mkdir()
    env = {**os.environ, "TEND_TOKEN": "mixed-model-usage-fixture",
           "TEND_URL": f"http://{address}", "CODEX_HOME": str(home)}
    flags = ["--config", root / "runner.json", "--db", root / "runner.sqlite"]
    launcher = ["--app-server", sys.executable, TESTS / "fixtures/token_usage_legacy_paging_app_server.py"]

    def cli(*words):
        reply = subprocess.run([args.cli, *words], env=env, text=True, capture_output=True, timeout=10)
        assert reply.returncode == 0, reply.stderr
        return json.loads(reply.stdout)

    def sql(statement, *parameters):
        with sqlite3.connect(root / "server.sqlite", timeout=5) as db:
            return db.execute(statement, parameters).fetchall()

    def usage(issue):
        return cli("issue", "token-usage", issue)["direct"]

    def assert_unknown(summary):
        for field in ("cached_input_tokens", "cache_write_input_tokens", "reasoning_output_tokens"):
            assert summary[field] == {"tokens": None, "reported_requests": 0}, summary

    def start():
        msg = cli("chat", "send", "main", "Dispatch from Chat.")["message_id"]
        timeline = wait_for(lambda: cli("chat", "read", "main")["messages"],
                            lambda rows: any(r["id"] == msg and r.get("issue_ids") for r in rows))
        [issue] = next(r["issue_ids"] for r in timeline if r["id"] == msg)
        summary = wait_for(lambda: usage(issue), lambda s: s["reported_requests"] >= 1)
        wait_for(lambda: sql("SELECT id FROM task_runs WHERE json_extract(observation, '$.phase.state')='stopped'"), bool)
        [(run, task)] = sql("SELECT r.run_id,a.task_id FROM token_runs r JOIN runner_assignments a ON a.id=r.assignment_id")
        if mode in ("current-restart", "conflicting-live-time"):
            [(automatic,)] = sql("SELECT job_id FROM token_backfill_items WHERE run_id=?", run)
            assert wait_done(automatic)["native_keys"] == 70
        return issue, run, task, summary

    first_date = "2026-01-02T03:04:05.000Z"
    second_date = "2026-01-03T03:04:05.000Z"

    def dated_rollout(timestamp):
        [original] = list(home.rglob("rollout-*.jsonl"))
        lines = [json.loads(line) for line in original.read_text().splitlines()]
        records = [line for line in lines if line["type"] == "token_usage_record"]
        assert len(records) == 70
        for record in records:
            record["timestamp"] = timestamp
        original.write_text("".join(json.dumps(line) + "\n" for line in lines))
        return original

    def counted_in_day(end):
        millis = str(int(datetime.fromisoformat(end).timestamp() * 1000))
        return cli("token-usage", "overview", "--range", "today", "--time-zone", "UTC",
                   "--as-of", millis)["total"]["reported_requests"]

    def wait_page(job):
        progress = wait_for(lambda: cli("token-usage", "status", job),
                            lambda result: result["runs"][0]["native_keys"] == 32)
        assert progress["runs"][0]["state"] == "pending", progress

    def wait_done(job):
        return wait_for(lambda: cli("token-usage", "status", job),
                        lambda result: result["state"].startswith("finished"))["runs"][0]

    if mode == "conflicting-live-time":
        keys = ["response-01", "response-02"]
        time = int(datetime.fromisoformat(first_date).timestamp() * 1000)
        with server(args.server, root, env, listen=address):
            with runner_process([args.runner, *flags, *launcher], env, root):
                issue, run, task, _ = start()
                profile = next(row["profile"] for row in cli("runner", "list")
                               if row["profile"]["runner_id"] == "demo-runner")
                [(assignment, thread, turn)] = sql(
                    "SELECT assignment_id, thread_id, turn_id FROM token_runs WHERE run_id=?", run)
                [original] = list(home.rglob("rollout-*.jsonl"))
                lines = [json.loads(line) for line in original.read_text().splitlines()]
                for line in lines:
                    if line["payload"].get("response_id") in keys:
                        line["payload"]["usage"].update(total_tokens=9, input_tokens=8)
                original.write_text("".join(json.dumps(line) + "\n" for line in lines))
                cli("token-usage", "backfill", "--run", run, "--job", "mixed-counts",
                    "--policy", "prefer-native")
                assert wait_done("mixed-counts")["native_keys"] == 70
            for key, values in zip(keys, [(5, 6), (6, 5)]):
                for tokens in values:
                    event = f"fixture-{key}-{tokens}"
                    meter = {
                        "event_id": event, "assignment_id": assignment, "task_id": task,
                        "run_id": run, "thread_id": thread, "turn_id": turn, "response_id": key,
                        "last": {"total_tokens": tokens}, "observed_at": 1,
                    }
                    if tokens == 6:
                        meter["occurrence"] = {"millis": time, "native": True}
                    request = urllib.request.Request(
                        env["TEND_URL"] + "/api/v1/runners/demo-runner/sync",
                        data=json.dumps({"protocol": 2, "profile": profile, "receipts": [],
                                         "token_usage": [meter]}).encode(),
                        headers={"Authorization": f"Bearer {env['TEND_TOKEN']}",
                                 "Content-Type": "application/json"},
                    )
                    with urllib.request.urlopen(request, timeout=5) as response:
                        assert json.load(response)["confirmed_token_usage"] == [event]
            assert sql(
                "SELECT run_id, conflict, json_extract(last,'$.total_tokens'),"
                "       json_extract(last,'$.occurrence.millis') FROM token_requests"
                " WHERE response_id IN (?,?) ORDER BY response_id", *keys,
            ) == [(run, None, 9, time)] * 2
            assert counted_in_day("2026-01-02T23:59:59Z") == 2
            assert counted_in_day("2026-01-03T23:59:59Z") == 0
            assert usage(issue)["total_tokens"]["tokens"] == "358"
        print("PASS opposite-order conflicting live receipts retain date, native counts and original Run")
        return

    if mode == "current-restart":
        with server(args.server, root, env, listen=address):
            with runner_process([args.runner, *flags, *launcher], env, root):
                issue, run, _, _ = start()
            for change in (True, False):
                job = "changed-time" if change else "same-time"
                with first_page_only(address) as proxy:
                    with runner_process([args.runner, *flags, *launcher], {**env, "TEND_URL": proxy}, root):
                        original = dated_rollout(first_date)
                        original_hash = hashlib.sha256(original.read_bytes()).hexdigest()
                        cli("token-usage", "backfill", "--run", run, "--job", job)
                        wait_page(job)
                [(usage_digest, time_digest)] = sql(
                    "SELECT snapshot, occurrence_snapshot FROM token_backfill_items WHERE job_id=?", job)
                assert len(usage_digest) == len(time_digest) == 64
                if change:
                    dated_rollout(second_date)
                with runner_process([args.runner, *flags, *launcher], env, root):
                    done = wait_done(job)
                assert sql("SELECT snapshot, occurrence_snapshot FROM token_backfill_items WHERE job_id=?", job) == [
                    (usage_digest, time_digest)]
                if change:
                    assert hashlib.sha256(original.read_bytes()).hexdigest() != original_hash
                    assert done["gap"] == "source_changed" and done["native_keys"] == 32, done
                else:
                    assert hashlib.sha256(original.read_bytes()).hexdigest() == original_hash
                    assert done["state"] == "scanned" and done["native_keys"] == 70, done
                    assert usage(issue)["total_tokens"]["tokens"] == "350"
                assert counted_in_day("2026-01-02T23:59:59Z") == (32 if change else 70)
                assert counted_in_day("2026-01-03T23:59:59Z") == 0
        print("PASS time-only changes stop a frozen scan; unchanged restart resumes the same 32→70-key scan")
        return

    if mode == "server-upgrade":
        job = "old-server-inflight"
        with server(args.legacy_server, root, env, listen=address, legacy_server=True), first_page_only(address) as proxy:
            with runner_process([args.legacy_runner, *flags, *launcher], {**env, "TEND_URL": proxy}, root):
                issue, run, _, _ = start()
                dated_rollout(first_date)
                cli("token-usage", "backfill", "--run", run, "--job", job)
                wait_page(job)
                [(digest,)] = sql("SELECT snapshot FROM token_backfill_items WHERE job_id=?", job)
        with server(args.server, root, env, listen=address):
            with runner_process([args.runner, *flags, *launcher], env, root):
                done = wait_done(job)
                assert done["gap"] == "child_reader_unsupported" and done["native_keys"] == 70, done
                assert sql("SELECT snapshot, occurrence_snapshot FROM token_backfill_items WHERE job_id=?", job) == [
                    (digest, None)]
                assert counted_in_day("2026-01-02T23:59:59Z") == 0
                assert usage(issue)["total_tokens"]["tokens"] == "350"
        print("PASS in-flight legacy snapshot survives Server and Runner upgrade without importing unbound times")
        return

    if mode == "old-runner":
        with server(args.server, root, env, listen=address):
            with runner_process([args.legacy_runner, *flags, *launcher], env, root):
                issue, run, task, first = start()
                assert first["total_tokens"]["tokens"] == "5"
                assert_unknown(first)
                cli("token-usage", "backfill", "--run", run, "--job", "old-root-current-server")
                state = wait_for(lambda: cli("token-usage", "status", "old-root-current-server"),
                                 lambda row: row["state"].startswith("finished"))
                assert state["runs"][0]["gap"] == "child_reader_unsupported", state
                assert state["runs"][0]["native_keys"] == 70, state
            subprocess.run([args.legacy_runner, *flags, "--reconcile", task], env=env, check=True, timeout=10)
            after = usage(issue)
            assert after["reported_requests"] == 70 and after["total_tokens"]["tokens"] == "350", after
            assert_unknown(after)
            cli("token-usage", "rebuild", "--all")
            assert usage(issue) == after
        print("PASS actual legacy Runner realtime, historical-key replay and rebuild retain unknown optional details")
        return

    with server(args.legacy_server, root, env, listen=address, legacy_server=True), first_page_only(address) as proxy:
        with runner_process([args.legacy_runner, *flags, *launcher], {**env, "TEND_URL": proxy}, root):
            issue, run, _, _ = start()
            cli("token-usage", "backfill", "--run", run, "--job", "continue-original")
            old = wait_for(lambda: cli("token-usage", "status", "continue-original"),
                           lambda result: result["runs"][0]["native_keys"] == 32)
            assert old["runs"][0]["state"] == "pending", old
            [(digest,)] = sql("SELECT snapshot FROM token_backfill_items WHERE job_id='continue-original'")
            [original] = list(home.rglob("rollout-*.jsonl"))
            original_hash = hashlib.sha256(original.read_bytes()).hexdigest()
        with runner_process([args.runner, *flags, *launcher], env, root):
            done = wait_for(lambda: cli("token-usage", "status", "continue-original"),
                            lambda result: result["state"].startswith("finished"))
            [row] = done["runs"]
            assert row["state"] == "scanned" and row["native_keys"] == 70, done
            assert sql("SELECT snapshot FROM token_backfill_items WHERE job_id='continue-original'") == [(digest,)]
            assert hashlib.sha256(original.read_bytes()).hexdigest() == original_hash
            total = usage(issue)
            assert total["reported_requests"] == 70 and total["total_tokens"]["tokens"] == "350", total
    print("PASS actual legacy Server resumes the same 32→70-key job across Runner replacement with identical digest")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("server", "legacy_server", "cli", "runner", "legacy_runner"):
        parser.add_argument(name, type=lambda path: Path(path).resolve())
    args = parser.parse_args()
    for mode in ("old-runner", "old-server", "current-restart", "server-upgrade", "conflicting-live-time"):
        with tempfile.TemporaryDirectory(prefix="tend-meter-mixed-") as path:
            run(args, Path(path), mode)


if __name__ == "__main__":
    main()
