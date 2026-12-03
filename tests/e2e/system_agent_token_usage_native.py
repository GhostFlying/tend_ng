"""Verify durable Router and Feishu identities against real Codex and a loopback model."""
import argparse
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time

from chat import server, wait_for
from native_app_fixture import AppServer
from issue_chat import TESTS, free_port

MODEL = "gpt-5.4"
FEISHU_MODEL = "gpt-5.3-codex"
ASSESSED = "isolated assessment result"
PROMPTS = ("Save a synthetic note.", "Repeat the synthetic note.")
PROVIDER_USAGE = {"input_tokens": 31, "output_tokens": 9, "total_tokens": 40}


@contextmanager
def responses():
    calls = []
    reads = {}

    class LocalResponses(BaseHTTPRequestHandler):
        def do_POST(self):
            assert self.path == "/v1/responses", self.path
            assert self.headers.get("Authorization") == "Bearer local-fixture-key"
            request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            prompts = [part["text"] for item in request["input"] if item.get("role") == "user"
                       for part in item.get("content", []) if part.get("type") == "input_text"]
            last = prompts[-1] if prompts else ""
            tool_outputs = [entry for entry in request["input"] if entry.get("type") == "function_call_output"
                            and entry.get("call_id") in reads]
            tool_call = None
            if request["model"] == FEISHU_MODEL:
                source = "feishu"
                assert {tool.get("name") for tool in request.get("tools", [])} == {
                    "feishu_read_messages", "feishu_history", "feishu_search", "feishu_board_items", "feishu_board_item"
                }, "unexpected board tools"
                if tool_outputs:
                    read = tool_outputs[-1]
                    anchor = reads[read["call_id"]]
                    assert anchor in str(read["output"]), read
                    text = json.dumps({"changes": [{"id": "local-check", "expected_revision": 0,
                        "title": ASSESSED, "background": "Loopback provider", "progress": "Read the mention",
                        "state": "uncertain", "todos": [], "evidence_ids": [anchor]}]})
                else:
                    assert last.startswith("读取本轮触发原文"), last
                    packet = next(json.loads(part) for part in prompts if part.startswith("{") and "trigger_ids" in part)
                    [anchor] = packet["trigger_ids"]
                    call_id = f"read-{anchor}"
                    reads[call_id] = anchor
                    tool_call = {"type": "function_call", "name": "feishu_read_messages", "call_id": call_id,
                                 "arguments": json.dumps({"ids": [anchor]})}
            else:
                assert last in PROMPTS, last
                if last == PROMPTS[1]:
                    assert PROMPTS[0] in prompts, "Router did not keep the original native thread history"
                text = "isolated Router result"
                source = "router"
            key = f"{source}-{anchor}-response-{len(calls)}" if source == "feishu" else f"router-response-{len(calls)}"
            calls.append((source, key))
            item = tool_call or {"type": "message", "role": "assistant", "phase": "final_answer",
                                 "content": [{"type": "output_text", "text": text, "annotations": []}]}
            item.update(id=f"msg-{key}", status="completed")
            response = {"id": key, "model": request["model"], "output": [item], "usage": PROVIDER_USAGE}
            events = [
                {"type": "response.created", "response": {"id": key}},
                {"type": "response.output_item.added", "output_index": 0, "item": item},
                {"type": "response.output_item.done", "output_index": 0, "item": item},
                {"type": "response.completed", "response": response},
            ]
            body = "".join(f"data: {json.dumps(event)}\n\n" for event in events).encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *_):
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), LocalResponses) as listener:
        thread = threading.Thread(target=listener.serve_forever)
        thread.start()
        try:
            yield f"http://127.0.0.1:{listener.server_port}/v1", calls
        finally:
            listener.shutdown()
            thread.join()


