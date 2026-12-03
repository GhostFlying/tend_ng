"""Replay redacted production fact shapes, on an isolated Server and SQLite file."""
import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import time
from urllib.request import Request, urlopen

from chat import server
from issue_business_deliveries import restore_previous_projection_schema
from issue_review_receipts import WEB, sync_body

PR = "https://github.com/example/project/pull/9"
MR = "https://code.byted.org/example/project/merge_requests/17"
SHA_REQUIRED = "770dcb03" + "0" * 32
SHA_WAIT = "68077266" + "0" * 32


def seed(db):
    db.execute("INSERT INTO chat_messages(id,chat_id,text) VALUES('source','main','核对工作记录')")
    titles = {92: "核对评审评论", 250: "取消定时复查", 274: "恢复工作区并重试", 278: "等待 PR #9 的 CI 结果", 301: "外部路由回归"}
    for n, title in titles.items():
        db.execute("INSERT OR REPLACE INTO sqlite_sequence(name,seq) SELECT 'issue_short_numbers',? "
                   "WHERE NOT EXISTS(SELECT 1 FROM sqlite_sequence WHERE name='issue_short_numbers')", (n-1,))
        db.execute("UPDATE sqlite_sequence SET seq=? WHERE name='issue_short_numbers'", (n-1,))
        issue = f"case-{n}"
        db.execute("INSERT INTO issues(id,source_seq,title,objective) VALUES(?,1,?,?)", (issue,title,title))
        make_task(db, issue, f"task-{n}")
    # The first attempt failed during workspace preparation and had no native
    # thread, turn or start receipt. The successor explicitly names the old Task.
    bad = dict(event_id="prepare-failed",assignment_id="claim-task-274",task_id="task-274",run_id="failed-run",
               thread_id=None,turn_id=None,phase={"state":"stopped","outcome":"failed",
               "error":"prepare Tend workspace: git fetch failed: private-path-and-host"})
    persist_run(db, bad)
    db.execute("UPDATE tasks SET status='failed' WHERE id='task-274'")
    make_task(db, "case-274", "retry-274", "task-274")
    native(db,"retry-274","retry-run",[],1796266273)

    db.execute("UPDATE issues SET state='cancelled' WHERE id='case-250'")
    db.execute("INSERT INTO issue_transitions VALUES('user-cancel','case-250','cancelled','用户要求结束每小时复查。')")
    db.execute("INSERT INTO task_controls VALUES('stop-control','task-250','claim-task-250',NULL,'{\"kind\":\"stop\"}','stopped')")
    db.execute("UPDATE tasks SET status='cancelled' WHERE id='task-250'")
    db.execute("INSERT INTO owner_timers(id,task_id,timer,deadline_ms,fired_ms,state) "
               "VALUES('unread-timer','task-250',?,1796198500000,1796198500123,'withdrawn')",
               (json.dumps(dict(due_at="2026-12-02T08:01:40Z", reason="定时复查")),))
    db.execute("INSERT INTO issue_title_changes(issue_id,operation_id,old_title,new_title,changed_at) "
               "VALUES('case-250','user-rename','定时检查','取消定时复查',1796198600)")

    for url,number,provider,n in [(PR,9,"github",278),(MR,17,"codebase",92)]:
        db.execute("INSERT INTO pulls(url,repository,number,provider,due_at) VALUES(?,'example/project',?,?,NULL)",
                   (url,number,provider))
        db.execute("INSERT INTO issue_pulls VALUES(?,?)",(f"case-{n}",url))
    for idx,(sha,mode,receipt_time) in enumerate([
            (SHA_REQUIRED,"required",1796269817),(SHA_WAIT,"wait",1796269888)]):
        wid, fid, iid = f"watch-{idx}", f"fact-{idx}", f"input-{idx}"
        condition = dict(url=PR,event="ci",state="terminal",head_sha=sha)
        fact = {**condition,"state":"success"}
        db.execute("INSERT INTO external_watches(id,issue_id,task_id,url,condition,mode,state) "
                   "VALUES(?,'case-278','task-278',?,?,?,?)",
                   (wid,PR,json.dumps(condition),mode,"active" if mode=="required" else "matched"))
        db.execute("INSERT INTO external_facts(id,url,fact,observed_at) VALUES(?,?,?,?)",
                   (fid,PR,json.dumps(fact),receipt_time-5))
        db.execute("INSERT INTO external_deliveries VALUES(?,?,?,?)",(iid,wid,fid,receipt_time-2))
        payload = dict(kind="external_fact",child_issue_id="case-278",child_task_id="task-278",
                       input_id=iid,summary="CI 已完成",fact_id=fid,watch_id=wid,mode=mode,fact=fact)
        run = f"ci-run-{idx}"
        db.execute("INSERT INTO issue_inputs(id,task_id,payload,run_id) VALUES(?,'task-278',?,?)",
                   (iid,json.dumps(payload),run))
        native(db,"task-278",run,[iid],receipt_time)

    db.execute("INSERT INTO external_routes VALUES('main-route',1,?,?,'required')",(PR,json.dumps(condition)))
    db.execute("INSERT INTO external_watches(id,issue_id,task_id,url,condition,mode,route_id) "
               "VALUES('routed-watch','case-301','task-301',?,?,'required','main-route')",(PR,json.dumps(condition)))
    db.execute("INSERT INTO external_deliveries VALUES('routed-input','routed-watch','fact-1',1796269901)")
    routed = dict(kind="external_fact",child_issue_id="case-301",child_task_id="task-301",input_id="routed-input",
                  summary="CI 已完成",fact_id="fact-1",watch_id="main-route",mode="required",fact=fact)
    db.execute("INSERT INTO issue_inputs(id,task_id,payload,run_id) VALUES('routed-input','task-301',?,'route-run')",
               (json.dumps(routed),))
    native(db,"task-301","route-run",["routed-input"],1796269905)
    for state in ("delivered","undelivered","unknown","queued"):
        db.execute("INSERT INTO task_controls VALUES(?,'task-301','claim-task-301','route-run',?,?)",
                   ("steer-"+state,json.dumps({"kind":"steer","text":"核对回执"}),state))
    db.execute("INSERT INTO external_route_batches VALUES('external-batch','main',1796269910,1796269911)")
    db.execute("INSERT INTO external_route_deliveries VALUES('rerouted','main-route','fact-1','external-batch','case-301')")
    db.execute("INSERT INTO router_inputs(chat_id,message_seq,external_batch) VALUES('main',1,'external-batch')")

    db.execute("INSERT INTO codebase_comment_polls(url,due_at) VALUES(?,9999999999)",(MR,))
    db.execute("INSERT INTO codebase_comment_links(issue_id,url,linked_at_ms) VALUES('case-92',?,1795700000123)",(MR,))
    # Six sightings, three delivered originals. Public text and identifiers are synthetic.
    for idx in range(6):
        iid = f"review-input-{idx}" if idx>=3 else None
        key = f"thread_comment:{idx}"
        fact = dict(id=str(idx),source="thread_comment",repository="example/project",number=17,url=MR,
                    created_at=f"2026-11-26T14:23:0{idx}Z",body=f"请核对第 {idx+1} 条评审意见。",username="reviewer")
        db.execute("INSERT INTO codebase_comment_facts VALUES(?,?,?)",(MR,key,json.dumps(fact)))
        db.execute("INSERT INTO codebase_comment_sightings(issue_id,url,comment_key,input_id,queued_at) "
                   "VALUES('case-92',?,?,?,?)",(MR,key,iid,1795700000 if iid else None))
        if iid:
            payload = dict(kind="codebase_review_comment",child_issue_id="case-92",child_task_id="task-92",
                           input_id=iid,mode="required",summary="评审评论",comment=fact)
            db.execute("INSERT INTO issue_inputs(id,task_id,payload,run_id) VALUES(?,'task-92',?,'review-run')",
                       (iid,json.dumps(payload)))
    native(db,"task-92","review-run",[f"review-input-{i}" for i in range(3,6)],1795700100)
    # Long-history control with equal timestamps and an old bookmark.
    db.executemany("INSERT INTO issue_messages(id,issue_id,kind,author,text,created_at) "
                   "VALUES(?,'case-274','agent','Cedar','历史复核记录',1796266000)",
                   [(f"older-{i}",) for i in range(2000)])


