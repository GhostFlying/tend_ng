"""Exercise the original issue and main Chat receipt paths for GitHub facts."""

import argparse
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
from urllib.request import Request, urlopen

from chat import server, wait_for
from issue_chat import TESTS, free_port, prepare

PULL = "https://github.com/example/guide/pull/"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for field in ("server", "cli", "runner"):
        parser.add_argument(field, type=lambda value: Path(value).resolve())
    parser.add_argument("--early-flush", action="store_true")
    args = parser.parse_args()
    server_bin, cli_bin = args.server, args.cli
    with tempfile.TemporaryDirectory(prefix="tend-external-routing-") as directory:
        root = Path(directory)
        addr = free_port()
        prepare(root, free_port())
        (root / "wait-mode").write_text("pending")
        env = {**os.environ, "CODEX_HOME": str(root / "fixture-codex"), "TEND_TOKEN": "external-routing", "TEND_URL": f"http://{addr}"}
        server_env = {**env, "GH_TOKEN": "fixture-read-token", "TEND_GITHUB_FIXTURE_DIR": str(root)}

        def cli(*words):
            return json.loads(subprocess.check_output([cli_bin, *words], env=env, timeout=6))

        def sql(statement, *values, database="server"):
            with sqlite3.connect(root / f"{database}.sqlite") as db:
                return db.execute(statement, values).fetchall()

        def read(path):
            request = Request(f"http://{addr}/api/v1/{path}",
                              headers={"Authorization": f"Bearer {env['TEND_TOKEN']}"})
            with urlopen(request, timeout=6) as response:
                return json.load(response)

        def deliveries(issue):
            return [row for row in read(f"issues/{issue}/messages?timeline=deliveries")["delivery_entries"]
                    if row["event"] and row["event"]["kind"] == "external_fact"]

        def require(message, number, event, state, op, **fields):
            return cli("pr", "require", message, json.dumps({
                "url": PULL + str(number), "event": event, "state": state, **fields
            }), op)

        with server(server_bin, root, server_env, listen=addr, github_cli=TESTS / "fixtures/github_cli.py"):
            # Register an eligible Owner without running it so this test can
            # inspect queued receipts before a Runner consumes them.
            subprocess.run([args.runner, "--config", root / "runner.json", "--db", root / "runner.sqlite",
                            "--once", "--app-server", "/bin/false"], env=env, check=True, timeout=10)
            original = cli("chat", "send", "main", "Dispatch from Chat.")["message_id"]
            [issue] = wait_for(lambda: cli("issue", "list", "main")["issues"], bool)
            cli("pr", "link", issue["id"], PULL + "73")
            wait_for(lambda: cli("pr", "list", issue["id"])[0].get("facts"), bool)
            assert sql("SELECT COUNT(*) FROM external_batches") == [(0,)]
            assert sql("SELECT COUNT(*) FROM external_route_batches") == [(0,)]
            for event, state, operation in [("pull", "open", "owned-open"), ("ci", "success", "owned-ci")]:
                assert require(original, 73, event, state, operation) == {"watch_id": operation}
            assert require(original, 73, "pull", "open", "owned-open") == {"watch_id": "owned-open"}
            [[task, due]] = sql("SELECT task_id, due_at FROM external_batches")
            assert task == cli("issue", "read", issue["id"])["task_id"] and due > 0
            assert sql("SELECT COUNT(*) FROM external_deliveries") == [(2,)]
            assert deliveries(issue["id"]) == [], "A watch match is not yet a Task input"
            if args.early_flush:
                original_message = cli("issue", "message", issue["id"], "Please continue.")["message_id"]
            else:
                [[due]] = sql("UPDATE external_batches SET due_at = unixepoch()-1 RETURNING due_at")
            rows = wait_for(lambda: sql("SELECT task_id,payload FROM issue_inputs WHERE payload->>'kind'='external_fact'"),
                            lambda rows: len(rows) == 2)
            for target, raw in rows:
                receipt = json.loads(raw)
                assert target == task and receipt["child_issue_id"] == issue["id"]
                assert receipt["mode"] == "required"
            assert sql("SELECT COUNT(*) FROM external_route_batches") == [(0,)]

            projected = deliveries(issue["id"])
            assert {row["event"]["fact"]["fact"]["event"] for row in projected} == {"pull", "ci"}
            assert all(row["receipts"]["receipts"][0]["mode"] == "required" for row in projected)
            proofs = [row["receipts"]["receipts"][0] for row in projected]
            assert all(proof["state"] == "queued" and proof["batch"] and proof["due_ms"] == due * 1000 for proof in proofs)
            expected = {p["id"] for p in proofs}
            for proof in proofs:
                members = read(f"issues/{issue['id']}/deliveries/batch/{proof['id']}")["receipts"]
                assert {m["id"] for m in members} == expected
            if args.early_flush:
                kind = "issue_message"
                [[trigger]] = sql("SELECT id FROM issue_inputs WHERE payload->>'kind'=?", kind)
                expected.add(trigger)
                for seed in expected:
                    members = read(f"issues/{issue['id']}/deliveries/flush/{seed}")["receipts"]
                    assert {m["id"] for m in members} == expected
                    assert any(m["message_id"] == original_message for m in members)
            else:
                assert not any(proof["flush"] for proof in proofs)

            topic = cli("chat", "send", "main", "Subscribe to demo CI.")["message_id"]
            wait_for(lambda: sql("SELECT id FROM external_routes WHERE mode = 'optional'"), bool)
            require(topic, 82, "pull", "open", "unassigned-open")
            wait_for(lambda: sql("SELECT COUNT(*) FROM external_route_deliveries"), lambda rows: rows == [(2,)])
            [[batch, due]] = sql("SELECT id,due_at FROM external_route_batches WHERE released_at IS NULL")
            assert due > 0 and sql("SELECT COUNT(*) FROM router_inputs WHERE external_batch IS NOT NULL") == [(0,)]
            sql("UPDATE pulls SET due_at = 0 WHERE number = 82")
            wait_for(lambda: sql("SELECT due_at > unixepoch() FROM pulls WHERE number = 82"),
                     lambda rows: rows == [(1,)])
            assert sql("SELECT COUNT(*) FROM external_route_deliveries") == [(2,)]
            assert sql("SELECT id,due_at FROM external_route_batches") == [(batch, due)]

            sql("UPDATE external_route_batches SET due_at = 0 WHERE id = ?", batch)
            wait_for(lambda: sql("SELECT outcome FROM router_inputs WHERE external_batch = ?", batch),
                     lambda rows: rows == [("completed",)])
            [[text]] = sql("SELECT input FROM start_requests WHERE input LIKE 'Tend external facts collected%'", database="app")
            entries = json.loads(text.split("\n", 1)[1])
            assert {entry["mode"] for entry in entries} == {"required", "optional"}
            assert {entry["original_message_id"] for entry in entries} == {topic}
            messages = cli("chat", "read", "main")["messages"]
            assert sum(message["id"] == topic for message in messages) == 1
            assert all(message["text"] != "TEND_NO_UPDATE" for message in messages)

            require(topic, 82, "ci", "success", "follow-head", check="build-linux")
            require(topic, 82, "ci", "success", "pinned-head", head_sha="b" * 40,
                    check="build-linux", run_id="13")
            (root / "wait-mode").write_text("advanced")
            sql("UPDATE pulls SET due_at = 0 WHERE number = 82")
            wait_for(lambda: sql("SELECT json_extract(facts, '$.head_sha') FROM pulls WHERE number = 82"),
                     lambda rows: rows == [("c" * 40,)])
            routed = sql("SELECT d.route_id, f.fact FROM external_route_deliveries d "
                         "JOIN external_facts f ON f.id = d.fact_id WHERE d.batch_id != ?", batch)
            facts = {name: json.loads(value) for name, value in routed}
            [optional] = [entry["watch_id"] for entry in entries if entry["mode"] == "optional"]
            assert facts.keys() == {"pinned-head", optional, "unassigned-open"}, facts
            assert facts["pinned-head"]["head_sha"] == "b" * 40
            assert facts["pinned-head"]["run_id"] == "13"
            assert len(deliveries(issue["id"])) == 2, "Router-only facts are not Issue deliveries"

    print("PASS observed PR state, required Issue and Router routes, native subscriptions, and one batch per recipient")


if __name__ == "__main__":
    main()
