"""Verify default Feishu long connections with the real Server, Runner and CLI."""
import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import sqlite3
import struct
import subprocess
import sys
import tempfile
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen
import zlib

from chat import server, wait_for
from fixture_sql import sql
from issue_chat import free_port, prepare
from issue_feishu_groups import fixture_process_lifetime, reply_placement, running_runner, setup_provider

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "fixtures"))
from feishu_event_stream import publish, publish_status

MESSAGE = "im.message.receive_v1"
ADDED = "im.chat.member.user.added_v1"
REMOVED = "im.chat.member.user.deleted_v1"
MENU = "application.bot.menu_v6"
CARD = "card.action.trigger"


def run(args, root, fds):
    address = free_port()
    prepare(root, free_port())
    env, provider, groups = setup_provider(root, address)
    group_config = {**json.loads(groups.read_text()), "app_id": "cli_group"}
    groups.write_text(json.dumps(group_config))
    (root / "realtime-group-mode").touch()
    (root / "long-group-attention").touch()
    # The group config uses a relative path. A symlink in the main config
    # must still resolve to the same event consumer.
    alias = root / "alias-lark"
    alias.symlink_to(root / "fixture-lark")
    channels = root / "channels.json"
    main_config = {"cli":str(alias), "profile":"fixture-user", "app_id":"cli_group",
                   "owner_open_id":"ou_owner", "chat_id":"oc_main"}
    channels.write_text(json.dumps({"feishu":main_config}))
    db = root / "server.sqlite"
    with sqlite3.connect(provider) as conn:
        conn.executescript("""
            CREATE TABLE reactions(target PRIMARY KEY,id UNIQUE);
            CREATE TABLE reaction_calls(method,target,path,params);
            CREATE TABLE post_edits(id,text,time);
        """)

    def start(groups_config=groups):
        return server(args.server, root, env, listen=address, feishu_groups_config=groups_config,
                      main_channels_config=channels, web_origin="https://tend.example", pass_fds=fds)

    def cli(*words):
        return json.loads(subprocess.check_output([args.cli, *words], env=env, timeout=8))

    def consumers():
        path = root / "lark-event-consumers"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def event(chat, mid, text, *, dm=False, sender="ou_owner", sender_type="user",
              mention=None, parent=None, thread=None, ty="text", content=None, queued=True, created=None,
              raw_text=None, extra_mentions=None):
        when = created if created is not None else int(time.time() * 1000)
        with sqlite3.connect(provider) as conn:
            conn.execute("INSERT OR IGNORE INTO messages VALUES(?,?,?,?,'Fixture',?,?,?)",
                         (mid, when, sender_type, sender, raw_text if raw_text is not None else
                          text.replace("@Tend", "@_user_1", 1) if mention else text, parent, chat))
            if content is not None or mention or thread is not None:
                fields = {}
                if thread is not None:
                    fields.update(thread_id=thread, root_id=parent)
                if content is not None:
                    fields.update(msg_type=ty, body={"content":json.dumps(content)})
                if mention:
                    fields["mentions"] = [{"id":{"open_id":"ou_tend"},"key":"@_user_1","name":"Tend"}]
                    fields["mentions"].extend(extra_mentions or [])
                conn.execute("INSERT OR IGNORE INTO message_meta VALUES(?,?)", (mid, json.dumps(fields)))
        payload = {"chat_id":chat,"chat_type":"p2p" if dm else "group","message_id":mid,
                   "message_type":ty,"sender_id":sender,"sender_type":sender_type,
                   "content":text,"create_time":str(when),"reply_to":parent,
                   "root_id":parent,"thread_id":thread,
                   "mentions":[{"id":mention,"key":"@_user_1","name":"Tend"}] if mention else []}
        if queued:
            publish(root, MESSAGE, payload)
        return payload

    def received(mid, *, timeout=1.5):
        return wait_for(lambda: sql(db, "SELECT feedback FROM main_channel_received WHERE event=?", mid),
                        bool, timeout=timeout)

    def group_received(mid):
        return wait_for(lambda: sql(db, "SELECT local_id FROM issue_group_inbox WHERE provider_id=?", mid),
                        bool, timeout=1.5)

    def count():
        return sql(db, "SELECT count(*) FROM issues")[0][0]

    def bound(number):
        wait_for(lambda: count() >= number, bool, timeout=2)
        return wait_for(lambda: cli("issue", "feishu-group", f"#{number}"),
                        lambda group: group["state"] == "active", timeout=10)

    def card(number, group):
        [(raw,)] = wait_for(lambda: sql(provider, "SELECT text FROM messages WHERE chat='oc_main' AND text LIKE ?",
                                        f'%**Issue #{number}**%'), bool, timeout=10)
        assert group["group_url"] in raw
        return next(e["actions"][0]["value"] for e in json.loads(raw)["elements"] if e["tag"] == "action")

    def webhook_disabled():
        request = Request(f"http://{address}/api/v1/feishu/group-events", data=b"{}")
        try:
            urlopen(request, timeout=3).close()
        except HTTPError as e:
            assert e.code == 404, e
        else:
            raise AssertionError("Webhooks must not accept requests outside webhook mode")

    def cursor():
        return sql(db, "SELECT cursor FROM main_channel_bindings WHERE platform='feishu'")[0][0]

    missing_bot = root / "bot-info-missing"
    missing_bot.touch()
    with running_runner(args.runner, root, env, pass_fds=fds), start():
        wait_for(lambda: sql(db, "SELECT id FROM runners"), bool)
        first = wait_for(consumers, lambda rows: len(rows) >= 5)
        assert Counter(key for key, _, _ in first) == Counter([MESSAGE, ADDED, REMOVED, MENU, CARD])
        assert {profile for _, profile, _ in first} == {"fixture-user"}
        webhook_disabled()

        # Exercise a profile whose Bot Info initially has no open ID. An
        # unbound room has no working input from this probe, and a subsequent
        # group message resolves the Bot again once the API recovers.
        event("oc_unbound","om_bot_probe","Bot Info probe",sender="ou_peer")
        wait_for(lambda: sql(provider, "SELECT 1 FROM calls WHERE path='/open-apis/bot/v3/info'"), bool)
        missing_bot.unlink()
        retry_after = time.monotonic() + 2.1

        # Start from a completed reconciliation. All early inputs are newer
        # than the floor of that scan. Live acceptance must not move its cursor.
        history = root / "bot-history-requests"
        checkpoint = cursor()
        event("oc_main","om_echo","Echo",dm=True,sender_type="bot")
        event("oc_main","om_other_owner","Not ours",dm=True,sender="ou_peer")
        live = event("oc_main","om_live_text","Storage measurement live DM {plain text}",dm=True)
        received("om_live_text")
        assert checkpoint == cursor(), (checkpoint, cursor())
        publish(root, MESSAGE, live)

        for ty, key, original in [("image","img_original",b"\x89PNG\r\n\x1a\nfixture"),
                                  ("file","file_original",b"The original file bytes.\n")]:
            (root / key).write_bytes(original)
            mid = "om_live_" + ty
            content = {"image_key":key} if ty == "image" else {"file_key":key,"file_name":"original.txt"}
            event("oc_main",mid,"CLI rendered placeholder",dm=True,ty=ty,content=content)
            assert received(mid) == [("",)]
            detail = "/open-apis/im/v1/messages/" + mid
            assert sql(provider, "SELECT count(*) FROM calls WHERE method='GET' AND path=?", detail) == [(1,)]
        def get(path):
            request = Request(f"http://{address}/api/v1/{path}",
                              headers={"Authorization": f"Bearer {env['TEND_TOKEN']}"})
            with urlopen(request, timeout=3) as response:
                return response.read()

        uploads = {a["name"]: a["id"] for row in json.loads(get("chats/main/messages"))["messages"]
                   for a in row.get("artifacts", [])}
        for name, key in (("image-1.png","img_original"), ("original.txt","file_original")):
            assert get("artifacts/" + uploads[name]) == (root / key).read_bytes()

        event("oc_main","om_live_post","CLI rendered post",dm=True,ty="post",
              content={"zh_cn":{"title":"Storage measurement raw post","content":[[{"tag":"text","text":"Original post body"}]]}})
        assert received("om_live_post") == [("",)]
        event("oc_main","om_live_unsupported","Unsupported card",dm=True,ty="interactive",content={})
        assert "支持文字、图片、文件和群聊合并转发" in received("om_live_unsupported")[0][0]
        offline_detail = root / "lark-detail-offline-om_failed_detail"
        offline_detail.touch()
        event("oc_main","om_failed_detail","Placeholder",dm=True,ty="post",
              content={"zh_cn":{"title":"Storage measurement recovered detail","content":[]}})
        wait_for(lambda: sql(provider,"SELECT 1 FROM calls WHERE path='/open-apis/im/v1/messages/om_failed_detail'"), bool)
        assert not sql(db,"SELECT 1 FROM main_channel_received WHERE event='om_failed_detail'")
        # No disconnect is needed to recover a failed detail read.
        assert received("om_failed_detail", timeout=6) == [("",)]
        offline_detail.unlink()
        assert not sql(provider, "SELECT * FROM calls WHERE path='/open-apis/im/v1/messages/om_live_text'")
        assert not sql(db, "SELECT 1 FROM chat_messages WHERE text IN ('Echo','Not ours')")

        event("oc_main","om_dm_mentions","Storage measurement CLI rendered placeholder",dm=True,
              mention="ou_tend",raw_text="Storage measurement 你好 @_user_10 @_user_1 @_user_100",
              extra_mentions=[{"id":{"open_id":"ou_peer"},"key":"@_user_10","name":"Peer"}])
        assert received("om_dm_mentions") == [("",)]
        assert sql(db,"""SELECT m.text FROM main_channel_map f JOIN chat_messages m ON m.id=f.message
                         WHERE f.provider_id='om_dm_mentions'""") == [(
            "Storage measurement 你好 @Peer @Tend @_user_100",)]

        # The leaf reaches the Server first. Hold the root out of history
        # until both pending edges exist, then let history map the root.
        history_hold = root / "hold-dm-history"
        history_hold.touch()
        root_time = int(time.time() * 1000)
        event("oc_main","om_exact_leaf","Storage measurement out-of-order leaf",dm=True,
              parent="om_exact_reply")
        wait_for(lambda: sql(db,"SELECT target FROM main_channel_feishu_references WHERE event='om_exact_leaf'"),
                 lambda rows: rows == [("om_exact_reply",)])
        event("oc_main","om_exact_reply","Storage measurement exact live reply",dm=True,parent="om_missed_parent")
        wait_for(lambda: sql(db,"SELECT target FROM main_channel_feishu_references WHERE event='om_exact_reply'"),
                 lambda rows: rows == [("om_missed_parent",)])
        time.sleep(3.15)  # The next history window can advance past both deferred rows.
        event("oc_main","om_missed_parent","Storage measurement missed parent",dm=True,queued=False,created=root_time)
        history_hold.unlink()
        assert received("om_exact_reply",timeout=6) == [("",)]
        assert received("om_exact_leaf",timeout=6) == [("",)]
        assert sql(db, """SELECT c.provider_id,m.reply_to=p.message FROM main_channel_map c
                          JOIN chat_messages m ON m.id=c.message
                          JOIN main_channel_map p ON p.binding=c.binding
                          WHERE (c.provider_id='om_exact_reply' AND p.provider_id='om_missed_parent')
                             OR (c.provider_id='om_exact_leaf' AND p.provider_id='om_exact_reply')
                          ORDER BY c.provider_id""") == [("om_exact_leaf",1),("om_exact_reply",1)]

        dm_new = event("oc_main","om_live_new","/new",dm=True)
        received("om_live_new")
        assert not sql(db, "SELECT 1 FROM chat_messages WHERE text LIKE '/new%'")
        group = bound(1)
        chat, binding = group["chat_id"], group["binding_id"]
        assert not sql(db, "SELECT id FROM tasks WHERE issue_id=?", group["issue_id"])
        action = card(1, group)

        wait_for(lambda: sql(db, "SELECT single_human FROM issue_group_bindings WHERE id=?", binding),
                 lambda rows: rows == [(1,)])
        wait_for(lambda: time.monotonic() >= retry_after, bool, timeout=3)
        group_msg = event(chat,"om_single_live","RT single")
        group_received("om_single_live")
        assert sql(db, "SELECT title FROM issues WHERE id=?",group["issue_id"]) == [
            ("RT single",)]
        assert sql(db, "SELECT count(*) FROM tasks WHERE issue_id=?",group["issue_id"]) == [(1,)]

        [(progress,)] = wait_for(lambda: sql(provider, "SELECT id FROM messages WHERE chat=? AND text LIKE '%RT FIRST RT single%'", chat), bool)
        assert reply_placement(provider, progress) == []
        wait_for(lambda: sql(provider, "SELECT id FROM reactions WHERE target='om_single_live'"), bool)
        (root / f"{group['issue_id']}-advance").touch()
        (root / f"{group['issue_id']}-finish").touch()
        wait_for(lambda: sql(db, "SELECT provider_id,attempt_thread,provider_thread,finished FROM issue_group_progress WHERE binding=?", binding),
                 lambda rows: rows == [(progress, "", "", 1)])
        assert "RT FINAL RT single" in sql(provider, "SELECT text FROM messages WHERE id=?", progress)[0][0]

        counts = root / "group-counts.json"
        generation = sql(db, "SELECT membership_generation FROM issue_group_bindings WHERE id=?", binding)[0][0]
        counts.write_text('{"user_count":2}')
        # Wrong app must not update membership. The following correct event
        # invalidates the old observation and wakes a fresh provider read.
        for app in ("cli_wrong", "cli_group"):
            publish(root, ADDED, {"header":{"app_id":app},"event":{"chat_id":chat}})
        wait_for(lambda: sql(db,"SELECT single_human,membership_generation FROM issue_group_bindings WHERE id=?",binding),
                 lambda rows: rows == [(0,generation+1)], timeout=3)
        event(chat,"om_live_mention","你好 @Tend @Tend @Tend Work on the peer request",sender="ou_peer",
              mention="ou_tend",raw_text="你好 @Tend @_user_10 @_user_1 Work on the peer request",
              extra_mentions=[{"id":{"open_id":"ou_peer"},"key":"@_user_10","name":"Tend"}])
        group_received("om_live_mention")
        # Only the structured bot mention is stripped. A plain spelling
        # does not wake a multi-human group's Owner.
        event(chat,"om_live_literal","@Tend plain spelling")
        group_received("om_live_literal")
        assert sql(db, """SELECT m.text FROM issue_group_inbox f JOIN issue_messages m ON m.id=f.local_id
                          WHERE f.provider_id='om_live_mention'""") == [("你好 @Tend @Tend  Work on the peer request",)]
        event(chat,"om_live_card","**卡片** Review this card",sender="ou_peer",ty="interactive",
              content={"title":"Raw fixture card"})
        group_received("om_live_card")
        assert sql(db, """SELECT m.text FROM issue_group_inbox f JOIN issue_messages m ON m.id=f.local_id
                          WHERE f.provider_id='om_live_card'""") == [("**卡片** Review this card",)]
        assert not sql(db, """SELECT 1 FROM issue_group_reactions r JOIN issue_group_inbox f USING(local_id)
                            WHERE f.provider_id='om_live_literal'""")

        # The flattened event's reply_to and thread_id are distinct. The CLI
        # mirrors both shapes without changing where the original appeared.
        topic = "omt_live_original"
        event(chat, "om_live_topic_root", "Existing topic", thread=topic)
        group_received("om_live_topic_root")
        for source, parent, thread in [("om_live_main_quote", "om_single_live", None),
                                       ("om_live_topic_child", "om_live_topic_root", topic)]:
            event(chat, source, "Original to quote from the Issue", parent=parent, thread=thread)
            [(local,)] = group_received(source)
            assert sql(db, "SELECT parent_id,thread_id FROM issue_group_inbox WHERE local_id=?", local) == [(parent, thread)]
            sent = cli("issue", "message", "#1", "Quoted with the long connection active", f"quote-{source}", "--reply-to", local)
            [(receipt,)] = wait_for(lambda: sql(db, "SELECT provider_id FROM issue_group_outbox WHERE source=? AND provider_id IS NOT NULL",
                                              sent["message_id"]), bool)
            assert reply_placement(provider, receipt) == []

        generation = sql(db, "SELECT membership_generation FROM issue_group_bindings WHERE id=?", binding)[0][0]
        counts.write_text('{"user_count":1}')
        publish(root, REMOVED, {"chat_id":chat})
        wait_for(lambda: sql(db,"SELECT membership_generation FROM issue_group_bindings WHERE id=?",binding),
                 lambda rows: rows == [(generation+1,)], timeout=3)
        counts.unlink()

        publish(root, CARD, {"operator_id":"ou_peer","action_value":json.dumps(action),"token":"wrong-click"})
        click = {"operator_id":"ou_owner","action_value":json.dumps(action),"event_id":"","token":"live-click"}
        # The action cannot be reconstructed from history and is not
        # published a second time after Bot Info returns.
        bot_offline = root / "bot-info-offline"
        bot_offline.touch()
        calls_before = sql(provider,"SELECT count(*) FROM calls WHERE path='/open-apis/bot/v3/info'")[0][0]
        publish(root, CARD, click)
        wait_for(lambda: sql(provider,"SELECT count(*) FROM calls WHERE path='/open-apis/bot/v3/info'")[0][0],
                 lambda n: n > calls_before)
        assert count() == 1
        bot_offline.unlink()
        card(2,bound(2))
        publish(root, CARD, click)

        publish(root, MENU, {"event_key":"tend:new_issue","operator_open_id":"ou_owner",
                            "event_id":"wrong-menu","app_id":"cli_wrong"})
        menu = {"event_key":"tend:new_issue","operator_open_id":"ou_owner",
                "event_id":"live-menu","app_id":"cli_group"}
        publish(root, MENU, menu)
        card(3,bound(3))
        assert count() == 3

        # This P2P chat is not the bound main channel. The group app still
        # accepts its owner's shortcut, with no main-channel receipt.
        event("oc_unbound","om_other_dm_new","/new",dm=True)
        card(4,bound(4))
        assert not sql(db,"SELECT 1 FROM main_channel_received WHERE event='om_other_dm_new'")
        event("oc_main","om_live_new_prompt","/new RT dm prompt",dm=True)
        received("om_live_new_prompt")
        prompted = bound(5)
        assert sql(db, "SELECT count(*) FROM tasks WHERE issue_id=?",prompted["issue_id"]) == [(1,)]
        assert count() == 5

        # Validate exact parent identity on a multi-human group's Attention.
        counts.write_text('{"user_count":2}')
        cli("issue","create","TG attention live connection","lc-attention","--feishu-group")
        waiting = bound(6)
        asking = waiting["chat_id"]
        [(question,)] = wait_for(lambda: sql(provider, "SELECT id FROM messages WHERE chat=? AND text LIKE '%TG QUOTED DECISION%'", asking), bool)
        event(asking,"om_peer_answer","Peer cannot decide",sender="ou_peer",parent=question)
        group_received("om_peer_answer")
        assert sql(db, "SELECT answer IS NOT NULL FROM attentions") == [(0,)]
        event(asking,"om_live_answer","Exact owner decision",parent=question)
        group_received("om_live_answer")
        wait_for(lambda: sql(db, "SELECT answer IS NOT NULL FROM attentions"), lambda rows: rows == [(1,)])

        # External history's fixture requires real Runner reads, including
        # byte-bounded numeric paging, provider-token paging and a known thread.
        (root / "verify-group-source").touch()
        event("oc_group","om_external_live","@Tend Read group history and mount the fixture repository",
              mention={"open_id":"ou_tend"})
        wait_for((root / "owner-read-original").exists, bool, timeout=25)
        assert sql(db, "SELECT title FROM issues WHERE id=(SELECT issue_id FROM issue_short_numbers WHERE number=7)") == [
            ("Read group history and mount the fixture repository",)]
        (root / "verify-group-source").unlink()

        # A source-status disconnect keeps the same consumer PID. The DM
        # is history-only, and must be seen before the source reconnects.
        publish_status(root, MESSAGE, "[source] feishu-websocket: disconnected (fixture)")
        event("oc_main","om_history_only","Storage measurement missed on socket",dm=True,queued=False)
        received("om_history_only", timeout=8)
        assert consumers() == first

        event(chat,"om_group_history_only","Missing group original",queued=False,created=int(time.time()*1000)-1500)
        publish_status(root, MESSAGE, "[source] feishu-websocket: reconnecting (attempt 1)")
        publish_status(root, MESSAGE, "[source] feishu-websocket: connected")
        wait_for(lambda: sql(db,"SELECT local_id FROM issue_group_inbox WHERE provider_id='om_group_history_only'"),
                 bool, timeout=10)
        assert consumers() == first
        event("oc_main","om_gap_original","Storage measurement missing at gap",dm=True,queued=False)
        publish_status(root, MESSAGE, "WARN: event seq gap 4->6, missed 1 events (dropped by bus backpressure)")
        with (root / f"lark-events-{MESSAGE}.ndjson").open("ab") as invalid:
            invalid.write(b"discard this malformed fixture line\n")
        received("om_gap_original",timeout=7)
        publish(root, MESSAGE, group_msg)
        publish(root, MESSAGE, dm_new)
        assert sql(db,"SELECT count(*) FROM main_channel_map WHERE provider_id='om_live_text'") == [(1,)]
        assert sql(db,"SELECT count(*) FROM issue_group_inbox WHERE provider_id='om_single_live'") == [(1,)]
        assert sql(provider,"SELECT count(*) FROM reaction_calls WHERE method='POST' AND target='om_single_live'") == [(1,)]
        assert count() == 7

    if sys.platform.startswith("linux"):
        def stopped(pid):
            status = Path(f"/proc/{pid}/stat")
            try:
                return status.read_text().rsplit(")",1)[1].split()[0] == "Z"
            except FileNotFoundError:
                return True

        wait_for(lambda: all(stopped(pid) for _, _, pid in consumers()), bool, timeout=2)

    # Changing both transports to poll must start no consumers. The HTTP
    # endpoint stays disabled with an explicit poll or just main Chat.
    seen = len(consumers())
    groups.write_text(json.dumps({**group_config,"intake":{"mode":"poll"}}))
    channels.write_text(json.dumps({"feishu":{**main_config,"event_mode":"poll"}}))
    with start():
        webhook_disabled()
        event("oc_main","om_poll_only","Storage measurement poll-only DM",dm=True,queued=False)
        received("om_poll_only",timeout=8)
        assert len(consumers()) == seen

    # With a poll-only Main Chat on the same app, group entry and the
    # later Main Chat scan must use the same bound-chat operation identity.
    groups.write_text(json.dumps(group_config))
    with start():
        wait_for(consumers, lambda rows: len(rows) == seen + 5)
        event("oc_main","om_mixed_new","/new",dm=True)
        card(8,bound(8))
        received("om_mixed_new",timeout=8)
        assert count() == 8
    seen = len(consumers())

    channels.write_text(json.dumps({"feishu":main_config}))
    with start(groups_config=None):
        webhook_disabled()
        wait_for(consumers, lambda rows: len(rows) > seen)
        event("oc_main","om_main_only","Storage measurement main-only connection",dm=True)
        received("om_main_only")
        assert [row[0] for row in consumers()[seen:]] == [MESSAGE]
    print("PASS default shared streams, live DM and group intake, entry and decisions, external paging, fallback and replay")