def make_task(db, issue, task, previous=None):
    db.execute("INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities,previous_task_id) "
               "VALUES(?,?,'implementation','accepted','[]','[]',?)",(task,issue,previous))
    claim=f"claim-{task}"
    contract=dict(placement=dict(assignment_id=claim,runner_id="fixture",host_id="fixture-host",
                                 agent=dict(id="Cedar",category="implementation",revision="1")),
                  task_id=task,issue_id=issue,source_message_id="source",chat_id="main",
                  work=dict(title="核对工作记录",objective="核对工作记录"))
    db.execute("INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at) "
               "VALUES(?,?,'fixture',?,'accepted',0)", (claim,task,json.dumps(contract)))
    db.execute("UPDATE tasks SET current_assignment=? WHERE id=?",(claim,task))


def persist_run(db, record):
    raw=json.dumps(record)
    db.execute("INSERT OR REPLACE INTO task_runs VALUES(?,?,?,?)",
               (record["run_id"],record["assignment_id"],record["task_id"],raw))
    db.execute("INSERT INTO runner_run_events VALUES(?,'fixture',?)",(record["event_id"],raw))


def native(db,task,run,inputs,at):
    start=dict(event_id=f"start-{run}",assignment_id=f"claim-{task}",task_id=task,run_id=run,
               thread_id=f"thread-{task}",turn_id=f"turn-{run}",input_ids=inputs,
               started_at=at,phase={"state":"started"})
    persist_run(db,start)
    db.execute("INSERT INTO issue_messages(id,issue_id,kind,author,text,run_id,created_at) "
               "SELECT ?,issue_id,'run','Cedar','',?,? FROM tasks WHERE id=?",(run,run,at,task))
    stop={**start,"event_id":f"stop-{run}","phase":{"state":"stopped","outcome":"completed"}}
    del stop["started_at"]
    persist_run(db,stop)


