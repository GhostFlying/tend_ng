"""Verify the mixed delivery timeline against a real Server and Web build."""
import argparse
from contextlib import closing
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import time

from chat import server
from issue_chat import WEB
from issue_review_receipts import FIRST, SECOND, seed as seed_review, run_records, sync_body



def restore_previous_projection_schema(db):
    db.executescript("""
        DROP TABLE issue_delivery_reviews;
        DROP TABLE issue_delivery_input_scope;
        DROP TABLE issue_delivery_inputs;
        DROP TABLE issue_delivery_messages;
        DROP TABLE issue_delivery_scope;
        DROP TABLE issue_delivery_entries;
        PRAGMA user_version=75;
    """)


def exercise(binary, screenshots, web):
    with tempfile.TemporaryDirectory(prefix="tend-business-deliveries-") as temp:
        root = Path(temp)
        home = root / "fixture-codex"
        home.mkdir()
        token = "isolated-business-delivery-fixture"
        env = {**os.environ, "CODEX_HOME": str(home), "TEND_TOKEN": token}

        def api(address, path, body=None, status=200):
            with closing(HTTPConnection(address, timeout=5)) as connection:
                connection.request("GET" if body is None else "POST", "/api/v1/" + path,
                                   None if body is None else json.dumps(body), {
                                       "Authorization": f"Bearer {token}", "Content-Type": "application/json",
                                   })
                with connection.getresponse() as response:
                    result = json.load(response)
                    assert response.status == status, (path, response.status, result)
                    return result

        config = dict(github_cli="/bin/false", codebase_cli="/bin/false")
        with server(binary, root, env, **config) as address:
            api(address, "runners/fixture/sync", sync_body())
            seed_review(root)

        # Reproduce the previous schema with its real source rows intact.
        with closing(sqlite3.connect(root / "server.sqlite")) as db, db:
            restore_previous_projection_schema(db)
            db.execute("UPDATE issue_inputs SET wake_at=? WHERE wake_at=100",
                       (int(time.time()*1000)-60000,))
            db.executescript("""
            INSERT INTO issues(id,source_seq,title,objective,parent_issue_id)
                SELECT 'grandchild',source_seq,'验证工作区','核对准备流程','child' FROM issues WHERE id='child';
            INSERT INTO issue_messages(id,issue_id,kind,author,text,created_at)
                VALUES('historical','grandchild','agent','Elm','早期历史记录。',1760000000),
                      ('discussion-only','child','user','飞书 · 示例成员','这条群讨论尚未送给 Agent。',1780000000);
            """)
            db.executemany(
                "INSERT INTO issue_messages(id,issue_id,kind,author,text,created_at) "
                "VALUES(?,'grandchild','agent','Elm','分页历史记录。',1760000001)",
                [(f"history-{index}",) for index in range(52)],
            )

        with server(binary, root, env, web_dir=WEB / "dist" if web else None, **config) as address:
            def get(path):
                return api(address, path)

            def sync(*records):
                result = api(address, "runners/fixture/sync", sync_body(*records))
                assert result.get("confirmed_runs", []) == [item["data"]["event_id"] for item in records], result
                return result

            def page(issue, before=None):
                suffix = f"&before={before}" if before is not None else ""
                return get(f"issues/{issue}/messages?timeline=deliveries{suffix}")

            def collect(issue):
                data = page(issue)
                rows = data["delivery_entries"][:]
                cursor = data["next_before"]
                while cursor is not None:
                    part = page(issue, cursor)
                    rows[:0] = part["delivery_entries"]
                    cursor = part["next_before"]
                assert [r["seq"] for r in rows] == sorted({r["seq"] for r in rows})
                return rows

            def mr_comment(rows, body):
                [row] = [item for item in rows if item["event"]
                         and item["event"]["fact"].get("comment", {}).get("body") == body]
                return row

            row = mr_comment(collect("parent"), FIRST)
            seq = row["seq"]
            assert row["recorded_ms"] is None  # no fabricated historic intake clock
            assert {r["state"] for r in row["receipts"]["receipts"]} == {"queued"}
            assert len(row["receipts"]["receipts"]) == 2
            assert "Observed only" not in json.dumps(collect("parent"), ensure_ascii=False)
            assert page("parent")["next_before"] is not None
            assert "historical" in [item["message_id"] for item in collect("parent")]
            assert page("child")["short_number"] != page("parent")["short_number"]
            assert len(mr_comment(collect("child"), FIRST)["receipts"]["receipts"]) == 1
            api(address, f"issues/evidence/deliveries/batch/parent-first", status=404)

            parent_run = run_records("parent", "merged", ["parent-first", "parent-second"])
            sync(*parent_run)
            sync(*parent_run)  # replay on the same receipt path
            late = get(f"issues/parent/deliveries/{seq}")["receipts"]
            assert [(r["id"],r["state"],r["agent_name"]) for r in late] == [
                ("parent-first", "received", "Laurel"), ("child-first", "queued", None)]
            assert late[0]["received_ms"] and late[0]["run_id"] == "parent-merged"
            assert mr_comment(collect("parent"), FIRST)["seq"] == seq

            body = {"operation_id": "native-message", "text": "请核对首次启动的离线提示。"}
            posted = api(address, "issues/child/messages", body)
            assert api(address, "issues/child/messages", body) == posted
            [message] = [r for r in page("parent")["delivery_entries"] if r["message_id"] == posted["message_id"]]
            assert [r["state"] for r in message["receipts"]["receipts"]] == ["queued"]
            inbox = sync()["inputs"]
            input_id = next(item["input_id"] for item in inbox if item.get("message", {}).get("id") == posted["message_id"])
            followup = run_records("child", "confirmed", ["child-first", "child-second", input_id])
            browser_env = {
                **env, "TEND_URL": f"http://{address}", "TEND_TOKEN": token,
                "TEND_PARENT": str(page("parent")["short_number"]),
                "TEND_SOURCE_ENTRY": str(seq),
                "TEND_OTHER_ENTRY": str(mr_comment(collect("parent"), SECOND)["seq"]),
                "TEND_SYNC_BODY": json.dumps(sync_body(*followup)),
                "TEND_NATIVE_MESSAGE": posted["message_id"],
            }
            if screenshots:
                browser_env["TEND_SCREENSHOTS"] = str(screenshots)
            if web:
                subprocess.run(["node", WEB / "tests/issue-business-deliveries.mjs"],
                               env=browser_env, check=True, timeout=110)
            else:
                sync(*followup)

            final = get(f"issues/parent/deliveries/{seq}")["receipts"]
            assert [(r["id"],r["state"],r["agent_name"]) for r in final] == [
                ("parent-first", "received", "Laurel"), ("child-first", "received", "Cedar")]
            [discussion] = [r for r in collect("parent") if r["message_id"] == "discussion-only"]
            assert discussion["receipts"]["receipts"] == []
            [message] = [r for r in collect("parent") if r["message_id"] == posted["message_id"]]
            assert message["receipts"]["receipts"][0]["run_id"] == "child-confirmed"
            assert len([r for r in collect("parent") if r["seq"] == seq]) == 1
    print("PASS legacy migration, mixed paging, subtree filtering, real HTTP queue, exact Run and replay receipts")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=lambda value: Path(value).resolve())
    parser.add_argument("--screenshots", type=lambda value: Path(value).resolve())
    parser.add_argument("--web", action="store_true")
    args = parser.parse_args()
    exercise(args.server, args.screenshots, args.web)


if __name__ == "__main__":
    main()
