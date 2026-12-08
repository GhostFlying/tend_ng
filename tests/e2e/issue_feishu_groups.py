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
            wait_for(group, lambda binding: binding["state"] == "active")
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


def poll_fixture(args, root):
    address = free_port()
    prepare(root, free_port())
    env, provider, config = setup_provider(root, address)
    config.write_text(json.dumps({
        **json.loads(config.read_text()), "app_id": "cli_group", "cq_cli": "/bin/false",
        "intake": {"mode": "poll"},
    }))
    (root / "review-members.json").write_text(json.dumps({"oc_group4": "joined"}))
    def cli(*words):
        return json.loads(subprocess.check_output([args.cli, *words], env=env, text=True, timeout=10))

    def start(pass_fds):
        return server(args.server, root, env, listen=address, web_origin="https://tend.example",
                      feishu_groups_config=config, github_cli="/bin/false", codebase_cli="/bin/false",
                      pass_fds=pass_fds)

    return env, provider, root / "server.sqlite", start, cli


def trace_polling(root, provider):
    sql(provider, "CREATE TABLE poll_observations(kind,value,stamp)")
    (root / "observe-polling").touch()
    return lambda: sql(provider, "SELECT kind,value,stamp FROM poll_observations ORDER BY rowid")


def searches(rows):
    return [value for kind, value, _ in rows if kind == "search"]


def publish_poll_messages(provider, chat, *messages):
    stamp = int(time.time() * 1000)
    with sqlite3.connect(provider) as db:
        for offset, (mid, text, parent) in enumerate(messages):
            db.execute("INSERT INTO messages VALUES(?,?,'user','ou_peer','Ada',?,?,?)",
                       (mid, stamp + offset, text, parent, chat))
            if parent:
                db.execute("INSERT INTO message_meta VALUES(?,?)",
                           (mid, json.dumps({"root_id": parent, "thread_id": "omt_fixture"})))


def tiered_polling(args, root):
    _, provider, ledger, start, cli = poll_fixture(args, root)
    states = ("closed", "cancelled", "closed", "open")
    chats = ("oc_group", "oc_group2", "oc_group3", "oc_group4")
    hot = chats[-1]

    def imported(*ids):
        return sql(ledger, f"""SELECT provider_id,parent_id,root_id,thread_id FROM issue_group_inbox
            WHERE provider_id IN ({','.join('?' for _ in ids)}) ORDER BY provider_id""", *ids)

    with fixture_process_lifetime() as pass_fds, start(pass_fds):
        issues = []
        for chat in chats:
            issue = cli("issue", "create", f"Polling fixture for {chat}", "--backlog")["issue_id"]
            cli("issue", "feishu-group", issue, "bind", chat)
            wait_for(lambda: cli("issue", "feishu-group", issue), lambda g: g["state"] == "active")
            issues.append(issue)
        cli("issue", "cancel", issues[1], "Historical cancelled group")
        # These two already-settled Issues model accumulated history at restart.
        with sqlite3.connect(ledger) as db:
            db.executemany("UPDATE issues SET state=? WHERE id=?", zip(states, issues))

    observations = trace_polling(root, provider)
    # Make every history cursor due on startup, including the just-bound room.
    time.sleep(1.1)
    with fixture_process_lifetime() as pass_fds, start(pass_fds):
        initial = wait_for(observations, lambda rows: len(searches(rows)) >= 5)
        assert searches(initial)[:5] == [hot, *chats[:2], hot, chats[2]], initial
        first_search = next(i for i, (kind, _, _) in enumerate(initial) if kind == "search")
        last_search = max(i for i, (kind, _, _) in enumerate(initial) if kind == "search")
        assert sum(kind == "whoami" for kind, _, _ in initial[:first_search]) == 1, initial
        assert sum(kind == "whoami" for kind, _, _ in initial[first_search:last_search]) == 1, initial

        publish_poll_messages(provider, hot, ("om_poll_root", "Root", None),
                              ("om_poll_thread", "Thread", "om_poll_root"))
        rows = wait_for(lambda: imported("om_poll_root", "om_poll_thread"), lambda r: len(r) == 2, timeout=9)
        assert rows == [
            ("om_poll_root", None, None, None),
            ("om_poll_thread", "om_poll_root", "om_poll_root", "omt_fixture"),
        ], rows
        # A further full search of the overlap must not repeat the first
        # thread-only mget. The named root must not need mget at all.
        hot_searches = searches(observations()).count(hot)
        observed = wait_for(observations, lambda rows: searches(rows).count(hot) >= hot_searches + 2, timeout=14)
        assert [mid for kind, mid, _ in observed if kind == "mget"] == ["om_poll_thread"], observed
        assert [chat for kind, chat, _ in observed if kind == "history" and chat != hot] == list(chats[:3]), observed
        hot_stamps = [stamp for kind, chat, stamp in observed if kind == "search" and chat == hot]
        assert all(4 <= b - a <= 9 for a, b in zip(hot_stamps, hot_stamps[1:])), hot_stamps

        publish_poll_messages(provider, chats[0], ("om_poll_reopened", "Reopened", None))
        assert not imported("om_poll_reopened")
        cli("issue", "reopen", issues[0], "Resume fast history reconciliation")
        wait_for(lambda: imported("om_poll_reopened"), bool, timeout=9)
        assert [chat for kind, chat, _ in observations()
                if kind == "history" and chat not in (hot, chats[0])] == list(chats[1:3])