def merge_forward_checks(args, root, fds):
    address = free_port()
    env, provider, _ = setup_provider(root, address)
    (root / "realtime-group-mode").touch()
    channels = root / "channels.json"
    channels.write_text(json.dumps({"feishu": {
        "cli": str(root / "fixture-lark"), "profile": "fixture-user", "app_id": "cli_group",
        "owner_open_id": "ou_owner", "chat_id": "oc_main",
    }}))
    db = root / "server.sqlite"
    with sqlite3.connect(provider) as conn:
        conn.executescript("""
            CREATE TABLE reactions(target PRIMARY KEY,id UNIQUE);
            CREATE TABLE reaction_calls(method,target,path,params);
        """)

    def event(mid, text, *, ty="text", parent=None, queued=True, created=None):
        created = int(time.time() * 1000) if created is None else created
        with sqlite3.connect(provider) as conn:
            conn.execute("INSERT INTO messages VALUES(?,?,'user','ou_owner','Fixture',?,?,?)",
                         (mid, created, text, parent, "oc_main"))
            if ty != "text":
                conn.execute("INSERT INTO message_meta VALUES(?,?)",
                             (mid, json.dumps({"msg_type": ty, "body": {"content": "{}"}})))
        payload = {"chat_id":"oc_main", "chat_type":"p2p", "message_id":mid, "message_type":ty,
                   "sender_id":"ou_owner", "sender_type":"user", "content":text,
                   "create_time":str(created), "reply_to":parent}
        if queued:
            publish(root, MESSAGE, payload)
        return payload

    def received(mid, timeout=5):
        return wait_for(lambda: sql(db, "SELECT feedback FROM main_channel_received WHERE event=?", mid),
                        bool, timeout=timeout)

    with server(args.server, root, env, listen=address, main_channels_config=channels, pass_fds=fds):
        wait_for((root / "bot-history-requests").exists, bool)
        def forward(mid, marker):
            payload = event(mid, "Fixture placeholder", ty="merge_forward", queued=False)
            bundle = json.loads((Path(__file__).resolve().parents[1] /
                                 "fixtures/feishu_main_merge_forward.json").read_text())
            for child in bundle["items"]:
                if child["message_id"] == "om_fixture_forward":
                    child.update(message_id=mid, create_time=payload["create_time"])
                else:
                    child["upper_message_id"] = mid
                    child["message_id"] = mid + child["message_id"].removeprefix("om_fixture")
                if child["msg_type"] == "text":
                    body = json.loads(child["body"]["content"])
                    body["text"] += "\n/new fixture child\n" + marker
                    child["body"]["content"] = json.dumps(body)
            (root / f"message-detail-{mid}.json").write_text(json.dumps(bundle))
            return payload

        first_forward = forward("om_fixture_live_forward", "live first")
        publish(root, MESSAGE, first_forward)
        assert received(first_forward["message_id"]) == [("",)]
        # Take the history route first for a different outer message, then
        # reconnect and feed both through the websocket.
        publish_status(root, MESSAGE, "[source] feishu-websocket: disconnected (fixture)")
        second_forward = forward("om_fixture_poll_forward", "poll first")
        assert received(second_forward["message_id"], timeout=8) == [("",)]
        publish_status(root, MESSAGE, "[source] feishu-websocket: connected")
        publish(root, MESSAGE, first_forward)
        publish(root, MESSAGE, second_forward)
        event("om_fixture_forward_reply", "Storage measurement reply to forwarded record",
              parent=first_forward["message_id"])
        assert received("om_fixture_forward_reply", timeout=5) == [("",)]
        request = Request(f"http://{address}/api/v1/chats/main/messages",
                          headers={"Authorization": f"Bearer {env['TEND_TOKEN']}"})
        with urlopen(request, timeout=3) as response:
            copied = json.load(response)["messages"]
        for payload in (first_forward, second_forward):
            mid = payload["message_id"]
            [(local, text, forwarded)] = sql(db, """SELECT m.id,m.text,f.feishu_forward
                FROM main_channel_map f JOIN chat_messages m ON m.id=f.message WHERE f.provider_id=?""", mid)
            assert forwarded == 1
            assert text.startswith("转发的群聊记录（仅作引用")
            assert text.count("（图片无法读取）") == 3
            assert "@收件人 见 https://example.invalid/notes\n> /approve v2\n> /new fixture child" in text
            assert text.endswith("转发中有 3 张图片，当前无法读取，请单独发送原图。")
            [message] = [m for m in copied if m["id"] == local]
            assert message["channel_origin"] == "feishu" and not message.get("artifacts")
            wait_for(lambda: sql(db, """SELECT i.outcome FROM router_inputs i
                JOIN chat_messages m ON m.seq=i.message_seq WHERE m.id=?""", local),
                lambda rows: rows == [("completed",)], timeout=8)
            assert sql(root / "app.sqlite", "SELECT routing_only FROM start_requests WHERE input=?", text) == [(1,)]
            assert sql(provider, "SELECT count(*) FROM calls WHERE method='GET' AND path=?",
                       "/open-apis/im/v1/messages/" + mid) == [(1,)]
            expected = [("Fixture forward acknowledged.",)] if payload == second_forward else []
            assert sql(db, "SELECT text FROM chat_messages WHERE reply_to=? AND operation_id IS NULL", local) == expected
        wait_for(lambda: sql(provider, "SELECT text FROM messages WHERE parent=? AND author_type='app'",
                             second_forward["message_id"]),
                 lambda rows: rows == [("Fixture forward acknowledged.",)], timeout=8)
        assert not sql(provider, "SELECT text FROM messages WHERE parent=? AND author_type='app'",
                       first_forward["message_id"])
        reply_text = "Storage measurement reply to forwarded record"
        wait_for(lambda: sql(root / "app.sqlite", "SELECT routing_only FROM start_requests WHERE input=?", reply_text),
                 lambda rows: rows == [(0,)], timeout=8)
        wait_for(lambda: sql(db, """SELECT i.outcome FROM router_inputs i
            JOIN chat_messages m ON m.seq=i.message_seq WHERE m.text=?""", reply_text),
            lambda rows: rows == [("completed",)], timeout=8)
        assert not sql(provider, "SELECT 1 FROM calls WHERE path LIKE '%fixture%forward%/resources/%'")
        assert not sql(db, "SELECT 1 FROM main_channel_received WHERE event GLOB 'om_fixture_*_forward_*'")
        assert sql(db, "SELECT count(*) FROM issues") == [(0,)]

    # The history API and its ordinary text row remain available while one
    # detail permanently fails. Both rows become visible in the same window.
    config = json.loads(channels.read_text())
    config["feishu"]["event_mode"] = "poll"
    channels.write_text(json.dumps(config))
    with server(args.server, root, env, listen=address, main_channels_config=channels, pass_fds=fds):
        broken = "om_fixture_unavailable_forward"
        (root / f"lark-detail-offline-{broken}").touch()
        created = (int(time.time()) + 1) * 1000
        event(broken, "Unavailable detail", ty="merge_forward", queued=False, created=created)
        event("om_fixture_after_unavailable", "Storage measurement after unavailable record",
              queued=False, created=created + 1)
        assert received("om_fixture_after_unavailable", timeout=10) == [("",)]
        assert received(broken) == [("",)]
        [(text, marker)] = sql(db, """SELECT m.text,f.feishu_forward
            FROM main_channel_map f JOIN chat_messages m ON m.id=f.message WHERE f.provider_id=?""", broken)
        assert marker == 1 and "暂时无法读取转发详情，请重新转发" in text
        assert "张图片" not in text
        wait_for(lambda: sql(db, "SELECT CAST(cursor AS INTEGER) FROM main_channel_bindings WHERE platform='feishu'"),
                 lambda rows: rows and rows[0][0] > created + 1, timeout=8)
        assert sql(provider, "SELECT count(*) FROM calls WHERE method='GET' AND path=?",
                   "/open-apis/im/v1/messages/" + broken) == [(1,)]
    print("PASS main Chat merge-forward order, unavailable resources and detail, reference-only Router, and live/history dedup")


