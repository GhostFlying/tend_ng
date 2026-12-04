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

    def check_replayed_delivery(binding, kind, source, pattern):
        [(provider_id,)] = wait_for(
            lambda: sql(root / "server.sqlite", "SELECT provider_id FROM issue_group_outbox "
                        "WHERE binding=? AND kind=? AND source=? AND provider_id IS NOT NULL",
                        binding, kind, source), bool, timeout=45)
        [(message_id, text)] = sql(provider, "SELECT id,text FROM messages WHERE chat='oc_group' "
                                   "AND author_type='app' AND text LIKE ?", pattern)
        assert message_id == provider_id
        [(key, attempts)] = sql(provider, "SELECT key,count(*) FROM attempts WHERE text=? GROUP BY key", text)
        assert "om_" + key == provider_id and attempts >= 2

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
        # Ensure both posts fall in the next whole-second history window.
        time.sleep(1.1)
        with start():
            rows = wait_for(timeline, lambda rows: any(m["text"] == "Use the second trace" for m in rows), timeout=45)
            colleague, owner = [next(m for m in rows if m["text"] == t)
                                for t in ("Check the new trace", "Use the second trace")]
            assert colleague["author"] == "飞书 · Ada" and owner["author"] == "飞书 · 你"
            assert owner["reply_to"] == colleague["id"]
            assert group()["navigation_pinned"]
            [(nav_id, nav_text)] = sql(provider, "SELECT id,text FROM messages WHERE author_type='app' AND chat='oc_group'")
            assert nav_text.splitlines()[-1] == first_pull
            pull = "https://code.byted.org/example/guide/merge_requests/8"
            for operation in ("associate-mr", "associate-mr", "associate-mr-again"):
                assert cli("pr", "link", "#1", pull, operation)["url"] == pull
            # Only fast-forward this fixture ledger's existing five-minute wake.
            expire_child_window(root, "issue_message")
            answer = wait_for(timeline, lambda r: any(m["text"] == "OWNER-ANSWER" for m in r))
            reply = next(m for m in answer if m["text"] == "OWNER-ANSWER")
            assert reply["reply_to"] == owner["id"]
            [received] = [json.loads(row) for row in (root / "owner-inputs.jsonl").read_text().splitlines()]
            assert received["issue"] == issue
            assert [i["message"]["id"] for i in received["inputs"]] == [colleague["id"], owner["id"]]
            assert "group participant" in received["inputs"][0]["summary"]
            assert "deployment owner" in received["inputs"][1]["summary"]
            for item, message, origin, provider_id, author_id in (
                (received["inputs"][0], colleague, "feishu_participant", "om_colleague", "ou_colleague"),
                (received["inputs"][1], owner, "feishu_owner", "om_owner", "ou_owner"),
            ):
                assert item["message"]["text"] == message["text"]
                assert item["message"]["owner_source"] == {
                    "origin": origin, "message_id": provider_id, "conversation_id": "oc_group",
                    "author": message["author"], "author_id": author_id, "created_at": message["created_at"],
                }

        # Recover the newly linked MR after the provider accepted the send and lost its receipt.
        notice = "已关联 PR / MR\n" + pull
        with start():
            wait_for(lambda: group()["last_error"], lambda s: s == "send_group_message_failed", timeout=45)
            assert sql(provider, "SELECT chat,text FROM messages WHERE text=?", notice) == [("oc_group", notice)]
            [(edited,)] = sql(provider, "SELECT text FROM messages WHERE id=?", nav_id)
            assert edited.splitlines()[-2:] == [first_pull, pull]
        # The bot sends the Owner's reply; its first receipt is also lost.
        with start():
            wait_for(lambda: sql(provider, "SELECT count(*) FROM messages WHERE text LIKE '%OWNER-ANSWER%'"),
                     lambda r: r == [(1,)], timeout=45)
            check_replayed_delivery(receipt["binding_id"], "pull_link", pull, notice)
        time.sleep(1.1)
        with start():
            check_replayed_delivery(receipt["binding_id"], "message_post", reply["id"], "%OWNER-ANSWER%")
            [(answer_id,)] = sql(provider, "SELECT id FROM messages WHERE author_type='app' AND text LIKE '%OWNER-ANSWER%'")
            assert reply_placement(provider, answer_id) == [("om_owner", 0, None)]
            wait_for(group, lambda g: g["last_error"] is None and g["state"] == "active")
            assert sql(provider, "SELECT count(*) FROM messages WHERE author_type='app' AND text LIKE '%/issues/1%'") == [(2,)]
            rows = timeline()
            assert [m["text"] for m in rows].count("Check the new trace") == 1
            assert [m["text"] for m in rows].count("Use the second trace") == 1
            assert not any(m["author"].startswith("飞书") and "/issues/1" in m["text"] for m in rows)
            calls = sql(provider, "SELECT DISTINCT method,path,identity FROM calls")
            assert ("POST", "/open-apis/im/v1/messages", "bot") in calls
            assert ("GET", "/open-apis/im/v1/messages", "user") in calls
            assert ("GET", "/open-apis/im/v1/messages/mget", "user") in calls
            assert ("POST", "/open-apis/im/v1/chats/oc_group/top_notice/put_top_notice", "bot") in calls
            assert not any(path == "/open-apis/im/v1/images" or
                           (path == "/open-apis/im/v1/chats/oc_group" and method != "GET")
                           for method, path, _ in calls)
        groups = root / "groups.json"
        settings = {"owner_open_id": "ou_newowner", "cli": "./fixture-lark", "profile": "fixture-groups"}
        groups.write_text(json.dumps({**settings, "app_id": "cli_mismatch"}))
        with start(groups):
            wait_for(group, lambda g: g["last_error"] == "bot_identity_unavailable")
        # A new app takes over the same binding and pin without replaying the
        # public messages, even when the navigation text itself is unchanged.
        groups.write_text(json.dumps({**settings, "app_id": "cli_newgroup"}))
        def queue_before_restart(message_id, author_id, name, text, parent):
            # History ends at the current whole second. Let the new message's
            # second close while the server is stopped so its first poll sees it.
            created = time.time_ns() // 1_000_000
            with sqlite3.connect(provider) as db:
                db.execute("INSERT INTO messages VALUES(?,?,'user',?,?,?,?,'oc_group')",
                           (message_id, created, author_id, name, text, parent))
            wait_for(lambda: int(time.time()), lambda now: now > created // 1000)

        queue_before_restart("om_newowner", "ou_newowner", "Owner", "New profile reply", "om_owner")
        with start(groups):
            wait_for(group, lambda g: g["last_error"] is None and g["navigation_pinned"])
            rows = wait_for(timeline, lambda r: any(m["text"] == "New profile reply" for m in r))
            reply = next(m for m in rows if m["text"] == "New profile reply")
            assert reply["author"] == "飞书 · 你" and reply["reply_to"] == owner["id"]
            assert group()["binding_id"] == receipt["binding_id"]
            assert sql(provider, "SELECT count(*) FROM messages WHERE author='cli_newgroup' AND text LIKE '%/issues/1%'") == [(1,)]
            assert sql(provider, "SELECT count(*) FROM messages WHERE text=?", notice) == [(1,)]
        queue_before_restart("om_after_restart", "ou_colleague", "Ada", "After restart", None)
        with start(groups):
            rows = wait_for(timeline, lambda r: any(m["text"] == "After restart" for m in r))
            wait_for(group, lambda g: g["navigation_pinned"] and g["last_error"] is None)
            assert sql(provider, "SELECT count(*) FROM messages WHERE author='cli_newgroup' AND text LIKE '%/issues/1%'") == [(1,)]
            assert not any(m["author"].startswith("飞书") and "/issues/1" in m["text"] for m in rows)
            assert group("stop", "stop-once")["state"] == "stopped"
        with sqlite3.connect(provider) as db:
            db.execute("INSERT INTO messages VALUES('om_after',?,'user','ou_colleague','Ada','After stop',NULL,'oc_group')",
                       (int(time.time() * 1000),))
        reads = sql(provider, "SELECT count(*) FROM calls WHERE path='/open-apis/im/v1/messages'")
        with start(groups):
            assert group()["state"] == "stopped"
            assert sql(provider, "SELECT count(*) FROM calls WHERE path='/open-apis/im/v1/messages'") == reads
            assert not any(m["text"] == "After stop" for m in timeline())
            (root / "lose-create-receipt").touch()
            created = group("create", "create-once")
            assert created["state"] == "pending" and created["chat_id"] is None
        with start(groups):
            wait_for(group, lambda g: g["last_error"] == "group_setup_failed", timeout=45)
            assert sql(provider, "SELECT owner,type,avatar FROM creations") == [("ou_newowner", "private", "img_avatar_1")]
        with start(groups):
            created = wait_for(group, lambda g: g["state"] == "active" and g["navigation_pinned"], timeout=45)
            assert created["chat_id"] == "oc_group2"
            # Identify the navigation by the persisted pin, independently of
            # replies from in-flight Owner work now that sends are event-driven.
            [(nav_receipt,)] = sql(root / "server.sqlite", "SELECT nav_id FROM issue_group_bindings WHERE id=?",
                                  created["binding_id"])
            [(new_nav,)] = sql(provider, "SELECT text FROM messages WHERE chat='oc_group2' AND id=?", nav_receipt)
            assert new_nav.splitlines()[-2:] == [first_pull, pull]
            for operation in ("create-once", "confirm-existing"):
                assert group("create", operation)["binding_id"] == created["binding_id"]
            assert sql(provider, "SELECT owner,type FROM creations") == [("ou_newowner", "private")]
            assert sql(provider, "SELECT path,count(*) FROM calls WHERE path IN ('/open-apis/im/v1/chats','/open-apis/im/v1/images') GROUP BY path ORDER BY path") == [
                ("/open-apis/im/v1/chats", 2), ("/open-apis/im/v1/images", 2)]
            assert group("stop", "stop-created")["state"] == "stopped"
            (root / "upload-unavailable").touch()
            assert group("create", "create-with-default")["state"] == "pending"
        with start(groups):
            fallback = wait_for(group, lambda g: g["state"] == "active" and g["navigation_pinned"], timeout=45)
            assert fallback["chat_id"] == "oc_group2"
            assert sql(provider, "SELECT avatar FROM creations ORDER BY rowid") == [("img_avatar_1",)]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("server", "cli", "runner"):
        parser.add_argument(name, type=lambda path: Path(path).resolve())
    with tempfile.TemporaryDirectory(prefix="tend-issue-group-") as directory:
        with fixture_process_lifetime() as pass_fds:
            run(parser.parse_args(), Path(directory), pass_fds)
    print("PASS Issue Feishu group: private bot-created group with avatar, lost creation receipt and reuse after stop, bound CLI, user history and main-timeline quote replies, batched Owner turn, initial PR navigation, one new MR notice and updated pin after lost send receipt, restart replay and stop")
