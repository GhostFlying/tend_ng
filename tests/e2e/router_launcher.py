"""Exercise named Router processes, reload and durable Main Chat attribution."""
import argparse
import json
import os
from pathlib import Path
import signal
import sqlite3
import subprocess
import sys
import tempfile

from chat import FIXTURE, server, wait_for
from issue_chat import WEB
from main_chat_channels import api


def check(binary, root, web):
    model, effort = "deepseek-v4.1-flash", "high"
    env = {**os.environ, "TEND_TOKEN": "fixture-local", "PYTHONDONTWRITEBYTECODE":"1"}
    env.pop("CODEX_HOME", None)
    path = root / "deployment.json"
    log = root / "server.log"
    pid = root / "pid"
    definitions = {}
    for name in ("default", "ark"):
        wrapper = root / f"launch-{name}"
        wrapper.write_text(
            "#!/bin/sh\nset -eu\n"
            f'test "$1" = "{name}-argument"\nshift\n'
            f'printf "%s\\n" "{name}" >> "$CODEX_HOME/starts"\n'
            f'exec "{sys.executable}" "{FIXTURE}" "$CODEX_HOME/native.sqlite" "$@"\n')
        wrapper.chmod(0o755)
        definitions[name] = {"program": f"./{wrapper.name}", "args": [name + "-argument"],
                             "codex_home": name + "-home"}

    def write(selected):
        path.write_text(json.dumps({"router": {"app_server": selected}, "app_servers": definitions}))

    def reject(*options):
        result = subprocess.run([binary, "--db", root / "unused.sqlite", *options], env=env,
                                capture_output=True, timeout=5)
        assert result.returncode and not (root / "unused.sqlite").exists()
        return result.stderr.decode()

    write("absent")
    assert "unconfigured" in reject("--router-config", path)
    assert "--router-config" in reject()
    for old in (["--app-server", "/bin/false"], ["--router-app-server-id", "ark"]):
        assert "Usage:" in reject("--router-config", path, *old)

    messages = "/api/v1/chats/main/messages"
    write("default")
    options = dict(router_file=path, router_name="Tend", router_model=model, router_effort=effort,
                   web_dir=WEB / "dist" if web else None, pid_file=pid, log_file=log)

    def chat(address, operation, text):
        return api(address, messages, {"operation_id": operation, "text": text})["message_id"]

    def reply(address, source, launcher):
        row = wait_for(lambda: next((m for m in api(address, messages)["messages"]
                                    if m["reply_to"] == source and m.get("router_signature")), None), bool)
        assert row["router_signature"] == {"name": "Tend", "config": {
            "category": "router", "model": model, "reasoning_effort": effort, "app_server": launcher}}
        return row["id"]

    def directory(address, name):
        config = wait_for(lambda: api(address, "/api/v1/agents")["router"],
                          lambda r: r and r.get("app_server") == name)
        assert config == dict(id="router", name="Tend", app_server=name, model=model, reasoning_effort=effort)

    def reload():
        os.kill(int(pid.read_text()), signal.SIGHUP)

    def native(name, sql):
        with sqlite3.connect(root / (name + "-home") / "native.sqlite") as db:
            return db.execute(sql).fetchall()

    def render(address, message, selected, current):
        if web:
            subprocess.run(["node", WEB / "tests/router-launcher.mjs", message, selected, current, model, effort],
                           env={**env, "TEND_URL": f"http://{address}"}, check=True, timeout=45)

    with server(binary, root, env, **options) as addr:
        directory(addr, "default")
        first = chat(addr, "first", "好，发我一份原文件就行。")
        first_reply = reply(addr, first, "default")
        render(addr, first_reply, "default", "default")
        held = chat(addr, "held", "这项工作现在到哪一步了？")
        wait_for(lambda: native("default", "SELECT thread_id FROM turns WHERE held"), bool)
        write("ark")
        directory(addr, "default")
        assert not (root / "ark-home").exists()
        reload()
        directory(addr, "ark")
        (root / "default-home/native.release").touch()
        reply(addr, held, "default")
        second = chat(addr, "second", "我稍后再决定，可以先继续聊吗？")
        second_reply = reply(addr, second, "ark")
        render(addr, second_reply, "ark", "ark")
        assert native("default", "SELECT count(DISTINCT thread_id),count(*) FROM turns") == [(1, 2)]
        [ark_thread] = native("ark", "SELECT DISTINCT thread_id FROM turns")
        assert ark_thread not in native("default", "SELECT thread_id FROM turns")
        for name in definitions:
            assert set((root / (name + "-home") / "starts").read_text().splitlines()) == {name}

        for count, invalid in enumerate(("absent", "broken"), 1):
            definitions["broken"] = {**definitions["default"], "program": "/bin/false"}
            write(invalid)
            reload()
            wait_for(lambda: log.read_text().count("Main Router reload failed"), lambda n: n == count)
            directory(addr, "ark")
            source = chat(addr, "after-failure-" + invalid, ("Hello, Tend.", "Next input.")[count-1])
            reply(addr, source, "ark")
        write("ark")
        reply(addr, first, "default")
        render(addr, first_reply, "default", "ark")
        assert native("ark", "SELECT DISTINCT thread_id FROM turns") == [ark_thread]

    with server(binary, root, env, **options) as addr:
        directory(addr, "ark")
        reply(addr, first, "default")
        reply(addr, second, "ark")
        reply(addr, chat(addr, "after-restart", "Keep going."), "ark")
        assert native("ark", "SELECT DISTINCT thread_id FROM turns") == [ark_thread]
    print("PASS named argv/home, shared model/effort/provider, queued reload, missing/broken reload, "
          "original reply identity and native thread after restart")


