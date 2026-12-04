"""Exercise the real Telegram inbound, topic and reaction workers with a Bot API fixture."""
import argparse
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Event
import time
from urllib.request import Request, urlopen

from chat import lose_first_response, server, wait_for
from fixture_sql import sql
from issue_chat import free_port, prepare
from issue_feishu_groups import fixture_process_lifetime, reply_placement, running_runner, setup_provider

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "fixtures"))
from main_channel_telegram import telegram


def args_for_test(description):
    parser = argparse.ArgumentParser(description=description)
    for program in ("server", "cli", "runner"):
        parser.add_argument(program, type=lambda value: Path(value).resolve())
    return parser.parse_args()


class Scenario:
    def __init__(self, args, root, tg, pass_fds, *, forum=True):
        self.args, self.root, self.tg, self.pass_fds = args, root, tg, pass_fds
        self.address = free_port()
        prepare(root, free_port())
        self.env, self.provider, self.feishu = setup_provider(root, self.address)
        self.db = root / "server.sqlite"
        self.channels = root / "channels.json"
        token = root / "tg-token"
        token.write_text("123:fixture")
        token.chmod(0o600)
        config = {"token_file":str(token), "user_id":42,"chat_id":42,"api_base":tg.url}
        if forum:
            config["forum_chat_id"] = tg.forum
        self.channels.write_text(json.dumps({"telegram":config}))
        (root / "telegram-issue-mode").touch()

    def cli(self, *words):
        return json.loads(subprocess.check_output([self.args.cli,*words],env=self.env,timeout=10))

    def start(self, *, feishu=False, **options):
        return server(self.args.server,self.root,self.env,listen=self.address,pass_fds=self.pass_fds,
                      main_channels_config=self.channels,web_origin="https://tend.example",
                      feishu_groups_config=self.feishu if feishu else None, **options)

    def runner(self):
        return running_runner(self.args.runner,self.root,self.env,pass_fds=self.pass_fds)

    def topic(self, issue):
        if issue.startswith("#"):
            wait_for(lambda:sql(self.db,"SELECT 1 FROM issue_short_numbers WHERE number=?",int(issue[1:])),bool)
        return wait_for(lambda:self.cli("issue","telegram-topic",issue),
                        lambda x:x["state"]=="active",timeout=10)

    def find(self, needle, *, chat=None, thread=None):
        return next(((m,f) for m,f in self.tg.sent
                     if (chat is None or m["chat"]["id"]==chat)
                     and (thread is None or m.get("message_thread_id")==thread)
                     and needle in (f.get("text") or f.get("rich_message",{}).get("markdown",""))), None)

    def number(self, title):
        return wait_for(lambda: sql(self.db,"SELECT n.number,i.id FROM issue_short_numbers n JOIN issues i ON i.id=n.issue_id WHERE i.title=?",title),
                        bool,timeout=12)[0]

    def marker(self, issue, name):
        return self.root / f"{issue}-{name}"

    def mock_cq(self, change):
        tool = self.root / "fixture-cq"
        result = self.root / "cq-result"
        tool.write_text(f"#!{sys.executable}\n"
                        "import sys\nfrom pathlib import Path\n"
                        f"assert sys.argv[1:] == ['cq', 'change', 'show', '--repo', 'lynx/template-assembler', '--change', '{change}']\n"
                        "result = Path(__file__).with_name('cq-result')\n"
                        "print(result.read_text(), end='', flush=True)\n"
                        "result.with_name('cq-observed').touch()\n")
        tool.chmod(0o700)
        config = json.loads(self.feishu.read_text())
        config.update(app_id="cli_group", cq_cli=str(tool))
        self.feishu.write_text(json.dumps(config))
        mr = f"https://code.byted.org/lynx/template-assembler/merge_requests/{change}"

        def expose(*rooms):
            result.write_text(f"External ID: {change}\nWeb URL: {mr}\n"
                              f"Submitted To Upstream: false\nReview Groups: {', '.join(rooms)}\n"
                              "Updated Time: 2026-01-01\n")

        return mr, expose


def mention(text):
    return [{"type":"mention","offset":0,"length":len(text.split()[0])}]


def react(tg, chat, message, value):
    return wait_for(lambda:(chat,message,value) in tg.room_reactions,bool,timeout=10)


def linked_pull_titles(s, tg):
    mr, expose = s.mock_cq(849201)
    expose("oc_review")
    review_members = s.root / "review-members.json"
    # Keep CQ-discovered bindings pending even if history runs before restart.
    review_members.write_text(json.dumps({"oc_review": "approval"}))
    (s.root / "realtime-group-mode").touch()
    groups = json.loads(s.feishu.read_text())
    groups["intake"] = {"bot_open_id": "ou_tend", "verification_token": "fixture-token"}
    s.feishu.write_text(json.dumps(groups))
    gh = s.root / "fixture-gh"
    gh.write_text(f"#!{sys.executable}\n"
                  "import json, sys\n"
                  "if 'head=example:child-work' not in sys.argv: sys.exit(1)\n"
                  "print(json.dumps([{'number': 46, 'head': {'ref': 'child-work', "
                  "'repo': {'full_name': 'example/guide'}}}]))\n")
    gh.chmod(0o700)
    child_pr = "https://github.com/example/guide/pull/45"
    discovered_pr = "https://github.com/example/guide/pull/46"

    def create(prompt, *flags):
        return s.cli("issue", "create", prompt, "--backlog", *flags)

    def feishu_binding(issue):
        return wait_for(lambda: s.cli("issue", "feishu-group", issue), lambda row: row["state"] == "active")

    def start():
        return s.start(feishu=True, github_cli=gh, codebase_cli="/bin/false")

    with start():
        root = create("Linked room titles", "--feishu-group", "--telegram-topic")
        parent, number = root["issue_id"], root["short_number"]
        child = create("Child work")["issue_id"]
        # Public creation only supports top-level Issues. Seed the parent edge
        # here, then exercise the real link endpoint and discovery worker.
        with sqlite3.connect(s.db) as conn:
            conn.execute("UPDATE issues SET parent_issue_id=? WHERE id=?", (parent, child))
        chat = feishu_binding(parent)["chat_id"]
        thread = s.topic(parent)["message_thread_id"]

        def feishu_names():
            return sql(s.provider, "SELECT method,name FROM title_history WHERE chat=? ORDER BY rowid", chat)

        plain = f"#{number} Linked room titles"
        assert feishu_names() == [("POST", plain + " · Tend")]
        assert tg.topics[thread]["name"] == plain + " · Tend"

        def wait_for_titles(suffix):
            expected = plain + suffix + " · Tend"
            wait_for(feishu_names, lambda names: names[-1] == ("PUT", expected), timeout=8)
            wait_for(lambda: tg.topics[thread]["name"], lambda name: name == expected, timeout=4)

        s.cli("pr", "link", child, child_pr, "child-room-title-pr")
        wait_for_titles(" · PR #45")
        s.cli("pr", "link", parent, mr, "parent-room-title-mr")
        wait_for_titles(" · MR !849201 PR #45")

        manual = create("Manual and shared review binding")["issue_id"]
        s.cli("issue", "feishu-group", manual, "bind", "oc_rebind")
        feishu_binding(manual)
        s.cli("pr", "link", manual, mr, "manual-room-pr")

        def review_states():
            return sql(s.db, """SELECT state FROM issue_group_bindings
                                WHERE issue_id IN (?,?) AND review_url=? AND chat_id='oc_review'""",
                       parent, manual, mr)

        # CQ publication and provider admission are independent loops. Wait
        # only for the durable CQ rows here, then use startup reconciliation.
        wait_for(review_states, lambda rows: rows == [("pending",)] * 2, timeout=25)

    review_members.write_text(json.dumps({"oc_review": "joined"}))
    with start():
        wait_for(review_states, lambda rows: rows == [("active",)] * 2, timeout=8)

        external_f = "@_user_1 External Feishu pull title"
        body = {"schema": "2.0", "header": {"event_type": "im.message.receive_v1", "app_id": "cli_group",
                "token": "fixture-token", "event_id": "external-pull-title-feishu"}, "event": {
            "sender": {"sender_id": {"open_id": "ou_owner"}, "sender_type": "user"},
            "message": {"chat_id": "oc_multi", "chat_type": "group", "message_id": "om_external_pull",
                        "create_time": str(int(time.time() * 1000)), "message_type": "text",
                        "content": json.dumps({"text": external_f}), "mentions": [
                            {"key": "@_user_1", "name": "Tend", "id": {"open_id": "ou_tend"}}]}}}
        request = Request(f"http://{s.address}/api/v1/feishu/group-events", data=json.dumps(body).encode(),
                          headers={"Content-Type": "application/json"})
        with urlopen(request, timeout=8) as response:
            assert json.load(response) == {}
        _, external_feishu = s.number("External Feishu pull title")
        feishu_binding(external_feishu)
        s.cli("pr", "link", external_feishu, child_pr, "external-feishu-pull-title")

        external_t = "@fixture_bot External Telegram pull title"
        tg.room_input(-1009876, 81, text=external_t, entities=mention(external_t))
        _, external_telegram = s.number(external_t)
        assert not s.topic(external_telegram)["dedicated"]
        s.cli("pr", "link", external_telegram, child_pr, "external-telegram-pull-title")

        # Seed an automatic discovery job as if Runner sync had recorded a
        # pushed branch. No subsequent command wakes either room worker.
        branches = [{"repo_id": "fixture-repo", "repository": "example/guide",
                     "head_repository": "example/guide", "branch": "child-work"}]
        with sqlite3.connect(s.db) as conn:
            conn.execute("""INSERT INTO pull_discoveries (operation_id,issue_id,task_id,automatic,state,branches)
                            VALUES ('child-room-title-discovery',?,'fixture-task',1,'pending',?)""",
                         (child, json.dumps(branches)))
        wait_for(lambda: sql(s.db, "SELECT url FROM issue_pulls WHERE issue_id=? AND url=?", child, discovered_pr), bool)
        wait_for_titles(" · MR !849201 PR #45 #46")

        assert not sql(s.provider, "SELECT chat FROM title_history WHERE method='PUT' AND chat<>?", chat)
        assert [tid for method, tid, _ in tg.topic_calls if method == "editForumTopic"] == [thread] * 3
        assert all(fields["chat_id"] == tg.forum for _, fields in tg.topic_state_requests)
        for table in ("issue_group_bindings", "telegram_issue_topics"):
            [(nav,)] = sql(s.db, f"SELECT nav_text FROM {table} WHERE issue_id=? AND nav_text IS NOT NULL", parent)
            assert nav.splitlines()[-1] == mr and child_pr not in nav and discovered_pr not in nav
    print("PASS direct and discovered child pull links rename both dedicated rooms while keeping shared and external rooms unchanged")