def exercise(binary, screenshots):
    with tempfile.TemporaryDirectory() as directory:
        root=Path(directory)
        home=root/"codex"
        home.mkdir()
        env={**os.environ,"CODEX_HOME":str(home),"TEND_TOKEN":"isolated-activity"}
        config=dict(web_dir=WEB/"dist" if screenshots else None,codebase_cli="/bin/false",github_cli="/bin/false")
        def api(path, data=None):
            req=Request(f"http://{address}/api/v1/{path}",headers={
                "Authorization":"Bearer isolated-activity","Content-Type":"application/json"},
                data=json.dumps(data).encode() if data is not None else None)
            with urlopen(req,timeout=10) as response:
                return json.load(response)
        with server(binary,root,env,**config) as address:
            api("runners/fixture/sync",sync_body())
        with closing(sqlite3.connect(root/"server.sqlite")) as db, db:
            restore_previous_projection_schema(db)
            seed(db)

        # Preserve the existing delivery index and its public sequence numbers
        # across v95 and v96 upgrades, including facts that already had a recipient.
        with server(binary,root,env,**config) as address:
            old_page = api("issues/92/messages?timeline=deliveries")
            old_ids = [r["seq"] for r in old_page["delivery_entries"]]
        for version in (95,96):
            with closing(sqlite3.connect(root/"server.sqlite")) as db, db:
                db.executescript("""
                    DROP TABLE activity_external_objects;
                    DROP TABLE activity_scope;
                    DROP TABLE activity_originals;
                    DROP TABLE activity_clock;
                    DROP INDEX activity_message_time;
                    DELETE FROM issue_delivery_entries WHERE kind IN ('activity','activity_input');
                """)
                if version==95:
                    db.execute("DROP TABLE feishu_todo_deliveries")
                db.execute(f"PRAGMA user_version={version}")
            with server(binary,root,env,**config) as address:
                assert [r["seq"] for r in api("issues/92/messages?timeline=deliveries")["delivery_entries"]] == old_ids
            with closing(sqlite3.connect(root/"server.sqlite")) as db:
                assert db.execute("PRAGMA user_version").fetchone()==(97,)
                db.execute("SELECT 1 FROM feishu_todo_deliveries LIMIT 1")

        with server(binary,root,env,**config) as address:
            assert [r["seq"] for r in api("issues/92/messages?timeline=deliveries")["delivery_entries"]] == old_ids
            def rows(number):
                path=f"issues/{number}/messages?timeline=activity"
                cursor=""
                pages=[]
                while True:
                    page=api(path+cursor)
                    pages.append(page["delivery_entries"])
                    if page["next_before"] is None:
                        break
                    cursor=f"&before={page['next_before']}"
                rows=[r for pg in reversed(pages) for r in pg]
                keys=[(r["sort_ms"],r.get("activity_seq",r["seq"])) for r in rows]
                assert keys==sorted(set(keys))
                return rows
            def events(number):
                return [r["event"]["fact"] for r in rows(number) if r["event"]]
            start=time.monotonic()
            history=rows(274)
            assert len([r for r in history if (r["message_id"] or "").startswith("older-")])==2000
            assert "private-path-and-host" not in json.dumps(history)
            facts=[r["event"]["fact"] for r in history if r["event"]]
            assert any(f.get("reason")=="git fetch 失败" and f.get("thread") for f in facts)
            assert any(f.get("previous_task")=="task-274" for f in facts)
            print(f"2000 old messages and lifecycle rows paged in {time.monotonic()-start:.2f}s",flush=True)
            facts=events(250)
            assert any(f.get("reason")=="用户要求结束每小时复查。" for f in facts)
            assert any(f.get("type")=="control_result" and f["state"]=="stopped" for f in facts)
            assert sum(f.get("type")=="rename" for f in facts)==1
            timer_rows = [r for r in rows(250) if r["event"] and r["event"]["fact"].get("watch") == "unread-timer"]
            [registration] = [r for r in timer_rows if r["event"]["fact"]["type"] == "timer"]
            assert len(timer_rows) == 3
            states = {r["event"]["fact"]["state"]: r for r in timer_rows if r is not registration}
            assert set(states) == {"withdrawn", "fired"}
            assert states["fired"]["recorded_ms"] == 1796198500123
            assert all(r["event"]["fact"]["watch_anchor"] == f"delivery-{registration['seq']}" for r in states.values())
            facts=events(278)
            assert {(f["sha"],f["mode"]) for f in facts if f.get("type")=="watch"}=={(SHA_WAIT,"wait"),(SHA_REQUIRED,"required")}
            assert {(f["sha"],f["run"]) for f in facts if f.get("type")=="received"}=={(SHA_REQUIRED,"ci-run-0"),(SHA_WAIT,"ci-run-1")}
            assert all(f.get("watch_anchor") and f.get("original_anchor") for f in facts if f.get("type")=="received")
            facts=events(301)
            assert any(f.get("type")=="received" and f.get("route")=="main-route" and f["watch"]=="routed-watch" and f.get("watch_anchor") for f in facts)
            assert {f.get("type") for f in facts if f.get("batch")=="external-batch"}=={"router_queue","router_handoff"}
            assert {f["state"] for f in facts if f.get("type")=="steer_result" and f["original_anchor"]}=={"delivered","undelivered","unknown","queued"}
            assert any(r["event"] and r["event"]["fact"].get("type")=="pull_link" and
                       r["recorded_ms"]==1795700000123 for r in rows(92))
            comments=[r for r in rows(92) if r["event"] and r["event"]["kind"]=="codebase_review_comment"]
            assert len(comments)==6
            assert sum(any(x["state"]=="received" for x in r["receipts"]["receipts"]) for r in comments)==3
            if screenshots:
                subprocess.run(["node",WEB/"tests/issue-activity.mjs"],check=True,
                    env={**env,"TEND_URL":f"http://{address}","TEND_SCREENSHOTS":str(screenshots)})


if __name__=="__main__":
    parser=argparse.ArgumentParser()
    parser.add_argument("server",type=Path)
    parser.add_argument("--screenshots",type=Path)
    args=parser.parse_args()
    exercise(args.server.resolve(),args.screenshots)
