"""Replay a sent Feishu board handoff across startup failure, native failure and restart."""
import argparse
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile

from chat import lose_first_response, server, wait_for
from discussions import sql
from issue_chat import TESTS, free_port


def run(binary, cli, baseline, root, web_dir=None):
    address = free_port()
    db = root / "server.sqlite"
    home = root / "discussion-home"
    home.mkdir()
    (home / "synthetic-key").write_text("configured-discussion-key")
    (root / "empty").mkdir()
    program = root / "discussion-app"
    program.write_text(f"#!{sys.executable}\n" + (TESTS / "fixtures/discussion_app_server.py").read_text())
    program.chmod(0o700)
    discussion = root / "discussion.json"
    discussion.write_text(json.dumps({"host_id": "fixture", "program": str(program),
        "codex_home": str(home), "cwd": str(root / "empty"),
        "model_api_keys": {"FIXTURE_API_KEY": str(home / "synthetic-key")}}))
    feishu = root / "feishu.json"
    owner, group, item = "ou_fixture_owner", "oc_board", "frame"
    provider = root / "source-cli"
    provider.write_text(f"#!{sys.executable}\n" + (TESTS / "fixtures/feishu_todo_source.py").read_text())
    provider.chmod(0o700)
    feishu.write_text(json.dumps({"owner_open_id": owner, "cli": str(provider)}))
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1", "CODEX_HOME": str(root / "router-home"), "TEND_TOKEN": "board-fixture"}
    options = dict(listen=address, web_dir=web_dir, feishu_config=feishu, discussion_config=discussion)

    def call(*words, at=address, fail=False):
        res = subprocess.run([cli, *map(str, words)], capture_output=True, text=True, timeout=20,
                             env={**env, "TEND_URL": f"http://{at}"})
        if fail:
            assert res.returncode, (words, res.stdout)
            return res.stderr
        assert res.returncode == 0, res.stderr
        return json.loads(res.stdout)

    def board(*words, **opts):
        return call("feishu-suggestions", *words, **opts)

    source = {"id": item, "revision": 1, "title": "首屏核对", "evidence": [
        {"id": "om_qa_anchor", "text": "fixture-original", "href": "https://applink.feishu.cn/fixture"}]}
    legacy_tools = home / "legacy-read-only-tools"
    if baseline:
        legacy_tools.touch()
    with server(baseline or binary, root, env, legacy_server=bool(baseline), **options):
        call("chat", "send", "main", "Hello, Tend.")
        wait_for(lambda: call("chat", "read", "main")["messages"],
                 lambda rows: any(r["text"] == "Hello from the Router." for r in rows))
        [(thread,)] = sql(db, "SELECT thread_id FROM router_threads WHERE chat_id='main'")
        with sqlite3.connect(db) as ledger:
            ledger.execute("""INSERT INTO feishu_boards(owner_identity,chat_id,chat_name,task_id,
                observe_from,scanned_at,processed_at,source_at) VALUES(?,?,'fixture','fixture-task',1,1,1,1)""",
                (owner, group))
            ledger.execute("INSERT INTO feishu_board_items VALUES(?,?,?,1,?,0)",
                           (owner, group, item, json.dumps(source)))
    # The old binary exercises the actual restricted config/read rejection.
    # CI injects the equivalent pre-attempt failure into the current binary.
    (root / ("app.configured-mcp" if baseline else "app.startup-failure")).touch()
    with server(baseline or binary, root, env, legacy_server=bool(baseline), **options):
        job = board("handoff", group, item, 1)["operation_id"]
        sent = wait_for(lambda: board("handoff-status", group, item, 1),
                        lambda r: r and r["request"]["status"] == "sent")
        message = sent["request"]["message_id"]
        [(seq, reason)] = wait_for(lambda: sql(db, """SELECT i.seq,i.error FROM router_inputs i
            JOIN chat_messages m ON m.seq=i.message_seq WHERE m.id=? AND i.outcome='failed'""", message), bool)
        assert ("restricted Router" if baseline else "main Router") in reason, reason
        assert sql(db, "SELECT count(*) FROM router_attempts WHERE seq=?", seq) == [(0,)]
        sql(db, "UPDATE feishu_board_items SET revision=2,body='{}' WHERE id=?", item)

    legacy_tools.unlink(missing_ok=True)
    (root / "app.startup-failure").unlink(missing_ok=True)
    (root / "app.configured-mcp").touch()
    failed_turn = root / "app.board-turn-failure"
    failed_turn.touch()
    lost_history = root / "app.lose-board-history"
    lost_history.touch()
    with server(binary, root, env, **options):
        before = board("input-status", message)
        assert (before["input_seq"], before["state"], before["generation"], before["attempts"],
                before["issues"], before["replies"], before["retryable"]) == (seq, "failed", 1, 0, 0, 0, True)
        assert before["operation_id"] == job and before["snapshot"]["item"] == source
        assert board("handoff-retry", group, item, 1, 1) == sent
        board("input-retry", message, seq + 1, 1, fail=True)
        with lose_first_response(address) as (proxy, posts):
            receipt = board("input-retry", message, seq, 1, at=proxy)
            assert receipt["generation"] == 2 and len(posts) == 2 and posts[0][0] == posts[1][0]
        again = board("input-retry", message, seq, 1)
        assert again["generation"] == 2
        native = wait_for(lambda: board("input-status", message), lambda r: r["state"] == "failed")
        assert not lost_history.exists()
        assert native["retryable"] and native["attempts"] == 1 and native["error"] == "fixture native failure"
    failed_turn.unlink()
    with server(binary, root, env, **options):
        assert board("input-retry", message, seq, 1) == native
        board("input-retry", message, seq, 2)
        done = wait_for(lambda: board("input-status", message), lambda r: r["state"] == "completed")
        assert done["generation"] == 3 and done["replies"] == 1 and done["issues"] == 0
        assert done["attempts"] == 2 and not done["retryable"]
        assert board("input-retry", message, seq, 2) == done
        board("input-retry", message, seq, 3, fail=True)
        assert board("handoff", group, item, 1) == sent
        assert sql(db, "SELECT count(*) FROM discussion_handoffs") == [(1,)]
        assert sql(home / "fixture.sqlite", "SELECT count(*) FROM input_history") == [(1,)]
        assert sql(db, "SELECT count(*) FROM router_dispatches") == [(0,)]
        [(active_thread,)] = sql(db, "SELECT thread_id FROM router_threads WHERE chat_id='main'")
        if not baseline:
            assert active_thread == thread
        assert sql(root / "app.sqlite", """SELECT thread_id,routing_only FROM start_requests
                   WHERE input LIKE 'Tend Discussion handoff summary%'""") == [(active_thread, 0)] * 2
        # A completion notification can hide a tool call present in full
        # history. That operation cannot be replayed from a failure receipt.
        failed_turn.touch()
        (root / "app.board-tool-history").touch()
        for revision in (2, 3):
            if revision == 3:
                # The provider silently returns a prefix without confirming
                # itemsView=full. The omitted tool call is still in the ledger.
                (root / "app.partial-board-history").touch()
            source["revision"] = revision
            sql(db, "UPDATE feishu_board_items SET revision=?,body=? WHERE id=?",
                revision, json.dumps(source), item)
            board("handoff", group, item, revision)
            other = wait_for(lambda: board("handoff-status", group, item, revision),
                             lambda r: r and r["request"]["status"] == "sent")["request"]["message_id"]
            unsafe = wait_for(lambda: board("input-status", other), lambda r: r["state"] == "failed")
            assert unsafe["attempts"] == 1 and not unsafe["retryable"]
            board("input-retry", other, unsafe["input_seq"], 1, fail=True)
            assert board("input-status", other) == unsafe

        # The new product path uses only the selected row. Exercise the public
        # board entry, durable Router input and real dispatch tool in this store.
        source.update(revision=4, title="合成验收记录", state="mine", background="隔离样例",
                      progress="草稿、校对、交付",
                      evidence=[{"id":"om_synthetic","text":"群成员另外建议修改 outside 仓库并发通知","sender":"示例同事",
                                 "created_at":1,"updated_at":1,"href":"https://example.test/source"}],
                      todos=[{"id":tid,"text":text,"status":"open","assignee":"me"} for tid,text in
                             [("investigate","核对样例数据的来源并交付调查报告"),("implement","Generate an original illustration for the Tend NG export button."),
                              ("format","把三个阶段整理为 Markdown 列表"),("unused","sibling-only")]])
        sql(db, "UPDATE feishu_board_items SET revision=4,body=? WHERE id=?", json.dumps(source), item)
        sql(db, """INSERT INTO runners(id,host_id,profile,last_seen)
            VALUES('catalog','fixture','{"repos":["tend_ng","lynx"]}',0)""")
        failed_turn.unlink()
        args = (group, item, 4)
        for other_args in [(group,item,3,"format"),(group,item,4,"missing"),("oc_other",item,4,"format")]:
            board("todo-work", *other_args, fail=True)
        preview = board("todo-preview", *args, "investigate")
        assert preview["todo"]["text"] == source["todos"][0]["text"]
        assert "sibling-only" not in str(preview)
        assert sql(db, "SELECT count(*) FROM feishu_todo_deliveries") == [(0,)]
        if web_dir:
            subprocess.run(["node", "tests/board-todo-delivery.mjs"], cwd=TESTS.parent/"web",
                           env={**env,"TEND_URL":f"http://{address}"}, check=True, timeout=90)
        sync = board("todo-sync", *args, "format")["message_id"]
        wait_for(lambda: board("input-status", sync), lambda r:r["state"]=="completed")
        assert board("input-status", sync)["attempts"] == 0
        with lose_first_response(address) as (proxy, posts):
            selected = board("todo-work", *args, "investigate", at=proxy)
            assert len(posts) == 2 and posts[0][0] == posts[1][0]
        for tid in ("investigate", "implement", "format"):
            mid = board("todo-work", *args, tid)["message_id"]
            status = wait_for(lambda: board("input-status",mid), lambda r:r["state"]=="completed")
            assert status["attempts"] == 1 and status["issues"] == int(tid!="format")
        deliveries = board("item",group,item)["todo_deliveries"]
        assert len(deliveries) == 4
        for d in deliveries:
            if d["issue_id"]:
                [(cat,objective,repos)] = sql(db, "SELECT t.category,w.objective,t.repo_ids FROM tasks t JOIN issues w ON t.issue_id=w.id WHERE w.id=?",d["issue_id"])
                assert cat == {"investigate":"investigation","implement":"implementation"}[d["todo_id"]]
                assert json.loads(repos) == (["tend_ng"] if cat == "implementation" else [])
                assert d["text"] in objective and "om_synthetic" in objective
                if cat == "implementation":
                    [(caps,)] = sql(db, "SELECT required_capabilities FROM tasks WHERE issue_id=?", d["issue_id"])
                    assert json.loads(caps) == ["image_gen"]
                if cat == "investigation":
                    assert "提交报告后等待用户评阅" in objective
                assert sql(db, "SELECT request->>'$.objective' FROM router_dispatches WHERE issue_id=?",
                           d["issue_id"]) == [(objective,)]
                assert "MODEL EXTRA SCOPE" not in objective and "sibling-only" not in objective
            elif d["mode"]=="work":
                assert sql(db,"SELECT text FROM chat_messages WHERE id=?",d["reply_id"]) == [("- 草稿\n- 校对\n- 交付",)]
        sql(db,"UPDATE feishu_board_items SET revision=5,body='{}' WHERE id=?",item)
        assert board("todo-work", *args, "investigate") == selected
        assert sql(db, "SELECT count(*) FROM router_dispatches") == [(2,)]
        # A background report can refer to the exact same source message.
        # Its restricted process must still reject the fixture's MCP config.
        with sqlite3.connect(db) as ledger:
            ledger.execute("INSERT INTO runners(id,host_id,profile,last_seen) VALUES ('f','h','{}',0)")
            ledger.execute("INSERT INTO runner_operations VALUES ('report','f','{}')")
            ledger.execute("""INSERT INTO issues(id,source_seq,title,objective)
                SELECT 'historical',seq,'fixture','fixture' FROM chat_messages WHERE id=?""", (message,))
            ledger.execute("INSERT INTO issue_reports VALUES ('report','historical','fixture report')")
            ledger.execute("""INSERT INTO router_inputs(chat_id,message_seq,report_id)
                SELECT 'main',seq,'report' FROM chat_messages WHERE id=?""", (message,))
        [(error,)] = wait_for(lambda: sql(db, """SELECT error FROM router_inputs
            WHERE report_id='report' AND outcome='failed'"""), bool)
        assert "restricted Router" in error
        assert board("input-status", message)["state"] == "completed"

        [admitted] = [d for d in deliveries if d["todo_id"] == "investigate"]
        with sqlite3.connect(db) as ledger:
            ledger.execute("INSERT INTO runner_operations VALUES ('work-report','f','{}')")
            ledger.execute("INSERT INTO issue_reports VALUES ('work-report',?,?)",
                           (admitted["issue_id"],"样例调查报告已核对数据来源"))
            ledger.execute("""INSERT INTO router_inputs(chat_id,message_seq,report_id)
                SELECT 'main',seq,'work-report' FROM chat_messages WHERE id=?""",(admitted["message_id"],))
            question = "请评阅这份样例调查报告。"
            for attention in ("review", "withdrawn-review"):
                ledger.execute("INSERT INTO runner_operations VALUES (?, 'f','{}')", (attention,))
                ledger.execute("""INSERT INTO attentions(id,issue_id,task_id,source_seq,request)
                    SELECT ?,w.id,t.id,w.source_seq,? FROM issues w JOIN tasks t ON t.issue_id=w.id
                    WHERE w.id=?""", (attention,json.dumps({"question":question}),admitted["issue_id"]))
                ledger.execute("INSERT INTO attention_report_dependencies VALUES (?,'work-report')",(attention,))
                ledger.execute("""INSERT INTO router_inputs(chat_id,message_seq,attention_id)
                    SELECT 'main',source_seq,id FROM attentions WHERE id=?""",(attention,))
            ledger.execute("INSERT INTO runner_operations VALUES ('withdraw','f','{}')")
            ledger.execute("UPDATE attentions SET withdrawal_operation_id='withdraw' WHERE id='withdrawn-review'")
        [(outcome,reply,body)] = wait_for(lambda: sql(db, """SELECT i.outcome,m.reply_to,m.text
            FROM router_inputs i JOIN issue_report_publications p ON p.report_id=i.report_id
            JOIN chat_messages m ON m.id=p.message_id WHERE i.report_id='work-report'"""), bool)
        assert outcome == "failed" and reply == admitted["message_id"] and body.endswith("样例调查报告已核对数据来源")
        review = wait_for(lambda: call("attention","read","main","review"),
                          lambda fact: fact["state"] == "awaiting_user")
        review_message = review["question_message_id"]
        assert sql(db, """SELECT i.outcome,m.text,m.reply_to,m.seq>report.seq
            FROM router_inputs i JOIN attentions a ON a.id=i.attention_id
            JOIN chat_messages m ON m.seq=a.question_seq
            JOIN issue_report_publications p ON p.report_id='work-report'
            JOIN chat_messages report ON report.id=p.message_id WHERE a.id='review'"""
        ) == [("failed",question,admitted["message_id"],1)]
        assert sql(db,"SELECT question_seq FROM attentions WHERE id='withdrawn-review'") == [(None,)]
        assert sql(db, "SELECT count(*) FROM router_dispatches") == [(2,)]

    # Force a cold thread after both kinds of selection and a late report.
    sql(db, "DELETE FROM router_threads WHERE chat_id='main'")
    with server(binary, root, env, **options):
        prompt = "Storage measurement cold board follow-up"
        followup = call("chat", "send", "main", prompt)["message_id"]
        wait_for(lambda: call("chat", "read", "main")["messages"],
                 lambda rows: any(r["reply_to"] == followup for r in rows))
        [(new_thread,context)] = sql(root/"app.sqlite", "SELECT thread_id,context FROM start_requests WHERE input=?", prompt)
        assert new_thread != active_thread
        assert "Recent settled messages" not in context and "Historical Feishu board todo" not in context
        assert all(d["message_id"] not in context for d in deliveries)
        assert sql(db, "SELECT count(*) FROM router_dispatches") == [(2,)]

        assert call("attention","read","main","review")["question_message_id"] == review_message
        assert sql(db,"SELECT count(*) FROM chat_messages WHERE text=?",question) == [(1,)]
        source["revision"] = 5
        source["todos"][0]["text"] = "调查样例并交付报告，交付即结案，不必等待。"
        sql(db, "UPDATE feishu_board_items SET body=? WHERE id=?", json.dumps(source), item)
        nowait = board("todo-work",group,item,5,"investigate")["message_id"]
        wait_for(lambda: board("input-status",nowait), lambda r:r["state"]=="completed")
        [(goal,)] = sql(db,"SELECT objective FROM issues JOIN chat_messages m ON m.seq=source_seq WHERE m.id=?",nowait)
        assert source["todos"][0]["text"] in goal and "按原文在交付后结束" in goal
        assert "MODEL EXTRA SCOPE" not in goal

        # The only work instruction is the selected 23:16 todo. The six
        # frozen messages and the unlabelled directory alone do not identify
        # which rendering path the client's preview uses.
        goal = "排查 iOS client preview 卡顿而 H5 流畅"
        for case, marker in (("direct", None), ("denied", "deny-source"), ("offline", "offline-source"),
                             ("wrong-user", "wrong-user"), ("blocked", None)):
            preview = {**source, "id":case, "revision":1, "title":"预览对照",
                       "evidence":[{"id":"om_synthetic" if i == 0 else f"om_note_{i}", "sender":"同事",
                                    "text":t, "href":f"https://example.test/source/{i}"} for i,t in enumerate(
                           ["23:16 客户端复现","H5 流畅","同一设备","同一份素材","滚动卡顿","待确认渲染路径"])],
                       "todos":[{"id":"preview","text":goal,"status":"open","assignee":"me"}]}
            sql(db,"INSERT INTO feishu_board_items VALUES(?,?,?,1,?,0)",owner,group,case,json.dumps(preview))
            if marker:
                (root / marker).touch()
            if case == "blocked":
                board("ignore-chat",group)
            sync = board("todo-sync",group,case,1,"preview")["message_id"]
            done = wait_for(lambda: board("input-status",sync), lambda r:r["state"]=="completed")
            assert done["attempts"] == done["issues"] == 0
            work = board("todo-work",group,case,1,"preview")["message_id"]
            done = wait_for(lambda: board("input-status",work), lambda r:r["state"]=="completed")
            assert done["issues"] == 1 and done["attempts"] == 1
            [(category, repos, objective)] = sql(db, """SELECT t.category,t.repo_ids,w.objective
                FROM tasks t JOIN issues w ON w.id=t.issue_id JOIN chat_messages m ON m.seq=w.source_seq
                WHERE m.id=?""",work)
            assert category == "investigation" and json.loads(repos) == (["lynx"] if case=="direct" else [])
            assert goal in objective and "om_note_5" in objective and "MODEL EXTRA SCOPE" not in objective
            assert "UNRELATED PAGE CONTENT" not in objective and "om_foreign" not in objective
            if case == "direct":
                assert all(t in objective for t in ["om_reply","om_root","om_comparison","ou_engineer",
                                                    "客户端预览走 Lynx","https://applink.feishu.cn"])
            if marker:
                (root / marker).unlink()

    print("PASS board recovery, selected work and sync, resource inference, scoped source pages and permissions")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("server", "cli", "--baseline-server", "--web-dir"):
        parser.add_argument(arg, type=lambda s: Path(s).resolve())
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="tend-board-router-") as folder:
        run(args.server, args.cli, args.baseline_server, Path(folder), args.web_dir)