def run(args, root, url, calls):
    def configure(home):
        home.mkdir(parents=True)
        (home / "config.toml").write_text(f'''model = "{MODEL}"
model_provider = "fixture"
[model_providers.fixture]
name = "Local metering fixture"
base_url = "{url}"
wire_api = "responses"
env_key = "ARK_API_KEY"
''')

    router_home = root / "router-home"
    assessor_home = root / "assessor-home"
    assessor_cwd = root / "assessor-cwd"
    assessor_cwd.mkdir()
    configure(router_home)
    configure(assessor_home / ".codex-ark")
    lark = root / "lark-local"
    lark.write_text(f"#!{sys.executable}\n" + (TESTS / "fixtures/feishu_board_cli.py").read_text())
    lark.chmod(0o700)
    feishu = root / "feishu.json"
    feishu.write_text(json.dumps({
        "owner_open_id": "ou_fixture_owner", "profile": "fixture-user", "cli": str(lark),
        "agent": {"id": "LocalRealAppServer", "program": str(args.codex), "model": FEISHU_MODEL,
                  "home": str(assessor_home), "cwd": str(assessor_cwd), "timeout_seconds": 15},
    }))
    now = int(time.time())
    scenario = root / "feishu-scenario.json"
    scenario.write_text(json.dumps({"mode": "empty", "at": now}))
    addr = free_port()
    env = {"PATH": os.environ["PATH"], "HOME": str(root / "os-home"),
           "CODEX_HOME": str(router_home), "ARK_API_KEY": "local-fixture-key",
           "TEND_TOKEN": "local-native-metering", "TEND_URL": f"http://{addr}",
           "NO_PROXY": "127.0.0.1,localhost"}

    def cli(*words):
        reply = subprocess.run([args.cli, *words], env=env, text=True, capture_output=True, timeout=10)
        assert reply.returncode == 0, reply.stderr
        return json.loads(reply.stdout)

    def sql(statement, *parameters):
        with sqlite3.connect(root / "server.sqlite", timeout=5) as conn:
            return conn.execute(statement, parameters).fetchall()

    def sources():
        return {row["source"]: row for row in cli("token-usage", "overview")["sources"]}

    def send(prompt):
        receipt = cli("chat", "send", "main", prompt)
        wait_for(lambda: cli("chat", "read", "main")["messages"],
                 lambda rows: any(row["reply_to"] == receipt["message_id"] for row in rows))

    def assert_usage(source, requests):
        usage = sources()[source]["usage"]
        assert usage["reported_requests"] == requests, usage
        assert usage["total_tokens"] == {"tokens": str(requests * 40), "reported_requests": requests}
        for field in ("cached_input_tokens", "cache_write_input_tokens", "reasoning_output_tokens"):
            assert usage[field] == {"tokens": None, "reported_requests": 0}, usage[field]
        if source == "feishu":
            assert len(usage["models"]) == 1 and usage["models"][0]["model"] == FEISHU_MODEL, usage

    def confirm_rollout(home, thread, turn):
        [path] = home.joinpath("sessions").rglob(f"rollout-*-{thread}.jsonl")
        records = [json.loads(line) for line in path.read_text().splitlines()]
        assert records[0]["type"] == "session_meta" and records[0]["payload"]["id"] == thread
        assert any(r["type"] == "turn_context" and r["payload"]["turn_id"] == turn for r in records)
        return records

    def confirm_reopened(home, attempts):
        with subprocess.Popen([args.codex, "app-server", "--listen", "stdio://"], cwd=assessor_cwd,
                              env={**env, "HOME": str(home), "CODEX_HOME": str(home)}, text=True,
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as process:
            app = AppServer(process)
            try:
                result = app.call("initialize", {"clientInfo": {"name": "rollout-check", "version": "1"},
                                                "capabilities": {"experimentalApi": True}})
                assert Path(result["codexHome"]) == home
                app.call("initialized", {}, notify=True)
                for thread, turn in attempts:
                    page = app.call("thread/turns/list", {"threadId": thread, "limit": 16, "itemsView": "full"})
                    assert any(row["id"] == turn and row["status"] == "completed" for row in page["data"])
            finally:
                process.stdin.close()
                process.wait(timeout=10)
                app.worker.join(timeout=10)

    # Initialize the isolated database before enabling scanning so the synthetic
    # mentions unambiguously fall after cutover regardless of startup timing.
    with server(args.server, root, env, listen=addr):
        sql("UPDATE feishu_board_epoch SET cutover=?", now - 7200)

    options = dict(listen=addr, feishu_config=feishu, router_launcher=args.codex, router_model=MODEL)
    with server(args.server, root, env, **options):
        wait_for(lambda: cli("feishu-suggestions", "list")["scan"]["phase"], lambda state: state == "idle")
        assert not calls and sources()["feishu"]["usage"]["reported_requests"] == 0
        send(PROMPTS[0])
        assert_usage("router", 1)
        # Simulate losing two live usage observations for one group. Reject the entire
        # record transaction so both the ledger and its aggregates reflect the same loss.
        sql("""CREATE TRIGGER fixture_lost_meter BEFORE INSERT ON token_agent_requests
               WHEN EXISTS (SELECT 1 FROM feishu_board_runs r JOIN token_agent_attempts a ON a.id=r.id
                WHERE r.chat_id='oc_meter_0' AND a.thread=NEW.thread AND a.turn=NEW.turn)
               BEGIN SELECT RAISE(ABORT,'fixture dropped live meter'); END""")
        sql("UPDATE feishu_scan SET checkpoint_at=?, last_success_at=?", now - 7200, now - 7200)
        # Context-managed sqlite commits DML, even though the helper reads its result.
        scenario.write_text(json.dumps({"mode": "recover", "at": now}))
        cli("feishu-suggestions", "sync")
        wait_for(lambda: sql("SELECT count(*) FROM feishu_board_runs WHERE state='done'"),
                 lambda done: done == [(4,)], timeout=90)
        boards = cli("feishu-suggestions", "list")["boards"]
        assert len(boards) == 4
        for board in boards:
            detail = cli("feishu-suggestions", "read", board["chat_id"])
            [item] = detail["items"]
            assert item["title"] == ASSESSED and len(item["evidence"]) == 1
        assert_usage("feishu", 6)
        feishu_home = assessor_home / ".codex-ark"
        bindings = sql("""SELECT thread,turn,codex_home,selected_model FROM token_agent_attempts a
            JOIN token_feishu_attempt_launch f ON f.attempt=a.id WHERE source='feishu'""")
        assert len(bindings) == len({thread for thread, *_ in bindings}) == 4
        for thread, turn, home, model in bindings:
            assert (home, model) == (str(feishu_home), FEISHU_MODEL)
            records = confirm_rollout(feishu_home, thread, turn)
            assert any(r["type"] == "turn_context" and r["payload"]["model"] == FEISHU_MODEL
                       for r in records)
            assert ASSESSED in json.dumps(records)
            assert not list(router_home.rglob(f"*-{thread}.jsonl"))
        meters = sql("""SELECT response,meter FROM token_agent_requests q JOIN token_agent_turns t
            USING(thread,turn) WHERE t.source='feishu'""")
        assert {key for key, _ in meters} == {key for source, key in calls if source == "feishu" and "om_meter_0" not in key}
        assert all(ASSESSED not in raw and json.loads(raw)["provider_counts"] for _, raw in meters)

    # Board Run IDs are the attempt IDs. Reconstruct missing per-request data
    # from the isolated rollout, while keeping the original business association.
    relation_query = """SELECT r.id,r.owner_identity,r.chat_id,a.thread,a.turn
        FROM feishu_board_runs r JOIN token_agent_attempts a ON a.id=r.id
        WHERE r.state='done' ORDER BY r.id"""
    relation = sql(relation_query)
    assert len(relation) == 4 and len({r[2] for r in relation}) == 4
    ledger_query = """SELECT q.thread,q.turn,q.response FROM token_agent_requests q
        JOIN token_agent_turns t USING(thread,turn) WHERE t.source='feishu' ORDER BY q.thread,q.turn,q.response"""
    omitted_keys = {key for source, key in calls if source == "feishu" and "om_meter_0" in key}
    assert len(omitted_keys) == 2
    for flags in ([], ["--apply"]):
        legacy = json.loads(subprocess.check_output(
            [args.server, "reconcile-feishu-usage", "--db", root / "server.sqlite", *flags], text=True, env=env))
        assert legacy["attempts"] == {}, legacy
    confirm_reopened(feishu_home, [(thread, turn) for thread, turn, *_ in bindings])
    config = json.loads(feishu.read_text())
    replacement = root / "new-assessor-home"
    replacement.mkdir()
    config["agent"]["home"] = str(replacement)
    feishu.write_text(json.dumps(config))
    with server(args.server, root, env, **options):
        send(PROMPTS[1])
        assert_usage("router", 2)
        assert sql("""SELECT count(DISTINCT thread),count(DISTINCT turn) FROM token_agent_turns
            WHERE source='router'""") == [(1, 2)]
        copies = sql("""SELECT meter FROM token_agent_requests q JOIN token_agent_turns t
            USING(thread,turn) WHERE t.source='router'""")
        assert len(copies) == 2 and any(json.loads(raw).get("provider_counts", False) for raw, in copies)
        router_attempts = sql("SELECT thread,turn FROM token_agent_turns WHERE source='router'")
        for thread, turn in router_attempts:
            confirm_rollout(router_home, thread, turn)
        sql("DROP TRIGGER fixture_lost_meter")
        assert len(sql(ledger_query)) == 6
        job = "native-optional-zeros"
        cli("token-usage", "backfill", "--all", "--job", job)
        receipt = wait_for(lambda: cli("token-usage", "status", job),
                           lambda status: status["state"].startswith("finished"))
        assert [r for r in receipt["server"] if r["source"] == "feishu"] == [{
            "source": "feishu", "state": "scanned", "detail": None, "attempts": 4, "native_keys": 8}], receipt
        assert sql(relation_query) == relation
        ledger_keys = sql(ledger_query)
        assert len(ledger_keys) == 8
        assert {key for _, _, key in ledger_keys} == {key for source, key in calls if source == "feishu"}
        for attempt, owner, chat, thread, turn in relation:
            assert owner == "ou_fixture_owner"
            [round_] = cli("feishu-suggestions", "read", chat)["assessment_usage"]["rounds"]
            assert (round_["attempt"], round_["requests"], round_["input"], round_["output"]) == (
                attempt, 2, "62", "18"), round_
            keys = {key for source, key in calls if source == "feishu" and f"om_{chat.removeprefix('oc_')}-" in key}
            assert {row[2] for row in ledger_keys if row[:2] == (thread, turn)} == keys
        cli("token-usage", "backfill", "--all", "--job", job)
        assert cli("token-usage", "status", job)["state"] == receipt["state"]
        assert sql(ledger_query) == ledger_keys
        assert not list(replacement.rglob("rollout-*.jsonl"))
        assert_usage("router", 2)
        assert_usage("feishu", 8)
    confirm_reopened(router_home, router_attempts)
    assert not (root / "os-home" / ".codex").exists()
    print("PASS real Router fresh/resumed and four Feishu threads in independent homes, original turn lookup, model, exact usage and backfill")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for field in ("server", "cli", "codex", "scratch"):
        parser.add_argument(field, type=lambda path: Path(path).resolve())
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="tend-native-system-meter-", dir=args.scratch) as directory, responses() as provider:
        run(args, Path(directory), *provider)


if __name__ == "__main__":
    main()
