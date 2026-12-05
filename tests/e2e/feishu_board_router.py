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
from fixture_sql import register_full_runner, sql
from issue_chat import TESTS, free_port


def run(binary, cli, root, web_dir=None):
    address = free_port()
    db = root / "server.sqlite"
    feishu = root / "feishu.json"
    owner, group, item = "ou_fixture_owner", "oc_board", "frame"
    provider = root / "source-cli"
    provider.write_text(f"#!{sys.executable}\n" + (TESTS / "fixtures/feishu_todo_source.py").read_text())
    provider.chmod(0o700)
    feishu.write_text(json.dumps({"owner_open_id": owner, "cli": str(provider)}))
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1", "CODEX_HOME": str(root / "router-home"), "TEND_TOKEN": "board-fixture"}
    options = dict(listen=address, web_dir=web_dir, feishu_config=feishu)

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

    source = {"id": item, "revision": 1, "title": "首屏核对", "background": "冻结候选背景",
              "evidence": [{"id": "om_synthetic", "text": "fixture-original"}],
              "todos": [{"id": "recover", "text": "Recover this selection", "status": "open", "assignee": "me"}]}
    with server(binary, root, env, **options):
        register_full_runner(db, ["tend_ng", "lynx"], {"investigation": [], "implementation": ["image_gen"]})
        sql(db, """UPDATE runners SET profile=json_set(profile, '$.agents[1].model','illustration-v2',
                   '$.agents[1].reasoning_effort','low') WHERE id='catalog'""")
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

    # Whole-item sync is supported even when no Router App Server can start.
    startup = root / "app.startup-failure"
    startup.touch()
    with server(binary, root, env, **options):
        with lose_first_response(address) as (proxy, posts):
            sync = board("handoff", group, item, 1, at=proxy)
            assert len(posts) == 2 and posts[0][0] == posts[1][0]
        message = sync["message_id"]
        assert board("handoff-status", group, item, 1) == sync
        synced = board("input-status", message)
        assert (synced["state"], synced["attempts"], synced["issues"]) == ("completed", 0, 0)
        assert synced["snapshot"]["item"] == source
        work = board("todo-work", group, item, 1, "recover")["message_id"]
        failed = wait_for(lambda: board("input-status", work), lambda r: r["state"] == "failed")
        seq = failed["input_seq"]
        assert failed["attempts"] == 0 and failed["retryable"]
        sql(db, "UPDATE feishu_board_items SET revision=2,body='{}' WHERE id=?", item)

    startup.unlink()
    (root / "app.configured-mcp").touch()
    failed_turn = root / "app.board-turn-failure"
    failed_turn.touch()
    lost_history = root / "app.lose-board-history"
    lost_history.touch()
    with server(binary, root, env, **options):
        assert board("input-status", work) == failed
        assert board("handoff", group, item, 1) == sync
        board("input-retry", work, seq + 1, 1, fail=True)
        with lose_first_response(address) as (proxy, posts):
            receipt = board("input-retry", work, seq, 1, at=proxy)
            assert receipt["generation"] == 2 and len(posts) == 2
        native = wait_for(lambda: board("input-status", work), lambda r: r["state"] == "failed")
        assert not lost_history.exists()
        assert native["retryable"] and native["attempts"] == 1 and native["error"] == "fixture native failure"
    failed_turn.unlink()
    with server(binary, root, env, **options):
        assert board("input-retry", work, seq, 1) == native
        board("input-retry", work, seq, 2)
        done = wait_for(lambda: board("input-status", work), lambda r: r["state"] == "completed")
        assert done["generation"] == 3 and done["replies"] == 1 and done["issues"] == 0
        assert done["attempts"] == 2 and not done["retryable"]
        assert board("input-retry", work, seq, 2) == done
        board("input-retry", work, seq, 3, fail=True)
        assert sql(db, "SELECT count(*) FROM feishu_item_syncs") == [(1,)]
        [(active_thread,)] = sql(db, "SELECT thread_id FROM router_threads WHERE chat_id='main'")
        assert active_thread == thread

        # A tool call present only in full history still forbids replay.
        failed_turn.touch()
        (root / "app.board-tool-history").touch()
        for revision in (2, 3):
            if revision == 3:
                (root / "app.partial-board-history").touch()
            source["revision"] = revision
            source["todos"][0]["text"] = f"Recover selection version {revision}"
            sql(db, "UPDATE feishu_board_items SET revision=?,body=? WHERE id=?",
                revision, json.dumps(source), item)
            other = board("todo-work", group, item, revision, "recover")["message_id"]
            unsafe = wait_for(lambda: board("input-status", other), lambda r: r["state"] == "failed")
            assert unsafe["attempts"] == 1 and not unsafe["retryable"]
            board("input-retry", other, unsafe["input_seq"], 1, fail=True)

        # The new product path uses only the selected row. Exercise the public
        # board entry, durable Router input and real dispatch tool in this store.
        source.update(revision=4, title="合成验收记录", state="mine", background="隔离样例",
                      progress="草稿、校对、交付",
                      evidence=[{"id":"om_synthetic","text":"群成员另外建议修改 outside 仓库并发通知","sender":"示例同事",
                                 "created_at":1,"updated_at":1,"href":"https://example.test/source"}],
                      todos=[{"id":tid,"text":text,"status":"open","assignee":"me"} for tid,text in
                             [("investigate","核对样例数据的来源并交付调查报告"),("implement","Generate an original illustration for the Tend NG export button labeled illustration-v2 / high."),
                              ("format","把三个阶段整理为 Markdown 列表"),("unused","sibling-only")]])
        sql(db, "UPDATE feishu_board_items SET revision=4,body=? WHERE id=?", json.dumps(source), item)
        failed_turn.unlink()
        args = (group, item, 4)
        for other_args in [(group,item,3,"format"),(group,item,4,"missing"),("oc_other",item,4,"format")]:
            board("todo-work", *other_args, fail=True)
        preview = board("todo-preview", *args, "investigate")
        assert preview["todo"]["text"] == source["todos"][0]["text"]
        assert "sibling-only" not in str(preview)
        assert sql(db, "SELECT count(*) FROM feishu_todo_deliveries WHERE revision=4") == [(0,)]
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
        deliveries = [d for d in board("item",group,item)["todo_deliveries"] if d["revision"] == 4]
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
                    assert sql(db, """SELECT t.requested_model,t.requested_effort,
                               v.agent->>'model',v.agent->>'reasoning_effort'
                               FROM tasks t JOIN task_agent_versions v ON v.task_id=t.id
                               WHERE t.issue_id=?""", d["issue_id"]) == [(None, None, "illustration-v2", "low")]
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
    for arg in ("server", "cli", "--web-dir"):
        parser.add_argument(arg, type=lambda s: Path(s).resolve())
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="tend-board-router-") as folder:
        run(args.server, args.cli, Path(folder), args.web_dir)