def equivalent_backend_retry(binary, root):
    app = dict(program=sys.executable, args=[str(FIXTURE),str(root / "native.sqlite")], codex_home="shared-home")
    path = root / "router.json"
    data = {"app_servers":{"default":app,"ark":app}, "router":{"app_server":"default"}}
    path.write_text(json.dumps(data))
    env = {**os.environ, "TEND_TOKEN":"fixture-local"}
    messages = "/api/v1/chats/main/messages"
    with server(binary, root, env, router_file=path) as addr:
        source = api(addr, messages, {"operation_id":"retry", "text":"Replay once."})["message_id"]
        # The first native process exits after receipt, before starting its turn.
        wait_for(lambda: (api(addr,"/api/v1/agents")["router"] or {}).get("app_server"), bool)
        def received():
            with sqlite3.connect(root / "native.sqlite") as db:
                return db.execute("SELECT count(*) FROM start_requests").fetchone()[0]
        wait_for(received, bool)
    data["router"]["app_server"] = "ark"
    path.write_text(json.dumps(data))
    with server(binary, root, env, router_file=path) as addr:
        reply = wait_for(lambda: next((m for m in api(addr,messages)["messages"]
                         if m["reply_to"] == source), None), bool)
        assert reply["text"] == "The second attempt answered."
        assert reply["router_signature"]["config"]["app_server"] == "ark"
    print("PASS retry after ID-only cutover on a verified identical backend")


def original_store(binary, root, redefine):
    # config/read, executable, script and CODEX_HOME agree. Only argv selects
    # which SQLite fixture actually owns the lost turn.
    messages = "/api/v1/chats/main/messages"
    path, log, pid = root / "router.json", root / "server.log", root / "pid"
    def launch(name):
        return dict(program=sys.executable, args=[str(FIXTURE),str(root / (name + ".sqlite"))],
                    codex_home="shared-home")
    data = {"router":{"app_server":"default"}, "app_servers":{"default":launch("first"), "ark":launch("second")}}
    env = {**os.environ, "TEND_TOKEN":"fixture-local"}
    options = dict(router_file=path, log_file=log, pid_file=pid)
    path.write_text(json.dumps(data))
    with server(binary, root, env, **options) as addr:
        source = api(addr, messages, {"operation_id":"lost-receipt", "text":"Recover this reply."})["message_id"]
        wait_for(lambda: "Chat main is pending" in log.read_text(), bool)
    if redefine:
        data["app_servers"]["default"] = launch("second")
    else:
        data["router"]["app_server"] = "ark"
    path.write_text(json.dumps(data))
    with server(binary, root, env, **options) as addr:
        if redefine:
            wait_for(lambda: "restore the original Router launcher" in log.read_text(), bool)
            data["app_servers"]["previous"] = launch("first")
            path.write_text(json.dumps(data))
            os.kill(int(pid.read_text()), signal.SIGHUP)
        reply = wait_for(lambda: next((m for m in api(addr,messages)["messages"] if m["reply_to"]==source),None), bool)
        assert reply["text"] == "This is the original reply."
        assert reply["router_signature"]["config"]["app_server"] == "default"
        for name, expected in [("first", 1), ("second", 0)]:
            with sqlite3.connect(root / (name + ".sqlite")) as db:
                assert db.execute("SELECT count(*) FROM turns").fetchone()[0] == expected
        with sqlite3.connect(root / "server.sqlite") as db:
            assert db.execute("SELECT count(*) FROM router_attempts").fetchone()[0] == 1
    print("PASS recovered original turn once across different argv, redefined ID:", redefine)


