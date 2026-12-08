"""Verify title history, navigation and lifecycle on both dedicated room providers."""
import json
from pathlib import Path
import sqlite3
import subprocess
from tempfile import TemporaryDirectory
import time
from urllib.request import Request, urlopen

from chat import wait_for
from fixture_sql import sql
from issue_feishu_groups import fixture_process_lifetime, runner_command
from telegram_issue_topics import Scenario, args_for_test, mention, telegram


def check(s, tg):
    # Real Feishu callbacks, with no Feishu private main-chat transport needed.
    mr, expose_review_rooms = s.mock_cq(111)
    groups = json.loads(s.feishu.read_text())
    groups.update(app_id="cli_group", intake={"bot_open_id":"ou_tend","verification_token":"fixture-token"})
    s.feishu.write_text(json.dumps(groups))
    (s.root/"realtime-group-mode").touch()
    sql(s.provider, "CREATE TABLE post_edits(id,text,time)")

    def feishu_callback(chat, text):
        moment = int(time.time()*1000)
        event = {"schema":"2.0","header":{"event_type":"im.message.receive_v1","app_id":"cli_group",
                 "token":"fixture-token","event_id":"fixture-external-room"},
                 "event":{"sender":{"sender_id":{"open_id":"ou_owner"},"sender_type":"user"},"message":{
                     "chat_id":chat,"chat_type":"group","message_id":"om_milestone_external",
                     "create_time":str(moment),"message_type":"text",
                     "content":json.dumps({"text":text}),
                     "mentions":[{"key":"@_user_1","name":"Tend","id":{"open_id":"ou_tend"}}]}}}
        req=Request(f"http://{s.address}/api/v1/feishu/group-events",data=json.dumps(event).encode(),
                    headers={"Content-Type":"application/json"})
        with urlopen(req,timeout=8) as res:
            assert json.load(res)=={}

    def feishu_binding(issue):
        return wait_for(lambda:s.cli("issue","feishu-group",issue),
                        lambda g:g["state"]=="active",timeout=12)

    def both(prompt, backlog=False):
        receipt = s.cli("issue","create",prompt,"--feishu-group","--telegram-topic","--category","implementation",
                        *(["--backlog"] if backlog else []))
        issue = receipt["issue_id"]
        f,t = feishu_binding(issue),s.topic(issue)
        return receipt,f["chat_id"],t["message_thread_id"]

    def titles(chat, thread):
        f = [(method, title) for method,title in sql(s.provider,
             "SELECT method,name FROM title_history WHERE chat=? ORDER BY rowid",chat)]
        t = [(method, title) for method, tid, title in tg.topic_calls if tid==thread
             and method in {"createForumTopic","editForumTopic"}]
        return f,t

    def last(chat, thread, left, right=None):
        right=left if right is None else right
        return wait_for(lambda:titles(chat,thread),
            lambda pair:all(rows and rows[-1][1]==want for rows,want in zip(pair,(left,right))),
            timeout=12)

    with s.start(feishu=True,github_cli="/bin/false",codebase_cli="/bin/false"):
        task,chat,thread=both("TG milestones",backlog=True)
        n,issue=task["short_number"],task["issue_id"]
        prefix=f"#{n} "
        plain=f"{prefix}TG milestones · Tend"
        assert last(chat,thread,plain)==([("POST",plain)],[("createForumTopic",plain)])
        wait_for(lambda:s.cli("issue","telegram-topic",issue)["navigation_pinned"],bool)
        _, nav=wait_for(lambda:s.find(f"Tend #{n} · TG milestones",thread=thread),bool)
        assert nav["disable_notification"] is True
        assert "https://tend.example/issues/"+str(n) in (nav.get("text") or nav["rich_message"]["markdown"])
        # Leave a registered, offline owner so start can queue the original task.
        subprocess.run(runner_command(s.args.runner, s.root, "--once"), env=s.env, check=True)
        sql(s.db, "UPDATE runners SET last_seen=0 WHERE id='demo-runner'")
        s.cli("issue","start",issue)
        wait_for(lambda:sql(s.db,"SELECT 1 FROM tasks WHERE issue_id=? AND status='awaiting_assignment'",issue),bool)
        assert titles(chat,thread)==([("POST",plain)],[("createForumTopic",plain)])

        with s.runner():
            wait_for(s.marker(issue,"running").exists,bool,timeout=15)
            wait_for(lambda:s.find("进行中",thread=thread),bool)
            s.marker(issue,"wait").touch()
            wait_for(lambda:sql(s.db,"SELECT 1 FROM tasks WHERE issue_id=? AND status='waiting'",issue),bool)
            wait_for(lambda:s.find("等待中",thread=thread),bool)
            assert titles(chat,thread)==([("POST",plain)],[("createForumTopic",plain)])

            parked=s.cli("issue","backlog",issue)
            last(chat,thread,"⏸ "+plain)
            for control in parked["stop_control_ids"]:
                wait_for(lambda:sql(s.db,"SELECT state FROM task_controls WHERE id=? AND state NOT IN ('pending','accepted')",control),bool)
            s.cli("issue","start",issue)
            last(chat,thread,plain)

            very_long="头部 " + "长度" * 115 + " 尾部"
            s.cli("issue","rename",issue,very_long)
            expected=[]
            for limit in (60,128):
                remaining=limit-len(prefix)-len(" · Tend")
                left=remaining//2
                right=remaining-left-1
                expected.append(prefix+very_long[:left]+"…"+very_long[-right:]+" · Tend")
            last(chat,thread,*expected)
            assert len(expected[0])==60 and len(expected[1])==128
            assert all(title.endswith("尾部 · Tend") for title in expected)

            # Agent rename travels through the Runner operation ledger.
            def stopped(iid):
                return not sql(s.db,"SELECT 1 FROM tasks WHERE issue_id=? AND status IN ('running','awaiting_assignment','reserved','awaiting_receipt','accepted')",iid)

            wait_for(lambda:stopped(issue),bool)
            s.cli("issue","message",issue,"TG agent rename")
            renamed=prefix+"Renamed by Owner · Tend"
            last(chat,thread,renamed)
            wait_for(lambda:stopped(issue),bool)

            # This Run closes both physical status bars. Explicit reopen again
            # uses the previous Telegram topic, not a new room.
            tg.topic_state_errors[("closeForumTopic",thread)] = "TOPIC_CLOSED"
            s.cli("issue","message",issue,"TG close")
            bubble,_=wait_for(lambda:s.find("TG PROGRESS BEFORE CLOSE",thread=thread),bool)
            bubble_id=bubble["message_id"]
            tg.hold_settlement.add(bubble_id)
            s.marker(issue,"close").touch()
            wait_for(lambda:sql(s.db,"SELECT 1 FROM issue_run_closures WHERE issue_id=? AND NOT completed",issue),bool)
            assert s.cli("issue","read",issue)["issue_state"] == "open"
            assert not tg.topics[thread]["closed"]
            s.marker(issue,"release-close").touch()
            wait_for(lambda:s.find("TG CLOSE FINAL",thread=thread),bool)
            wait_for(lambda:bubble_id in tg.settlement_attempts,bool)
            assert s.cli("issue","read",issue)["issue_state"] == "closed"
            assert titles(chat,thread)[1][-1][1] == renamed
            assert not tg.topics[thread]["closed"]
            tg.hold_settlement.remove(bubble_id)
            wait_for(lambda:s.find("本轮已结束",thread=thread),bool)
            wait_for(lambda:tg.topics[thread]["closed"],bool)
            last(chat,thread,"✓ "+renamed)
            assert ("closeForumTopic",thread,None) in tg.topic_calls

            # Replay a late report arrival at the Server ledger boundary,
            # after the original Run and the first provider close receipt.
            with sqlite3.connect(s.db) as db:
                db.execute("INSERT INTO runner_operations(id,runner_id,operation) VALUES('late-fixture-report','demo-runner','{}')")
                db.execute("INSERT INTO issue_reports(id,issue_id,summary) VALUES('late-fixture-report',?,'TG LATE REPORT')",(issue,))
            wait_for(lambda:s.find("TG LATE REPORT",thread=thread),bool)
            wait_for(lambda:tg.topics[thread]["closed"],bool)
            assert [method for method,tid,_ in tg.topic_calls if tid==thread and method in {"closeForumTopic","reopenForumTopic"}]==[
                "closeForumTopic","reopenForumTopic","closeForumTopic"]
            assert sql(s.db,"SELECT state FROM issues WHERE id=?",issue)==[("closed",)]
            tg.topic_state_errors[("reopenForumTopic",thread)] = "TOPIC_NOT_MODIFIED"
            s.cli("issue","reopen",issue,"Reopen isolated fixture")
            last(chat,thread,renamed)
            wait_for(lambda:not tg.topics[thread]["closed"],bool)
            assert ("reopenForumTopic",thread,None) in tg.topic_calls
            s.cli("issue","cancel",issue,"Finish isolated fixture")
            last(chat,thread,"× "+renamed)
            wait_for(lambda:tg.topics[thread]["closed"],bool)

            for condition in ("CI", "CQ"):
                receipt,fc,tt=both(f"TG wait {condition}",backlog=True)
                iid=receipt["issue_id"]
                expected=f"#{receipt['short_number']} TG wait {condition} · Tend"
                s.cli("issue","start",iid)
                wait_for(s.marker(iid,"running").exists,bool)
                s.marker(iid,"wait").touch()
                wait_for(lambda:sql(s.db,"SELECT 1 FROM tasks WHERE issue_id=? AND status='waiting'",iid),bool)
                assert titles(fc,tt)==([("POST",expected)],[("createForumTopic",expected)])
                s.cli("issue","cancel",iid,f"Finish {condition} fixture")

            for decision in ("attention", "clear by Web", "clear by Telegram"):
                prompt = f"TG {decision} milestone"
                receipt, fc, tt=both(prompt,backlog=True)
                num,iid=receipt["short_number"],receipt["issue_id"]
                normal=f"#{num} {prompt} · Tend"
                last(fc,tt,normal)
                s.cli("issue","start",iid)
                last(fc,tt,"🔴 "+normal)
                [(aid,)]=sql(s.db,"SELECT id FROM attentions WHERE issue_id=?",iid)
                if decision=="attention":
                    s.cli("issue","answer",iid,aid,"Resolve the fixture question")
                else:
                    text = "This fixture no longer needs a decision."
                    if decision == "clear by Telegram":
                        tg.room_input(tg.forum, 73, thread=tt, owner=False, text="Collaborator suggestion")
                        wait_for(lambda: sql(s.db, "SELECT local_id FROM telegram_issue_inbox WHERE issue=? AND provider_id=73", iid), bool)
                        assert sql(s.db, "SELECT cleared_by_message_id FROM attentions WHERE id=?", aid) == [(None,)]
                        last(fc, tt, "🔴 " + normal)
                        tg.room_input(tg.forum, 74, thread=tt, text=text)
                        [(message,)] = wait_for(lambda: sql(
                            s.db, "SELECT local_id FROM telegram_issue_inbox WHERE issue=? AND provider_id=74", iid), bool)
                    else:
                        message = s.cli("issue", "message", iid, text)["message_id"]
                    assert sql(s.db, "SELECT cleared_by_message_id FROM attentions WHERE id=?", aid) == [(message,)]
                    wait_for(lambda: sql(s.db, "SELECT status FROM tasks WHERE issue_id=?", iid),
                             lambda rows: rows == [("completed",)])
                last(fc,tt,normal)

            manual=s.cli("issue","create","Manually bound fixture","--backlog")
            mid=manual["issue_id"]
            s.cli("issue","feishu-group",mid,"bind","oc_rebind")
            feishu_binding(mid)
            feishu_callback("oc_multi","@_user_1 External Feishu milestone")
            _,external_f=s.number("External Feishu milestone")
            feishu_binding(external_f)
            external_room=-1009876
            title="@fixture_bot External Telegram milestone"
            tg.room_input(external_room,81,text=title,entities=mention(title))
            _,external_t=s.number(title)
            assert not s.topic(external_t)["dedicated"]

            retired=s.cli("issue","create","Retired work group","--backlog","--feishu-group")["issue_id"]
            retired_chat=feishu_binding(retired)["chat_id"]
            assert s.cli("issue","feishu-group",retired,"stop")["state"]=="stopped"
            # CQ discovery admits both live and historical dedicated rooms
            # for review. The live alias fences title writes at the physical room.
            prior_titles=titles(chat,thread)[0]
            rooms={chat,retired_chat,"oc_review"}
            (s.root/"review-members.json").write_text(json.dumps(dict.fromkeys(rooms,"joined")))
            expose_review_rooms(*sorted(rooms))
            s.cli("pr","link",mid,mr,"physical-review-alias")
            wait_for(lambda:s.cli("issue","feishu-group",mid)["review_groups"],
                     lambda rows:{r["chat_id"] for r in rows if r["state"]=="dormant" and r["mr_url"]==mr}==rooms,
                     timeout=32)
            assert s.cli("issue","feishu-group",retired)["state"]=="stopped"
            s.cli("issue","rename",issue,"Do not rename physical review alias")
            last(chat,thread,prior_titles[-1][1],f"× #{n} Do not rename physical review alias · Tend")
            for i, channel_issue in enumerate((mid,external_f,external_t)):
                s.cli("issue","rename",channel_issue,f"External title {i}")
                s.cli("issue","cancel",channel_issue,"External room must not change")
            # Another dedicated edit proves the same workers have observed the mutations.
            receipt,fc,tt=both("Dedicated sentinel",backlog=True)
            s.cli("issue","rename",receipt["issue_id"],"Updated sentinel")
            last(fc,tt,f"#{receipt['short_number']} Updated sentinel · Tend")
            assert not sql(s.provider,"SELECT chat,name FROM title_history WHERE method='PUT' AND chat IN ('oc_multi','oc_rebind','oc_review',?)",retired_chat)
            assert titles(chat,thread)[0]==prior_titles
            assert all(fields.get("chat_id") != external_room or not fields.get("disable_notification")
                       for _,fields in tg.requests)
            assert all(fields.get("chat_id") != external_room for fields in tg.edits)
            print("PASS dedicated titles, silent navigation, wait/park/decision milestones, rename, closure and external scope")