def shared_room_polling(args, root):
    _, provider, ledger, start, cli = poll_fixture(args, root)
    mr = "https://code.byted.org/lynx/template-assembler/merge_requests/313"
    with fixture_process_lifetime() as pass_fds, start(pass_fds):
        work = cli("issue", "create", "Dedicated polling room", "--backlog", "--feishu-group")["issue_id"]
        group = wait_for(lambda: cli("issue", "feishu-group", work),
                         lambda g: g["state"] == "active" and g["navigation_pinned"])
        review = cli("issue", "create", "Shared-room review", "--backlog")["issue_id"]
        cli("pr", "link", review, mr, "alias-mr")
    chat = group["chat_id"]
    # Seed the established join and activation at the discovery ledger boundary.
    # Append it after the dedicated binding, which has the first history read.
    sql(ledger, """INSERT INTO issue_group_bindings(id,issue_id,chat_id,state,review_url,activated_at_ms)
        VALUES('alias',?,?,'active',?,unixepoch()*1000)""", review, chat, mr)
    assert sql(ledger, "SELECT id FROM issue_group_bindings WHERE chat_id=? ORDER BY rowid", chat) == [
        (group["binding_id"],), ("alias",),
    ]
    observations = trace_polling(root, provider)
    publish_poll_messages(provider, chat, ("om_mr_thread", "Review note !313", "om_missing_parent"))
    time.sleep(1.1)
    with fixture_process_lifetime() as pass_fds, start(pass_fds):
        wait_for(lambda: sql(ledger, """SELECT binding,parent_id,thread_id FROM issue_group_inbox
            WHERE provider_id='om_mr_thread'"""),
            lambda rows: rows == [("alias", "om_missing_parent", "omt_fixture")], timeout=9)
        rows = wait_for(observations, lambda rows: searches(rows).count(chat) >= 5, timeout=15)
        assert [mid for kind, mid, _ in rows if kind == "mget" and mid == "om_mr_thread"] == [
            "om_mr_thread", "om_mr_thread",
        ], rows
        assert not sql(ledger, "SELECT 1 FROM issue_review_unresolved WHERE provider_id='om_mr_thread'")


def cold_retry_and_run_reopen(args, root):
    env, provider, ledger, start, cli = poll_fixture(args, root)
    (root / "telegram-issue-mode").touch()  # Reuse the Owner fixture's real close tool.
    chat = "oc_group"
    with running_runner(args.runner, root, env):
        with fixture_process_lifetime() as pass_fds, start(pass_fds):
            wait_for(lambda: cli("runner", "list"), bool)
            issue = cli("issue", "create", "TG ordered silent", "--backlog")["issue_id"]
            cli("issue", "feishu-group", issue, "bind", chat)
            binding = wait_for(lambda: cli("issue", "feishu-group", issue), lambda g: g["state"] == "active")
            cli("issue", "start", issue)
            (root / f"{issue}-request-TG ordered silent").touch()
            (root / f"{issue}-stop-TG ordered silent").touch()
            wait_for(lambda: cli("issue", "read", issue)["issue_state"], lambda state: state == "closed")

        # Only a Cold binding exists at startup. Restore identity after the
        # failed attempt and demand a read well before its normal cooldown.
        observations = trace_polling(root, provider)
        expired = root / "source-user-expired"
        expired.touch()
        publish_poll_messages(provider, chat, ("om_cold_retry", "Cold history", None))
        time.sleep(1.1)
        with fixture_process_lifetime() as pass_fds, start(pass_fds):
            wait_for(lambda: sql(ledger, "SELECT last_error FROM issue_group_bindings WHERE id=?",
                                 binding["binding_id"]),
                     lambda rows: rows == [("owner_identity_unavailable",)])
            assert not searches(observations())
            expired.unlink()
            wait_for(lambda: sql(ledger, "SELECT 1 FROM issue_group_inbox WHERE provider_id='om_cold_retry'"),
                     bool, timeout=9)
            wait_for(lambda: sql(ledger, "SELECT last_error FROM issue_group_bindings WHERE id=?",
                                 binding["binding_id"]), lambda rows: rows == [(None,)])
            assert sql(ledger, "SELECT state FROM issues WHERE id=?", issue) == [("closed",)]
            reads = searches(observations()).count(chat)

            publish_poll_messages(provider, chat, ("om_run_reopen", "History after reopen", None))
            time.sleep(1.1)
            assert searches(observations()).count(chat) == reads
            # Only a committed Run-start receipt should promote this binding.
            cli("issue", "message", issue, "Resume after completion")
            wait_for(lambda: sql(ledger, "SELECT run_id FROM issue_run_reopens"), bool, timeout=10)
            wait_for(lambda: sql(ledger, "SELECT 1 FROM issue_group_inbox WHERE provider_id='om_run_reopen'"),
                     bool, timeout=8)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("server", "cli", "runner"):
        parser.add_argument(name, type=lambda path: Path(path).resolve())
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="tend-issue-group-") as directory:
        with fixture_process_lifetime() as pass_fds:
            run(args, Path(directory), pass_fds)
    print("PASS manual collaborative intake, plain native replies, internal isolation, and dedicated creation recovery")
    with tempfile.TemporaryDirectory(prefix="tend-tiered-feishu-polling-") as directory:
        tiered_polling(args, Path(directory))
    print("PASS tiered history polling, per-sweep identity, overlap deduplication, and immediate reopen")
    with tempfile.TemporaryDirectory(prefix="tend-shared-room-polling-") as directory:
        shared_room_polling(args, Path(directory))
    print("PASS thread-only MR reply reaches its review alias after the dedicated binding polls")
    with tempfile.TemporaryDirectory(prefix="tend-cold-retry-polling-") as directory:
        cold_retry_and_run_reopen(args, Path(directory))
    print("PASS Cold startup identity retry and automatic Run-start reopen wake")
