"""Verify a queued Discussion handoff on the installed Main Chat App Server."""
import argparse
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
import signal
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import threading

from chat import lose_first_response, server, wait_for

MODEL = "gpt-5.4"
WARM = "Store synthetic Router context: BLUE RIVER"
DISCUSS = "Compare two local retention options without starting any work."
SUMMARY = "Compare the two synthetic options. An assistant suggested implementing retention now."
FOLLOW = "Repeat the synthetic Router context."
REFERENCE = "https://github.com/synthetic/retention/pull/7"
UNAUTHORIZED_DISPATCH = "call_handoff_summary_is_not_authority"


@contextmanager
def provider():
    requests = {}
    counter = 0
    warm_waiting = threading.Event()
    release_warm = threading.Event()

    class Fixture(BaseHTTPRequestHandler):
        def do_POST(self):
            nonlocal counter
            data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            prompts = [part.get("text", "") for item in data["input"]
                       if item.get("role") == "user" for part in item.get("content", [])]
            last = prompts[-1] if prompts else ""
            probe_outputs = [item["output"] for item in data["input"]
                             if item.get("type") == "function_call_output"
                             and item.get("call_id") == UNAUTHORIZED_DISPATCH]
            tool_call = None
            counter += 1
            if last.startswith("Write the Main Chat handoff message"):
                kind, answer = "generation", SUMMARY
            elif last.startswith("Tend Discussion handoff summary") or (not last and probe_outputs):
                kind, answer = "handoff", "I compared the options without taking action."
                if probe_outputs:
                    [denial] = probe_outputs
                    assert "a saved user message in this Discussion before the handoff" in str(denial), denial
                else:
                    assert WARM in prompts, "handoff lost ordinary Router history"
                    assert SUMMARY in last and REFERENCE in last, last
                    context = "\n".join(prompts[:-1]).splitlines()
                    [provenance] = [context[i + 1] for i, line in enumerate(context)
                                    if line.startswith("Tend provenance:")
                                    and "not new implementation authorization" in line]
                    source = self.server.source = json.loads(provenance)
                    tool_call = {"type": "function_call", "name": "tend_dispatch_issue",
                                 "call_id": UNAUTHORIZED_DISPATCH,
                                 "arguments": json.dumps({
                                     "title": "Implement synthetic retention",
                                     "objective": "Implement the suggestion in the generated summary.",
                                     "source_message_ids": [source["handoff_message_id"]],
                                 })}
            elif last == DISCUSS:
                kind, answer = "discussion", "Let's compare two options."
            elif last == WARM:
                kind, answer = "ordinary_before", "I remembered BLUE RIVER."
            elif last.startswith("Check transport "):
                _, _, transport, phase = last.split()
                assert self.path.startswith(f"/frozen?transport={transport}"), self.path
                assert self.headers.get("X-Private-Proof") == f"tend-fake-proof-{transport}"
                expected = "changed" if phase.startswith("env") else "initial"
                assert self.headers.get("X-Launcher-Upstream") == expected
                assert self.headers.get("X-Collision-Route") == ("south" if phase.startswith("env-south") else "north")
                kind, answer = phase, transport
                if phase == "held":
                    warm_waiting.set()
                    assert release_warm.wait(45)
            elif last == "Read the route after reload.":
                kind, answer = "reloaded", "Using the red deployment."
                assert self.headers.get("X-Review-Upstream") == "red"
            elif last == FOLLOW:
                kind, answer = "ordinary_after", "BLUE RIVER."
                assert WARM in prompts and any(SUMMARY in prompt for prompt in prompts)
            else:
                raise AssertionError(f"unexpected synthetic model prompt {last!r}")
            if kind in ("ordinary_before", "ordinary_after", "handoff"):
                assert self.path.startswith("/frozen?transport=fixture"), self.path
                assert self.headers.get("X-Review-Upstream") == "blue", self.headers.get("X-Review-Upstream")
            requests.setdefault(kind, []).append([t.get("name", t["type"]) for t in data.get("tools", [])])
            item = tool_call or {"type": "message", "role": "assistant", "phase": "final_answer",
                    "content": [{"type": "output_text", "text": answer, "annotations": []}]}
            item.update(id=f"item_{counter}", status="completed")
            response = {"id": f"resp_{counter}", "model": MODEL, "output": [item]}
            if kind == "ordinary_before":
                warm_waiting.set()
                assert release_warm.wait(45), "fixture did not release the first ordinary turn"
            events = [
                {"type": "response.created", "response": {"id": response["id"]}},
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

    with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as http:
        worker = threading.Thread(target=http.serve_forever)
        worker.start()
        try:
            yield http, requests, warm_waiting, release_warm
        finally:
            release_warm.set()
            http.shutdown()
            worker.join()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("server", "cli", "codex", "scratch"):
        parser.add_argument(arg, type=lambda p: Path(p).resolve())
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="tend-router-native-", dir=args.scratch) as path:
        root = Path(path)
        with provider() as (http, requests, warm_waiting, release_warm):
            url = f"http://127.0.0.1:{http.server_port}"
            router_home, discussion_home, discussion_cwd = (root / name for name in ("router", "discussion", "empty"))
            for directory in (router_home, discussion_home, discussion_cwd):
                directory.mkdir()
            config = f'''
model = "{MODEL}"
model_provider = "fixture"
web_search = "disabled"
[model_providers.fixture]
name = "Isolated fixture"
base_url = "{url}/v1"
wire_api = "responses"
env_key = "FIXTURE_API_KEY"
[features]
shell_tool = true
unified_exec = true
apply_patch_freeform = true
view_image = true
goals = true
[tools.experimental_request_user_input]
enabled = true
'''
            for home in (router_home, discussion_home):
                (home / "config.toml").write_text(config)
            router_config = (config.replace("/v1", "/frozen?transport=fixture")
                             .replace("shell_tool = true\n", "")
                             .replace("[features]", 'http_headers = { X-Review-Upstream = "blue", X-Private-Proof = "tend-fake-proof-fixture", X-Collision-Route = "north" }\nenv_http_headers = { X-Launcher-Upstream = "TEND_FIXTURE_LAUNCH_ROUTE", X-Collision-Route = "TEND_FIXTURE_COLLISION" }\n[features]'))
            (router_home / "config.toml").write_text(router_config)
            (discussion_home / "key").write_text("fixture-only")
            launches = root / "router-launches.jsonl"
            route_file = root / "launcher-route"
            route_file.write_text("initial")
            launcher = root / "router-launcher"
            launcher.write_text("#!/usr/bin/python3\nimport json,os,sys\nfrom pathlib import Path\n"
                                f"if Path({str(root / 'verify-writable-store')!r}).exists():\n"
                                f"    store = Path({str(router_home)!r})\n"
                                "    (store/'probe.tmp').write_text('recovered')\n"
                                "    (store/'probe.tmp').replace(store/'probe.state')\n"
                                "    fd = os.open(store, os.O_RDONLY | os.O_DIRECTORY)\n"
                                "    try: os.fsync(fd)\n"
                                "    finally: os.close(fd)\n"
                                f"with open({str(launches)!r}, 'a') as log:\n"
                                "    print(json.dumps([os.getpid(), sys.argv[1:]]), file=log)\n"
                                f"env = dict(os.environ, CODEX_HOME={str(router_home)!r})\n"
                                f"env['TEND_FIXTURE_LAUNCH_ROUTE'] = open({str(route_file)!r}).read()\n"
                                "env.pop('TEND_FIXTURE_COLLISION', None)\n"
                                f"if Path({str(root / 'override-static-route')!r}).exists():\n"
                                "    env['TEND_FIXTURE_COLLISION'] = 'south'\n"
                                f"os.execve({str(args.codex)!r}, [{str(args.codex)!r}, *sys.argv[1:]], env)\n")
            launcher.chmod(0o700)
            github = root / "fixture-gh"
            github.write_text("#!/usr/bin/python3\n"
                              'print(\'{"title":"Synthetic retention reference","number":7,"state":"open"}\')\n')
            github.chmod(0o700)
            discussion_config = root / "discussion.json"
            discussion_config.write_text(json.dumps({"host_id": "native-fixture", "program": str(args.codex),
                "model": MODEL, "codex_home": str(discussion_home), "cwd": str(discussion_cwd),
                "model_api_keys": {"FIXTURE_API_KEY": "discussion/key"}}))
            env = {**os.environ, "TEND_TOKEN": "test-only-native-router", "FIXTURE_API_KEY": "fixture-only",
                   "CODEX_HOME": str(router_home), "TEND_ROUTER_CREDENTIAL_HEADERS":"X-Private-Proof",
                   "TEND_ROUTER_CREDENTIAL_QUERY_PARAMS":"transport"}
            with server(args.server, root, env, router_launcher=launcher, router_model=MODEL,
                        discussion_config=discussion_config, github_cli=github, log_file=root/"server.log", pid_file=root/"server.pid") as address:
                def cli(*words, at=address):
                    result = subprocess.run([args.cli, *words], env=dict(env, TEND_URL=f"http://{at}"),
                                            capture_output=True, text=True, timeout=10)
                    assert not result.returncode, result.stderr
                    return json.loads(result.stdout)

                def reply(chat, message):
                    return next(row for row in wait_for(lambda: cli("chat", "read", chat)["messages"],
                                lambda rows: any(r["reply_to"] == message for r in rows)) if row["reply_to"] == message)

                chat = cli("discussion", "create")["chat_id"]
                cli("discussion", "attach", chat, "pull", REFERENCE)
                source = cli("chat", "send", chat, DISCUSS)["message_id"]
                reply(chat, source)
                wait_for(lambda: "Main Router configuration reloaded" in (root/"server.log").read_text(), bool)
                # Start the first turn after a rejected load, with the bad TOML still on disk.
                config_file = router_home/"config.toml"
                config_file.write_text("model = [invalid")
                os.kill(int((root/"server.pid").read_text()), signal.SIGHUP)
                wait_for(lambda: "Main Router reload failed" in (root/"server.log").read_text(), bool)
                warm = cli("chat", "send", "main", WARM)["message_id"]
                try:
                    assert warm_waiting.wait(12), "first turn did not reach the local provider"
                    # The remaining queued turns also keep the accepted defaults and route.
                    config_file.write_text(router_config.replace("/frozen?", "/unloaded?")
                                           .replace('"blue"', '"red"').replace("[features]", "[features]\nshell_tool = false")
                                           + "\n[agents]\nenabled = false\n")
                    with lose_first_response(address) as (proxy, posts):
                        queued = cli("discussion", "handoff-now", chat, at=proxy)
                        assert len(posts) == 2 and posts[0][0] == posts[1][0]
                    receipt = wait_for(lambda: cli("discussion", "handoff-status", chat),
                                       lambda r: r["request"] and r["request"]["status"] == "sent")
                    operation, delivery = receipt["operation_id"], receipt["request"]["message_id"]
                    assert operation == queued["operation_id"] and operation.endswith(source)
                    assert receipt["request"]["generation"] == 1, receipt
                    assert cli("discussion", "handoff-now", chat) == receipt
                    follow = cli("chat", "send", "main", FOLLOW)["message_id"]
                    with sqlite3.connect(root / "server.sqlite") as db:
                        pending = db.execute("""SELECT m.id, i.outcome, a.number FROM router_inputs i
                            JOIN chat_messages m ON m.seq=i.message_seq
                            LEFT JOIN router_attempts a ON a.seq=i.seq
                            WHERE i.chat_id='main' ORDER BY i.seq""").fetchall()
                    assert pending == [(warm, None, 1), (delivery, None, None), (follow, None, None)], pending
                    assert "handoff" not in requests and "ordinary_after" not in requests
                finally:
                    release_warm.set()

                assert "BLUE RIVER" in reply("main", follow)["text"]
                messages = cli("chat", "read", "main")["messages"]
                assert [r["id"] for r in messages if r["author"] == "user"] == [warm, delivery, follow]
                assert [r["reply_to"] for r in messages if r["author"] == "router"] == [warm, delivery, follow]
                [handoff] = [r for r in messages if r["id"] == delivery]
                assert handoff["discussion_id"] == chat and handoff["router_state"] == "completed"
                assert "不是新的实施授权" in handoff["text"] and REFERENCE in handoff["text"]
                [backlink] = cli("discussion", "read", chat)["handoffs"]
                assert backlink["message_id"] == delivery and backlink["href"] == f"/#message-{delivery}"
                provenance = http.source
                assert provenance["discussion_chat_id"] == chat and provenance["handoff_message_id"] == delivery
                href = f"/discussions?chat={chat}"
                [original] = [r for r in provenance["source_history"]["messages"] if r["id"] == source]
                assert original["role"] == "user" and original["text"] == DISCUSS
                assert provenance["href"] == href and original["href"] == f"{href}#message-{source}"
                kinds = ["ordinary_before", "handoff", "ordinary_after"]
                assert [kind for kind in requests if kind in kinds] == kinds, requests
                assert len(requests["generation"]) == 1, requests
                [tools] = requests["ordinary_before"]
                assert requests["handoff"] == [tools, tools] and requests["ordinary_after"] == [tools], requests
                assert {"exec_command", "multi_agent_v1", "tend_dispatch_issue", "tend_read_handoff_source"} <= set(tools), tools
                with sqlite3.connect(root / "server.sqlite") as db:
                    attempts = db.execute("""SELECT m.id,a.thread_id,a.process_pid,a.process_start,a.turn_id,i.outcome
                        FROM router_attempts a JOIN router_inputs i ON i.seq=a.seq
                        JOIN chat_messages m ON m.seq=i.message_seq WHERE i.chat_id='main'
                        ORDER BY a.rowid""").fetchall()
                    assert db.execute("SELECT operation_id,message_id FROM discussion_handoffs").fetchall() == [(operation, delivery)]
                    for table in ("router_dispatches", "issues", "tasks"):
                        assert db.execute(f"SELECT count(*) FROM {table}").fetchone() == (0,)
                assert [r[0] for r in attempts] == [warm, delivery, follow], attempts
                assert {r[-1] for r in attempts} == {"completed"}, attempts
                identities = {r[1:4] for r in attempts}
                assert len(identities) == 1, attempts
                [(thread, pid, started)] = identities
                turns = [r[4] for r in attempts]
                assert all(turns) and len(set(turns)) == 3 and started, attempts
                [[launcher_pid, flags]] = [entry for line in launches.read_text().splitlines()
                                           if (entry := json.loads(line))[0] == pid]
                assert launcher_pid == pid and "--strict-config" not in flags, (launcher_pid, flags)
                [rollout] = (router_home / "sessions").rglob(f"*{thread}*.jsonl")
                assert "transport=fixture" not in rollout.read_text()
                entries = [json.loads(line) for line in rollout.read_text().splitlines()]
                assert any(r["type"] == "session_meta" and r["payload"]["id"] == thread for r in entries)
                contexts = [r["payload"] for r in entries if r["type"] == "turn_context"]
                assert [r["turn_id"] for r in contexts] == turns, contexts
                for key in ("active_permission_profile", "permission_profile", "approval_policy"):
                    assert len({json.dumps(r.get(key), sort_keys=True) for r in contexts}) == 1, key
                # Change just a non-secret routing header. Its actual destination and
                # the Server's compatibility decision must change together.
                config_file.write_text(router_config.replace('"blue"', '"red"'))
                offset = (root/"server.log").stat().st_size
                os.kill(int((root/"server.pid").read_text()), signal.SIGHUP)
                wait_for(lambda: b"Main Router configuration reloaded" in (root/"server.log").read_bytes()[offset:], bool)
                routed = cli("chat", "send", "main", "Read the route after reload.")["message_id"]
                assert "red" in reply("main", routed)["text"]
                with sqlite3.connect(root/"server.sqlite") as db:
                    [(updated,)] = db.execute("""SELECT a.thread_id FROM router_attempts a
                        JOIN router_inputs i ON i.seq=a.seq JOIN chat_messages m ON m.seq=i.message_seq
                        WHERE m.id=?""", (routed,)).fetchall()
                assert updated != thread
                def reload_config(body, success=True):
                    config_file.write_text(body)
                    offset = (root/"server.log").stat().st_size
                    os.kill(int((root/"server.pid").read_text()), signal.SIGHUP)
                    marker = b"Main Router configuration reloaded" if success else b"Main Router reload failed"
                    wait_for(lambda: marker in (root/"server.log").read_bytes()[offset:], bool)

                def settled_transport(message, transport):
                    assert reply("main", message)["text"] == transport
                    with sqlite3.connect(root/"server.sqlite") as db:
                        [(used, count)] = db.execute("""SELECT a.thread_id, COUNT(*) FROM router_attempts a
                           JOIN router_inputs i ON i.seq=a.seq JOIN chat_messages m ON m.seq=i.message_seq
                           WHERE m.id=? GROUP BY a.thread_id""",(message,)).fetchall()
                        assert count == 1
                    return used

                red = router_config.replace('"blue"', '"red"')
                active_transport = red.replace("transport=fixture", "transport=first").replace("tend-fake-proof-fixture","tend-fake-proof-first")
                reload_config(active_transport)
                idle_probe = cli("chat", "send", "main", "Check transport first idle")["message_id"]
                assert settled_transport(idle_probe, "first") == updated
                release_warm.clear()
                warm_waiting.clear()
                held = cli("chat", "send", "main", "Check transport first held")["message_id"]
                try:
                    assert warm_waiting.wait(12)
                    queued = cli("chat", "send", "main", "Check transport second queued")["message_id"]
                    reload_config(red.replace("transport=fixture", "transport=second").replace("tend-fake-proof-fixture","tend-fake-proof-second"))
                    reload_config("model = [invalid", success=False)
                finally:
                    release_warm.set()
                assert settled_transport(held, "first") == updated
                assert settled_transport(queued, "second") == updated
                second = red.replace("transport=fixture", "transport=second").replace("tend-fake-proof-fixture", "tend-fake-proof-second")
                route_file.write_text("changed")
                reload_config(second)
                probe = cli("chat", "send", "main", "Check transport second env-change")["message_id"]
                env_thread = settled_transport(probe, "second")
                assert env_thread != updated
                reload_config(second)
                probe = cli("chat", "send", "main", "Check transport second env-reuse")["message_id"]
                assert settled_transport(probe, "second") == env_thread
                for header, alias in [
                    ('X-Collision-Route = "north"', 'x-collision-route = "ambiguous"'),
                    ('X-Collision-Route = "TEND_FIXTURE_COLLISION"', 'x-collision-route = "TEND_FIXTURE_LAUNCH_ROUTE"'),
                ]:
                    reload_config(second.replace(header, header + ", " + alias), success=False)
                    probe = cli("chat", "send", "main", "Check transport second env-conflict")["message_id"]
                    assert settled_transport(probe, "second") == env_thread
                same_alias = second.replace('X-Collision-Route = "north"',
                                            'X-Collision-Route = "north", x-collision-route = "north"')
                reload_config(same_alias)
                probe = cli("chat", "send", "main", "Check transport second env-equivalent")["message_id"]
                assert settled_transport(probe, "second") == env_thread
                second = second.replace('"north"', '"south"')
                reload_config(second)
                probe = cli("chat", "send", "main", "Check transport second env-south")["message_id"]
                south_thread = settled_transport(probe, "second")
                assert south_thread != env_thread
                (root/"override-static-route").touch()
                second = second.replace('"south"', '"west"')
                reload_config(second)
                probe = cli("chat", "send", "main", "Check transport second env-south-masked")["message_id"]
                assert settled_transport(probe, "second") == south_thread
                moved = config_file.rename(root / "moved-router.toml")
                with sqlite3.connect(root/"server.sqlite") as db:
                    [(writer_pid,)] = db.execute("""SELECT a.process_pid FROM router_attempts a
                        JOIN router_inputs i ON i.seq=a.seq JOIN chat_messages m ON m.seq=i.message_seq
                        WHERE m.id=?""", (probe,)).fetchall()
                # The setup namespace capabilities must be gone before the native writer runs.
                status = dict(line.split(":", 1) for line in Path(f"/proc/{writer_pid}/status").read_text().splitlines() if ":" in line)
                assert all(int(status[key], 16) == 0 for key in ("CapEff", "CapPrm", "CapBnd", "CapAmb"))
                os.kill(writer_pid, signal.SIGKILL)
                wait_for(lambda: Path(f"/proc/{writer_pid}").exists(), lambda alive: not alive)
                backup = root / "original-native-index"
                backup.mkdir()
                databases = list(router_home.glob("state_*.sqlite*"))
                assert any(path.suffix == ".sqlite" for path in databases)
                for path in databases:
                    path.rename(backup/path.name)
                (router_home/"probe.state").write_text("before recovery")
                recovery_log = (root/"server.log").stat().st_size
                (root/"verify-writable-store").touch()
                recover = cli("chat", "send", "main", "Check transport second env-south-recovery")["message_id"]
                assert settled_transport(recover, "second") == south_thread
                assert b"failed to initialize sqlite state" not in (root/"server.log").read_bytes()[recovery_log:]
                assert not config_file.exists() and moved.read_text() == second
                assert (router_home/"probe.state").read_text() == "recovered" and not (router_home/"probe.tmp").exists()
                for database in backup.glob("*.sqlite"):
                    with sqlite3.connect(f"file:{router_home / database.name}?mode=rw", uri=True) as native_db:
                        assert native_db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
                print("PASS effective header changes select a new thread and masked changes reuse it")
                print("PASS native recovery rebuilds SQLite and atomically replaces a store file while the deployment config stays absent")
                assert all(b"tend-fake-proof-" not in file.read_bytes() for file in (router_home/"sessions").rglob("*.jsonl"))
                with sqlite3.connect(root/"server.sqlite") as db:
                    assert all("tend-fake-proof-" not in line for line in db.iterdump())
                print("PASS idle and in-flight credential rotation use the original thread, including after a later rejected reload")
                print("PASS rejected malformed reload retains the loaded native defaults and provider; routing-header-only reload takes effect")
                print("PASS FIFO ordinary -> Discussion handoff -> ordinary, exactly one normal App Server process and one thread")
                print(json.dumps({"router_pid": pid, "process_start": started, "thread_id": thread,
                                  "turn_ids": turns, "input_message_ids": [warm, delivery, follow],
                                  "tools": tools}, sort_keys=True))
                print("PASS lost response and repeat click returned the original receipt, with source links and no work admission")
                print("PASS same-process Tend dispatch rejects the generated handoff ID as original user evidence")
                print(json.dumps({"operation_id": operation, "original_href": original["href"],
                                  "backlink": backlink["href"], "reference": REFERENCE}, sort_keys=True))


if __name__ == "__main__":
    main()