def merge_forward_original_checks(args, root, fds):
    address = free_port()
    env, provider, _ = setup_provider(root, address)
    (root / "realtime-group-mode").touch()
    (root / "forward-originals").touch()
    channels = root / "channels.json"
    channels.write_text(json.dumps({"feishu": {
        "cli": str(root / "fixture-lark"), "profile": "fixture-user", "app_id": "cli_group",
        "owner_open_id": "ou_owner", "chat_id": "oc_main",
    }}))
    db = root / "server.sqlite"
    calls = "/open-apis/im/v1/messages"
    with sqlite3.connect(provider) as conn:
        conn.executescript("""
            CREATE TABLE reactions(target PRIMARY KEY,id UNIQUE);
            CREATE TABLE reaction_calls(method,target,path,params);
        """)

    def png(index):
        def chunk(tag, payload):
            return (struct.pack(">I", len(payload)) + tag + payload
                    + struct.pack(">I", zlib.crc32(tag + payload)))
        return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 1, 1, 8, 2, 0, 0, 0))
                + chunk(b"IDAT", zlib.compress(bytes([0, index, 0, 255]))) + chunk(b"IEND", b""))

    def row(mid, ty, body, **source):
        return {"message_id": mid, "msg_type": ty, "body": {"content": json.dumps(body)},
                "sender": {"sender_type": "user", "id_type": "open_id", "id": "ou_owner"}, **source}

    def inbound(mid, ty, body, stamp=None):
        stamp = stamp if stamp is not None else int(time.time() * 1000)
        with sqlite3.connect(provider) as conn:
            conn.execute("INSERT INTO messages VALUES(?,?,'user','ou_owner','Fixture','',null,'oc_main')",
                         (mid, stamp))
            conn.execute("INSERT INTO message_meta VALUES(?,?)", (mid, json.dumps(row(mid, ty, body))))
        return {"chat_id": "oc_main", "chat_type": "p2p", "message_id": mid, "message_type": ty,
                "sender_type": "user", "sender_id": "ou_owner", "content": "",
                "create_time": str(stamp)}

    def forward(label, *, fail=(), mismatch=False, text_only=False, edited=False, revision_delta=None,
                stamp=None):
        mid = "om_original_fixture_" + label
        payload = inbound(mid, "merge_forward", {}, stamp)
        parent = row(mid, "merge_forward", {}, chat_id="oc_main", create_time=payload["create_time"])
        text = row(mid + "_text", "text", {"text": f"Synthetic record {label}"}, upper_message_id=mid)
        items = [parent, text]
        if not text_only:
            def post(prefix, alternate_only=False):
                lines = [[{"tag": "text", "text": "Ordered original pictures"}],
                         *[[{"tag": "img", "image_key": f"img_{prefix}_{n}"}] for n in range(1, 6)]]
                if edited and prefix == "original":
                    # Same ID, type and image count, but the original was
                    # edited to put the second image before the opening text.
                    lines.insert(0, lines.pop(2))
                return ({"content_v2": lines} if alternate_only else {"content": lines, "content_v2": lines})

            post_id, single_id = mid + "_rich", mid + "_single"
            items = [
                row(post_id, "post", post("forward", alternate_only=label == "history"), upper_message_id=mid),
                parent, text,
                row(single_id, "image", {"image_key": "img_forward_6"}, upper_message_id=mid),
                row(mid + "_foreign", "image", {"image_key": "img_forward_7"}, upper_message_id="om_other"),
            ]
            lookup = [(post_id, row(post_id if not mismatch else "om_wrong_original", "post",
                                    post("original"), chat_id="oc_private")),
                      (single_id, row(single_id, "image", {"image_key": "img_original_6"}, chat_id="oc_private"))]
            if revision_delta is not None:
                original = lookup[0][1]
                original.update(updated=True, update_time=str(int(payload["create_time"]) + revision_delta))
            for key, original in lookup:
                (root / f"original-message-{key}.json").write_text(json.dumps([original]))
            for n in range(1, 7):
                owner_id = post_id if n <= 5 else single_id
                if n not in fail:
                    pixels = 3 - n if revision_delta is not None and n <= 2 else n
                    (root / f"original-resource-{owner_id}-img_original_{n}").write_bytes(png(pixels))
        (root / f"message-detail-{mid}.json").write_text(json.dumps({"items": items}))
        return payload

    def verify(payload, indices, missing, fetched=None, pixels=None):
        mid = payload["message_id"]
        [(local, text, forwarded)] = wait_for(lambda: sql(db, """SELECT m.id,m.text,f.feishu_forward
            FROM main_channel_map f JOIN chat_messages m ON m.id=f.message WHERE f.provider_id=?""", mid), bool)
        [(context, routing_only)] = wait_for(lambda: sql(root / "app.sqlite", """SELECT context,routing_only
            FROM start_requests WHERE input=?""", text), bool)
        assert forwarded == routing_only == 1
        assert text.count("（图片无法读取）") == missing
        assert (f"有 {missing} 张图片，当前无法读取" in text) == bool(missing)
        expected = [f"feishu-forward-1-{n}.png" if n <= 5 else "feishu-forward-3-1.png" for n in indices]
        request = Request(f"http://{address}/api/v1/chats/main/messages",
                          headers={"Authorization": f"Bearer {env['TEND_TOKEN']}"})
        with urlopen(request, timeout=3) as response:
            [message] = [m for m in json.load(response)["messages"] if m["id"] == local]
        assert [a["name"] for a in message.get("artifacts", [])] == expected
        if expected:
            attached = json.loads(context.split("Use the local originals when needed.\n", 1)[1].splitlines()[0])
            assert [a["artifact_id"] for a in attached] == [a["id"] for a in message["artifacts"]]
            assert [Path(a["path"]).read_bytes() for a in attached] == [
                png(n) for n in (pixels if pixels is not None else indices)]
        else:
            assert "Files attached to this message" not in context
        resources = sql(provider, "SELECT path,identity FROM calls WHERE path GLOB ? ORDER BY rowid",
                        f"{calls}/{mid}_*/resources/*")
        assert resources == [(f"{calls}/{mid}_{'rich' if n <= 5 else 'single'}/resources/img_original_{n}", "user")
                             for n in (fetched if fetched is not None else indices)], resources
        return text

    with server(args.server, root, env, listen=address, main_channels_config=channels, pass_fds=fds):
        wait_for((root / "bot-history-requests").exists, bool)
        live = forward("live")
        publish(root, MESSAGE, live)
        verify(live, range(1, 7), 0)
        publish_status(root, MESSAGE, "[source] feishu-websocket: disconnected (fixture)")
        history = forward("history")
        assert "Ordered original pictures" in verify(history, range(1, 7), 0)
        publish_status(root, MESSAGE, "[source] feishu-websocket: connected")
        publish(root, MESSAGE, live)
        publish(root, MESSAGE, history)

        partial = forward("partial", fail=[2])
        publish(root, MESSAGE, partial)
        verify(partial, [1, 3, 4, 5, 6], 1, fetched=range(1, 7))
        all_failed = forward("failed", fail=[6], mismatch=True)
        publish(root, MESSAGE, all_failed)
        verify(all_failed, [], 6, fetched=[6])
        edited = forward("edited", edited=True)
        publish(root, MESSAGE, edited)
        assert "Ordered original pictures" in verify(edited, [6], 5)
        # Keep the rich text and image slots identical. Only the actual image
        # bytes and the verified original-message update timestamp change.
        newer = forward("later_revision", revision_delta=300)
        publish(root, MESSAGE, newer)
        assert "Ordered original pictures" in verify(newer, [6], 5)
        older = forward("earlier_revision", revision_delta=-300)
        publish(root, MESSAGE, older)
        verify(older, range(1, 7), 0, pixels=[2, 1, 3, 4, 5, 6])
        lookup_file = root / "forward-original-lookups"
        expected_ids = [f"{item['message_id']}_{kind}"
                        for item in (live, history, partial, all_failed, edited, newer, older)
                        for kind in ("rich", "single")]
        assert lookup_file.read_text().splitlines() == expected_ids
        for flag in ("source-user-expired", "source-user-mismatch"):
            marker = root / flag
            marker.touch()
            no_user = forward(flag.replace("-", "_"))
            publish(root, MESSAGE, no_user)
            verify(no_user, [], 6)
            marker.unlink()
        text_only = forward("text_only", text_only=True)
        publish(root, MESSAGE, text_only)
        verify(text_only, [], 0)
        assert lookup_file.read_text().splitlines() == expected_ids
        assert not sql(provider, "SELECT path FROM calls WHERE identity='user' AND path=?", calls)
        assert not sql(provider, "SELECT path FROM calls WHERE path LIKE '%/resources/img_forward_%'")
        for payload in (live, history):
            text = verify(payload, range(1, 7), 0)
            assert sql(root / "app.sqlite", "SELECT count(*) FROM start_requests WHERE input=?", text) == [(1,)]
            assert sql(db, "SELECT count(*) FROM main_channel_received WHERE event=?", payload["message_id"]) == [(1,)]

        # Model the exact persisted state between staging and receipt. Use the
        # real upload path, not a synthetic ledger row or a timing-based kill.
        retry_id = "om_original_fixture_retry"
        headers = {"Authorization": f"Bearer {env['TEND_TOKEN']}"}
        seeded = []
        for n, pixels in [(1, png(1)), (2, png(123))]:
            slot = f"feishu-forward-1-{n}"
            name = slot + ".png"
            digest = hashlib.sha256()
            for value in ("feishu:cli_group:oc_main:ou_owner", retry_id, slot):
                encoded = value.encode()
                digest.update(struct.pack(">Q", len(encoded)) + encoded)
            request = Request(f"http://{address}/api/v1/chats/main/uploads/channel-{digest.hexdigest()}?name={name}",
                              headers=headers, method="PUT", data=pixels)
            with urlopen(request, timeout=3) as response:
                seeded.append(json.load(response)["id"])
        assert not sql(db, "SELECT feedback FROM main_channel_received WHERE event=?", retry_id)

    config = json.loads(channels.read_text())
    config["feishu"]["event_mode"] = "poll"
    channels.write_text(json.dumps(config))
    created = (int(time.time()) + 1) * 1000
    retry = forward("retry", stamp=created)
    following = "om_fixture_after_stage_conflict"
    inbound(following, "text", {"text": "Storage measurement after forward stage conflict"}, created + 1)
    with server(args.server, root, env, listen=address, main_channels_config=channels, pass_fds=fds):
        verify(retry, [1, 3, 4, 5, 6], 1, fetched=range(1, 7))
        assert wait_for(lambda: sql(db, "SELECT feedback FROM main_channel_received WHERE event=?", following),
                        bool) == [("",)]
        wait_for(lambda: sql(db, "SELECT CAST(cursor AS INTEGER) FROM main_channel_bindings WHERE platform='feishu'"),
                 lambda rows: rows and rows[0][0] > created + 1)
        assert sql(db, "SELECT count(*) FROM chat_message_uploads WHERE upload_id IN (?,?)", *seeded) == [(1,)]
        assert (db.with_suffix(".artifacts") / seeded[1]).read_bytes() == png(123)
        assert sql(db, "SELECT count(*) FROM chat_message_uploads WHERE upload_id=?", seeded[0]) == [(1,)]
    print("PASS Feishu merged-forward byte order, layout checks and retry-safe delivery")


