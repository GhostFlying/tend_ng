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
        DROP TABLE IF EXISTS activity_external_objects;
        DROP TABLE IF EXISTS activity_scope;
        DROP TABLE IF EXISTS activity_originals;
        DROP TABLE IF EXISTS activity_clock;
        DROP TABLE issue_delivery_reviews;
        DROP TABLE issue_delivery_input_scope;
        DROP TABLE issue_delivery_batch_scope;
        DROP TABLE issue_delivery_inputs;
        DROP TABLE issue_delivery_messages;
        DROP TABLE issue_delivery_scope;
        DROP TABLE issue_delivery_entries;
        PRAGMA user_version=75;
    """)



def seed_mixed(db):
    for issue, title, agent, parent in (
        ("mixed", "交付前复核", "Laurel", None),
        ("mixed-child", "验证离线启动", "Cedar", "mixed"),
        ("mixed-review", "独立审阅打包改动", "Elm", "mixed"),
        ("approval-history", "历史批准位置", "Pine", None),
    ):
        db.execute("INSERT INTO issues(id,source_seq,title,objective,parent_issue_id) "
                   "SELECT ?,seq,?,'核对发布候选。',? FROM chat_messages WHERE id='source'",
                   (issue, title, parent))
        task, claim = f"{issue}-task", f"{issue}-claim"
        db.execute("INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities) "
                   "VALUES(?,?,'implementation','accepted','[]','[]')", (task, issue))
        contract = {"placement": {"assignment_id": claim, "runner_id": "fixture", "host_id": "fixture-host",
                                    "agent": {"id": agent, "category": "implementation", "revision": "1"}},
                    "task_id": task, "issue_id": issue, "source_message_id": "source", "chat_id": "main",
                    "work": {"title": title, "objective": "核对发布候选。"}}
        db.execute("INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at) "
                   "VALUES(?,?,'fixture',?,'accepted',0)", (claim, task, json.dumps(contract)))
        db.execute("UPDATE tasks SET current_assignment=? WHERE id=?", (claim, task))
    for event, state, mode in (("pull", "merged", "required"), ("ci", "success", "wait")):
        name = f"mixed-{event}"
        fact = {"url": "https://github.com/example/release/pull/48", "event": event, "state": state,
                "head_sha": "a"*40, "check": "linux-build" if event == "ci" else None,
                "run_id": "328" if event == "ci" else None}
        body = {"input_id": name, "child_issue_id": "mixed-child", "child_task_id": "mixed-task",
                "summary": f"GitHub {event} {state}", "kind": "external_fact", "watch_id": name,
                "fact_id": f"fact-{name}", "mode": mode, "fact": fact}
        db.execute("INSERT INTO issue_inputs(id,task_id,payload) VALUES(?,'mixed-task',?)",
                   (name, json.dumps(body)))

    db.executescript("""
    INSERT INTO issues(id,source_seq,title,objective)
        SELECT 'aliases-root',seq,'高扇出转交','核对旧锚点' FROM chat_messages WHERE id='source';
    INSERT INTO issue_messages(id,issue_id,kind,author,text,created_at) VALUES
        ('original-alias','aliases-root','user','user','多方采用同一个原说明。',1780000050);
    WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<35)
        INSERT INTO issues(id,source_seq,title,objective,parent_issue_id)
        SELECT 'alias-child-'||i,seq,'收件方 '||i,'沿用原说明','aliases-root' FROM n
        CROSS JOIN chat_messages WHERE id='source';
    WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<35)
        INSERT INTO issue_messages(id,issue_id,kind,author,text,forwarded_from,created_at)
        SELECT 'alias-message-'||i,'alias-child-'||i,'relay','Laurel','多方采用同一个原说明。','original-alias',1780000050 FROM n;
    INSERT INTO issue_messages(id,issue_id,kind,author,text,reply_to,created_at) VALUES
        ('alias-reply-preview','alias-child-2','user','user','已核对前面的转达。','alias-message-2',1780000051),
        ('alias-reply-lazy','alias-child-7','user','user','另外核对这一条转达。','alias-message-7',1780000052);

    INSERT INTO runner_operations(id,runner_id,operation) VALUES
        ('historic-attention','fixture','{}'),('historic-report','fixture','{}'),('historic-artifact','fixture','{}'),
        ('mixed-review-request','fixture','{}');
    INSERT INTO child_dispatches(task_id,operation_id) VALUES('mixed-review-task','mixed-review-request');
    INSERT INTO issue_messages(id,issue_id,kind,author,text,created_at) VALUES
        ('mixed-review-request','mixed-review','dispatch','Cedar','独立核对发布材料的变更范围。',1780000060),
        ('approval-before','approval-history','agent','Pine','批准前的最后一条原消息。',1780000070);
    INSERT INTO tend_reviews(request_id,author_issue_id,author_task_id,review_issue_id,review_task_id,candidate,scope)
        VALUES('mixed-review-request','mixed-child','mixed-child-task','mixed-review','mixed-review-task','fixture','复核交付材料');
    INSERT INTO issue_reports(id,issue_id,summary) VALUES('historic-report','approval-history','历史批准原报告');
    INSERT INTO artifacts(id,issue_id,task_id,runner_id,name,bytes)
        VALUES('historic-artifact','approval-history','approval-history-task','fixture','plan.md',10);
    INSERT INTO attentions(id,issue_id,task_id,source_seq,request)
        SELECT 'historic-attention','approval-history','approval-history-task',seq,'{"question":"批准吗？"}'
        FROM chat_messages WHERE id='source';
    INSERT INTO proposal_versions(attention_id,version,operation_id,report_id,artifact_id,question,title,highlights,action)
        VALUES('historic-attention',1,'historic-attention','historic-report','historic-artifact','批准吗？','历史批准','[]','试验');
    INSERT INTO issue_inputs(id,task_id,payload)
        VALUES('historic-approval','approval-history-task',
          '{"input_id":"historic-approval","kind":"attention_answered","attention_id":"historic-attention","answer":"同意","summary":"同意","child_issue_id":"approval-history","child_task_id":"approval-history-task"}');
    INSERT INTO proposal_decisions(attention_id,version,input_id,decided_at,after_issue_seq)
        SELECT 'historic-attention',1,'historic-approval',1780000070,seq FROM issue_messages WHERE id='approval-before';
    INSERT INTO issue_messages(id,issue_id,kind,author,text,created_at) VALUES
        ('approval-after','approval-history','agent','Pine','批准后的下一条原消息。',1780000070);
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
            seed_mixed(db)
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

            alias = get("issues/aliases-root/deliveries/message/alias-message-35")
            assert alias["message_id"] == "original-alias"
            assert get("issues/alias-child-1/deliveries/message/alias-message-35")["message_id"] is None
            alias_page = page("aliases-root")
            [alias_row] = [entry for entry in alias_page["delivery_entries"]
                           if entry["message_id"] == "original-alias"]
            assert len(alias_page["delivery_entries"]) == 3 and alias_page["next_before"] is None
            assert "alias-message-2" in alias_row["aliases"]
            assert {"alias-message-7", "alias-message-35"}.isdisjoint(alias_row["aliases"])
            assert {m["reply_to"] for m in alias_page["messages"] if m["reply_to"]} == {
                "alias-message-2", "alias-message-7"}
            approval = collect("approval-history")
            assert [(entry["message_id"], entry["approval"] is not None) for entry in approval] == [
                ("approval-before", False), (None, True), ("approval-after", False)]
            [review] = [row for row in collect("mixed-child") if row["message_id"] == "mixed-review-request"]
            for scope in ("mixed-child","mixed-review"):
                entries=get(f"issues/{scope}/messages?timeline=activity")["delivery_entries"]
                [request] = [r for r in entries if r["message_id"]=="mixed-review-request"]
                assert request["event"]["fact"]["candidate"]=="fixture"
                assert request["event"]["fact"]["scope"]=="复核交付材料"
            assert review["message_in_scope"] is False
            api(address, "issues/mixed-child/messages",
                {"operation_id": "x-review", "text": "Out of scope", "reply_to": "mixed-review-request"},
                status=404)

            def operate(name, action):
                payload = {"operation_id": name, "assignment_id": "mixed-child-claim",
                           "run_id": "mixed-child-verify", "action": action}
                result = api(address, "runners/fixture/sync", sync_body({"kind": "operation", "data": payload}))
                assert result["confirmed_operations"] == [name], result

            child_start, child_stop = run_records("mixed-child", "verify", [])
            sync(child_start)
            operate("mixed-attention", {"kind": "ask_attention", "request": {"question": "离线启动已核对。请确认是否将缺少缓存时的提示列入发布说明？"}})
            operate("mixed-close", {"kind": "close_issue", "summary": "离线启动复核完成。两种缓存状态均已记录。"})
            sync(child_stop)
            sync(*run_records("mixed", "received", ["mixed-ci", "mixed-attention"]))
            mixed = {row["event"]["kind"]: row for row in collect("mixed")
                     if row["event"] and row["event"]["kind"] in ("attention_requested", "issue_closed")}
            assert mixed["attention_requested"]["receipts"]["receipts"][0]["state"] == "received"
            assert mixed["issue_closed"]["receipts"]["receipts"][0]["state"] == "delayed"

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
                "TEND_MIXED": str(page("mixed")["short_number"]),
                "TEND_MIXED_AUTHOR": str(page("mixed-child")["short_number"]),
                "TEND_ALIASES": str(page("aliases-root")["short_number"]),
            }
            if screenshots:
                browser_env["TEND_MIXED_SCREENSHOTS"] = str(screenshots)
            if web:
                subprocess.run(["node", WEB / "tests/issue-business-deliveries.mjs"],
                               env=browser_env, check=True, timeout=110)
            else:
                sync(*followup)

            activity = get("issues/child/messages?timeline=activity")["delivery_entries"]
            assert sum((r["event"] or {}).get("fact",{}).get("input")==input_id and
                       r["event"]["fact"]["type"]=="received" for r in activity)==1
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