def inherited_home(binary, root):
    # Discussion reserves both explicit and service-inherited homes before issuing read grants.
    discussion = root / "discussion.json"
    for path in ("discussion-home", "discussion-cwd", "fallback"):
        (root / path).mkdir()
    discussion.write_text(json.dumps(dict(host_id="local", program="/bin/false",
        codex_home="discussion-home", cwd="discussion-cwd", repos={})))
    path = root / "router.json"
    app = {"program":sys.executable, "args":[str(FIXTURE),str(root / "native.sqlite")]}
    data = {"router":{"app_server":"ark"}, "app_servers":{"ark":{**app,"codex_home":"ark-home"}, "default":app}}
    path.write_text(json.dumps(data))
    env = {**os.environ, "TEND_TOKEN":"fixture-local", "CODEX_HOME":str(root / "fallback")}
    pid = root / "pid"
    log = root / "server.log"
    with server(binary, root, env, router_file=path, discussion_config=discussion, pid_file=pid, log_file=log) as addr:
        def active():
            return (api(addr, "/api/v1/agents")["router"] or {}).get("app_server")
        wait_for(active, lambda value: value == "ark")
        data["router"]["app_server"] = "default"
        path.write_text(json.dumps(data))
        os.kill(int(pid.read_text()), signal.SIGHUP)
        wait_for(active, lambda value: value == "default")
        data["app_servers"]["default"]["codex_home"] = "discussion-cwd/mistyped"
        path.write_text(json.dumps(data))
        os.kill(int(pid.read_text()), signal.SIGHUP)
        wait_for(lambda: "Main Router reload failed" in log.read_text(), bool)
        assert not any((root / "discussion-cwd").iterdir())
        assert active() == "default"
    print("PASS Discussion reservation for the named launcher's inherited home")


def cutover(binary, previous, root):
    env = {**os.environ, "TEND_TOKEN": "fixture-local", "CODEX_HOME": str(root / "original-home")}
    path = "/api/v1/chats/main/messages"

    def sql(query):
        with sqlite3.connect(root / "server.sqlite") as db:
            return db.execute(query).fetchall()

    def send(addr, key, text):
        source = api(addr, path, {"operation_id": key, "text": text})["message_id"]
        wait_for(lambda: next(m for m in api(addr, path)["messages"] if m["id"] == source),
                 lambda m: m["router_state"] == "completed")
        return source

    def binding():
        [row] = sql("SELECT thread_id,fingerprint FROM router_threads JOIN router_session_bindings "
                    "USING(thread_id) WHERE chat_id='main'")
        return row

    with server(previous, root, env, legacy_server=True) as addr:
        original = send(addr, "old-dispatch", "Dispatch from Chat.")
        [issue_task] = sql("SELECT issues.id,tasks.id FROM issues JOIN tasks ON tasks.issue_id=issues.id")
        old_messages = {m["id"] for m in api(addr, path)["messages"]}
        previous_binding = binding()
        assert original in old_messages

    config = root / "migration.json"
    config.write_text(json.dumps({"router":{"app_server":"ark"}, "app_servers":{"ark":{
        "program":sys.executable, "args":[str(FIXTURE),str(root / "app.sqlite")],
        "codex_home":env["CODEX_HOME"]}}}))
    with server(binary, root, env, router_file=config) as addr:
        source = send(addr, "new-answer", "Hello, Tend.")
        messages = api(addr, path)["messages"]
        reply = next(m for m in messages if m["reply_to"] == source)
        assert reply["router_signature"]["config"]["app_server"] == "ark"
        assert old_messages <= {m["id"] for m in messages}
        assert all("router_signature" not in m for m in messages if m["id"] in old_messages)
        assert sql("SELECT issues.id,tasks.id FROM issues JOIN tasks ON tasks.issue_id=issues.id") == [issue_task]
        current = binding()
        assert (current[0] == previous_binding[0]) == (current[1] == previous_binding[1])

    with server(previous, root, env, legacy_server=True) as addr:
        send(addr, "rollback-answer", "Next input.")
        assert old_messages | {source, reply["id"]} <= {m["id"] for m in api(addr, path)["messages"]}
        assert sql("SELECT issues.id,tasks.id FROM issues JOIN tasks ON tasks.issue_id=issues.id") == [issue_task]

    with server(binary, root, env, router_file=config) as addr:
        assert next(m for m in api(addr, path)["messages"] if m["id"] == reply["id"]) == reply
    print("PASS old binary/unit -> named -> old -> named, Issue/Task IDs, native compatibility and history")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=lambda v: Path(v).resolve())
    parser.add_argument("--web", action="store_true")
    parser.add_argument("--previous-server", type=lambda v: Path(v).resolve())
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="tend-router-launcher-") as temp:
        check(args.server, Path(temp), args.web)
    with tempfile.TemporaryDirectory(prefix="tend-router-inherited-") as temp:
        inherited_home(args.server, Path(temp))
    with tempfile.TemporaryDirectory(prefix="tend-router-id-retry-") as temp:
        equivalent_backend_retry(args.server, Path(temp))
    for redefine in (False, True):
        with tempfile.TemporaryDirectory(prefix="tend-router-stores-") as temp:
            original_store(args.server, Path(temp), redefine)
    if args.previous_server:
        with tempfile.TemporaryDirectory(prefix="tend-router-cutover-") as temp:
            cutover(args.server, args.previous_server, Path(temp))