def exercise(s, tg):
    upload_held = Event()
    with s.start(), lose_first_response(s.address, drop_when=lambda _: False,
            block_upload=upload_held.is_set) as (proxy, _), running_runner(
                s.args.runner, s.root, {**s.env, "TEND_URL":f"http://{proxy}"}, pass_fds=s.pass_fds):
        wait_for(lambda:sql(s.db,"SELECT id FROM runners WHERE id='demo-runner'"),bool)
        wait_for(lambda:tg.polling==1,bool)
        start = time.monotonic()
        tg.input(1,text="/start@fixture_bot")
        welcome, fields = wait_for(lambda:s.find("已连接 Tend 主会话",chat=42),bool)
        assert time.monotonic()-start < 3
        assert fields["reply_markup"]["inline_keyboard"][0][0]["callback_data"]=="tend:new_issue"
        tg.click(welcome,query="same-new")
        tg.click(welcome,query="same-new")
        first=s.topic("#1")
        blank=first["issue_id"]
        thread=first["message_thread_id"]
        assert first["topic_url"]==f"https://t.me/c/1234567890/{thread}"
        _, entry=wait_for(lambda:s.find("已创建 #1",chat=42),bool)
        assert entry["reply_markup"]["inline_keyboard"][0][0]["url"]==first["topic_url"]
        assert entry["reply_markup"]["inline_keyboard"][1][0]["callback_data"]=="tend:new_issue"
        assert first["topic_url"] in (entry.get("text") or entry["rich_message"]["markdown"])
        tg.input(2,text="/new@FIXTURE_BOT")
        original=s.topic("#2")
        tg.room_input(-100222,3,text="not a command")
        tg.room_input(tg.forum,4,thread=thread,owner=False,text="Not authorized to start")
        wait_for(lambda:sql(s.db,"SELECT owner FROM telegram_issue_inbox WHERE issue=? AND provider_id=4",blank),bool)
        assert sql(s.db,"SELECT q.urgent FROM issue_group_unassigned q JOIN telegram_issue_inbox i ON i.local_id=q.local_id WHERE i.issue=? AND i.provider_id=4",blank)==[(0,)]
        assert sql(s.db,"SELECT task_id FROM direct_issue_admissions WHERE issue_id=?",blank)==[(None,)]
        assert sql(s.db,"SELECT count(*) FROM issues")==[(2,)]

        tg.room_input(tg.forum,5,thread=thread,text="TG live")
        bubble, published=wait_for(lambda:s.find("TG FIRST TG live",thread=thread),bool,timeout=12)
        assert published["reply_parameters"]["message_id"]==5
        react(tg,tg.forum,5,True)
        react(tg,tg.forum,5,False)
        s.marker(blank,"advance").touch()
        latest, _=wait_for(lambda:s.find("TG LATEST TG live",thread=thread),bool)
        assert latest["message_id"]==bubble["message_id"]
        s.marker(blank,"finish").touch()
        final, _=wait_for(lambda:s.find("TG FINAL TG live",thread=thread),bool)
        assert final["message_id"]==bubble["message_id"]
        assert not any("TG FINAL TG live" in (body or "") for body in tg.initial_text.values())
        assert s.cli("issue","read","#1")["title"]=="TG live"

        second=original["issue_id"]
        second_thread=original["message_thread_id"]
        assert s.cli("issue","telegram-topic",second,"stop")["state"]=="stopped"
        tg.room_input(tg.forum,14,thread=second_thread,text="Ignored while stopped")
        tg.input(15,text="/start")
        wait_for(lambda:sql(s.db,"SELECT 1 FROM main_channel_received WHERE event='message:15'"),bool)
        assert not sql(s.db,"SELECT 1 FROM telegram_issue_inbox WHERE issue=? AND provider_id=14",second)
        assert s.cli("issue","telegram-topic",second,"create")["message_thread_id"]==second_thread
        tg.room_input(tg.forum,16,thread=second_thread,text="No automatic start after resuming a stopped topic")
        wait_for(lambda:sql(s.db,"SELECT 1 FROM telegram_issue_inbox WHERE issue=? AND provider_id=16",second),bool)
        assert sql(s.db,"SELECT task_id FROM direct_issue_admissions WHERE issue_id=?",second)==[(None,)]

        tg.input(6,text="/new TG dm prompt")
        n,issue=s.number("TG dm prompt")
        started=s.marker(issue,"running")
        wait_for(started.exists,bool)
        react(tg,42,6,True)
        dm=s.topic(f"#{n}")
        wait_for(lambda:s.find(f"已创建 #{n}",chat=42),bool)
        s.marker(issue,"finish").touch()
        react(tg,42,6,False)
        _, reply=wait_for(lambda:s.find("TG FINAL TG dm prompt",thread=dm["message_thread_id"]),bool)
        assert "reply_parameters" not in reply
        tg.room_input(tg.forum,7,text="/new@fixture_bot forum command")
        n,_=s.number("forum command")
        s.topic(f"#{n}")

        created=s.cli("issue","create","CLI topic","--telegram-topic","--backlog")
        assert created["telegram_topic"]["state"] in ("pending","active")
        cli_topic=s.topic(created["issue_id"])
        assert s.cli("issue","read",created["issue_id"])["telegram_topic"]["topic_url"]==cli_topic["topic_url"]
        assert tg.polling == 1
        s.cli("chat","send","main","TG create topic from Router")
        n,_=s.number("TG router")
        s.topic(f"#{n}")
        receipt=wait_for(lambda:sql(s.root/"app.sqlite","SELECT receipt FROM dispatch_receipts WHERE input='TG create topic from Router'"),bool)
        assert json.loads(receipt[0][0])["telegram_topic"]["dedicated"]

        external=-100222
        tagged="@FiXtUrE_BoT external request"
        tg.room_input(external,8,owner=False,text=tagged,entities=mention(tagged))
        tg.room_input(external,9,text="@fixture_bot plain text is not targeting")
        tg.room_input(external,10,text=tagged,entities=mention(tagged))
        n,issue=s.number(tagged)
        ext=s.topic(f"#{n}")
        assert not ext["dedicated"] and ext["chat_id"]==external
        result, data=wait_for(lambda:s.find("TG FINAL "+tagged,chat=external),bool)
        assert data["reply_parameters"]["message_id"]==10
        assert sql(s.db,"SELECT provider_id FROM telegram_issue_inbox WHERE issue=?",issue)==[(10,)]
        assert s.cli("issue","telegram-topic",issue,"stop")["state"]=="stopped"
        tg.room_input(external,11,text="@fixture_bot stopped",entities=mention("@fixture_bot stopped"))
        tg.input(12,text="/start")
        wait_for(lambda:sql(s.db,"SELECT feedback FROM main_channel_received WHERE event='message:12'"),bool)
        assert not sql(s.db,"SELECT 1 FROM telegram_issue_inbox WHERE provider_id=11")
        assert s.cli("issue","telegram-topic",issue,"create")["state"]=="active"
        tg.room_input(external,13,text="TG answer after resume",reply_to_message=result)
        wait_for(lambda:s.find("TG FINAL TG answer after resume",chat=external),bool)

        # The native Run keeps its first bubble on the original input. A
        # received Steer changes the separate final target without moving it.
        for case, mid in (("steer",20), ("uncertain",30), ("unavailable",40), ("long",50), ("rejected",55)):
            prior=sql(s.db,"SELECT max(number) FROM issue_short_numbers")[0][0]
            tg.input(mid,text="/new")
            n,issue=wait_for(lambda:sql(s.db,
                "SELECT n.number,e.issue_id FROM telegram_issue_entries e JOIN issue_short_numbers n ON n.issue_id=e.issue_id WHERE e.blank_origin ORDER BY n.number DESC LIMIT 1"),
                lambda rows:bool(rows) and rows[0][0]>prior,
                timeout=12)[0]
            topic=s.topic(f"#{n}")
            assert n>2
            thread=topic["message_thread_id"]
            if case=="uncertain":
                tg.drop_text_once.add("TG FIRST TG uncertain")
            if case=="rejected":
                tg.reject_text_once.add("TG FIRST TG rejected")
            tg.room_input(tg.forum,mid+1,thread=thread,text=f"TG {case}")
            if case in {"uncertain","rejected"}:
                wait_for(lambda:sql(s.db,"SELECT provider_id,fenced,finished FROM telegram_issue_progress WHERE issue=?",issue),
                         lambda rows:rows==[(None,1,1)])
            if case=="rejected":
                s.marker(issue,"advance").touch()
                s.marker(issue,"finish").touch()
                wait_for(lambda:s.find("TG FINAL TG rejected",thread=thread),bool)
                assert s.find("TG FIRST TG rejected",thread=thread) is None
                assert s.find("TG LATEST TG rejected",thread=thread) is None
                continue
            progress, fields=wait_for(lambda:s.find(f"TG FIRST TG {case}",thread=thread),bool)
            if case=="steer":
                tg.room_input(tg.forum,mid+2,thread=thread,text="TG steered request")
                wait_for(s.marker(issue,"steered").exists,bool)
                wait_for(lambda:sql(s.db,"SELECT receipt_id FROM issue_input_steers WHERE receipt_id IS NOT NULL"),bool)
            if case=="unavailable":
                tg.reject_edits.add(progress["message_id"])
            s.marker(issue,"advance").touch()
            s.marker(issue,"finish").touch()
            needle="TG LONG FINAL" if case=="long" else f"TG FINAL TG {case}"
            final, data=wait_for(lambda:s.find(needle,thread=thread),bool)
            assert final["message_id"]!=progress["message_id"]
            assert data["reply_parameters"]["message_id"]==mid+(2 if case=="steer" else 1)
            assert sum((initial or "").startswith(f"正在处理\nTG FIRST TG {case}")
                       for initial in tg.initial_text.values())==1
            if case in {"steer","long"}:
                wait_for(lambda:s.find("本轮已结束",thread=thread),bool)

        # File-backed ingress uses the same immutable upload ledger as main Chat.
        tg.resources["issue-image.png"]=b"synthetic image bytes"
        tg.room_input(tg.forum,60,thread=dm["message_thread_id"],caption="TG photo attachment",
                      photo=[{"file_id":"issue-image.png","file_size":len(tg.resources["issue-image.png"]),
                              "width":10,"height":10}])
        [(upload,)]=wait_for(lambda:sql(s.db,"SELECT a.id FROM chat_uploads a JOIN telegram_issue_uploads f ON f.upload_id=a.id"),bool)
        assert (s.root/"server.artifacts"/upload).read_bytes()==tg.resources["issue-image.png"]
        wait_for(lambda:s.find("TG FINAL TG photo attachment",thread=dm["message_thread_id"]),bool)

        # Keep report parts pending long enough for the stopped Run to be
        # observable. The progress must not claim a delivered report yet.
        report=s.cli("issue","create","TG report","--telegram-topic")
        rid=report["issue_id"]
        thread=s.topic(rid)["message_thread_id"]
        bubble,_=wait_for(lambda:s.find("TG FIRST TG report",thread=thread),bool)
        s.marker(rid,"advance").touch()
        wait_for(lambda:s.find("TG LATEST TG report",thread=thread),bool)
        tg.unavailable=True
        upload_held.set()
        s.marker(rid,"finish").touch()
        s.marker(rid,"publish-report").touch()
        wait_for(lambda:sql(s.db,"SELECT 1 FROM telegram_issue_parts p JOIN telegram_issue_outbox o ON o.seq=p.seq WHERE o.issue=? AND o.kind='report_parts' AND p.state='pending'",rid),bool)
        assert s.find("已更新报告",thread=thread) is None
        tg.unavailable=False
        wait_for(lambda:s.find("TG FORMAL REPORT",thread=thread),bool,timeout=20)
        [(original,)]=wait_for(lambda:sql(s.db,"""SELECT a.id FROM artifacts a JOIN telegram_issue_parts p ON p.artifact=a.id
            WHERE a.issue_id=? AND NOT a.available AND p.state='pending'""",rid),bool)
        s.cli("issue","cancel",rid,"The Runner original is still uploading")
        assert not tg.topics[thread]["closed"] and s.find(original,thread=thread) is None
        assert s.find("已更新报告",thread=thread) is None
        upload_held.clear()
        done,_=wait_for(lambda:s.find("已更新报告",thread=thread),bool,timeout=20)
        assert done["message_id"]==bubble["message_id"]
        assert sum("evidence" in (body or "") for body in tg.initial_text.values()) >= 3
        assert any(method=="sendDocument" and fields.get("document")==b"Synthetic Telegram evidence."
                   for method,fields in tg.requests)
        wait_for(lambda:tg.topics[thread]["closed"],bool)

        asked=s.cli("issue","create","TG attention","--telegram-topic")
        at=s.topic(asked["issue_id"])
        tid=at["message_thread_id"]
        question,_=wait_for(lambda:s.find("TG QUOTED DECISION",thread=tid),bool)
        tg.room_input(tg.forum,70,thread=tid,owner=False,text="Wrong author",reply_to_message=question)
        tg.room_input(tg.forum,71,thread=tid,text="Owner exact answer",reply_to_message=question)
        wait_for(lambda:sql(s.db,"SELECT answer FROM attentions WHERE issue_id=? AND answer='Owner exact answer'",asked["issue_id"]),bool)
        wait_for(lambda:s.find("TG DECISION RECEIVED",thread=tid),bool)
        assert tg.max_polling==1
        print("PASS Telegram topics, owner scope, CLI and Router parity, long poll, reactions, progress and exact replies")