def generation_checks(args, root, fds):
    import os
    import signal

    address = free_port()
    prepare(root, free_port())
    env, provider, groups = setup_provider(root, address)
    installed = root / "installed"
    installed.mkdir()
    launcher = installed / "late-lark"
    env["PATH"] = f"{installed}:{env['PATH']}"
    group_config = {**json.loads(groups.read_text()), "app_id":"cli_group", "cli":"late-lark"}
    groups.write_text(json.dumps(group_config))
    (root / "realtime-group-mode").touch()
    channels = root / "channels.json"
    channels.write_text(json.dumps({"feishu":{"cli":str(launcher),"profile":"fixture-user",
        "app_id":"cli_group","owner_open_id":"ou_owner","chat_id":"oc_main"}}))
    with sqlite3.connect(root / "provider.sqlite") as conn:
        conn.executescript("CREATE TABLE reactions(target PRIMARY KEY,id UNIQUE); CREATE TABLE reaction_calls(method,target,path,params);")
    db = root / "server.sqlite"
    log = root / "lark-event-consumers"

    def start():
        return server(args.server, root, env, listen=address, feishu_groups_config=groups,
                      main_channels_config=channels, web_origin="https://tend.example", pass_fds=fds)

    def history_starts():
        return [json.loads(line) for line in log.read_text().splitlines()] if log.exists() else []

    def dm(mid, text, *, listed=False):
        when = int(time.time()*1000)
        if listed:
            with sqlite3.connect(provider) as conn:
                conn.execute("INSERT INTO messages VALUES(?,?,'user','ou_owner','Fixture',?,NULL,'oc_main')",
                             (mid, when, text))
        publish(root, MESSAGE, {"chat_id":"oc_main","chat_type":"p2p","message_id":mid,
                    "sender_id":"ou_owner","sender_type":"user","message_type":"text",
                    "create_time":str(when), "content":text})

    def action(event_id):
        publish(root, CARD, {"operator_id":"ou_owner","event_id":event_id,
                            "action_value":{"tend_action":"new_issue_group"}})

    app = root / "lark-effective-app"
    with start():
        assert not history_starts()
        app.write_text("cli_wrong")
        launcher.symlink_to(root / "fixture-lark")
        # An absent binary and a wrong profile are both offline, without even
        # opening a mismatched subscription.
        time.sleep(1.6)
        assert not history_starts()
        app.unlink()
        rows = wait_for(history_starts, lambda rows: len(rows) >= 5, timeout=10)
        assert Counter(key for key, _, _ in rows) == Counter([MESSAGE, ADDED, REMOVED, MENU, CARD])
        dm("om_warm_app","Storage measurement original app",listed=True)
        wait_for(lambda: sql(db,"SELECT 1 FROM main_channel_received WHERE event='om_warm_app'"), bool)
        action("warm-card")
        wait_for(lambda: sql(db,"SELECT count(*) FROM issues"), lambda count: count == [(1,)])

        # Same-PID reconnect of two keys while the effective profile changed.
        # Flat DM and card messages don't carry the replay source's app ID.
        app.write_text("cli_wrong")
        for key in (MESSAGE, CARD):
            publish_status(root, key, "[source] feishu-websocket: disconnected")
            publish_status(root, key, "[source] feishu-websocket: connected")
        dm("om_changed_app","Storage measurement wrong app")
        action("wrong-card")
        time.sleep(1.6)
        assert not sql(db,"SELECT 1 FROM main_channel_received WHERE event='om_changed_app'")
        assert sql(db,"SELECT count(*) FROM issues") == [(1,)]
        assert len(history_starts()) == 5

        # Discard the disposable wrong-app source's queues before allowing the
        # fixture's next generation to connect under the original profile.
        for key in (MESSAGE, CARD):
            (root / f"lark-events-{key}.ndjson").unlink()
            (root / f"lark-diagnostics-{key}").unlink()
        app.unlink()
        (root / "lark-p2p-is-group").touch()
        rows = wait_for(history_starts, lambda rows: len(rows) == 7, timeout=10)
        dm("om_not_p2p","Storage measurement wrong chat type")
        time.sleep(0.9)
        assert not sql(db,"SELECT 1 FROM main_channel_received WHERE event='om_not_p2p'")
        (root / "lark-events-im.message.receive_v1.ndjson").unlink()
        (root / "lark-p2p-is-group").unlink()
        message_pid = next(pid for key, _, pid in reversed(rows) if key == MESSAGE)
        os.kill(message_pid, signal.SIGTERM)
        wait_for(history_starts, lambda rows: len(rows) == 8, timeout=22)
        dm("om_correct_p2p","Storage measurement restored P2P",listed=True)
        wait_for(lambda: sql(db,"SELECT 1 FROM main_channel_received WHERE event='om_correct_p2p'"), bool)

    groups.write_text(json.dumps({**group_config,"intake":{"bot_open_id":"ou_bad_pin"}}))
    with start():
        action("wrong-pin-action")
        # A successful Bot Info lookup that disagrees with the pin must
        # never be treated as the older CLI's missing-open-ID fallback.
        wait_for(history_starts, lambda rows: len(rows) == 13)
        time.sleep(0.7)
        assert sql(db,"SELECT count(*) FROM issues") == [(1,)]
    (root / f"lark-events-{CARD}.ndjson").unlink()
    groups.write_text(json.dumps({**group_config,"intake":{"bot_open_id":"ou_tend"}}))
    (root / "bot-info-missing").touch()
    with start():
        action("legacy-successful-info")
        wait_for(lambda: sql(db,"SELECT count(*) FROM issues"), lambda count: count == [(2,)])
    print("PASS late executable convergence, cold and same-PID app verification, P2P revalidation and Bot pins")