def rename_ordered_with_review_discovery(s):
    mr, expose = s.mock_cq(313)
    with s.start(feishu=True, github_cli="/bin/false", codebase_cli="/bin/false"):
        def dedicated(title):
            issue = s.cli("issue", "create", title, "--backlog", "--feishu-group")["issue_id"]
            group = wait_for(lambda: s.cli("issue", "feishu-group", issue), lambda row: row["state"] == "active")
            return issue, group["chat_id"]

        work, chat = dedicated("Dedicated before review")
        control, control_chat = dedicated("Unrelated dedicated room")
        review = s.cli("issue", "create", "MR under concurrent review", "--backlog")["issue_id"]
        (s.root / "review-members.json").write_text(json.dumps({chat: "joined"}))
        expose(chat)
        (s.root / f"hold-title-put-{chat}").touch()
        release = s.root / f"release-title-put-{chat}"
        try:
            s.cli("issue", "rename", work, "Concurrent review rename")
            wait_for((s.root / f"title-put-ready-{chat}").exists, bool)
            s.cli("pr", "link", review, mr, "review-title-race")
            wait_for((s.root / "cq-observed").exists, bool, timeout=14)
            # Other SQLite writes can complete while the provider CLI is held.
            s.cli("issue", "rename", control, "Independent edit during held PUT")
            assert s.cli("issue", "read", control)["title"] == "Independent edit during held PUT"
            time.sleep(1)
            assert not sql(s.db, "SELECT 1 FROM issue_group_bindings WHERE chat_id=? AND review_url=?", chat, mr)
            assert not sql(s.provider, "SELECT 1 FROM title_history WHERE chat=? AND method='PUT'", chat)
        finally:
            release.touch()
        at_request = s.root / f"review-aliases-at-title-put-{chat}"
        wait_for(at_request.exists, bool)
        assert json.loads(at_request.read_text()) == []
        wait_for(lambda: s.cli("issue", "feishu-group", review)["review_groups"],
                 lambda rows: len(rows) == 1 and rows[0]["state"] == "dormant" and rows[0]["chat_id"] == chat,
                 timeout=40)
        before = sql(s.provider, "SELECT name FROM title_history WHERE chat=? AND method='PUT'", chat)
        assert len(before) == 1 and "Concurrent review rename" in before[0][0]
        s.cli("issue", "rename", work, "Forbidden rename after review publication")
        s.cli("issue", "rename", control, "Control title still syncs")
        wait_for(lambda: sql(s.provider, "SELECT name FROM title_history WHERE chat=? AND method='PUT'", control_chat),
                 lambda rows: any("Control title still syncs" in title for title, in rows))
        assert sql(s.provider, "SELECT name FROM title_history WHERE chat=? AND method='PUT'", chat) == before
    print("PASS an in-flight title PUT precedes CQ publication without holding a SQLite write transaction")