def file_intake_and_forum(s, tg):
    tg.forum_owner={"status":"left"}
    with s.start():
        tg.input(100,text="/start")
        wait_for(lambda:s.find("已连接 Tend 主会话",chat=42),bool)
        tg.input(101,text="/new")
        _, pending=wait_for(lambda:s.find("话题尚未就绪",chat=42),bool)
        assert pending["reply_markup"]["inline_keyboard"][0][0]["callback_data"]=="tend:new_issue"
        assert "Telegram forum verification:" in s.cli("issue","telegram-topic","#1")["last_error"]
        tg.forum_owner={"status":"restricted","is_member":True,"can_send_messages":True,"can_send_documents":False}
        original=s.topic("#1")
        wait_for(lambda:s.find("话题已就绪 #1",chat=42),bool)
        assert original["last_error"] is None

        a=s.cli("issue","create","Ordered files","--backlog","--telegram-topic")["issue_id"]
        first=s.topic(a)["message_thread_id"]
        b=s.cli("issue","create","Independent room","--backlog","--telegram-topic")["issue_id"]
        second=s.topic(b)["message_thread_id"]
        slow={"file_id":"room-transient.dat","file_name":"room-transient.dat","file_size":3}
        tg.file_failures[slow["file_id"]]=503
        tg.room_input(tg.forum,102,thread=first,owner=False,caption="Transient reference",document=slow)
        tg.room_input(tg.forum,103,thread=first,text="Must follow the reference")
        tg.room_input(tg.forum,104,thread=second,text="Independent owner input")
        tg.input(105,text="/new")
        wait_for(lambda:sql(s.db,"SELECT 1 FROM telegram_issue_inbox WHERE issue=? AND provider_id=104",b),bool)
        wait_for(lambda:s.find("已创建 #4",chat=42),bool)
        assert not sql(s.db,"SELECT 1 FROM telegram_issue_inbox WHERE issue=? AND provider_id=103",a)
        tg.resources[slow["file_id"]]=b"123"
        wait_for(lambda:sql(s.db,"SELECT provider_id FROM telegram_issue_inbox WHERE issue=? ORDER BY rowid",a),
                 lambda rows:rows==[(102,),(103,)])
        assert sql(s.db,"SELECT a.name FROM telegram_issue_uploads f JOIN chat_uploads a ON a.id=f.upload_id")==[("room-transient.dat",)]

        bad={"file_id":"room-invalid.dat","file_name":"room-invalid.dat","file_size":3}
        tg.file_failures[bad["file_id"]]=400
        tg.room_input(tg.forum,106,thread=first,caption="Caption retained",document=bad)
        tg.room_input(tg.forum,107,thread=first,text="Released after bounded retries")
        _, guidance=wait_for(lambda:s.find("暂无法下载",thread=first),bool,timeout=18)
        assert guidance["reply_parameters"]["message_id"]==106
        assert tg.file_requests.count(bad["file_id"])==4
        wait_for(lambda:sql(s.db,"SELECT provider_id FROM telegram_issue_inbox WHERE issue=? ORDER BY rowid",a),
                 lambda rows:rows==[(102,),(103,),(106,),(107,)])
        large={"file_id":"oversize","file_name":"large.zip","file_size":21*1024*1024}
        tg.room_input(tg.forum,108,thread=first,document=large)
        tg.room_input(tg.forum,109,thread=first,owner=False,document=large)
        tg.room_input(tg.forum,108,thread=first,document=large)
        tg.room_input(tg.forum,110,thread=first,text="Later owner input")
        _, guidance=wait_for(lambda:s.find("文件超过 Telegram",thread=first),bool)
        assert guidance["reply_parameters"]["message_id"]==108
        wait_for(lambda:sql(s.db,"SELECT 1 FROM telegram_issue_inbox WHERE issue=? AND provider_id=110",a),bool)
        assert not sql(s.db,"SELECT 1 FROM telegram_issue_inbox WHERE issue=? AND provider_id IN (108,109)",a)
        assert sql(s.db,"SELECT source FROM telegram_issue_outbox WHERE issue=? AND kind='room_notice' ORDER BY seq",a)==[
            ("106",),("108",)]
        # Hold the provider request open, not just between retries. A file
        # in an unrelated room can still be hydrated and admitted.
        release=Event()
        tg.file_gates["held.dat"]=release
        tg.resources.update({"held.dat":b"old", "fast.dat":b"new"})
        try:
            tg.room_input(tg.forum,111,thread=first,document={"file_id":"held.dat","file_size":3})
            wait_for(lambda:"held.dat" in tg.file_requests,bool)
            tg.room_input(tg.forum,112,thread=second,document={"file_id":"fast.dat","file_size":3})
            wait_for(lambda:sql(s.db,"SELECT 1 FROM telegram_issue_inbox WHERE issue=? AND provider_id=112",b),bool)
            assert not sql(s.db,"SELECT 1 FROM telegram_issue_inbox WHERE issue=? AND provider_id=111",a)
        finally:
            release.set()
        wait_for(lambda:sql(s.db,"SELECT 1 FROM telegram_issue_inbox WHERE issue=? AND provider_id=111",a),bool)
        # The size can be absent from the Update and only known at getFile.
        tg.resources["late-size.dat"]=b"fixture"
        tg.reported_file_sizes["late-size.dat"]=21*1024*1024
        tg.room_input(tg.forum,113,thread=first,caption="Oversize is not an instruction",
                      document={"file_id":"late-size.dat"})
        tg.room_input(tg.forum,114,thread=first,text="After late size rejection")
        wait_for(lambda:sql(s.db,"SELECT 1 FROM telegram_issue_inbox WHERE issue=? AND provider_id=114",a),bool)
        wait_for(lambda:sql(s.db,"SELECT 1 FROM telegram_issue_outbox WHERE issue=? AND kind='room_notice' AND source='113'",a),bool)
        assert not sql(s.db,"SELECT 1 FROM telegram_issue_inbox WHERE issue=? AND provider_id=113",a)
        gif = {"file_id":"native-topic-gif", "file_name":"loop.gif", "file_size":6}
        tg.resources[gif["file_id"]] = b"GIF89a"
        issues = sql(s.db, "SELECT count(*) FROM issues")
        tg.room_input(tg.forum, 115, thread=first, animation=gif, document=gif)
        _, guidance = wait_for(lambda: s.find("Tend 支持文字", thread=first), bool)
        assert guidance["reply_parameters"]["message_id"] == 115
        assert gif["file_id"] not in tg.file_requests
        assert not sql(s.db, "SELECT 1 FROM telegram_issue_inbox WHERE issue=? AND provider_id=115", a)
        assert sql(s.db, "SELECT count(*) FROM issues") == issues
        assert tg.max_polling==1
    print("PASS ordered, bounded room hydration, owner-only media guidance, and Forum verification isolation")


