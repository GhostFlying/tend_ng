"""Exercise CQ discovery, admission and thread deliveries with isolated providers."""
import argparse
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import time
from urllib.request import Request, urlopen

from chat import server, wait_for
from fixture_sql import sql
from issue_chat import free_port, prepare
from issue_feishu_groups import fixture_process_lifetime, running_runner, setup_provider


def run(args, root, pass_fds):
    address = free_port()
    prepare(root, free_port())
    env, provider, _ = setup_provider(root, address)
    ledger = root / "server.sqlite"
    cq = root / "fixture-cq"
    cq.write_text(f"#!{sys.executable}\n" + """import json, os, sys
from pathlib import Path
assert not os.environ.get("TEND_TOKEN")
args = sys.argv[1:]
assert args[:5] == ["cq", "change", "show", "--repo", "lynx/template-assembler"]
assert args[5:] == ["--change", "17"]
print("External ID: 17\\nWeb URL: https://code.byted.org/lynx/template-assembler/merge_requests/17")
print("Submitted To Upstream: false")
groups = json.loads(Path(__file__).with_name("review-groups.json").read_text())
if groups:
    print("Review Groups:", ", ".join(groups))
print("Updated Time: 2026-01-01")
""")
    cq.chmod(0o700)
    config = root / "groups.json"
    config.write_text(json.dumps({"owner_open_id": "ou_newowner", "profile": "fixture-groups",
                                  "app_id": "cli_newgroup", "cli": "./fixture-lark", "cq_cli": str(cq)}))
    groups = root / "review-groups.json"
    groups.write_text("[]")
    members = {"oc_review_a": "outside", "oc_review_b": "outside", "oc_denied": "denied",
               "oc_approval": "approval"}
    (root / "review-members.json").write_text(json.dumps(members))
    (root / "group-counts.json").write_text('{"user_count":"3"}')

    def start():
        return server(args.server, root, env, listen=address, web_origin="https://tend.example",
                      feishu_groups_config=config, github_cli="/bin/false", codebase_cli="/bin/false",
                      pass_fds=pass_fds)

    def cli(*words):
        result = subprocess.run([args.cli, *words], env=env, capture_output=True, text=True, timeout=10)
        assert result.returncode == 0, result.stderr
        return json.loads(result.stdout)

    def status():
        return cli("issue", "feishu-group", "#1")["review_groups"]

    def due():
        with sqlite3.connect(ledger) as db:
            db.execute("UPDATE review_group_watches SET due_at=0")

    def active():
        return wait_for(status, lambda rows: len([r for r in rows if r["state"] == "active"]) == 2
                        and all(r["state"] == "active" or r["last_error"] for r in rows), timeout=48)

    with running_runner(args.runner, root, env, pass_fds=pass_fds):
        with start():
            wait_for(lambda: cli("runner", "list"), bool)
            cli("chat", "send", "main", "Deliver the formal report fixture to the bound Feishu group.")
            wait_for(lambda: (root / "owner-ready").exists(), bool)
            cli("issue", "feishu-group", "#1", "bind", "oc_group", "work-group")
            cli("pr", "link", "#1", "https://code.byted.org/lynx/template-assembler/merge_requests/17",
                "review-link")
            wait_for(lambda: sql(ledger, "SELECT due_at>unixepoch(),error FROM review_group_watches"),
                     lambda rows: rows == [(1, None)], timeout=20)
            assert len(status()) == 1 and status()[0]["chat_id"] is None
        groups.write_text(json.dumps([*members, "oc_review_a"]))
        due()
        with start():
            rows = active()
            assert len(rows) == 4
            assert "232006" in next(r for r in rows if r["chat_id"] == "oc_denied")["last_error"]
            assert "approval" in next(r for r in rows if r["chat_id"] == "oc_approval")["last_error"]
        due()
        stamp = time.time_ns() // 1_000_000
        with sqlite3.connect(provider) as db:
            db.execute("INSERT INTO messages VALUES(?,?,'app','cli_cq','CQ','Commit Queue',NULL,'oc_review_a')",
                       ("om_old_cq", stamp))
            db.execute("INSERT INTO message_meta VALUES('om_old_cq',?)", (json.dumps({"msg_type":"interactive"}),))
            db.execute("INSERT INTO messages VALUES('om_peer',?,'user','ou_reviewer','Ada','Review',NULL,'oc_review_a')",
                       (stamp,))
            db.execute("INSERT INTO message_meta VALUES('om_peer',?)", (json.dumps({
                "mentions":[{"id":"cli_newgroup","id_type":"app_id"}]}),))
        options = json.loads(config.read_text())
        config.write_text(json.dumps({**options, "intake": {"mode":"webhook", "bot_open_id":"ou_tend",
                                                            "verification_token":"fixture-token"}}))
        time.sleep(1.1)
        with start():
            wait_for(lambda: sql(ledger, "SELECT cursor FROM issue_group_bindings WHERE chat_id='oc_review_a'"),
                     lambda rows: rows and rows[0][0] > stamp // 1000, timeout=48)
            assert not sql(ledger, "SELECT 1 FROM issue_group_inbox")
            assert not sql(ledger, "SELECT 1 FROM review_group_intake WHERE provider_id IS NOT NULL")
            # The callback omits its parent. The actual provider original is a
            # quote, even when multiple quoted IDs cannot select a single parent.
            quoted = time.time_ns() // 1_000_000
            mentions = [{"id":{"open_id":"ou_tend"},"key":"@_user_1","name":"Tend"}]
            with sqlite3.connect(provider) as db:
                db.execute("INSERT INTO messages VALUES('om_quote',?,'user','ou_newowner','Owner','Quote',NULL,'oc_review_a')",
                           (quoted,))
                db.execute("INSERT INTO message_meta VALUES('om_quote',?)", (json.dumps({
                    "quoted_message_ids":["om_old_cq","om_peer"],"mentions":mentions}),))
            message = {"chat_type":"group","chat_id":"oc_review_a","message_type":"text",
                       "message_id":"om_quote","create_time":str(quoted),
                       "content":json.dumps({"text":"@_user_1 Quote"}),"mentions":mentions}
            event = {"schema":"2.0","header":{"event_type":"im.message.receive_v1","app_id":"cli_newgroup",
                     "token":"fixture-token"},"event":{"message":message,"sender":{
                         "sender_type":"user","sender_id":{"open_id":"ou_newowner"}}}}
            request = Request(f"http://{address}/api/v1/feishu/group-events", data=json.dumps(event).encode(),
                              headers={"Content-Type":"application/json"})
            with urlopen(request,timeout=8) as response:
                assert json.load(response) == {}
            assert not sql(ledger, "SELECT 1 FROM review_group_intake WHERE provider_id IS NOT NULL")
            activation_b = time.time_ns() // 1_000_000
            with sqlite3.connect(provider) as db:
                db.execute("INSERT INTO messages VALUES('om_start_b',?,'user','ou_newowner','Owner','Start',NULL,'oc_review_b')",
                           (activation_b,))
                db.execute("INSERT INTO message_meta VALUES('om_start_b',?)", (json.dumps({"mentions":mentions}),))
            message.update(chat_id="oc_review_b", message_id="om_start_b", create_time=str(activation_b),
                           content=json.dumps({"text":"@_user_1 Start"}))
            request.data = json.dumps(event).encode()
            with urlopen(request,timeout=8) as response:
                assert json.load(response) == {}
            assert sql(ledger, "SELECT provider_id,sent_ms FROM review_group_intake WHERE chat='oc_review_b'") == [
                ("om_start_b", activation_b)]
        config.write_text(json.dumps({**options, "intake":{"mode":"poll"}}))
        activation = time.time_ns() // 1_000_000
        with sqlite3.connect(provider) as db:
            db.execute("INSERT INTO messages VALUES('om_start_a',?,'user','ou_newowner','Owner','Start',NULL,'oc_review_a')",
                       (activation,))
            db.execute("INSERT INTO message_meta VALUES('om_start_a',?)", (json.dumps({
                "mentions":[{"id":"cli_newgroup","id_type":"app_id"}]}),))
        time.sleep(1.1)
        with start():
            wait_for(lambda: sql(ledger, "SELECT count(*) FROM review_group_intake WHERE source='group_history' AND sent_ms=?", activation),
                     lambda rows: rows == [(1,)], timeout=48)
        stamp = time.time_ns() // 1_000_000
        with sqlite3.connect(provider) as db:
            db.executemany("INSERT INTO messages VALUES(?,?,'user','ou_reviewer','Ada',?,NULL,?)", [
                ("om_a", stamp, "review A", "oc_review_a"), ("om_b", stamp+1, "review B", "oc_review_b"),
                ("om_late", activation-1, "Delayed pre-activation original", "oc_review_a")])
            # A was posted on the main timeline. A review delivery must still
            # create a topic; B already belongs to a topic.
            db.execute("INSERT INTO message_meta VALUES(?,?)",
                       ("om_b", json.dumps({"thread_id":"omt_b", "mentions":[{"id":"cli_newgroup","id_type":"app_id"}]})))
        time.sleep(1.1)
        with start():
            wait_for(lambda: sql(ledger, "SELECT count(*) FROM issue_group_outbox WHERE reply_id IS NOT NULL"),
                     lambda rows: rows == [(3,)], timeout=48)
            rows = sql(ledger, """SELECT b.chat_id,o.reply_id,o.kind FROM issue_group_outbox o
                JOIN issue_group_bindings b ON b.id=o.binding WHERE o.reply_id IS NOT NULL ORDER BY o.kind""")
            assert rows == [("oc_review_b","om_b","attention"),("oc_review_b","om_b","message_post"),
                            ("oc_review_a","om_a","report_parts")], rows
        with start():
            wait_for(lambda: sql(provider, "SELECT count(*) FROM messages WHERE parent IN ('om_a','om_b')"),
                     lambda rows: rows == [(3,)], timeout=47)
        with start():
            wait_for(lambda: sql(ledger, "SELECT count(*) FROM issue_group_outbox WHERE reply_id IS NOT NULL AND provider_id IS NOT NULL"),
                     lambda rows: rows == [(3,)], timeout=47)
            assert len(status()) == 4
            assert sql(provider,"SELECT count(*) FROM creations") == [(0,)]
            assert sql(provider, "SELECT count(*) FROM messages WHERE chat='oc_group' AND text LIKE '%review %'") == [(0,)]
            assert sql(provider, "SELECT count(*),count(DISTINCT key) FROM attempts WHERE text LIKE '%review report A%'") == [(2,1)]
            assert sql(ledger, "SELECT provider_id FROM issue_group_inbox ORDER BY provider_id") == [
                ("om_a",), ("om_b",), ("om_start_a",), ("om_start_b",)]
            assert sql(provider, "SELECT chat,parent,count(*) FROM messages WHERE author_type='app' AND author!='cli_cq' AND chat!='oc_group' GROUP BY chat,parent ORDER BY chat") == [
                ("oc_review_a","om_a",1),("oc_review_b","om_b",2)]
            assert sql(provider, """SELECT m.parent,r.in_thread,json_extract(f.fields,'$.thread_id') FROM messages m
                JOIN reply_requests r ON r.id=m.id JOIN message_meta f ON f.id=m.id ORDER BY m.parent""") == [
                ("om_a",1,"omt_om_a"),("om_b",1,"omt_b"),("om_b",1,"omt_b")]
            inputs = [i for line in (root / "review-inputs.jsonl").read_text().splitlines() for i in json.loads(line)]
            inputs = [i for i in inputs if i.get("message", {}).get("text") in ("review A", "review B")]
            assert [i["message"]["owner_source"]["conversation_id"] for i in inputs] == ["oc_review_a","oc_review_b"]
            assert all(i["message"]["owner_source"]["origin"] == "feishu_participant" for i in inputs)
        saved = json.loads((root / "review-members.json").read_text())
        assert saved == {**members, "oc_review_a": "joined", "oc_review_b": "joined"}
        (root / "review-members.json").write_text(json.dumps({**saved, "oc_denied": "outside"}))
        with start():
            rows = wait_for(status, lambda rows: any(r["chat_id"] == "oc_denied" and r["state"] == "active"
                                                      and not r["last_error"] for r in rows), timeout=48)
            assert len(rows) == 4
            assert json.loads((root / "review-members.json").read_text())["oc_denied"] == "joined"
            assert sql(provider, "SELECT count(*) FROM calls WHERE method='POST' "
                       "AND path='/open-apis/im/v1/chats/oc_review_a/members'") == [(1,)]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("server","cli","runner"):
        parser.add_argument(name,type=lambda path: Path(path).resolve())
    with tempfile.TemporaryDirectory(prefix="tend-review-groups-") as directory, fixture_process_lifetime() as fds:
        run(parser.parse_args(), Path(directory), fds)
    print("PASS CQ empty, later and repeated multi-group discovery, scoped invitations, owner activation, restart and late history, real Runner tools, original reply threads, report retry and no cross-group broadcast")