def owner_rebind_waits_for_title(s):
    _, expose = s.mock_cq(333)
    expose()
    with s.start(feishu=True, github_cli="/bin/false", codebase_cli="/bin/false"), s.runner():
        wait_for(lambda: s.cli("runner", "list"), bool)
        issue = s.cli("issue", "create", "TG staged owner rebind", "--feishu-group")["issue_id"]
        wait_for(s.marker(issue, "rebind-ready").exists, bool)
        original = wait_for(lambda: s.cli("issue", "feishu-group", issue), lambda row: row["state"] == "active")
        chat = original["chat_id"]
        s.marker(issue, "requested-binding").write_text(chat)
        (s.root / f"hold-title-put-{chat}").touch()
        release = s.root / f"release-title-put-{chat}"
        try:
            s.cli("issue", "rename", issue, "Hold title during Owner bind")
            wait_for((s.root / f"title-put-ready-{chat}").exists, bool)
            assert s.cli("issue", "feishu-group", issue, "stop")["state"] == "stopped"
            manual = [s.args.cli, "issue", "feishu-group", issue, "bind", chat, "manual-bind-retry"]
            rejected = subprocess.run(manual, env=s.env, text=True, capture_output=True, timeout=8)
            assert rejected.returncode and "Feishu room is busy, retry the binding" in rejected.stderr
            assert not sql(s.db, "SELECT 1 FROM issue_group_operations WHERE id='manual-bind-retry'")
            s.marker(issue, "perform-rebind").touch()
            pending = s.marker(issue, "bind-operation")
            wait_for(pending.exists, bool)
            operation = pending.read_text()
            wait_for(lambda: sql(s.root / "runner.sqlite", "SELECT acknowledged FROM run_outbox WHERE id=?", operation),
                     lambda rows: rows == [(1,)])
            assert sql(s.db, """SELECT issue_id,action,chat_id FROM issue_group_pending_owner_commands
                                WHERE operation_id=?""", operation) == [(issue, "bind", chat)]
            assert not sql(s.db, "SELECT 1 FROM issue_group_operations WHERE id=?", operation)
        finally:
            release.touch()
        result = wait_for(lambda: s.cli("issue", "feishu-group", issue), lambda row: row["state"] == "active")
        assert result["chat_id"] == chat and result["binding_id"] != original["binding_id"]
        assert sql(s.db, "SELECT action,binding,error FROM issue_group_operations WHERE id=?", operation) == [
            ("bind", result["binding_id"], None)]
        assert not sql(s.db, "SELECT 1 FROM issue_group_pending_owner_commands WHERE operation_id=?", operation)
        assert s.cli(*manual[1:])["binding_id"] == result["binding_id"]
        s.marker(issue, "finish").touch()
    print("PASS acknowledged Owner bind resumes under its original ID, and a contended CLI bind can retry")