def review_origin_stays_in_feishu(s, tg):
    (s.root / "telegram-issue-mode").unlink()
    (s.root / "review-members.json").write_text('{"oc_review_a":"joined","oc_review_b":"joined"}')
    mr, expose = s.mock_cq(17)
    expose("oc_review_a", "oc_review_b")
    with s.start(feishu=True, github_cli="/bin/false", codebase_cli="/bin/false"), s.runner():
        wait_for(lambda: s.cli("runner", "list"), bool)
        issue = s.cli("issue", "create", "Review routing control", "--telegram-topic")["issue_id"]
        thread = s.topic(issue)["message_thread_id"]
        wait_for((s.root / "owner-ready").exists, bool)
        s.cli("pr", "link", issue, mr, "telegram-review-origin")
        wait_for(lambda: s.cli("issue", "feishu-group", issue)["review_groups"],
                 lambda rows: len(rows) == 2 and all(r["state"] == "active" for r in rows),
                 timeout=30)
        stamp = int(time.time() * 1000)
        with sqlite3.connect(s.provider) as db:
            db.executemany("INSERT INTO messages VALUES(?,?,'user','ou_reviewer','Ada',?,NULL,?)", [
                ("om_a", stamp, "review A", "oc_review_a"),
                ("om_b", stamp + 1, "review B", "oc_review_b")])
            for room in ("a", "b"):
                activation = f"om_start_{room}"
                db.execute("INSERT INTO messages VALUES(?,?,'user','ou_owner','Owner','Start',NULL,?)",
                           (activation, stamp-1, f"oc_review_{room}"))
                db.execute("INSERT INTO message_meta VALUES(?,?)", (activation, json.dumps({
                    "mentions": [{"id": "cli_group", "id_type": "app_id"}]})))
            db.executemany("INSERT INTO message_meta VALUES(?,?)", [
                ("om_a", json.dumps({"thread_id": "omt_a"})),
                ("om_b", json.dumps({"thread_id": "omt_b", "mentions": [
                    {"id": "cli_group", "id_type": "app_id"}]}))])
        wait_for(lambda: sql(s.db, """SELECT b.chat_id,o.reply_id,o.kind FROM issue_group_outbox o
                     JOIN issue_group_bindings b ON b.id=o.binding
                     WHERE o.reply_id IS NOT NULL AND o.provider_id IS NOT NULL ORDER BY o.kind"""),
                 lambda rows: rows == [("oc_review_b", "om_b", "attention"),
                                       ("oc_review_b", "om_b", "message_post"),
                                       ("oc_review_a", "om_a", "report_parts")], timeout=48)
        ordinary = "Ordinary Issue delivery after scoped review output"
        s.cli("issue", "message", issue, ordinary)
        wait_for(lambda: s.find(ordinary, chat=tg.forum, thread=thread), bool)
        # No queued Telegram delivery (and thus no provider receipt to quote
        # for an Attention answer), even if the worker has not sent it yet.
        assert not sql(s.db, """SELECT o.kind FROM telegram_issue_outbox o
                   JOIN issue_review_routes r ON r.source=o.source WHERE o.issue=?""", issue)
        assert not any(s.find(text, chat=tg.forum, thread=thread) for text in
                       ("review report A", "review reply B", "review decision B?"))

        # Exercise the deferred replay deterministically. For a revised
        # proposal, the originating Attention and outgoing operation differ.
        with sqlite3.connect(s.db) as db:
            db.execute("SAVEPOINT deferred_route")
            db.execute("INSERT INTO issue_review_routes(source,native_input) VALUES('unresolved-origin','native-review')")
            db.execute("INSERT INTO issue_group_dispatch VALUES(?,'proposal_revision','revision-op','unresolved-origin',2)", (issue,))
            assert db.execute("SELECT origin FROM issue_review_deferred WHERE source='revision-op'").fetchall() == [
                ("unresolved-origin",)]
            assert not db.execute("SELECT 1 FROM telegram_issue_outbox WHERE source='revision-op'").fetchall()
            db.execute("""UPDATE issue_review_routes SET local_id=(
                SELECT local_id FROM issue_group_inbox WHERE provider_id='om_b')
                WHERE source='unresolved-origin'""")
            assert db.execute("SELECT reply_id,reply_thread FROM issue_group_outbox WHERE source='revision-op'").fetchall() == [
                ("om_b", "omt_b")]
            assert not db.execute("SELECT 1 FROM issue_review_deferred WHERE source='revision-op'").fetchall()
            assert not db.execute("SELECT 1 FROM telegram_issue_outbox WHERE source='revision-op'").fetchall()
            db.execute("ROLLBACK TO deferred_route")
    print("PASS explicit and deferred Feishu review output stays in its original threads")


