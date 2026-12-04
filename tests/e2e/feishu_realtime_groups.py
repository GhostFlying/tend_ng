"""Run Feishu callbacks, group outbox, native progress and entry shortcuts end to end."""
import argparse
import json
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from chat import server, wait_for
from fixture_sql import sql
from issue_chat import free_port, prepare
from issue_feishu_groups import fixture_process_lifetime, reply_placement, running_runner, setup_provider


def run(args, root, pass_fds, *, rereview=False):
    address = free_port()
    prepare(root, free_port())
    env, provider, groups = setup_provider(root, address)
    groups.write_text(json.dumps({**json.loads(groups.read_text()), "app_id": "cli_group",
        "intake": {"mode":"webhook", "bot_open_id": "ou_tend", "verification_token": "fixture-token"}}))
    channels = root / "channels.json"
    channels.write_text(json.dumps({"feishu":{"cli":str(root / "fixture-lark"), "profile":"fixture-user",
        "app_id":"cli_group","owner_open_id":"ou_owner","chat_id":"oc_main","event_mode":"poll"}}))
    (root / "realtime-group-mode").touch()
    db = root / "server.sqlite"
    with sqlite3.connect(provider) as conn:
        conn.executescript("""
            CREATE TABLE reactions(target PRIMARY KEY,id UNIQUE);
            CREATE TABLE reaction_calls(method,target,path,params);
            CREATE TABLE post_edits(id,text,time);
        """)

    def start():
        return server(args.server, root, env, listen=address, feishu_groups_config=groups,
                      main_channels_config=channels, web_origin="https://tend.example", pass_fds=pass_fds)

    def cli(*words):
        return json.loads(subprocess.check_output([args.cli, *words], env=env, timeout=10))

    def event(kind, fields, key):
        return {"schema":"2.0","header":{"event_type":kind,"token":"fixture-token",
                "app_id":"cli_group","event_id":key},"event":fields}

    def callback(body, status=200):
        request = Request(f"http://{address}/api/v1/feishu/group-events", data=json.dumps(body).encode(),
                          headers={"Content-Type": "application/json"})
        try:
            with urlopen(request, timeout=8) as response:
                assert response.status == status
                return json.load(response)
        except HTTPError as error:
            assert error.code == status, (error.code, error.read())

    def incoming(chat, mid, text, *, sender="ou_owner", kind="user", mention=False, parent=None, thread=None, dm=False):
        when = int(time.time()*1000)
        with sqlite3.connect(provider) as conn:
            conn.execute("INSERT OR IGNORE INTO messages VALUES(?,?,?,?,'Fixture',?,?,?)",
                         (mid,when,kind,sender,text,parent,chat))
            if thread:
                conn.execute("INSERT OR IGNORE INTO message_meta VALUES(?,?)",
                             (mid, json.dumps({"thread_id": thread})))
        mentions = [{"key":"@_user_1","name":"Tend","id":{"open_id":"ou_tend"}}] if mention else []
        return event("im.message.receive_v1", {
            "sender":{"sender_type":kind,"sender_id":{"open_id":sender}},
            "message":{"message_id":mid,"chat_id":chat,"chat_type":"p2p" if dm else "group",
                       "message_type":"text","create_time":str(when),"mentions":mentions,"parent_id":parent,
                       "root_id":parent,"thread_id":thread,
                       "content":json.dumps({"text":text})},
        }, f"event-{mid}")

    def bound(number):
        wait_for(lambda: sql(db, "SELECT issue_id FROM issue_short_numbers WHERE number=?", number), bool)
        group = wait_for(lambda: cli("issue", "feishu-group", f"#{number}"),
                         lambda g: g["state"] == "active", timeout=7)
        assert group["group_url"].endswith("openChatId=" + group["chat_id"])
        return group

    def verified_singleton(group):
        wait_for(lambda: sql(db, "SELECT single_human FROM issue_group_bindings WHERE id=?", group["binding_id"]),
                 lambda rows: rows == [(1,)])

    def card(group, number):
        [(content,)] = wait_for(lambda: sql(provider, "SELECT text FROM messages WHERE chat='oc_main' AND text LIKE ?",
                                        f'%**Issue #{number}**%'), bool, timeout=10)
        assert group["group_url"] in content
        assert '+ 新建会话群' in content and 'new_issue_group' in content

    def live(chat, description, prefix):
        [(mid, parent)] = wait_for(lambda: sql(provider,
            "SELECT id,parent FROM messages WHERE chat=? AND text LIKE ?", chat, f'%{prefix} {description}%'),
            bool, timeout=8)
        return mid, parent

    def allow(issue, name):
        (root / f"{issue}-{name}").touch()

    def assert_no_main_input():
        assert not sql(db, "SELECT id FROM chat_messages WHERE chat_id='main' AND text LIKE '/new%'")

    def group_intake_latency(body, mid):
        begin = time.monotonic()
        assert callback(body) == {}
        assert sql(db, "SELECT count(*) FROM issue_group_inbox WHERE provider_id=?", mid) == [(1,)]
        assert time.monotonic() - begin < 1.0, "callback did not durably ingest in under a second"

    def new_menu(key):
        return event("application.bot.menu_v6", {"event_key":"tend:new_issue",
                     "operator":{"operator_id":{"open_id":"ou_owner"}}}, key)

    if rereview:
        counts = root / "group-counts.json"
        (root / "hold-create-receipt").touch()
        (root / "hold-count-oc_group2").touch()
        with start():
            cli("issue", "create", "Replayed group create", "replayed-create", "--backlog", "--feishu-group")
            wait_for(lambda: sql(provider, "SELECT key FROM creations"), bool)
            assert sql(db, "SELECT state,chat_id,membership_generation FROM issue_group_bindings") == [("pending",None,0)]
            counts.write_text('{"user_count":2}')
            callback(event("im.chat.member.user.added_v1", {"chat_id":"oc_group2","users":[{"open_id":"ou_peer"}]}, "unbound-join"))
        (root / "hold-create-receipt").unlink()
        with start():
            group = bound(1)
            chat = group["chat_id"]
            wait_for((root / f"count-in-flight-{chat}").exists, bool)
            group_intake_latency(incoming(chat, "om_replayed_room", "Ordinary owner message in the recovered room"),
                                 "om_replayed_room")
            assert sql(db, """SELECT q.urgent,b.single_human FROM issue_group_unassigned q
                              JOIN issue_group_inbox f USING(local_id)
                              JOIN issue_group_bindings b ON b.id=f.binding
                              WHERE f.provider_id='om_replayed_room'""") == [(0,0)]
            (root / f"release-count-{chat}").touch()
        incoming(chat, "om_departed_peer", "Plain message from the departing member", sender="ou_peer")
        counts.write_text('{"user_count":1}')
        time.sleep(1.05)
        with start():
            actual = wait_for(lambda: sql(db, """SELECT q.urgent,f.is_owner,b.single_human,f.sent_ms<b.membership_observed_ms
                  FROM issue_group_unassigned q JOIN issue_group_inbox f USING(local_id)
                  JOIN issue_group_bindings b ON b.id=f.binding WHERE f.provider_id='om_departed_peer'"""), bool)
            assert actual == [(0,0,1,1)], actual

            (root / "entry-offline-2").touch()
            callback(incoming("oc_main", "om_rereview_dm", "/new", dm=True))
            created = bound(2)
            wait_for((root / "entry-offline-seen").exists, bool)
        (root / "entry-offline-2").unlink()
        (root / "slow-entry-pagination").touch()
        with sqlite3.connect(db) as conn:
            conn.execute("UPDATE issue_group_entries SET notice_started=unixepoch()-3601,notice_retry_at=0 WHERE issue_id=?",
                         (created["issue_id"],))
        with sqlite3.connect(provider) as conn:
            conn.executemany("INSERT INTO messages VALUES(?,?,'user','ou_owner','Owner','Routine history',NULL,'oc_main')",
                             [(f"om_rereview_page_{n}", int(time.time()*1000)-60_000+n) for n in range(100)])
        with start():
            wait_for(lambda: sql(db,"SELECT notice_scan->>'page' FROM issue_group_entries WHERE issue_id=?",
                                 created["issue_id"]), lambda rows: rows == [("50",)])
        with start():
            card(created, 2)
            notice = wait_for(lambda: sql(db,"SELECT notice_generation,notice_id,notice_scan FROM issue_group_entries WHERE issue_id=?",
                                           created["issue_id"]), lambda rows: rows and rows[0][1])
            assert notice[0][0] == 1 and notice[0][2] is None
            calls = [json.loads(line) for line in (root / "entry-page-calls").read_text().splitlines()]
            assert calls[0][0] == 0 and sum(offset == 0 for offset, *_ in calls) == 1, calls
            assert {row[0] for row in calls} == {0,50,100} and len({tuple(row[1:]) for row in calls}) == 1, calls
            assert sql(db,"SELECT count(*) FROM issues") == [(2,)]

        # A first successful create receipt, not just an idempotent replay,
        # may be delayed while the new room already receives membership events.
        next_chat = "oc_group4"
        (root / "delay-group-create-receipt").touch()
        (root / f"hold-count-{next_chat}").touch()
        with start():
            cli("issue", "create", "Delayed first create", "delayed-create", "--backlog", "--feishu-group")
            wait_for((root / "group-create-receipt-waiting").exists, bool)
            assert sql(db, "SELECT state,chat_id FROM issue_group_bindings WHERE chat_id IS NULL") == [("pending",None)]
            counts.write_text('{"user_count":2}')
            callback(event("im.chat.member.user.added_v1", {"chat_id":next_chat,"users":[{"open_id":"ou_peer"}]}, "join-before-create-receipt"))
            (root / "release-group-create-receipt").touch()
            created = bound(3)
            assert created["chat_id"] == next_chat
            wait_for((root / f"count-in-flight-{next_chat}").exists, bool)
            group_intake_latency(incoming(next_chat, "om_before_membership", "Ordinary owner message"), "om_before_membership")
            assert sql(db, """SELECT q.urgent,b.single_human FROM issue_group_unassigned q
                       JOIN issue_group_inbox f USING(local_id) JOIN issue_group_bindings b ON b.id=f.binding
                       WHERE f.provider_id='om_before_membership'""") == [(0,0)]
            (root / f"release-count-{next_chat}").touch()
            (root / "delay-group-create-receipt").unlink()
            (root / "entry-offline-seen").unlink()
            (root / "entry-offline-4").touch()
            callback(new_menu("slow-menu-dm-bootstrap"))
            menu_group = bound(4)
            wait_for((root / "entry-offline-seen").exists, bool)
        (root / "entry-offline-4").unlink()
        (root / "delay-entry-dm-resolution").touch()
        (root / "entry-page-calls").unlink()
        with sqlite3.connect(db) as conn:
            conn.execute("UPDATE issue_group_entries SET notice_started=unixepoch()-3601,notice_retry_at=0 WHERE issue_id=?",
                         (menu_group["issue_id"],))
        with start():
            wait_for(lambda: sql(db, "SELECT notice_scan->>'chat',notice_scan->>'page' FROM issue_group_entries WHERE issue_id=?",
                                 menu_group["issue_id"]), lambda rows: rows == [("oc_main","")])
        with start():
            card(menu_group, 4)
            wait_for(lambda: sql(db, "SELECT notice_generation,notice_id FROM issue_group_entries WHERE issue_id=?",
                                 menu_group["issue_id"]), lambda rows: rows and rows[0][0] == 1 and rows[0][1])
            calls = [json.loads(line) for line in (root / "entry-page-calls").read_text().splitlines()]
            assert [row[0] for row in calls] == [0,50,100] and len({tuple(row[1:]) for row in calls}) == 1, calls
            assert sql(provider, "SELECT count(*) FROM calls WHERE path='/open-apis/im/v1/chat_p2p/batch_query'") == [(1,)]
            assert sql(db, "SELECT count(*) FROM issues") == [(4,)]

        print("PASS create replay and first-receipt membership, departed-peer history and restart-safe DM bootstrap and pagination")
        return

    menu = new_menu("menu-1")
    click = event("card.action.trigger", {"action":{"value":{"tend_action":"new_issue_group"}},
        "operator":{"open_id":"ou_owner"}}, "card-1")
    with running_runner(args.runner, root, env, pass_fds=pass_fds):
        with start():
            wait_for(lambda: sql(db, "SELECT id FROM runners"), bool)
            callback({**menu,"header":{**menu["header"],"token":"incorrect"}}, 403)
            callback({**menu,"header":{**menu["header"],"app_id":"cli_wrong"}}, 403)
            assert callback({**menu,"event":{**menu["event"],"operator":{"operator_id":{"open_id":"ou_other"}}}}) == {}
            assert not sql(db, "SELECT id FROM issues")
            assert callback(menu) == callback(menu) == {}
            group = bound(1)
            issue, chat = group["issue_id"], group["chat_id"]
            card(group, 1)
            assert not sql(db, "SELECT id FROM tasks")
            assert sql(db, "SELECT title FROM issues") == [("新会话",)]

            (root / "lose-add-reaction").touch()
            body = incoming(chat,"om_single","RT single")
            group_intake_latency(body,"om_single")
            assert callback(body) == {}
            assert sql(db, "SELECT title,objective FROM issues") == [("RT single","RT single")]
            assert sql(db, "SELECT count(*) FROM tasks WHERE issue_id=?", issue) == [(1,)]
            progress, parent = live(chat,"RT single","RT FIRST")
            assert parent == "om_single"
            assert reply_placement(provider, progress) == [("om_single", 0, None)]
            allow(issue, "advance")
            assert live(chat,"RT single","RT LATEST")[0] == progress
            wait_for(lambda: sql(db, "SELECT applied FROM issue_group_reactions x JOIN issue_group_inbox f"
                                    " ON f.local_id=x.local_id WHERE f.provider_id='om_single'"),
                     lambda rows: rows == [(1,)], timeout=8)
            assert sql(provider, "SELECT count(*) FROM reaction_calls WHERE method='POST' AND target='om_single'") == [(1,)]
            assert sql(provider, "SELECT id FROM reactions WHERE target='om_single'")

            verified_singleton(group)
            steer = incoming(chat,"om_steer","RT steer",parent="om_single")
            group_intake_latency(steer,"om_steer")
            wait_for((root / f"{issue}-steered").exists, bool)
            wait_for(lambda: sql(provider, "SELECT id FROM reactions WHERE target='om_steer'"), bool, timeout=7)
            (root / "lose-remove-reaction").touch()
            allow(issue, "finish")
            final, parent = live(chat,"RT single","RT FINAL")
            assert final != progress and parent == "om_steer"
            assert reply_placement(provider, final) == [("om_steer", 0, None)]
            wait_for(lambda: sql(db, "SELECT finished FROM issue_group_reactions ORDER BY local_id"),
                     lambda rows: rows == [(1,), (1,)], timeout=10)
            assert not sql(provider, "SELECT * FROM reactions")
            assert sql(provider, "SELECT count(*) FROM reaction_calls WHERE method='DELETE'") == [(2,)]
            assert sql(db, "SELECT provider_id,finished FROM issue_group_progress WHERE binding=?", group["binding_id"]) == [(progress,1)]
            assert sql(db, "SELECT reply_id FROM issue_group_outbox WHERE provider_id=?", final) == [("om_steer",)]
            assert sql(provider, "SELECT count(*) FROM posts JOIN messages USING(id) WHERE chat=?", chat) == [(2,)]
            assert "本轮已结束" in sql(provider,"SELECT text FROM messages WHERE id=?",progress)[0][0]

            [(local,)] = sql(db, "SELECT local_id FROM issue_group_inbox WHERE provider_id='om_steer'")
            sent = cli("issue", "message", "#1", "Reply from the Issue CLI", "fixture-cli-quote", "--reply-to", local)
            [(quoted,)] = wait_for(lambda: sql(db, "SELECT provider_id FROM issue_group_outbox WHERE source=? AND provider_id IS NOT NULL",
                                            sent["message_id"]), bool)
            assert reply_placement(provider, quoted) == [("om_steer", 0, None)]

            assert callback(click)["toast"]["type"] == "success"
            assert callback(click)["toast"]["type"] == "success"
            second = bound(2)
            card(second, 2)
            assert not sql(db, "SELECT id FROM tasks WHERE issue_id=?", second["issue_id"])
            assert sql(db, "SELECT count(*) FROM issues") == [(2,)]

            # The real DM poller's /new is local as well. Then send a prompt
            # through the webhook and let the poller see the same native ID.
            incoming("oc_main","om_new","/new",dm=True)
            wait_for(lambda: sql(db,"SELECT count(*) FROM issues"),lambda result: result == [(3,)],timeout=10)
            third = bound(3)
            card(third,3)
            assert not sql(db,"SELECT id FROM tasks WHERE issue_id=?",third["issue_id"])
            prompt = incoming("oc_main","om_new_prompt","/new RT dm prompt",dm=True)
            assert callback(prompt) == {}
            assert callback(prompt) == {}
            fourth = bound(4)
            card(fourth,4)
            wait_for(lambda: sql(db, "SELECT id FROM tasks WHERE issue_id=?", fourth["issue_id"]), bool)
            assert_no_main_input()

            cli("chat","send","main","RT create group for example repository")
            fifth = bound(5)
            assert sql(db,"SELECT repo_ids FROM tasks WHERE issue_id=?",fifth["issue_id"]) == [('["example"]',)]
            direct = cli("issue","create","RT CLI","realtime-cli","--feishu-group")
            sixth = bound(6)
            assert direct["issue_id"] == sixth["issue_id"] and direct["feishu_group"]["state"] in {"pending","active"}
            assert cli("issue","create","RT CLI","realtime-cli","--feishu-group")["feishu_group"]["group_url"] == sixth["group_url"]
            assert sql(db,"SELECT count(*) FROM issues") == [(6,)]

            # Existing manual groups can be multi-human. Only the mention
            # is immediately eligible, even though both originals are durable.
            reserve = cli("issue","create","RT multi","realtime-multi")
            cli("issue","feishu-group","#7","bind","oc_multi","rt-bind")
            multi = bound(7)
            assert reserve["issue_id"] == multi["issue_id"]
            group_intake_latency(incoming("oc_multi","om_batch","Other discussion",sender="ou_member"),"om_batch")
            assert sql(db,"SELECT wake_at IS NOT NULL FROM issue_inputs WHERE id=(SELECT local_id FROM issue_group_inbox WHERE provider_id='om_batch')") == [(1,)]
            group_intake_latency(incoming("oc_multi","om_mention","@_user_1 RT member",sender="ou_member",mention=True),"om_mention")
            live("oc_multi","RT member","RT FINAL")
            callback(incoming("oc_multi","om_echo","echo",sender="ou_tend",kind="app"))
            assert not sql(db,"SELECT provider_id FROM issue_group_inbox WHERE provider_id='om_echo'")

            for number, description, status in [(8,"RT silent","本轮已结束"),(9,"RT report","已更新报告"),
                                                (10,"RT deleted",None)]:
                if number == 9:
                    callback(new_menu("report-reaction"))
                    entry = bound(number)
                    issue, chat = entry["issue_id"], entry["chat_id"]
                    (root / "hold-reaction-receipt-om_report").touch()
                    callback(incoming(chat, "om_report", description))
                    wait_for(lambda: sql(provider, "SELECT id FROM reactions WHERE target='om_report'"), bool)
                else:
                    receipt = cli("issue","create",description,f"realtime-{number}","--backlog","--feishu-group")
                    entry = bound(number)
                    issue, chat = entry["issue_id"], entry["chat_id"]
                    assert receipt["issue_id"] == issue
                    cli("issue","start",f"#{number}")
                mid, _ = live(chat,description,"RT FIRST")
                allow(issue,"advance")
                assert live(chat,description,"RT LATEST")[0] == mid
                if status is None:
                    (root / "delete-progress-before-final").touch()
                if number == 9:
                    (root / "hold-after-live-report").touch()
                allow(issue,"finish")
                if number == 9:
                    wait_for((root / f"{issue}-reported").exists, bool)
                    wait_for(lambda: sql(db, "SELECT provider_id FROM issue_group_outbox WHERE binding=? AND kind IN ('report','report_parts') AND provider_id IS NOT NULL",
                                         entry["binding_id"]), bool)
                    (root / "hold-reaction-receipt-om_report").unlink()
                    wait_for(lambda: sql(db, "SELECT finished,applied FROM issue_group_reactions WHERE binding=?",
                                         entry["binding_id"]), lambda rows: rows == [(1,0)], timeout=10)
                    assert not sql(provider, "SELECT id FROM reactions WHERE target='om_report'")
                    assert sql(db, "SELECT observation->>'$.phase.state' FROM task_runs r JOIN tasks t ON t.id=r.task_id WHERE t.issue_id=?",issue) == [("started",)]
                    allow(issue,"stop-after-report")
                if status is None:
                    assert live(chat,description,"RT FINAL")[0] != mid
                    assert not sql(provider,"SELECT id FROM messages WHERE id=?",mid)
                else:
                    wait_for(lambda: sql(provider,"SELECT text FROM messages WHERE id=?",mid),
                             lambda rows: rows and status in rows[0][0], timeout=12)
                    if number == 9:
                        assert sql(provider,"SELECT count(*) FROM messages WHERE chat=? AND text LIKE '交付报告%'",chat)[0][0] > 1

            assert sql(db,"SELECT count(*) FROM issue_group_inbox WHERE provider_id='om_single'") == [(1,)]

        (root / "slow-history").touch()
        with start():
            wait_for((root / "history-reading").exists,bool,timeout=8)
            extra = cli("issue","create","RT blocking history","realtime-slow","--backlog","--feishu-group")
            entry = bound(11)
            assert entry["issue_id"] == extra["issue_id"]
            cli("issue","start","#11")
            live(entry["chat_id"],"RT blocking history","RT FIRST")
            allow(extra["issue_id"],"advance")
            allow(extra["issue_id"],"finish")
            live(entry["chat_id"],"RT blocking history","RT FINAL")

            legacy = {"app_id":"cli_group","verification_token":"fixture-token","token":"legacy-operation",
                      "operator":{"open_id":"ou_owner"},"action":{"value":{"tend_action":"new_issue_group"}}}
            callback({**legacy,"verification_token":"unverified"},403)
            assert callback(legacy) == callback(legacy) == {}
            card(bound(12),12)
            assert sql(db,"SELECT count(*) FROM issues") == [(12,)]


        (root / "slow-history").unlink()
        (root / "hold-count-oc_group13").touch()
        with start():
            rebind_menu = new_menu("rebind-dedicated")
            callback(rebind_menu)
            dedicated = bound(13)
            assert dedicated["chat_id"] == "oc_group13", dedicated
            chat = dedicated["chat_id"]
            wait_for((root / f"count-in-flight-{chat}").exists, bool)
            (root / "group-counts.json").write_text('{"user_count":2}')
            callback(event("im.chat.member.user.added_v1", {"chat_id":chat,"users":[{"open_id":"ou_other"}]}, "member-race"))
            # The history-only original is from a peer and may not inherit a stale
            # one-human count. An owner callback in this room is tested separately below.
            older = incoming(chat, "om_race_parent", "Older original", sender="ou_other")
            time.sleep(0.02)
            younger = incoming(chat, "om_race_child","Younger reply",sender="ou_other",parent="om_race_parent")
            group_intake_latency(younger, "om_race_child")
            time.sleep(1.05)  # complete the fixture's provider read window
            (root / f"release-count-{chat}").touch()
            wait_for(lambda: sql(db, "SELECT local_id FROM issue_group_inbox WHERE provider_id='om_race_parent'"), bool)
            assert sql(db, "SELECT single_human FROM issue_group_bindings WHERE id=?", dedicated["binding_id"]) == [(0,)]
            orig = dict(sql(db, "SELECT provider_id,local_id FROM issue_group_inbox WHERE binding=?", dedicated["binding_id"]))
            replay_before = cli("issue","messages","#13")["messages"]
            assert callback(older) == callback(younger) == {}
            assert cli("issue","messages","#13")["messages"] == replay_before
            originals = [m for m in replay_before if m["id"] in orig.values()]
            assert [(m["id"],m.get("reply_to")) for m in originals] == [
                (orig["om_race_parent"],None),(orig["om_race_child"],orig["om_race_parent"])]
            assert sql(db,"SELECT urgent FROM issue_group_unassigned WHERE local_id IN (?,?)",*orig.values()) == [(0,),(0,)]
            card(dedicated, 13)
            cli("issue","feishu-group","#13","stop","stop-dedicated")
            cli("issue","feishu-group","#13","bind","oc_rebind","replace-with-manual")
            manual = bound(13)
            assert manual["chat_id"] == "oc_rebind"
            group_intake_latency(incoming("oc_rebind","om_wrong_room","Unrelated chatter"),"om_wrong_room")
            assert sql(db,"SELECT task_id FROM direct_issue_admissions WHERE issue_id=?",dedicated["issue_id"]) == [(None,)]
            assert sql(db,"SELECT objective FROM issues WHERE id=?",dedicated["issue_id"]) == [("新会话",)]
            cli("issue","feishu-group","#13","stop","stop-manual")
            cli("issue","feishu-group","#13","create","resume-dedicated")
            resumed = bound(13)
            assert resumed["chat_id"] == chat
            callback(incoming(chat,"om_resume","Start in original dedicated room"))
            assert sql(db,"SELECT objective FROM issues WHERE id=?",dedicated["issue_id"]) == [("Start in original dedicated room",)]
            (root / "group-counts.json").unlink()

            # A top-level progress message cannot replace a final reply to a new topic.
            cli("issue","create","RT single","different-thread","--backlog","--feishu-group")
            routed = bound(14)
            issue, chat = routed["issue_id"], routed["chat_id"]
            cli("issue","start","#14")
            progress, parent = live(chat,"RT single","RT FIRST")
            assert parent is None
            verified_singleton(routed)
            group_intake_latency(incoming(chat,"om_new_topic","RT steer",thread="omt_new_topic"),"om_new_topic")
            wait_for((root / f"{issue}-steered").exists, bool)
            allow(issue,"advance"); allow(issue,"finish")
            final, parent = live(chat,"RT single","RT FINAL")
            assert final != progress and parent == "om_new_topic"
            assert reply_placement(provider, final) == [("om_new_topic", 1, "omt_new_topic")]
            wait_for(lambda: sql(provider,"SELECT text FROM messages WHERE id=?",progress),
                     lambda rows: rows and "本轮已结束" in rows[0][0])

            # The hold ends only after Server has committed the stop observation.
            # Consequently, only the final path can recover this first POST.
            for number, recover in [(15,True),(16,False)]:
                (root / "hold-progress-receipt").touch()
                if recover:
                    (root / "release-progress-at-stop").touch()
                else:
                    (root / "hold-recovery-history").touch()
                cli("issue","create","RT deleted",f"lost-progress-{number}","--backlog","--feishu-group")
                lost = bound(number)
                issue, chat = lost["issue_id"], lost["chat_id"]
                cli("issue","start",f"#{number}")
                progress, _ = live(chat,"RT deleted","RT FIRST")
                assert sql(db,"SELECT provider_id FROM issue_group_progress WHERE binding=?",lost["binding_id"]) == [(None,)]
                allow(issue,"advance"); allow(issue,"finish")
                final, _ = live(chat,"RT deleted","RT FINAL")
                key = progress.removeprefix("om_")
                assert sql(provider,"SELECT count(*) FROM attempts WHERE key=?",key)[0][0] >= 2
                if recover:
                    assert final == progress
                    (root / "release-progress-at-stop").unlink()
                else:
                    assert final != progress
                    assert sql(db,"SELECT fenced,provider_id FROM issue_group_progress WHERE binding=?",lost["binding_id"]) == [(1,None)]
                    attempts = sql(provider,"SELECT count(*) FROM attempts WHERE key=?",key)
                    (root / "hold-recovery-history").unlink()
                    (root / "hold-progress-receipt").unlink()
                    with sqlite3.connect(db) as conn:
                        conn.execute("UPDATE issue_group_progress SET reconcile_after=0 WHERE binding=?", (lost["binding_id"],))
                    # Write a new binding to wake reconciliation without waiting 30 s.
                    callback(new_menu("reconcile-fenced-progress"))
                    bound(17)
                    wait_for(lambda: sql(provider,"SELECT text FROM messages WHERE id=?",progress),
                             lambda rows: rows and "本轮已结束" in rows[0][0],timeout=12)
                    assert sql(provider,"SELECT count(*) FROM attempts WHERE key=?",key) == attempts

            # A stopped Run must not settle while multipart report rows are pending.
            (root / "hold-after-live-report").unlink()
            (root / "hold-report-parts").touch()
            cli("issue","create","RT report","report-retry","--backlog","--feishu-group")
            report = bound(18)
            issue, chat = report["issue_id"], report["chat_id"]
            cli("issue","start","#18")
            progress, _ = live(chat,"RT report","RT FIRST")
            allow(issue,"advance"); allow(issue,"finish")
            wait_for((root / "report-part-attempted").exists, bool)
            wait_for(lambda: sql(db, "SELECT observation->>'$.phase.state' FROM task_runs r JOIN tasks t ON t.id=r.task_id WHERE t.issue_id=?",issue),
                     lambda rows: rows == [("stopped",)])
            assert sql(db,"SELECT finished FROM issue_group_progress WHERE binding=?",report["binding_id"]) == [(0,)]
            assert "⏳" in sql(provider,"SELECT text FROM messages WHERE id=?",progress)[0][0]
            (root / "hold-report-parts").unlink()
            wait_for(lambda: sql(provider,"SELECT text FROM messages WHERE id=?",progress),
                     lambda rows: rows and "已更新报告" in rows[0][0],timeout=12)

            offline = new_menu("expired-absent")
            (root / "entry-offline-19").touch()
            callback(offline)
            absent = bound(19)
            wait_for((root / "entry-offline-seen").exists,bool)
            assert sql(db,"SELECT notice_started IS NOT NULL,notice_id FROM issue_group_entries WHERE issue_id=?",absent["issue_id"]) == [(1,None)]
            (root / "hold-entry-receipt").touch()
            # The second scenario enters through the authenticated private chat, not the menu.
            callback(incoming("oc_main","om_receipt_unknown","/new",dm=True))
            present = bound(20)
            card(present,20)
            assert sql(db,"SELECT notice_id FROM issue_group_entries WHERE issue_id=?",present["issue_id"]) == [(None,)]

        (root / "hold-entry-receipt").unlink()
        (root / "entry-offline-19").unlink()
        (root / "hold-recovery-history").touch()
        with sqlite3.connect(db) as conn:
            conn.execute("UPDATE issue_group_entries SET notice_started=unixepoch()-3601,notice_retry_at=0 WHERE issue_id IN (?,?)",
                         (absent["issue_id"],present["issue_id"]))
        with start():
            callback(offline)
            wait_for(lambda: sql(db,"SELECT count(*) FROM issue_group_entries WHERE issue_id IN (?,?) AND notice_retry_at>0",
                                 absent["issue_id"],present["issue_id"]),lambda rows: rows == [(2,)])
            assert not sql(provider,"SELECT id FROM messages WHERE chat='oc_main' AND text LIKE '%**Issue #19**%'")
            (root / "hold-recovery-history").unlink()
            card(absent,19); card(present,20)
            wait_for(lambda: sql(db,"SELECT notice_generation,notice_id FROM issue_group_entries WHERE issue_id=?",
                                 absent["issue_id"]),lambda rows: rows and rows[0][0] == 1 and rows[0][1])
            wait_for(lambda: sql(db,"SELECT notice_generation,notice_id FROM issue_group_entries WHERE issue_id=?",
                                 present["issue_id"]),lambda rows: rows and rows[0][0] == 0 and rows[0][1])
            assert sql(db,"SELECT count(*) FROM issues") == [(20,)]
            assert sql(provider,"SELECT count(*) FROM messages WHERE chat='oc_main' AND text LIKE '%**Issue #20**%'") == [(1,)]

            (root / "entry-denied").touch()
            callback(new_menu("definite-pre-send-rejection"))
            rejected = bound(21)
            wait_for((root / "entry-denied-seen").exists,bool)
            wait_for(lambda: sql(db,"SELECT notice_started,notice_generation,notice_retry_at>0 FROM issue_group_entries WHERE issue_id=?",
                                 rejected["issue_id"]),lambda rows: rows == [(None,0,1)])
            (root / "entry-denied").unlink()
            card(rejected,21)

            # Recover accepted quote replies from chat history, and accepted
            # topic replies from thread history. No retried POST returns an ID.
            cases = [(22, None, None), (23, "omt_recovery", None), (24, None, "oc_group"),
                     (25, "omt_external", "oc_external_topic"), (26, "omt_hidden", "oc_external_hidden"),
                     (27, "omt_legacy_fast", None), (28, "omt_legacy_periodic", None)]
            for number, thread, external in cases:
                if external:
                    callback(incoming(external, f"om_external_open_{number}", "@_user_1 Open this external room", mention=True))
                else:
                    callback(new_menu(f"quote-recovery-{number}"))
                recovered = bound(number)
                issue, chat = recovered["issue_id"], recovered["chat_id"]
                if external:
                    wait_for(lambda: sql(db, """SELECT observation->>'$.phase.state' FROM task_runs r
                        JOIN tasks t ON t.id=r.task_id WHERE t.issue_id=?""", issue), lambda rows: rows == [("stopped",)])
                source, parent = f"om_lost_{number}", None
                if thread:
                    parent = f"om_recovery_root_{number}"
                    incoming(chat, parent, "An existing topic", sender="ou_peer", thread=thread)
                    with sqlite3.connect(provider) as conn:
                        conn.execute("UPDATE messages SET created=created-60000 WHERE id=?", (parent,))
                (root / "hold-progress-receipt").touch()
                hide_location = root / f"hide-location-{source}"
                if number == 26:
                    hide_location.touch()
                body = incoming(chat, source, "RT deleted", mention=bool(external), parent=parent, thread=thread)
                if external:
                    del body["event"]["message"]["thread_id"]
                callback(body)
                progress, _ = live(chat, "RT deleted", "RT FIRST")
                frozen_thread = thread if thread and number != 26 else ""
                assert reply_placement(provider, progress) == [(source, int(bool(frozen_thread)), thread)]
                assert sql(db, "SELECT provider_id,attempt_thread FROM issue_group_progress WHERE binding=?",
                           recovered["binding_id"]) == [(None, frozen_thread)]
                hide_location.unlink(missing_ok=True)
                slow_chat = root / f"slow-bot-history-{chat}"
                if number in (26, 27, 28):
                    slow_chat.touch()
                if number in (27, 28):
                    # Equivalent to the migrated row for a lost pre-upgrade
                    # POST. The parent GET is down and chat history stalls,
                    # but the inbox already names a healthy topic.
                    assert sql(db, "SELECT thread_id FROM issue_group_inbox WHERE provider_id=?", source) == [(thread,)]
                    hide_location.touch()
                    with sqlite3.connect(db) as conn:
                        conn.execute("UPDATE issue_group_progress SET attempt_thread=NULL,reconcile_after=unixepoch()+? WHERE binding=?",
                                     (120 if number == 27 else 0, recovered["binding_id"]))
                    if number == 28:
                        # A new group wakes history reconciliation. Keep the
                        # Run live to prove this is not final-path recovery.
                        callback(new_menu("topic-after-progress-29"))
                        bound(29)
                        wait_for(lambda: sql(db, "SELECT provider_id,provider_thread FROM issue_group_progress WHERE binding=?",
                                             recovered["binding_id"]), lambda rows: rows == [(progress, thread)], timeout=18)
                allow(issue, "advance"); allow(issue, "finish")
                assert live(chat, "RT deleted", "RT FINAL") == (progress, source)
                (root / "hold-progress-receipt").unlink()
                hide_location.unlink(missing_ok=True)
                slow_chat.unlink(missing_ok=True)
                assert sql(provider, "SELECT count(*) FROM posts JOIN messages USING(id) WHERE chat=?", chat) == [(1,)]
                wait_for(lambda: sql(db, "SELECT provider_id,provider_thread,finished FROM issue_group_progress WHERE binding=?",
                                     recovered["binding_id"]), lambda rows: rows == [(progress, thread or "", 1)])
                assert sql(db, "SELECT provider_id FROM issue_group_outbox WHERE provider_id=?", progress) == [(progress,)]
                assert not sql(db, "SELECT 1 FROM issue_group_inbox WHERE provider_id=?", progress)
                logs = [json.loads(line) for line in (root / "bot-history-requests").read_text().splitlines()]
                assert any((p["container_id_type"],p["container_id"]) == ("thread" if thread else "chat",thread or chat)
                           for p in logs)
                recovery_containers = [(p["container_id_type"], p["container_id"]) for p in logs
                                       if p["container_id"] in (chat, thread)]
                if number == 26:
                    # A frozen chat attempt still tries chat first, but a
                    # timeout leaves time to resolve and scan the real topic.
                    assert recovery_containers[:2] == [("chat", chat), ("thread", thread)]
                if number in (27, 28):
                    assert recovery_containers == [("thread", thread)]
                    assert not sql(provider, "SELECT 1 FROM calls WHERE method='GET' AND path=?",
                                   f"/open-apis/im/v1/messages/{source}")

            for number, lost in [(29, False), (30, True)]:
                if number != 29:  # Already opened to wake the history worker.
                    callback(new_menu(f"topic-after-progress-{number}"))
                group = bound(number)
                issue, chat = group["issue_id"], group["chat_id"]
                source, thread = f"om_promoted_{number}", f"omt_late_{number}"
                hold = root / "hold-progress-receipt"
                if lost:
                    hold.touch()
                body = incoming(chat, source, "RT deleted")
                callback(body)
                progress, _ = live(chat, "RT deleted", "RT FIRST")
                assert reply_placement(provider, progress) == [(source, 0, None)]
                wait_for(lambda: sql(db, "SELECT provider_id,attempt_thread,provider_thread FROM issue_group_progress WHERE binding=?",
                                     group["binding_id"]), lambda rows: rows == [(None, "", None) if lost else (progress, "", "")])
                with sqlite3.connect(provider) as conn:
                    conn.execute("INSERT INTO message_meta VALUES(?,?)", (source, json.dumps({"thread_id": thread})))
                body["event"]["message"]["thread_id"] = thread
                callback(body)
                assert sql(db, "SELECT thread_id FROM issue_group_inbox WHERE provider_id=?", source) == [(thread,)]
                allow(issue, "advance")
                if lost:
                    wait_for(lambda: sql(provider, "SELECT in_thread FROM reply_attempts WHERE id=?", progress),
                             lambda attempts: len(attempts) >= 2 and set(attempts) == {(0,)})
                allow(issue, "finish")
                final, _ = live(chat, "RT deleted", "RT FINAL")
                hold.unlink(missing_ok=True)
                assert final != progress and reply_placement(provider, final) == [(source, 1, thread)]
                wait_for(lambda: sql(db, "SELECT provider_id,provider_thread,finished FROM issue_group_progress WHERE binding=?",
                                     group["binding_id"]), lambda rows: rows == [(progress, "", 1)])
                assert "本轮已结束" in sql(provider, "SELECT text FROM messages WHERE id=?", progress)[0][0]

            def stop_during_location(number, source):
                wait_for((root / f"location-reading-{source}").exists, bool)
                stopped = cli("issue", "feishu-group", f"#{number}", "stop", f"stop-during-location-{number}")
                assert stopped["state"] == "stopped"
                (root / f"release-location-{source}").touch()
                wait_for((root / f"location-released-{source}").exists, bool)
                (root / f"hold-location-{source}").unlink()
                # The same outbound worker must get past the held read before
                # it can create and send the next group's entry card.
                callback(new_menu(f"outbound-barrier-{number}"))
                following = bound(number + 1)
                card(following, number + 1)
                assert not sql(provider, "SELECT 1 FROM calls WHERE method='POST' AND path=?",
                               f"/open-apis/im/v1/messages/{source}/reply")
                return following

            callback(new_menu("stop-quoted-message"))
            group = bound(31)
            source = "om_stop_quoted_message"
            callback(incoming(group["chat_id"], source, "Seed a quiet work group"))
            [(local,)] = sql(db, "SELECT local_id FROM issue_group_inbox WHERE provider_id=?", source)
            (root / f"hold-location-{source}").touch()
            sent = cli("issue", "message", "#31", "Quote stays pending after stop", "quote-races-stop", "--reply-to", local)
            progress_group = stop_during_location(31, source)
            assert sql(db, "SELECT provider_id,skipped,reply_id FROM issue_group_outbox WHERE source=?",
                       sent["message_id"]) == [(None, 0, source)]

            source = "om_stop_progress"
            (root / f"hold-location-{source}").touch()
            callback(incoming(progress_group["chat_id"], source, "RT deleted"))
            stop_during_location(32, source)
            assert not sql(db, "SELECT 1 FROM issue_group_progress WHERE binding=?", progress_group["binding_id"])
            allow(progress_group["issue_id"], "advance")
            allow(progress_group["issue_id"], "finish")

    print("PASS real-time admission, scoped one-click groups, paginated reaction recovery and one-bubble progress")
    print("PASS dedicated and external quote-reply recovery from chat history and existing-topic recovery from thread history")
    print("PASS known legacy topic recovery with slow chat and no parent GET, bounded chat fallback, and stop during location reads")
    print("PASS explicit group and DM entry, Router dispatch, silent/report cleanup and rejected final edit fallback")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("server", "cli", "runner"):
        parser.add_argument(name, type=lambda p: Path(p).resolve())
    args = parser.parse_args()
    for rereview in (False, True):
        with tempfile.TemporaryDirectory() as temp, fixture_process_lifetime() as inherited_fds:
            run(args, Path(temp), inherited_fds, rereview=rereview)
