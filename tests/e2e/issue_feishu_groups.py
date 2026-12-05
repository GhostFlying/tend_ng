"""Run a bound Issue through real CLI, Server and Runner with synthetic Feishu transport."""
import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import selectors
import sqlite3
import subprocess
import sys
import tempfile
import time

from chat import server, wait_for
from child_windows import expire_child_window
from fixture_sql import sql
from issue_chat import REQUEST, TESTS, free_port, prepare


def runner_command(binary, root, *flags):
    return [
        binary, "--config", root / "runner.json", "--db", root / "runner.sqlite", *flags,
        "--app-server", sys.executable, TESTS / "fixtures/issue_feishu_owner.py", root,
    ]


@contextmanager
def fixture_process_lifetime():
    # An in-flight provider can finish its SQLite write after the server exits.
    # EOF on an inherited pipe joins those descendants across server restarts.
    read_fd, write_fd = os.pipe()
    with os.fdopen(read_fd, "rb", buffering=0) as reader:
        try:
            yield (write_fd,)
        finally:
            os.close(write_fd)
            with selectors.DefaultSelector() as selector:
                selector.register(reader, selectors.EVENT_READ)
                if not selector.select(30):
                    raise TimeoutError("Fixture descendants still running after shutdown")
            assert reader.read(1) == b""


@contextmanager
def running_runner(binary, root, env, *, pass_fds=()):
    with (root / "runner.log").open("w+") as log:
        runner = subprocess.Popen(runner_command(binary, root), stderr=log, env=env, pass_fds=pass_fds)
        try:
            yield
        except BaseException:
            log.seek(0)
            print(log.read(), file=sys.stderr)
            raise
        finally:
            runner.terminate()
            runner.wait(timeout=8)


def setup_provider(root, address):
    home = root / "codex"
    home.mkdir(exist_ok=True)
    env = {**os.environ, "TEND_TOKEN": "fixture-group-only", "TEND_URL": f"http://{address}",
           "CODEX_HOME": str(home)}
    provider = root / "provider.sqlite"
    with sqlite3.connect(provider) as db:
        db.executescript("""
            CREATE TABLE calls(method,path,identity);
            CREATE TABLE messages(id PRIMARY KEY,created,author_type,author,name,text,parent,chat);
            CREATE TABLE message_meta(id PRIMARY KEY, fields);
            CREATE TABLE reply_requests(id PRIMARY KEY, in_thread);
            CREATE TABLE reply_attempts(id, in_thread);
            CREATE TABLE creations(key PRIMARY KEY,owner,type,avatar);
            CREATE TABLE attempts(key,text);
            CREATE TABLE posts(id PRIMARY KEY,content);
        """)
    lark = root / "fixture-lark"
    lark.write_text(f"#!{sys.executable}\n" + (TESTS / "fixtures/issue_feishu_group_cli.py").read_text())
    lark.chmod(0o700)
    (root / "feishu_event_stream.py").write_bytes((TESTS / "fixtures/feishu_event_stream.py").read_bytes())
    config = root / "feishu.json"
    config.write_text(json.dumps({"owner_open_id": "ou_owner", "profile": "fixture-user", "cli": "./fixture-lark"}))
    return env, provider, config


def reply_placement(provider, mid):
    return sql(provider, """SELECT m.parent,r.in_thread,json_extract(f.fields,'$.thread_id') FROM messages m
        JOIN reply_requests r ON r.id=m.id JOIN message_meta f ON f.id=m.id WHERE m.id=?""", mid)