def live_photo_payload(tg, name):
    still = {"file_id":f"{name}-still", "width":32, "height":32, "file_size":6}
    tg.resources.update({still["file_id"]:b"static", f"{name}-motion":b"motion"})
    return {"live_photo":{"file_id":f"{name}-motion", "photo":[still], "width":32, "height":32, "duration":2},
            "photo":[still]}


def early_forum_messages(s, tg):
    release = Event()
    tg.topic_create_gate = release
    log = s.root / "server.log"
    with s.start(log_file=log):
        try:
            tg.room_input(tg.forum, 100, text="/new")
            [(thread, _)] = wait_for(lambda: list(tg.topics.items()), bool)
            [(original,)] = sql(s.db, "SELECT id FROM issues")
            assert s.cli("issue", "telegram-topic", original)["state"] == "uncertain"
            owner_text = "@fixture_bot first message while the receipt is held"
            tg.room_input(tg.forum, 101, thread=thread, owner=False, text="Early participant reference")
            tg.room_input(tg.forum, 102, thread=thread, text=owner_text, entities=mention(owner_text))
            tg.room_input(tg.forum, 102, thread=thread, text=owner_text, entities=mention(owner_text))
            tg.room_input(tg.forum, 103, thread=thread, text="Second early owner message")
            tg.room_input(tg.forum, 104, thread=999, text=owner_text, entities=mention(owner_text))
            tg.room_input(tg.forum, 105, text=owner_text, entities=mention(owner_text))
            tg.input(109, **live_photo_payload(tg, "private-live"))
            tg.input(106, text="/start")
            wait_for(lambda: s.find("已连接 Tend 主会话", chat=42), bool)
            _, guidance = wait_for(lambda: s.find("Tend 支持文字", chat=42), bool)
            assert guidance["reply_parameters"]["message_id"] == 109
            assert not release.is_set()
            assert s.cli("issue", "telegram-topic", original)["state"] == "uncertain"
            assert not any(file_id.startswith("private-live-") for file_id in tg.file_requests)
            assert not sql(s.db, "SELECT 1 FROM telegram_room_notices WHERE event='message:109'")
            assert sql(s.db, "SELECT id FROM issues") == [(original,)]
            assert not sql(s.db, "SELECT 1 FROM tasks")
            assert sql(s.db, "SELECT thread,event FROM telegram_room_pending WHERE awaiting_topic_until IS NOT NULL ORDER BY seq") == [
                (thread, f"room:{tg.forum}:{mid}") for mid in (101,102,103)] + [(999, f"room:{tg.forum}:104")]
        finally:
            release.set()
        confirmed = s.topic(original)
        assert confirmed["dedicated"] and confirmed["message_thread_id"] == thread
        wait_for(lambda: sql(s.db, "SELECT provider_id,owner FROM telegram_issue_inbox WHERE issue=? ORDER BY rowid", original),
                 lambda rows: rows == [(101,0),(102,1),(103,1)])
        wait_for(lambda: sql(s.db, "SELECT count(*) FROM telegram_room_pending"), lambda rows: rows == [(0,)])
        assert sql(s.db, "SELECT id,objective FROM issues") == [(original, owner_text)]
        assert sql(s.db, "SELECT issue_id FROM tasks") == [(original,)]
        tg.room_input(tg.forum, 107, thread=1000, text=owner_text, entities=mention(owner_text))
        tg.input(108, text="/start")
        wait_for(lambda: sql(s.db, "SELECT 1 FROM main_channel_received WHERE event='message:108'"), bool)
        assert sql(s.db, "SELECT id FROM issues") == [(original,)]
        assert not sql(s.db, "SELECT 1 FROM telegram_room_pending")
        assert "UNIQUE constraint failed" not in log.read_text()
    print("PASS early Forum messages attach in order and a held creation does not delay private rejection replies")