def ordered_completion(s):
    (s.root / "realtime-group-mode").touch()
    s.feishu.write_text(json.dumps({**json.loads(s.feishu.read_text()), "app_id": "cli_group",
                                    "intake": {"mode": "webhook", "bot_open_id": "ou_tend",
                                               "verification_token": "fixture-token"}}))
    with sqlite3.connect(s.provider) as db:
        db.executescript("""
            CREATE TABLE post_edits(id,text,time);
            CREATE TABLE delivery_order(kind, target, text);
            CREATE TRIGGER record_edit AFTER INSERT ON post_edits BEGIN
              INSERT INTO delivery_order VALUES('edit',NEW.id,NEW.text);
            END;
        """)

    def start():
        return s.start(feishu=True, github_cli="/bin/false", codebase_cli="/bin/false")

    def state():
        return s.cli("issue", "read", issue)["issue_state"]

    def board_stage():
        req = Request(f"http://{s.address}/api/v1/issues/{issue}/overview",
                      headers={"Authorization": f"Bearer {s.env['TEND_TOKEN']}"})
        with urlopen(req, timeout=5) as response:
            return json.load(response)["stage"]

    def progress(description):
        return wait_for(lambda: sql(s.provider, "SELECT id FROM messages WHERE chat=? AND text LIKE ?",
                                    chat, f"%Progress before {description}%"), bool)[0][0]

    def request_close(description):
        s.marker(issue, "request-" + description).touch()
        wait_for(lambda: sql(s.db, "SELECT run_id FROM issue_run_closures WHERE issue_id=? AND NOT completed",
                             issue), bool)
        assert state() == "open" and board_stage() == "in_progress"

    def complete_events(message):
        return sql(s.provider, """SELECT kind,target FROM delivery_order
                          WHERE (target=? AND kind='edit') OR (kind='title' AND target=?)
                          ORDER BY rowid""", message, chat)

    with start(), s.runner():
        initial = "TG ordered silent"
        receipt = s.cli("issue", "create", initial, "--feishu-group", "--telegram-topic",
                        "--category", "implementation")
        issue = receipt["issue_id"]
        chat = wait_for(lambda: s.cli("issue", "feishu-group", issue),
                        lambda row: row["state"] == "active")["chat_id"]
        topic = s.topic(issue)["message_thread_id"]
        sql(s.provider, """CREATE TRIGGER record_completion AFTER INSERT ON title_history
            WHEN NEW.method='PUT' AND NEW.name LIKE '✓ %' BEGIN
              INSERT INTO delivery_order VALUES('title',NEW.chat,NEW.name);
            END""")
        bubble = progress(initial)
        denied = s.root / "deny-navigation-edit"
        denied.write_text(bubble)
        request_close(initial)
        s.marker(issue, "stop-" + initial).touch()
        wait_for((s.root / f"progress-edit-denied-{bubble}").exists, bool)
        assert state() == "closed" and board_stage() == "done"
        assert complete_events(bubble) == []
        assert sql(s.db, "SELECT finished FROM issue_group_progress WHERE provider_id=?", bubble) == [(0,)]
        assert sql(s.provider, "SELECT text FROM messages WHERE id=?", bubble)[0][0].startswith("⏳ 正在处理")
        wait_for(lambda: s.tg.topics[topic]["closed"], bool)
        denied.unlink()
        wait_for(lambda: complete_events(bubble), lambda rows: ("title", chat) in rows)
        assert complete_events(bubble) == [("edit", bubble), ("title", chat)]
        assert [text.strip() for (text,) in sql(s.provider, "SELECT text FROM post_edits WHERE id=?", bubble)] == ["本轮已结束"]
        assert state() == "closed" and board_stage() == "done"

        followup = "TG ordered close"
        s.cli("issue", "message", issue, followup)
        bubble = progress(followup)
        wait_for(lambda: sql(s.provider, "SELECT name FROM title_history WHERE chat=? ORDER BY rowid DESC LIMIT 1",
                             chat), lambda rows: not rows[0][0].startswith("✓ "))
        request_close(followup)
        assert not any("TG ORDERED FINAL" in m["text"]
                       for m in s.cli("issue", "messages", issue)["messages"])
        blocked = s.root / f"fail-progress-edit-{bubble}"
        blocked.touch()
        s.marker(issue, "stop-" + followup).touch()
        wait_for((s.root / f"progress-edit-rejected-{bubble}").exists, bool)
        assert state() == "closed" and board_stage() == "done"
        assert any("TG ORDERED FINAL" in m["text"]
                   for m in s.cli("issue", "messages", issue)["messages"])
        wait_for(lambda: s.find("TG ORDERED FINAL", thread=topic), bool)
        assert complete_events(bubble) == [("title", chat)]

    # The destination gate survives a Server restart and the retry edits the
    # original message once. Other destinations and the board were not blocked.
    with start():
        assert state() == "closed" and board_stage() == "done"
        assert complete_events(bubble) == [("title", chat)]
        (s.root / f"lose-progress-edit-receipt-{bubble}").touch()
        (s.root / f"lose-title-receipt-{chat}").touch()
        blocked.unlink()
        final_title = wait_for(lambda: complete_events(bubble),
                               lambda rows: len(rows) == 3, timeout=28)
        assert final_title == [("title", chat), ("edit", bubble), ("title", chat)]
        wait_for(lambda: sql(s.db, """SELECT rename_attempt_title,synced_title FROM issue_group_bindings
                                      WHERE issue_id=? AND state='active'""", issue),
                 lambda rows: rows and rows[0][0] is None and rows[0][1].startswith("✓ "))
        assert complete_events(bubble) == [("title", chat), ("edit", bubble), ("title", chat)]
        assert len(sql(s.provider, "SELECT id FROM messages WHERE chat=? AND text LIKE '%TG ORDERED FINAL%'",
                       chat)) == 1
        assert sql(s.db, """SELECT count(*) FROM issue_activity
                             WHERE issue_id=? AND task_id IS NULL AND current='closed'""", issue) == [(2,)]
    print("PASS stopped silent closure and reopened reply before each destination's completed title, with Feishu restart retry")


