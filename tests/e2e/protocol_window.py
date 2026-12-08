"""Check the real v2 sync path and the upgrade window for simulated generations."""

import argparse
from contextlib import closing
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile

from chat import server


def exercise(args, root, address, env):
    host_id = "fixture-host"
    second_host_id = "second-fixture-host"
    v1, v2, v3 = "runner-v1", "simulated-v2", "simulated-v3"

    def cli(*words):
        return json.loads(subprocess.check_output([args.cli, *words], env=env, timeout=10))

    def register(runner_id, host):
        config = root / f"{runner_id}.json"
        config.write_text(json.dumps({
            "runner_id": runner_id, "host_id": host, "slot_limit": 1,
            "repos": [], "agents": [], "workspace_root": "workspaces",
        }))
        subprocess.run(
            [args.runner, "--config", config, "--db", root / f"{runner_id}.sqlite", "--once"],
            env=env, check=True, timeout=10,
        )

    def runners():
        return {row["profile"]["runner_id"]: row for row in cli("runner", "list")}

    def check_upgrade(target, minimum, blockers):
        result = cli("server", "upgrade-check", str(target))
        assert result == {
            "target_protocol": target,
            "compatible_range": {"min": minimum, "max": target},
            "allowed": not blockers,
            "blockers": blockers,
        }, result

    register(v1, host_id)
    [registration] = runners().values()
    assert registration["profile"]["runner_id"] == v1, registration
    assert registration["profile"]["host_id"] == host_id, registration
    assert registration["protocol"] == 2, registration
    assert registration["profile"]["review_watches"] is True, registration
    check_upgrade(1, 1, [{"host_id": host_id, "runner_id": v1, "protocol": 2}])
    check_upgrade(2, 1, [])
    print("PASS real v2 Runner registration and target 1 and 2 upgrade preflight")

    for protocol, expected in [(1, 200), (2, 200), (0, 426), (3, 426)]:
        payload = {"protocol": protocol, "profile": registration["profile"],
                   "receipts": [], "records": []}
        with closing(HTTPConnection(address, timeout=5)) as connection:
            connection.request("POST", f"/api/v1/runners/{v1}/sync", json.dumps(payload), {
                "Authorization": f"Bearer {env['TEND_TOKEN']}",
                "Content-Type": "application/json",
            })
            response = connection.getresponse()
            body = json.load(response)
            assert response.status == expected, (protocol, response.status, body)
            if expected == 426:
                assert body["error"] == "unsupported Runner protocol", body
            else:
                # Old-style requests omit both commentary and its capability.
                assert body.get("run_commentary") is True and "confirmed_commentary" not in body
    print("PASS current Server sync accepts protocols 1 and 2 and rejects 0 and 3")

    # Simulate an older Runner with a claimed Run and an unacknowledged
    # quoted or unquoted reply. Both replay in one verified room, but an
    # unquoted write with mixed private context must not reach that room.
    with sqlite3.connect(root / "server.sqlite") as ledger:
        ledger.executescript("""
            INSERT INTO chat_messages(id,chat_id,text) VALUES('legacy-request','main','Fixture');
            INSERT INTO issues(id,source_seq,title,objective)
                SELECT 'legacy-issue',seq,'Fixture','Fixture' FROM chat_messages WHERE id='legacy-request';
            INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities)
                VALUES('legacy-task','legacy-issue','implementation','running','[]','[]');
            INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at)
                VALUES('legacy-claim','legacy-task','runner-v1',
                   '{"placement":{"agent":{"id":"Legacy"}}}','accepted',0);
            UPDATE tasks SET current_assignment='legacy-claim' WHERE id='legacy-task';
            INSERT INTO task_runs(id,assignment_id,task_id,observation)
                VALUES('legacy-run','legacy-claim','legacy-task',
                   '{"turn_id":"turn","phase":{"state":"started"},"input_ids":["legacy-question"]}');
            INSERT INTO issue_messages(id,issue_id,kind,author,text)
                VALUES('legacy-question','legacy-issue','user','user','Fixture question?');
            INSERT INTO issue_group_bindings(id,issue_id,chat_id,state,activated_at_ms)
                VALUES('legacy-room','legacy-issue','oc_legacy','active',1);
            INSERT INTO issue_group_inbox(chat,provider_id,binding,local_id,author_id,is_owner)
                VALUES('oc_legacy','om_legacy','legacy-room','legacy-question','ou_owner',1);
            INSERT INTO issue_review_routes(source,local_id)
                VALUES('legacy-question','legacy-question');
            INSERT INTO issue_inputs(id,task_id,run_id,payload)
                VALUES('legacy-question','legacy-task','legacy-run','{"kind":"issue_message","message":{"id":"legacy-question"}}');
        """)
    def post(operation_id, message, **fields):
        return {"kind": "operation", "data": {
            "operation_id": operation_id, "assignment_id": "legacy-claim", "run_id": "legacy-run",
            "action": {"kind": "post_issue_message", "text": message, "independent": True, **fields}}}

    def replay(*records):
        payload = {"protocol": 1, "profile": registration["profile"], "receipts": [],
                   "records": records}
        with closing(HTTPConnection(address, timeout=5)) as connection:
            connection.request("POST", f"/api/v1/runners/{v1}/sync", json.dumps(payload), {
                "Authorization": f"Bearer {env['TEND_TOKEN']}", "Content-Type": "application/json",
            })
            response = connection.getresponse()
            body = json.load(response)
            assert response.status == 200, body
            assert set(body["confirmed_operations"]) == {record["data"]["operation_id"] for record in records}, body

    quoted = post("legacy-post", "An in-flight legacy reply.", reply_to="legacy-question")
    unquoted = post("legacy-unquoted", "An unquoted in-flight legacy reply.")
    for _ in range(2):
        replay(quoted, unquoted)
    with sqlite3.connect(root / "server.sqlite") as ledger:
        ledger.executescript("""
            INSERT INTO issue_messages(id,issue_id,kind,author,text)
                VALUES('legacy-private','legacy-issue','user','user','Private context');
            INSERT INTO issue_inputs(id,task_id,run_id,payload)
                VALUES('legacy-private','legacy-task','legacy-run','{"kind":"issue_message","message":{"id":"legacy-private"}}');
            UPDATE task_runs SET observation=json_insert(observation,'$.input_ids[#]','legacy-private') WHERE id='legacy-run';
        """)
    replay(post("legacy-mixed", "Mixed context stays in the Issue."))
    with sqlite3.connect(root / "server.sqlite") as ledger:
        assert ledger.execute("""SELECT text,reply_to FROM issue_messages WHERE id IN
             ('legacy-post','legacy-unquoted','legacy-mixed') ORDER BY id""").fetchall() == [
            ("Mixed context stays in the Issue.", None),
            ("An in-flight legacy reply.", "legacy-question"),
            ("An unquoted in-flight legacy reply.", None)]
        assert ledger.execute("""SELECT operation->'action'->>'independent' FROM runner_operations
                              WHERE id='legacy-post'""").fetchall() == [(1,)]
        assert ledger.execute("""SELECT source,binding,reply_id FROM issue_group_outbox WHERE source IN
             ('legacy-post','legacy-unquoted','legacy-mixed') ORDER BY source""").fetchall() == [
            ("legacy-post", "legacy-room", None), ("legacy-unquoted", "legacy-room", None)]
        ledger.execute("INSERT INTO issue_inputs(id,task_id,payload) VALUES('review','legacy-task',?)", (
            json.dumps({"kind": "external_fact", "input_id": "review", "child_issue_id": "legacy-issue",
                        "child_task_id": "legacy-task", "summary": "Human approval",
                        "mode": "required", "watch_id": "linked", "fact_id": "approval",
                        "fact": {"url": "https://github.com/example/guide/pull/73", "event": "review",
                                 "state": "approved", "approved_by": ["alice"], "review_passed": True}}),
        ))
    for capable in (False, True):
        profile = registration["profile"].copy()
        if not capable:
            profile.pop("review_watches")
        payload = {"protocol": 2, "profile": profile, "receipts": [], "records": []}
        with closing(HTTPConnection(address, timeout=5)) as connection:
            connection.request("POST", f"/api/v1/runners/{v1}/sync", json.dumps(payload), {
                "Authorization": f"Bearer {env['TEND_TOKEN']}", "Content-Type": "application/json",
            })
            response = connection.getresponse()
            body = json.load(response)
            assert response.status == 200, body
            assert body.get("review_watches", False) is capable, body
            assert any(entry["input_id"] == "review" for entry in body.get("inputs", [])) is capable, body
    with sqlite3.connect(root / "server.sqlite") as ledger:
        ledger.execute("UPDATE tasks SET status='completed' WHERE id='legacy-task'")
    print("PASS older quoted and unquoted replies replay once in their verified room without publishing mixed context")
    print("PASS an older Runner does not receive the review event and a capable Runner receives the same pending fact")

    # Register valid records with the v2 binary. Only the temporary Server database
    # supplies the simulated v2 and v3 declarations used by upgrade preflight.
    register(v2, host_id)
    register(v3, second_host_id)
    with closing(sqlite3.connect(root / "server.sqlite")) as ledger:
        with ledger:
            ledger.executemany(
                "UPDATE runners SET protocol = ? WHERE id = ?", [(1, v1), (2, v2), (3, v3)],
            )

        blocked_v1 = {"host_id": host_id, "runner_id": v1, "protocol": 1}
        blocked_v2 = {"host_id": host_id, "runner_id": v2, "protocol": 2}
        blocked_v3 = {"host_id": second_host_id, "runner_id": v3, "protocol": 3}
        check_upgrade(2, 1, [blocked_v3])
        check_upgrade(3, 2, [blocked_v1])
        check_upgrade(4, 3, [blocked_v1, blocked_v2])
        print("PASS simulated matrix: v3 blocks target 2, v1 blocks target 3, v1/v2 block target 4")

        downgrade = subprocess.run([args.cli, "runner", "replace", v2, v1],
                                   env=env, text=True, capture_output=True, timeout=10)
        assert downgrade.returncode and "HTTP 409" in downgrade.stderr, downgrade.stderr
        assert runners()[v2]["successor"] is None
        print("PASS newer Runner cannot drain into an older protocol")
        cli("runner", "replace", v1, v2)
        replacing = runners()[v1]
        assert replacing["successor"] == v2 and replacing["drained_at"] is None, replacing
        check_upgrade(3, 2, [blocked_v1])
        with ledger:
            ledger.execute(
                "UPDATE runner_replacements SET drained_at = unixepoch() WHERE predecessor = ?",
                (v1,),
            )
            ledger.execute("UPDATE runners SET last_seen = 0 WHERE id = ?", (v1,))
        drained = runners()[v1]
        assert drained["drained_at"] is not None and drained["retired_at"] is None, drained
        assert not drained["online"], drained
        check_upgrade(3, 2, [blocked_v1])
        print("PASS a replaced v1 still blocks target 3 before and after an offline drain")

    cli("runner", "retire", v1)
    roster = runners()
    assert {runner: row["protocol"] for runner, row in roster.items()} == {
        v1: 1, v2: 2, v3: 3,
    }, roster
    assert roster[v1]["retired_at"] is not None, roster[v1]
    assert roster[v2]["retired_at"] is None and roster[v3]["retired_at"] is None, roster
    check_upgrade(3, 2, [])
    print("PASS retired v1 remains listed and simulated v2/v3 allow target 3")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for executable in ("server", "cli", "runner"):
        parser.add_argument(executable, type=lambda value: Path(value).resolve())
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="tend-protocol-window-") as temp:
        root = Path(temp)
        env = {**os.environ, "TEND_TOKEN": "protocol-window-fixture",
               "CODEX_HOME": str(root / "codex")}
        with server(args.server, root, env) as address:
            exercise(args, root, address, {**env, "TEND_URL": f"http://{address}"})


if __name__ == "__main__":
    main()