def external_media_notices(s, tg):
    with s.start():
        room, thread = -100222, 77
        caption = "@fixture_bot please use this file"
        addressed = {"caption":caption, "caption_entities":mention(caption)}
        large = {"file_id":"inline-oversize-external","file_size":21 * 1024 * 1024}
        tg.room_input(room, 200, thread=thread, document=large, **addressed)
        tg.resources["late-oversize-external"] = b"fixture"
        tg.reported_file_sizes["late-oversize-external"] = 21 * 1024 * 1024
        tg.room_input(-100223, 201, thread=81, document={"file_id":"late-oversize-external"}, **addressed)
        tg.room_input(-100224, 202, video={"file_id":"unsupported-external"},
                      reply_to_message={"message_id":501,"from":{"id":123}})
        tg.room_input(-100225, 203, owner=False, document=large, **addressed)
        tg.room_input(-100226, 204, owner=False, video={"file_id":"unsupported-non-owner"}, **addressed)
        gif = {"file_id":"animation-alias", "file_name":"loop.gif", "file_size":6}
        tg.resources[gif["file_id"]] = b"GIF89a"
        tg.room_input(-100227, 208, thread=82, animation=gif, document=gif, **addressed)
        tg.input(209, animation=gif, document=gif)
        live = live_photo_payload(tg, "external-live")
        tg.room_input(-100228, 210, thread=83, **live, **addressed)
        tg.input(205, text="/start")
        wait_for(lambda: sql(s.db, "SELECT 1 FROM main_channel_received WHERE event='message:205'"), bool)
        assert not sql(s.db, "SELECT 1 FROM issues")
        wait_for(lambda: sql(s.db, "SELECT chat,thread,reply_to FROM telegram_room_notices WHERE state='sent' ORDER BY reply_to"),
                 lambda rows: rows == [(room,thread,200),(-100223,81,201),(-100224,0,202),(-100227,82,208),(-100228,83,210)])
        _, guidance = wait_for(lambda: s.find("Tend 支持文字", chat=42), bool)
        assert guidance["reply_parameters"]["message_id"] == 209
        assert not sql(s.db, "SELECT 1 FROM issues")
        assert "inline-oversize-external" not in tg.file_requests
        assert gif["file_id"] not in tg.file_requests
        assert not any(file_id.startswith("external-live-") for file_id in tg.file_requests)
        assert "late-oversize-external" in tg.file_requests
        tg.room_input(room, 200, thread=thread, document=large, **addressed)

        def replies():
            return [(m["chat"]["id"], m.get("message_thread_id"), fields["reply_parameters"]["message_id"])
                    for m, fields in tg.sent
                    if fields.get("reply_parameters") and any(
                        label in (fields.get("text") or fields.get("rich_message",{}).get("markdown",""))
                        for label in ("文件超过 Telegram", "Tend 支持文字"))]

        ordinary = "@fixture_bot use the GIF I sent as a file"
        tg.room_input(room, 206, thread=thread, caption=ordinary, caption_entities=mention(ordinary), document=gif)
        _, issue = s.number(ordinary)
        assert s.topic(issue)["message_thread_id"] == thread
        assert tg.file_requests.count(gif["file_id"]) == 1
        assert sql(s.db, """SELECT a.name FROM telegram_issue_uploads f JOIN chat_uploads a ON a.id=f.upload_id
                            JOIN telegram_issue_inbox i ON i.local_id=f.local_id WHERE i.issue=?""", issue) == [("loop.gif",)]
        plain = "@fixture_bot use the plain photo"
        tg.room_input(-100228, 211, thread=83, caption=plain, caption_entities=mention(plain), photo=live["photo"])
        _, photo_issue = s.number(plain)
        assert s.topic(photo_issue)["message_thread_id"] == 83
        assert tg.file_requests.count("external-live-still") == 1
        assert "external-live-motion" not in tg.file_requests
        assert sql(s.db, """SELECT a.name FROM telegram_issue_uploads f JOIN chat_uploads a ON a.id=f.upload_id
                            JOIN telegram_issue_inbox i ON i.local_id=f.local_id WHERE i.issue=?""", photo_issue) == [("telegram-211.jpg",)]
        tg.room_input(room, 207, thread=thread, document=large, **addressed)
        wait_for(replies, lambda rows: (room,thread,207) in rows)
        assert sorted(replies(), key=lambda row:row[2]) == [
            (room,thread,200),(-100223,81,201),(-100224,None,202),(room,thread,207),(-100227,82,208),(42,None,209),(-100228,83,210)]
        assert sql(s.db, "SELECT issue,source FROM telegram_issue_outbox WHERE kind='room_notice'") == [(issue,"207")]
        assert sql(s.db, "SELECT count(*) FROM telegram_room_notices") == [(5,)]
    print("PASS first-contact external media gets one quoted explanation without creating an Issue")


