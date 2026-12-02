"""Deliver actual MR transitions to independent linked owners across restarts."""

import argparse
from contextlib import closing
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile

from chat import server, wait_for
from issue_chat import TESTS, WEB
from issue_review_receipts import MR, seed, sync_body, run_records


def exercise(binary, root, screenshots):
    token = "isolated-lifecycle-fixture"
    env = {**os.environ, "TEND_TOKEN": token, "CODEX_HOME": str(root / "codex"),
           "TEND_CODEBASE_FIXTURE_DIR": str(root)}
    (root / "codex").mkdir()
    provider = root / "mr-state-73"
    provider.write_text("open")

    def start():
        return server(binary, root, env, web_dir=WEB / "dist" if screenshots else None,
                      github_cli="/bin/false", codebase_cli=TESTS / "fixtures/codebase_cli.py")

    def sql(query, *args):
        with closing(sqlite3.connect(root / "server.sqlite")) as db, db:
            return db.execute(query, args).fetchall()

    def api(path, data=None):
        with closing(HTTPConnection(address, timeout=8)) as client:
            client.request("GET" if data is None else "POST", "/api/v1/" + path,
                           None if data is None else json.dumps(data),
                           {"Authorization": "Bearer " + token, "Content-Type": "application/json"})
            reply = client.getresponse()
            body = json.load(reply)
            assert 200 <= reply.status < 300, (path, reply.status, body)
            return body

    def link(issue):
        request = {"url": MR, "operation_id": issue + "-link"}
        assert api(f"issues/{issue}/pulls", request) == api(f"issues/{issue}/pulls", request)

    def events(issue):
        page = api(f"issues/{issue}/messages?timeline=deliveries")
        return [row for row in page["delivery_entries"] if row.get("event")
                and row["event"]["fact"].get("fact", {}).get("url") == MR]

    def poll(state):
        provider.write_text(state)
        sql("UPDATE pulls SET due_at=0 WHERE url=?", MR)
        wait_for(lambda: sql("SELECT facts->>'state',facts->>'ci',due_at>unixepoch() FROM pulls WHERE url=?", MR),
                 lambda rows: rows == [(state, "success", 1)])
        assert api("issues/parent/pulls")[0]["facts"]["state"] == state

    def sync(*records, receipts=(), capacity=0):
        request = sync_body(*records)
        request["profile"] = {**request["profile"], "direct_issue_owners": True,
                              "available_for_assignment": capacity,
                              "agents": [{"id": "Laurel", "category": "implementation", "revision": "1"}]}
        request["receipts"] = list(receipts)
        return api("runners/fixture/sync", request)

    with start() as address:
        sync()
        seed(root, owners_only=True)
        sql("INSERT INTO router_inputs(seq,message_seq,chat_id,outcome) VALUES(1,1,'main','completed')")
        sql("INSERT INTO router_attempts(seq,number,id,thread_id) VALUES(1,1,'attempt','thread')")
        sql("INSERT INTO router_dispatches(operation_id,issue_id,task_id,attempt_id,call_id,request) "
            "VALUES('origin','parent','parent-task','attempt','call',?)",
            json.dumps({"title": "示例项目上手指南", "objective": "复核安装步骤"}))
        sql("INSERT INTO runner_operations(id,runner_id,operation) VALUES('child-origin','fixture','{}')")
        sql("INSERT INTO child_dispatches(task_id,operation_id) VALUES('child-task','child-origin')")
        wrong_target = root / "wrong-target-73"
        unavailable_ci = root / "denied-checks-73"
        wrong_target.touch()
        provider.write_text("merged")
        link("parent")
        wait_for(lambda: api("issues/parent/pulls")[0], lambda row: row["observation_error"] == "invalid_response")
        assert not sql("SELECT 1 FROM mr_state_links WHERE baseline IS NOT NULL")
        provider.write_text("open")
        unavailable_ci.touch()
        wrong_target.unlink()
        sql("UPDATE pulls SET due_at=0")
        partial = wait_for(lambda: api("issues/parent/pulls")[0], lambda row: row["observation_error"] == "not_accessible")
        assert partial["facts"]["state"] == "open" and partial["facts"]["ci"] is None
        assert not sql("SELECT 1 FROM mr_state_deliveries")
        unavailable_ci.unlink()
        poll("open")
        assert not events("parent")
        sql("UPDATE tasks SET status='completed' WHERE id='parent-task'")
        sql("UPDATE issues SET state='closed' WHERE id='parent'")
        provider.write_text("closed")
        link("child")
        assert sql("SELECT issue_id,baseline,state FROM mr_state_links ORDER BY issue_id") == [
            ("child", "closed", "closed"), ("parent", "open", "closed")]
        assert not events("parent")
        poll("closed")
        poll("open")
        poll("merged")
        assert sql("SELECT issue_id,count(*) FROM mr_state_deliveries GROUP BY issue_id ORDER BY issue_id") == [
            ("child", 2), ("parent", 3)]
        assert not events("parent")

    with start() as address:
        poll("merged")
        due = sql("SELECT due_at,retry_at FROM codebase_comment_batches")
        assert len(due) == 2 and all(end == retry for end, retry in due)
        sql("UPDATE codebase_comment_batches SET due_at=unixepoch()*1000-(issue_id='parent'),"
            "retry_at=unixepoch()*1000-(issue_id='parent')")
        wait_for(lambda: sql("SELECT count(*) FROM mr_state_deliveries WHERE queued_at IS NOT NULL"),
                 lambda rows: rows == [(5,)])
        assert api("issues/parent")["issue_state"] == "closed"
        [contract] = wait_for(lambda: sync(capacity=1)["assignments"], bool)
        assert contract["issue_id"] == "parent" and contract["task_id"] != "parent-task"
        assert contract["placement"]["agent"]["id"] == "Laurel"
        claim = contract["placement"]["assignment_id"]
        receipt = {"assignment_id": claim, "decision": {"status": "accepted"}}
        inbox = sync(receipts=[receipt])["inputs"]
        assert {row["input_id"] for row in sync()["inputs"]} == {row["input_id"] for row in inbox}
        pending = events("parent")
        assert len(pending) == 3 and len(events("child")) == 2
        assert all(r["state"] == "queued" for row in pending for r in row["receipts"]["receipts"])
        assert api("issues/parent")["issue_state"] == "closed"
        for issue, states in [("parent", ["closed", "open", "merged"]), ("child", ["open", "merged"])]:
            batch = [row for row in inbox if row["child_issue_id"] == issue]
            assert [row["fact"]["state"] for row in batch] == states
            assert all(row["mode"] == "required" and row["fact"]["event"] == "pull" for row in batch)
            records = run_records(issue, "updates", [row["input_id"] for row in batch])
            if issue == "parent":
                for record in records:
                    record["data"].update(assignment_id=claim, task_id=contract["task_id"])
            for _ in range(2):
                assert len(sync(*records)["confirmed_runs"]) == 2
        assert api("issues/parent")["issue_state"] == "open"
        assert not sync().get("inputs")
        confirmed = events("parent")
        assert {row["event"]["fact"]["fact"]["state"]: len(row["receipts"]["receipts"]) for row in confirmed} == {
            "closed": 1, "open": 2, "merged": 2}
        assert all(r["state"] == "received" and r["run_id"] == r["target_issue"]["id"] + "-updates"
                   for row in confirmed for r in row["receipts"]["receipts"])
        if screenshots:
            subprocess.run(["node", WEB / "tests/codebase-lifecycle.mjs"], check=True, timeout=60,
                           env={**env, "TEND_URL": "http://" + address, "TEND_SCREENSHOTS": str(screenshots),
                                "TEND_ISSUE": str(api("issues/parent")["short_number"])})
    with start() as address:
        poll("merged")
        assert not sync().get("inputs") and events("parent") == confirmed
        (root / "deny-after-detail-74").touch()
        api("issues/evidence/pulls", {"url": MR.removesuffix("73")+"74", "operation_id":"only-good-read"})
        cached = wait_for(lambda: api("issues/evidence/pulls")[0], lambda row: row["observation_error"] == "not_accessible")
        assert cached["facts"]["state"] == "closed" and cached["facts"]["ci"] is None
        assert sql("SELECT baseline,state FROM mr_state_links WHERE issue_id='evidence'") == [("closed","closed")]
        assert not sql("SELECT 1 FROM mr_state_deliveries WHERE issue_id='evidence'")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=lambda path: Path(path).resolve())
    parser.add_argument("--screenshots", type=lambda path: Path(path).resolve())
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="tend-mr-state-") as directory:
        exercise(args.server, Path(directory), args.screenshots)
    print("PASS per-link baselines, deduplicated transitions, closed owner continuation, exact timeline receipts and restart")