def delivery_and_shutdown_checks(args, root, fds):
    address = free_port()
    prepare(root, free_port())
    env, provider, groups = setup_provider(root, address)
    groups.write_text(json.dumps({**json.loads(groups.read_text()), "app_id":"cli_group"}))
    (root / "realtime-group-mode").touch()
    (root / "quick-card-once").touch()
    if sys.platform == "linux":
        (root / "consumer-shutdown-helper").touch()
    db = root / "server.sqlite"
    pid_file = root / "server-pid"
    with sqlite3.connect(provider) as conn:
        conn.executescript("CREATE TABLE reactions(target PRIMARY KEY,id UNIQUE); CREATE TABLE reaction_calls(method,target,path,params);")
    helper = None
    with server(args.server, root, env, listen=address, feishu_groups_config=groups,
                web_origin="https://tend.example", pass_fds=fds, pid_file=pid_file):
        count = lambda: sql(db, "SELECT count(*) FROM issue_group_entries")
        wait_for((root / "quick-card-sent").exists, bool)
        wait_for((root / "quick-card-identity-retried").exists, bool)
        wait_for(count, lambda rows: rows == [(1,)])
        log = root / "lark-event-consumers"
        def started():
            return [json.loads(line) for line in log.read_text().splitlines()]
        wait_for(started, lambda rows: sum(key == CARD for key, _, _ in rows) >= 2)
        assert count() == [(1,)]

        # The unbound owner P2P shortcut previously warmed the same gateway
        # that would next receive the follow-up mention, but not the plain
        # message's gateway. Only the event pipe supplies these two messages.
        def payload(chat, id, content, *, dm=False, mention=False):
            return {"chat_id":chat, "chat_type":"p2p" if dm else "group", "message_id":id,
                    "sender_id":"ou_owner", "sender_type":"user", "message_type":"text",
                    "create_time":str(int(time.time() * 1000)), "content":content,
                    "mentions":[{"id":"ou_tend","key":"@_user_1","name":"Tend"}] if mention else []}
        publish(root, MESSAGE, payload("oc_unbound", "om_ordered_entry", "/new", dm=True))
        [(chat, issue)] = wait_for(lambda: sql(db, """SELECT b.chat_id,b.issue_id FROM issue_group_bindings b
            JOIN issue_short_numbers n ON n.issue_id=b.issue_id WHERE n.number=2 AND b.state='active'"""), bool)
        hold = root / "hold-live-bot-info"
        hold.touch()
        try:
            publish(root, MESSAGE, payload(chat, "om_ordered_plain", "Original owner objective"))
            wait_for((root / "live-bot-info-in-flight").exists, bool)
            publish(root, MESSAGE, payload(chat, "om_ordered_followup", "Later owner followup", mention=True))
            time.sleep(0.7)
            assert not sql(db, "SELECT id FROM tasks WHERE issue_id=?", issue)
        finally:
            hold.unlink()
        wait_for(lambda: sql(db,"SELECT provider_id FROM issue_group_inbox WHERE chat=?",chat),
                 lambda rows: len(rows) == 2)
        assert sql(db,"SELECT title,objective FROM issues WHERE id=?",issue) == [
            ("Original owner objective", "Original owner objective")]

        if sys.platform == "linux":
            helper_file = root / "consumer-helper-pid"
            helper, group = map(int, wait_for(
                lambda: helper_file.read_text().split() if helper_file.exists() else [],
                lambda fields: len(fields) == 2))
            assert any(key == MENU and pid == group for key, _, pid in started())
            assert Path(f"/proc/{helper}/stat").exists()
            assert Path(f"/proc/{pid_file.read_text()}/stat").exists()
    # chat.server() sent normal SIGTERM to the actual Tend Server PID. The
    # surviving watchdog must terminate AND reap its adopted helper.
    if helper is not None:
        wait_for(lambda: not Path(f"/proc/{helper}/stat").exists(), bool, timeout=4)
    print("PASS dependency-ordered intake, one-shot pipe-tail delivery across identity failure and Server SIGTERM cleanup")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    for name in ("server", "cli", "runner"):
        parser.add_argument(name,type=lambda path: Path(path).resolve())
    with tempfile.TemporaryDirectory() as directory, fixture_process_lifetime() as fds:
        args = parser.parse_args()
        run(args, Path(directory), fds)
    with tempfile.TemporaryDirectory() as directory, fixture_process_lifetime() as fds:
        merge_forward_checks(args, Path(directory), fds)
    with tempfile.TemporaryDirectory() as directory, fixture_process_lifetime() as fds:
        merge_forward_original_checks(args, Path(directory), fds)
    with tempfile.TemporaryDirectory() as directory, fixture_process_lifetime() as fds:
        generation_checks(args, Path(directory), fds)
    with tempfile.TemporaryDirectory() as directory, fixture_process_lifetime() as fds:
        delivery_and_shutdown_checks(args, Path(directory), fds)