def rejected_private_notice_does_not_block(s, tg):
    welcome = "已连接 Tend 主会话"

    def welcome_count():
        return sum(welcome in (fields.get("text") or fields.get("rich_message", {}).get("markdown", ""))
                   for _, fields in tg.sent)

    def notice_attempts(target):
        return sum(fields.get("chat_id") == 42 and fields.get("reply_parameters", {}).get("message_id") == target
                   for _, fields in tg.requests)

    def notices():
        return sql(s.db, """SELECT json_extract(e.detail,'$.target'),p.state,p.error
                   FROM main_channel_events e JOIN main_channel_parts p ON p.event=e.seq
                   WHERE e.kind='quoted_notice' ORDER BY e.seq""")

    skipped = ("120", "skipped", "Telegram rejected quoted notice (400)")
    tg.reply_failures[(42, 120)] = 400
    with s.start():
        tg.input(120, **live_photo_payload(tg, "rejected-private"))
        tg.input(121, text="/start")
        wait_for(welcome_count, lambda count: count == 1, timeout=6)
        assert notices() == [skipped]
        assert notice_attempts(120) == 1

        tg.reply_failures[(42, 122)] = 429
        tg.input(122, **live_photo_payload(tg, "throttled-private"))
        wait_for(notices, lambda rows: rows == [skipped, ("122", "ready", "provider send failed")])
        before = notice_attempts(122)

    # Keep the rejection in force across restart. Only the throttled notice
    # should retry, and an ordinary text send that fails once must also retry.
    with s.start():
        wait_for(lambda: notice_attempts(122), lambda count: count > before)
        tg.reject_text_once.add(welcome)
        tg.input(123, text="/start")
        wait_for(lambda: sql(s.db, "SELECT 1 FROM main_channel_received WHERE event='message:123'"), bool)
        del tg.reply_failures[(42, 122)]
        wait_for(welcome_count, lambda count: count == 2)
        assert notices() == [skipped, ("122", "sent", None)]
        assert notice_attempts(120) == 1
        assert [fields["reply_parameters"]["message_id"] for _, fields in tg.sent
                if fields.get("reply_parameters")] == [122]
        assert welcome not in tg.reject_text_once
        assert not tg.file_requests
        assert not sql(s.db, "SELECT 1 FROM issues")
    print("PASS a rejected private notice is terminal across restart while rate limiting and ordinary text still retry")


def review_message(s, provider_id, text, author="ou_reviewer"):
    created_ms = time.time_ns() // 1_000_000
    with sqlite3.connect(s.provider) as db:
        db.execute("INSERT INTO messages VALUES(?,?,'user',?,'Member',?,NULL,'oc_review')",
                   (provider_id, created_ms, author, text))
        db.execute("INSERT INTO message_meta VALUES(?,?)", (provider_id, json.dumps({
            "thread_id": "omt_review_progress", "mentions": [{"id": "cli_group", "id_type": "app_id"}]})))
    return created_ms


def no_implicit_room_final(s, run):
    [(final,)] = wait_for(lambda: sql(s.db, "SELECT message_id FROM issue_native_replies WHERE run_id=?", run), bool)
    assert sql(s.db, "SELECT local_id,native_input FROM issue_review_routes WHERE source=?", final) == [(None, None)]
    assert not sql(s.db, "SELECT 1 FROM telegram_issue_outbox WHERE source=?", final)
    assert not sql(s.db, "SELECT 1 FROM issue_group_outbox WHERE source=?", final)


class ReviewSteerGate:
    """Split either direction of Runner sync without dropping commentary or final records."""
    def __init__(self):
        self.target = None
        self.intercepted = Event()

    def rewrite_request(self, request):
        target = self.target
        if target is not None and target[0] == "receipt":
            records = request.get("records", [])
            remaining = [r for r in records if not
                         (r["kind"] == "issue_steered" and r["data"]["run_id"] == target[1])]
            if len(remaining) < len(records):
                request["records"] = remaining
                self.intercepted.set()
        return request

    def rewrite_reply(self, reply):
        target = self.target
        if target is not None and target[0] == "delivery":
            inputs = reply.get("inputs", [])
            remaining = [i for i in inputs if i.get("steer_run_id") != target[1]]
            if len(remaining) < len(inputs):
                reply["inputs"] = remaining
                self.intercepted.set()
        return reply


def ordinary_bubble(s, issue, thread, work, *, topic_input=False):
    for marker in ("advance", "finish", "steered"):
        s.marker(issue, marker).unlink(missing_ok=True)
    if topic_input:
        # A native Topic input gives both progress and the final the same
        # reply target. A CLI input's Telegram mirror need not match it.
        s.tg.room_input(s.tg.forum, 9801, thread=thread, text="TG live")
    else:
        s.cli("issue", "message", issue, "TG live")
    bubble, _ = wait_for(lambda: s.find("TG FIRST TG live", thread=thread), bool)
    [(run,)] = wait_for(lambda: sql(s.db, "SELECT run FROM telegram_issue_progress WHERE issue=? AND provider_id=?",
                                   issue, bubble["message_id"]), bool)
    [(fs_bubble,)] = wait_for(lambda: sql(s.db, """SELECT provider_id FROM issue_group_progress
                         WHERE binding=? AND run_id=? AND provider_id IS NOT NULL""", work["binding_id"], run), bool)
    return run, bubble["message_id"], fs_bubble