def reopened_after_lost_title(s):
    (s.root / "realtime-group-mode").touch()
    s.feishu.write_text(json.dumps({**json.loads(s.feishu.read_text()), "app_id": "cli_group",
                                    "intake": {"mode": "webhook", "bot_open_id": "ou_tend",
                                               "verification_token": "fixture-token"}}))
    sql(s.provider, "CREATE TABLE post_edits(id,text,time)")

    def start(enabled):
        return s.start(feishu=enabled, github_cli="/bin/false", codebase_cli="/bin/false")

    def names():
        return [title for (title,) in sql(s.provider,
            "SELECT name FROM title_history WHERE chat=? ORDER BY rowid", chat)]

    def ledger():
        return sql(s.db, "SELECT synced_title,rename_attempt_title FROM issue_group_bindings WHERE chat_id=?", chat)

    with s.runner():
        with start(True):
            description = "TG ordered silent"
            receipt = s.cli("issue", "create", description, "--feishu-group", "--category", "implementation")
            issue = receipt["issue_id"]
            chat = wait_for(lambda: s.cli("issue", "feishu-group", issue),
                            lambda row: row["state"] == "active")["chat_id"]
            plain = f"#{receipt['short_number']} {description} · Tend"
            hold = s.root / f"hold-title-after-loss-{chat}"
            hold.touch()
            (s.root / f"lose-title-receipt-{chat}").touch()
            s.marker(issue, "request-" + description).touch()
            s.marker(issue, "stop-" + description).touch()
            wait_for((s.root / f"title-loss-applied-{chat}").exists, bool)
            assert names() == [plain, "✓ " + plain]
            assert ledger() == [(plain, "✓ " + plain)]

        # The actual follow-up starts while the Feishu worker is unavailable.
        with start(False):
            s.cli("issue", "message", issue, "TG ordered close")
            wait_for(lambda: s.cli("issue", "read", issue)["issue_state"], lambda state: state == "open")
            assert ledger() == [(plain, "✓ " + plain)]
        hold.unlink()
        with start(True):
            wait_for(ledger, lambda rows: rows == [(plain, None)])
            assert names() == [plain, "✓ " + plain, plain]
            assert s.cli("issue", "read", issue)["issue_state"] == "open"
    print("PASS lost Feishu completion title is undone once after reopen and Server restart")