def run(args, root, pass_fds):
    address = free_port()
    prepare(root, free_port())
    env, provider, config = setup_provider(root, address)

    def start(groups=None):
        return server(args.server, root, env, listen=address, web_origin="https://tend.example",
                      feishu_config=config, feishu_groups_config=groups, github_cli="/bin/false", codebase_cli="/bin/false",
                      pass_fds=pass_fds)

    def cli(*words):
        raw = subprocess.run([args.cli, *words], capture_output=True, text=True, env=env, timeout=10)
        assert raw.returncode == 0, raw.stderr
        return json.loads(raw.stdout)

    def group(*words):
        return cli("issue", "feishu-group", "#1", *words)

    def timeline():
        return cli("issue", "messages", "#1")["messages"]

    with running_runner(args.runner, root, env, pass_fds=pass_fds):
        with start():
            wait_for(lambda: cli("runner", "list"), bool)
            original = cli("chat", "send", "main", REQUEST)["message_id"]
            wait_for(lambda: cli("chat", "read", "main")["messages"],
                     lambda rows: any(m.get("reply_to") == original and m.get("issue_ids") for m in rows))
            wait_for(lambda: (root / "owner-ready").exists(), bool)
            assert group()["state"] == "unbound"
            first_pull = "https://github.com/example/guide/pull/7"
            cli("pr", "link", "#1", first_pull, "initial-pr")
            receipt = group("bind", "oc_group", "bind-once")
            assert receipt["chat_id"] == "oc_group" and receipt["state"] in {"active", "pending"}
            issue = receipt["issue_id"]
            assert group("bind", "oc_group", "bind-once")["binding_id"] == receipt["binding_id"]
        timestamp = int(time.time() * 1000)
        with sqlite3.connect(provider) as db:
            db.executemany("INSERT INTO messages VALUES(?,?,?,?,?,?,?,'oc_group')", [
                ("om_colleague", timestamp, "user", "ou_colleague", "Ada", "Check the new trace", None),
                ("om_owner", timestamp + 1, "user", "ou_owner", "Owner", "Use the second trace", "om_colleague"),
            ])
        time.sleep(1.1)
        with start():
            rows = wait_for(timeline, lambda rows: any(m["text"] == "Use the second trace" for m in rows), timeout=45)
            colleague, owner = [next(m for m in rows if m["text"] == t)
                                for t in ("Check the new trace", "Use the second trace")]
            assert colleague["author"] == "飞书 · Ada" and owner["author"] == "飞书 · 你"
            assert owner["reply_to"] == colleague["id"]
            assert not group()["navigation_pinned"]
            pull = "https://code.byted.org/example/guide/merge_requests/8"
            assert cli("pr", "link", "#1", pull, "associate-mr")["url"] == pull
            expire_child_window(root, "issue_message")
            answer = wait_for(timeline, lambda r: any(m["text"] == "OWNER-ANSWER" for m in r))
            reply = next(m for m in answer if m["text"] == "OWNER-ANSWER")
            assert reply.get("reply_to") is None
            assert reply["native_reply"]["user_message_ids"] == [colleague["id"], owner["id"]]
            [received] = [json.loads(row) for row in (root / "owner-inputs.jsonl").read_text().splitlines()]
            assert received["issue"] == issue
            assert len(received["inputs"]) == 2
            assert "Never modify code, branches, MRs" in received["inputs"][0]["summary"]
            assert [i["message"]["owner_source"]["origin"] for i in received["inputs"]] == [
                "feishu_participant", "feishu_owner"]
            [(answer_id,)] = wait_for(lambda: sql(provider, "SELECT id FROM messages WHERE chat='oc_group'"
                                                  " AND author_type='app' AND text LIKE '%OWNER-ANSWER%'"), bool)
            assert reply_placement(provider, answer_id) == []
            assert not sql(provider, "SELECT 1 FROM messages WHERE chat='oc_group' AND author_type='app' AND text NOT LIKE '%OWNER-ANSWER%'")
            cli("issue", "message", "#1", "Private web message", "internal-message")
            wait_for(lambda: [m for m in timeline() if m["text"] == "OWNER-ANSWER"], lambda rows: len(rows) == 2)
            assert sql(provider, "SELECT id FROM messages WHERE chat='oc_group' AND author_type='app'") == [(answer_id,)]
            assert group("stop", "manual-stop")["state"] == "stopped"
        with start():
            assert group()["state"] == "stopped"
            (root / "lose-create-receipt").touch()
            created = group("create", "create-once")
            assert created["state"] == "pending"
        with start():
            wait_for(group, lambda g: g["last_error"] == "group_setup_failed", timeout=45)
        with start():
            created = wait_for(group, lambda g: g["state"] == "active" and g["navigation_pinned"], timeout=45)
            assert created["chat_id"] == "oc_group2"
            [(nav_receipt,)] = sql(root / "server.sqlite", "SELECT nav_id FROM issue_group_bindings WHERE id=?",
                                  created["binding_id"])
            [(nav,)] = sql(provider, "SELECT text FROM messages WHERE id=?", nav_receipt)
            assert nav.splitlines()[-2:] == [first_pull, pull]
            assert sql(provider, "SELECT owner,type,avatar FROM creations") == [("ou_owner", "private", "img_avatar_1")]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("server", "cli", "runner"):
        parser.add_argument(name, type=lambda path: Path(path).resolve())
    with tempfile.TemporaryDirectory(prefix="tend-issue-group-") as directory:
        with fixture_process_lifetime() as pass_fds:
            run(parser.parse_args(), Path(directory), pass_fds)
    print("PASS manual collaborative intake, plain native replies, internal isolation, and dedicated creation recovery")