def reverse_mixed_commentary(s, tg, issue, thread, work, gate):
    history_issue = None
    for mode, name in (("receipt", "delayed_review_receipt"), ("delivery", "unconsumed_review_steer")):
        run, tg_bubble, fs_bubble = ordinary_bubble(s, issue, thread, work, topic_input=mode == "delivery")
        gate.intercepted.clear()
        gate.target = (mode, run)
        try:
            source = f"om_{name}"
            created_ms = review_message(s, source, "Scoped feedback after the ordinary bubble")
            # The early history scan can only read messages before its whole-second end.
            wait_for(lambda: int(time.time()), lambda end: end > created_ms // 1000)
            # Activating an independent work group wakes the existing history lane.
            if history_issue is None:
                history_issue = s.cli("issue", "create", "Wake review history", "--backlog", "--feishu-group")["issue_id"]
            else:
                s.cli("issue", "feishu-group", history_issue, "stop")
                s.cli("issue", "feishu-group", history_issue, "create")
            assert gate.intercepted.wait(12), f"Runner sync did not reach review steer {mode}"
            [(input_id, receipt)] = sql(s.db, """SELECT st.input_id,st.receipt_id FROM issue_input_steers st
                 JOIN issue_review_routes r ON r.source=st.input_id
                 JOIN issue_group_inbox f ON f.local_id=r.local_id
                 WHERE f.provider_id=? AND st.run_id=?""", source, run)
            assert receipt is None
            s.marker(issue, "advance").touch()
            wait_for(lambda: sql(s.db, "SELECT 1 FROM issue_run_commentary WHERE run_id=? AND text='TG LATEST TG live'", run), bool)
            # Allow both live workers to pass their 1750 ms debounce while the
            # Server still lacks proof that the review steer was consumed.
            time.sleep(2.2)
            assert sql(s.db, "SELECT receipt_id FROM issue_input_steers WHERE input_id=?", input_id) == [(None,)]
            assert not any("TG LATEST TG live" in str(edit) for edit in tg.edits
                           if edit["message_id"] == tg_bubble)
            assert not sql(s.provider, "SELECT text FROM post_edits WHERE id=?", fs_bubble)

            if mode == "receipt":
                gate.target = None
                wait_for(lambda: sql(s.db, "SELECT receipt_id FROM issue_input_steers WHERE input_id=? AND receipt_id IS NOT NULL", input_id), bool)
            s.marker(issue, "finish").touch()
            if mode == "receipt":
                no_implicit_room_final(s, run)
                end = "本轮已结束"
            else:
                end = "TG FINAL TG live"
                assert not sql(s.root / "runner.sqlite", "SELECT 1 FROM local_issue_inputs WHERE id=?", input_id)
            wait_for(lambda: sql(s.db, "SELECT finished FROM telegram_issue_progress WHERE issue=? AND run=?", issue, run),
                     lambda rows: rows == [(1,)])
            wait_for(lambda: sql(s.db, "SELECT finished FROM issue_group_progress WHERE binding=? AND run_id=?", work["binding_id"], run),
                     lambda rows: rows == [(1,)])
            settled, _ = wait_for(lambda: s.find(end, thread=thread), bool)
            assert settled["message_id"] == tg_bubble
            [(feishu_edit,)] = sql(s.provider, "SELECT text FROM post_edits WHERE id=?", fs_bubble)
            if mode == "receipt":
                assert feishu_edit == f"\n{end}"
            else:
                assert end in feishu_edit
            assert not any("TG LATEST TG live" in str(edit) for edit in tg.edits
                           if edit["message_id"] == tg_bubble)
            if mode == "delivery":
                assert sql(s.db, "SELECT receipt_id FROM issue_input_steers WHERE input_id=?", input_id) == [(None,)]
        finally:
            gate.target = None
            s.marker(issue, "finish").touch()


def review_only_commentary(s, tg, *, mixed=False):
    (s.root / "review-members.json").write_text('{"oc_review":"joined"}')
    with sqlite3.connect(s.provider) as db:
        db.execute("CREATE TABLE post_edits(id,text,time)")
    mr, expose = s.mock_cq(331)
    expose("oc_review")
    gate = ReviewSteerGate()
    with s.start(feishu=True, github_cli="/bin/false", codebase_cli="/bin/false"), lose_first_response(
            s.address, drop_when=lambda _: False, rewrite_request=gate.rewrite_request, rewrite_reply=gate.rewrite_reply
    ) as (proxy, _), running_runner(s.args.runner, s.root, {**s.env, "TEND_URL": f"http://{proxy}"}, pass_fds=s.pass_fds):
        wait_for(lambda: s.cli("runner", "list"), bool)
        issue = s.cli("issue", "create", "Review-only progress", "--feishu-group", "--telegram-topic")["issue_id"]
        thread = s.topic(issue)["message_thread_id"]
        work = wait_for(lambda: s.cli("issue", "feishu-group", issue), lambda row: row["state"] == "active")
        s.cli("pr", "link", issue, mr, "review-progress-link")
        wait_for(lambda: s.cli("issue", "feishu-group", issue)["review_groups"],
                 lambda rows: len(rows) == 1 and rows[0]["state"] == "active", timeout=40)
        review_message(s, "om_progress_source", "TG live", author="ou_owner")
        [(run,)] = wait_for(lambda: sql(s.db, """SELECT c.run_id FROM issue_run_commentary c
                JOIN issue_inputs i ON i.run_id=c.run_id
                JOIN issue_review_routes r ON r.source=i.payload->'message'->>'id'
                JOIN issue_group_inbox f ON f.local_id=r.local_id
                WHERE c.text='TG FIRST TG live' AND f.provider_id='om_progress_source'"""), bool, timeout=45)
        if mixed:
            s.cli("issue", "message", issue, "Ordinary steer after review input")
            wait_for(lambda: sql(s.db, """SELECT 1 FROM issue_input_steers st JOIN issue_inputs i ON i.id=st.input_id
                WHERE st.run_id=? AND st.receipt_id IS NOT NULL
                AND i.payload->'message'->>'text'='Ordinary steer after review input'""", run), bool)
        s.marker(issue, "advance").touch()
        wait_for(lambda: sql(s.db, "SELECT 1 FROM issue_run_commentary WHERE run_id=? AND text='TG LATEST TG live'", run), bool)
        if mixed:
            time.sleep(2)
        s.marker(issue, "finish").touch()
        if mixed:
            no_implicit_room_final(s, run)
        else:
            [(answer,)] = wait_for(lambda: sql(s.provider, "SELECT id FROM messages WHERE chat='oc_review' AND text LIKE '%TG FINAL TG live%'"), bool)
            assert reply_placement(s.provider, answer) == [("om_progress_source", 1, "omt_review_progress")]
        assert not sql(s.db, "SELECT 1 FROM telegram_issue_progress WHERE issue=? AND run=?", issue, run)
        assert not sql(s.db, "SELECT 1 FROM issue_group_progress WHERE binding=? AND run_id=?", work["binding_id"], run)
        assert not s.find("TG FIRST TG live", thread=thread)
        assert not s.find("TG LATEST TG live", thread=thread)
        if mixed:
            reverse_mixed_commentary(s, tg, issue, thread, work, gate)
            print("PASS split sync suppresses edits before a review receipt and preserves the final for an unconsumed steer")
            return

        control = s.cli("issue", "create", "TG live", "--feishu-group", "--telegram-topic")["issue_id"]
        control_thread = s.topic(control)["message_thread_id"]
        bubble, _ = wait_for(lambda: s.find("TG FIRST TG live", thread=control_thread), bool)
        wait_for(lambda: sql(s.db, """SELECT 1 FROM issue_group_progress p JOIN issue_group_bindings b
                     ON b.id=p.binding WHERE b.issue_id=? AND p.provider_id IS NOT NULL""", control), bool)
        s.marker(control, "advance").touch()
        s.marker(control, "finish").touch()
        wait_for(lambda: any(edit["message_id"] == bubble["message_id"] and "TG FINAL TG live" in str(edit)
                             for edit in tg.edits), bool)
    print("PASS review-only native commentary stays out of both ordinary rooms, with in-place ordinary final delivery")


def main():
    args=args_for_test(__doc__)
    with TemporaryDirectory(prefix="tend-linked-pull-titles-") as path, telegram() as tg, fixture_process_lifetime() as fds:
        linked_pull_titles(Scenario(args, Path(path), tg, fds), tg)
    with TemporaryDirectory(prefix="tend-telegram-topics-") as path, telegram() as tg, fixture_process_lifetime() as fds:
        exercise(Scenario(args,Path(path),tg,fds),tg)
    with TemporaryDirectory(prefix="tend-telegram-room-media-") as path, telegram() as tg, fixture_process_lifetime() as fds:
        file_intake_and_forum(Scenario(args,Path(path),tg,fds),tg)
    with TemporaryDirectory(prefix="tend-telegram-early-forum-") as path, telegram() as tg, fixture_process_lifetime() as fds:
        early_forum_messages(Scenario(args,Path(path),tg,fds),tg)
    with TemporaryDirectory(prefix="tend-telegram-external-media-") as path, telegram() as tg, fixture_process_lifetime() as fds:
        external_media_notices(Scenario(args,Path(path),tg,fds),tg)
    with TemporaryDirectory(prefix="tend-telegram-rejected-dm-") as path, telegram() as tg, fixture_process_lifetime() as fds:
        rejected_private_notice_does_not_block(Scenario(args,Path(path),tg,fds,forum=False),tg)
    with TemporaryDirectory(prefix="tend-telegram-review-origin-") as path, telegram() as tg, fixture_process_lifetime() as fds:
        review_origin_stays_in_feishu(Scenario(args,Path(path),tg,fds),tg)
    with TemporaryDirectory(prefix="tend-telegram-review-progress-") as path, telegram() as tg, fixture_process_lifetime() as fds:
        review_only_commentary(Scenario(args,Path(path),tg,fds),tg)
    with TemporaryDirectory(prefix="tend-telegram-mixed-progress-") as path, telegram() as tg, fixture_process_lifetime() as fds:
        review_only_commentary(Scenario(args,Path(path),tg,fds),tg,mixed=True)
    with TemporaryDirectory(prefix="tend-telegram-private-") as path, telegram() as tg, fixture_process_lifetime() as fds:
        s=Scenario(args,Path(path),tg,fds,forum=False)
        with s.start():
            tg.input(1,text="/new")
            _, fields=wait_for(lambda:s.find("已创建 #1",chat=42),bool)
            assert fields["reply_markup"]["inline_keyboard"][0][0]["callback_data"]=="tend:new_issue"
            assert s.cli("issue","telegram-topic","#1")["state"]=="unbound"
            assert sql(s.db,"SELECT count(*) FROM tasks")==[(0,)]
            assert not tg.topic_calls
        print("PASS private-only deployment can create an unstarted Issue")


if __name__=="__main__":
    main()