def feishu_edit_limits_and_removal(s):
    (s.root / "realtime-group-mode").touch()
    s.feishu.write_text(json.dumps({**json.loads(s.feishu.read_text()), "app_id": "cli_group",
                                    "intake": {"mode": "webhook", "bot_open_id": "ou_tend",
                                               "verification_token": "fixture-token"}}))
    sql(s.provider, "CREATE TABLE post_edits(id,text,time)")
    with s.start(feishu=True, github_cli="/bin/false", codebase_cli="/bin/false"), s.runner():
        for removal in (230110, 230011):
            description = "TG ordered silent"
            receipt = s.cli("issue", "create", description, "--feishu-group", "--category", "implementation")
            issue = receipt["issue_id"]
            chat = wait_for(lambda: s.cli("issue", "feishu-group", issue),
                            lambda g: g["state"] == "active")["chat_id"]
            [(bubble,)] = wait_for(lambda: sql(s.provider, "SELECT id FROM messages WHERE chat=? AND text LIKE '%Progress before TG ordered silent%'", chat), bool)
            limit = s.root / f"limit-progress-edits-{bubble}"
            limit.touch()
            s.marker(issue, "request-" + description).touch()
            s.marker(issue, "stop-" + description).touch()
            wait_for((s.root / f"progress-edit-denied-{bubble}").exists, bool)
            assert s.cli("issue", "read", issue)["issue_state"] == "closed"
            assert sql(s.db, "SELECT finished FROM issue_group_progress WHERE provider_id=?", bubble) == [(0,)]
            assert sql(s.provider, "SELECT text FROM messages WHERE id=?", bubble)[0][0].startswith("⏳ 正在处理")
            def completed_titles():
                return sql(s.provider, "SELECT 1 FROM title_history WHERE chat=? AND name LIKE '✓ %'", chat)

            assert not completed_titles()
            (s.root / f"remove-progress-{bubble}").write_text(str(removal))
            limit.unlink()
            wait_for(completed_titles, bool)
            assert completed_titles() == [(1,)]
            assert not sql(s.provider, "SELECT 1 FROM messages WHERE id=?", bubble)
            assert sql(s.db, "SELECT finished FROM issue_group_progress WHERE provider_id=?", bubble) == [(1,)]
    print("PASS Feishu edit-count limit preserves live progress; deletion and recall settle it")


def telegram_completion_receipts(s):
    tg = s.tg

    def unknown(issue):
        return s.cli("issue", "telegram-topic", issue)["unconfirmed_deliveries"]

    def pending(thread):
        wait_for(lambda: s.find("本话题有未确认的消息", thread=thread), bool)
        assert not tg.topics[thread]["name"].startswith("✓ ")
        assert not tg.topics[thread]["closed"]

    def complete(thread):
        wait_for(lambda: tg.topics[thread]["closed"], bool)
        assert tg.topics[thread]["name"].startswith("✓ ")

    def found(needle, thread):
        return wait_for(lambda: s.find(needle, thread=thread), bool)[0]["message_id"]

    with s.runner():
        with s.start():
            description = "TG ordered silent"
            tg.drop_text_once.add("Progress before " + description)
            receipt = s.cli("issue", "create", description, "--telegram-topic", "--category", "implementation")
            issue = receipt["issue_id"]
            thread = s.topic(issue)["message_thread_id"]
            original = found("Progress before " + description, thread)
            s.marker(issue, "request-" + description).touch()
            s.marker(issue, "stop-" + description).touch()
            pending(thread)
            assert s.cli("issue", "read", issue)["issue_state"] == "closed"
            [row] = unknown(issue)
            assert row["kind"] == "progress"
            run = row["run_id"]
        with s.start():
            assert unknown(issue) == [row]
            pending(thread)
            args = ("reconcile", "progress", run, "received", str(original), "restore-progress")
            assert s.cli("issue", "telegram-topic", issue, *args) == {"resolved": True}
            assert found("本轮已结束", thread) == original
            complete(thread)
            assert s.cli("issue", "telegram-topic", issue, *args) == {"resolved": True}
            assert not unknown(issue)
            assert [edit["text"] for edit in tg.edits if edit["message_id"] == original] == ["本轮已结束"]

            tg.drop_text_once.add("TG CLOSE FINAL")
            s.cli("issue", "message", issue, "TG close")
            found("TG PROGRESS BEFORE CLOSE", thread)
            s.marker(issue, "close").touch()
            s.marker(issue, "release-close").touch()
            final = found("TG CLOSE FINAL", thread)
            pending(thread)
            assert s.cli("issue", "read", issue)["issue_state"] == "closed"
            [part] = unknown(issue)
            assert part["kind"] == "part" and part["part"] == 0 and "TG CLOSE FINAL" in part["preview"]
            assert sql(s.db, "SELECT state FROM telegram_issue_parts WHERE seq=? ORDER BY part",
                       part["delivery_id"]) == [("uncertain",), ("sent",)]
            other = s.cli("issue", "create", "Another Topic", "--telegram-topic", "--backlog")["issue_id"]
            other_thread = s.topic(other)["message_thread_id"]
            [other_nav] = wait_for(lambda: sql(s.db,
                "SELECT nav_id FROM telegram_issue_topics WHERE issue_id=? AND nav_id IS NOT NULL", other), bool)[0]

        with s.start():
            assert unknown(issue) == [part]
            pending(thread)
            args = ("reconcile", "part", str(part["delivery_id"]), "0", "received", str(final), "restore-part")
            denied = subprocess.run([s.args.cli, "issue", "telegram-topic", other, *args],
                                    env=s.env, capture_output=True, timeout=10)
            assert denied.returncode != 0 and b"no matching unconfirmed delivery" in denied.stderr, denied.stderr
            for evidence, error in (
                (str(other_nav), b"already mapped"),
                (f"https://t.me/c/1234567890/{other_thread}/{final}", b"does not match"),
                (f"https://t.me/c/7654321/{thread}/{final}", b"does not match"),
            ):
                rejected = subprocess.run([s.args.cli, "issue", "telegram-topic", issue, *args[:-2], evidence, args[-1]],
                                          env=s.env, capture_output=True, timeout=10)
                assert rejected.returncode != 0 and error in rejected.stderr, rejected.stderr
                assert unknown(issue) == [part] and not tg.topics[thread]["closed"]
            link = f"https://t.me/c/1234567890/{final}?thread={thread}&single"
            assert s.cli("issue", "telegram-topic", issue, *args[:-2], link, args[-1]) == {"resolved": True}
            assert s.cli("issue", "telegram-topic", issue, *args[:-2], link, args[-1]) == {"resolved": True}
            complete(thread)
            assert not unknown(issue)
            assert not tg.topics[other_thread]["closed"]
            assert sql(s.db, "SELECT state FROM telegram_issue_parts WHERE seq=? ORDER BY part",
                       part["delivery_id"]) == [("sent",), ("sent",)]
            assert sum("TG CLOSE FINAL" in (text or "") for text in tg.initial_text.values()) == 1

        with s.start():
            desc = "TG ordered close"
            tg.drop_before_text_once.update({"Progress before " + desc, "TG ORDERED FINAL"})
            receipt = s.cli("issue", "create", desc, "--telegram-topic", "--category", "implementation")
            missing = receipt["issue_id"]
            thread = s.topic(missing)["message_thread_id"]
            wait_for(lambda: unknown(missing), bool)
            s.marker(missing, "request-" + desc).touch()
            s.marker(missing, "stop-" + desc).touch()
            progress, part = wait_for(lambda: unknown(missing), lambda rows: len(rows) == 2)
            pending(thread)
            assert s.find("Progress before " + desc, thread=thread) is None
            assert s.find("TG ORDERED FINAL", thread=thread) is None
            absent = ("reconcile", "progress", progress["run_id"], "absent", "absent-progress")
            retry = ("reconcile", "part", str(part["delivery_id"]), str(part["part"]), "retry", "retry-part")
            assert s.cli("issue", "telegram-topic", missing, *absent) == {"resolved": True}
            assert not tg.topics[thread]["closed"]
            assert s.cli("issue", "telegram-topic", missing, *retry) == {"resolved": True}
            found("TG ORDERED FINAL", thread)
            complete(thread)
            assert s.cli("issue", "telegram-topic", missing, *retry) == {"resolved": True}
            assert sum("TG ORDERED FINAL" in (text or "") for text in tg.initial_text.values()) == 1
    print("PASS Telegram lost progress and multipart receipts block only their Topic and reconcile after restart")


def telegram_legacy_progress_upgrade(s, *, paused=False):
    tg = s.tg
    description = "TG ordered silent"
    current = s.args.server
    original_config = s.channels.read_text()
    with s.runner():
        s.args.server = s.args.schema_124_server
        try:
            with s.start():
                assert sql(s.db, "PRAGMA user_version") == [(124,)]
                tg.drop_text_once.add("Progress before " + description)
                receipt = s.cli("issue", "create", description, "--telegram-topic", "--category", "implementation")
                issue = receipt["issue_id"]
                thread = s.topic(issue)["message_thread_id"]
                bubble = wait_for(lambda: s.find("Progress before " + description, thread=thread), bool)[0]["message_id"]
                [(run, fenced, finished, provider)] = sql(s.db,
                    "SELECT run,fenced,finished,provider_id FROM telegram_issue_progress WHERE issue=?", issue)
                assert (fenced, finished, provider) == (1, 1, None)
                if paused:
                    assert s.cli("issue", "telegram-topic", issue, "stop")["state"] == "stopped"
            if paused:
                config = json.loads(original_config)
                del config["telegram"]["forum_chat_id"]
                s.channels.write_text(json.dumps(config))
                # Use the original Server's supported configuration path so
                # even the persisted Forum is absent at migration time.
                with s.start():
                    wait_for(lambda: sql(s.db, "SELECT chat_id FROM telegram_forum"), lambda rows: not rows)
        finally:
            s.args.server = current
        if paused:
            with s.start():
                assert sql(s.db, "PRAGMA user_version") == [(128,)]
                paused_topic = s.cli("issue", "telegram-topic", issue)
                assert paused_topic["state"] == "stopped" and "unconfirmed_deliveries" not in paused_topic
                assert not sql(s.db, "SELECT chat_id FROM telegram_forum")
                assert sql(s.db, "SELECT send_unconfirmed FROM telegram_issue_progress WHERE run=?", run) == [(1,)]
                assert not tg.topics[thread]["closed"]
            s.channels.write_text(original_config)
        with s.start():
            assert sql(s.db, "PRAGMA user_version") == [(128,)]
            if paused:
                restored = s.cli("issue", "telegram-topic", issue, "create")
                assert restored["state"] == "active" and restored["message_thread_id"] == thread
            topic = s.topic(issue)
            assert topic["message_thread_id"] == thread
            internal = -tg.forum - 1_000_000_000_000
            assert topic["topic_url"] == f"https://t.me/c/{internal}/{thread}"
            assert s.cli("issue", "read", issue)["issue_state"] == "open"
            assert topic["unconfirmed_deliveries"][0]["run_id"] == run
            s.marker(issue, "request-" + description).touch()
            s.marker(issue, "stop-" + description).touch()
            wait_for(lambda: s.find("本话题有未确认的消息", thread=thread), bool)
            assert sql(s.db, "SELECT run_id,completed FROM issue_run_closures WHERE issue_id=?", issue) == [(run, 1)]
            assert not tg.topics[thread]["closed"] and not tg.topics[thread]["name"].startswith("✓ ")
            link = f"https://t.me/c/{internal}/{thread}/{bubble}"
            assert s.cli("issue", "telegram-topic", issue, "reconcile", "progress", run, "received", link) == {"resolved": True}
            wait_for(lambda: tg.topics[thread]["closed"], bool)
            assert tg.topics[thread]["name"].startswith("✓ ")
            assert s.find("本轮已结束", thread=thread)[0]["message_id"] == bubble
            assert [f["text"] for f in tg.edits if f["message_id"] == bubble] == ["本轮已结束"]
    print(f"PASS v124 online Server upgrade preserves uncertain progress of the same live Runner/Run/Topic (paused={paused})")


def main():
    args=args_for_test(__doc__, schema124=True)
    with TemporaryDirectory(prefix="tend-room-milestones-") as path, telegram() as tg, fixture_process_lifetime() as fds:
        check(Scenario(args,Path(path),tg,fds),tg)
    with TemporaryDirectory(prefix="tend-room-completion-") as path, telegram() as tg, fixture_process_lifetime() as fds:
        ordered_completion(Scenario(args, Path(path), tg, fds))
    with TemporaryDirectory(prefix="tend-room-lost-title-") as path, telegram() as tg, fixture_process_lifetime() as fds:
        reopened_after_lost_title(Scenario(args, Path(path), tg, fds))
    with TemporaryDirectory(prefix="tend-feishu-edit-codes-") as path, telegram() as tg, fixture_process_lifetime() as fds:
        feishu_edit_limits_and_removal(Scenario(args, Path(path), tg, fds))
    with TemporaryDirectory(prefix="tend-topic-receipts-") as path, telegram() as tg, fixture_process_lifetime() as fds:
        telegram_completion_receipts(Scenario(args, Path(path), tg, fds))
    with TemporaryDirectory(prefix="tend-feishu-title-race-") as path, telegram() as tg, fixture_process_lifetime() as fds:
        rename_ordered_with_review_discovery(Scenario(args,Path(path),tg,fds,forum=False))
    with TemporaryDirectory(prefix="tend-feishu-owner-bind-") as path, telegram() as tg, fixture_process_lifetime() as fds:
        owner_rebind_waits_for_title(Scenario(args,Path(path),tg,fds,forum=False))
    if args.schema_124_server:
        with TemporaryDirectory(prefix="tend-topic-online-upgrade-") as path, telegram() as tg, fixture_process_lifetime() as fds:
            telegram_legacy_progress_upgrade(Scenario(args, Path(path), tg, fds))
        with TemporaryDirectory(prefix="tend-paused-topic-upgrade-") as path, telegram() as tg, fixture_process_lifetime() as fds:
            tg.forum = -1_012_345_678_901
            telegram_legacy_progress_upgrade(Scenario(args, Path(path), tg, fds), paused=True)


if __name__ == "__main__":
    main()
