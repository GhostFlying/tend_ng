"""Read-model fixture for a Pine owner and an Elm folded review.

Host/Runner IDs, revisions, model values, text and execution records are
synthetic. Seed only a temporary ledger and exercise the real read APIs.
"""
import argparse
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
from http.server import BaseHTTPRequestHandler, HTTPServer
from threading import Event, Thread
from urllib.error import HTTPError
from urllib.request import ProxyHandler, Request, build_opener

from chat import server, wait_for
from issue_chat import WEB, free_port

ROUTER = "调度助手"
RUNNER = "runner-devbox"
HOST = "devbox-fixture"


def agent(name, category, revision, model, effort, harness):
    return dict(id=name, category=category, revision=revision, model=model,
                reasoning_effort=effort, app_server=harness, capabilities=[])


PINE_SOURCE = agent("Pine", "implementation", "pine-1", "fixture-work-v1", "high", "work-codex")
ELM_SOURCE = agent("Elm", "review", "elm-1", "fixture-review-v1", "high", "review-codex")
PINE_CURRENT = dict(PINE_SOURCE, category="implementation-economy",
                    revision="pine-2", model="fixture-work-v2", reasoning_effort="medium")
ELM_CURRENT = dict(ELM_SOURCE, revision="elm-2", model="fixture-review-v2", reasoning_effort="medium")
ASTER_SOURCE = agent("Aster", "investigation", "aster-1", "fixture-aster-original", None, "history-codex")
ASTER_SUCCESSOR = agent("Aster", "implementation", "aster-3", "fixture-aster-successor", "high", "new-codex")
ASTER_PREDECESSOR = "runner-aster-previous"
ASTER_MESSAGE = "aster-history-note"


def seed(db, inspect_url):
    def runner(rid, host, agents, *, running=0, age=0, inspect=None):
        profile = dict(runner_id=rid, host_id=host, agents=agents, repos=["example"],
                       slot_limit=4, running_slots=running, available_for_assignment=4-running)
        if inspect:
            profile["inspect_url"] = inspect
        db.execute("INSERT INTO runners(id,host_id,profile,last_seen,protocol) VALUES (?,?,?,unixepoch()-?,2)",
                   (rid, host, json.dumps(profile), age))

    runner(RUNNER, HOST, [PINE_CURRENT, ELM_CURRENT, ASTER_SUCCESSOR], running=1, inspect=inspect_url)
    runner("runner-spare", "spare-fixture",
           [dict(ELM_CURRENT, model="other-host-review"), dict(PINE_CURRENT, model="other-host-work")])
    runner(ASTER_PREDECESSOR, HOST, [dict(ASTER_SOURCE, revision="aster-2")])
    runner("runner-retired", HOST, [PINE_SOURCE, ELM_SOURCE], age=3600)
    db.execute("INSERT INTO runner_replacements(predecessor,successor,drained_at,retired_at) "
               "VALUES ('runner-retired',?,unixepoch(),unixepoch())", (RUNNER,))
    db.execute("INSERT INTO chat_messages(id,chat_id,text) VALUES ('source','main','核对 Agent 归属')")
    db.execute("DELETE FROM sqlite_sequence WHERE name='issue_short_numbers'")
    db.execute("INSERT INTO sqlite_sequence(name,seq) VALUES ('issue_short_numbers',167)")
    for issue, parent, title in [
        ("work", None, "完善任务归属与定义导航"),
        ("review", "work", "独立评审署名与原定义"),
        ("legacy", "work", "保留旧记录署名"),
    ]:
        db.execute("INSERT INTO issues(id,source_seq,title,objective,parent_issue_id) "
                   "SELECT ?,seq,?,'从已有结构化身份打开对应 Agent 的定义。',? "
                   "FROM chat_messages WHERE id='source'", (issue, title, parent))
    db.execute("UPDATE sqlite_sequence SET seq=187 WHERE name='issue_short_numbers'")
    db.execute("INSERT INTO issues(id,source_seq,title,objective) "
               "SELECT 'aster-history',seq,'历史署名与 Runner 换代','离线验收脱敏示例' "
               "FROM chat_messages WHERE id='source'")

    def assign(key, issue, profile, *, runner_id=RUNNER, started=False, legacy=False):
        task, assignment, run = f"task-{key}", f"claim-{key}", f"run-{key}"
        placement = dict(assignment_id=assignment, runner_id=runner_id, host_id=HOST, agent=profile)
        if legacy:
            placement = {"agent": {"id": profile["id"]}}
        contract = dict(placement=placement, task_id=task, issue_id=issue, chat_id="main",
                        source_message_id="source", work={"title": issue, "objective": "fixture"})
        db.execute("INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities) "
                   "VALUES(?,?,?,?,'[]','[]')",
                   (task, issue, profile["category"], "running" if started else "completed"))
        db.execute("INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at) "
                   "VALUES(?,?,?,?,'accepted',0)", (assignment, task, runner_id, json.dumps(contract)))
        db.execute("UPDATE tasks SET current_assignment=? WHERE id=?", (assignment, task))
        phase = {"state": "started"} if started else {"state": "stopped", "outcome": "completed"}
        observed = db.execute("SELECT unixepoch()").fetchone()[0]
        observation = dict(assignment_id=assignment, task_id=task, run_id=run, event_id=f"event-{key}",
                           phase=phase, thread_id=f"thread-{key}", turn_id=f"turn-{key}",
                           started_at=observed-180, branches=[])
        db.execute("INSERT INTO task_runs(id,assignment_id,task_id,observation) VALUES(?,?,?,?)",
                   (run, assignment, task, json.dumps(observation)))
        return task, assignment, run

    _, prior, prior_run = assign("old-pine", "work", PINE_SOURCE, runner_id="runner-retired")
    _, pine, pine_run = assign("pine", "work", PINE_SOURCE, started=True)
    db.execute("INSERT INTO task_runs(id,assignment_id,task_id,observation) "
               "SELECT 'run-pine-final',assignment_id,task_id,"
               "json_set(observation,'$.run_id','run-pine-final','$.event_id','event-pine-final',"
               "'$.turn_id','turn-pine-final','$.phase',json(?),"
               "'$.started_at',json_extract(observation,'$.started_at')-600) FROM task_runs WHERE id=?",
               (json.dumps({"state": "stopped", "outcome": "completed"}), pine_run))
    task_review, elm, elm_run = assign("elm", "review", ELM_SOURCE)
    _, _, legacy = assign("legacy", "legacy", ELM_SOURCE, legacy=True)
    _, _, aster_run = assign("aster", "aster-history", ASTER_SOURCE, runner_id=ASTER_PREDECESSOR)

    def message(mid, issue, kind, author, text="", **extra):
        columns = ("id", "issue_id", "kind", "author", "text", *extra)
        values = (mid, issue, kind, author, text, *extra.values())
        db.execute(f"INSERT INTO issue_messages({','.join(columns)}) VALUES({','.join('?' for _ in values)})",
                   values)

    def operation(mid, assignment, run, kind, **action):
        db.execute("INSERT INTO runner_operations(id,runner_id,operation) VALUES (?,?,?)",
                   (mid, RUNNER, json.dumps(dict(operation_id=mid, assignment_id=assignment,
                                                run_id=run, action=dict(kind=kind, **action)))))

    message("dispatch-root", "work", "dispatch", "Router", "核对 Agent 归属与跳转",
            source_message_id="source", dispatcher_name=ROUTER)
    message("dispatch-old", "legacy", "dispatch", "Router", "旧派发未保存名称",
            source_message_id="source")
    message("claim-old", "work", "takeover", "Pine", assignment_id=prior)
    message(prior_run, "work", "run", "Pine", run_id=prior_run)
    message("claim-work", "work", "takeover", "Pine", assignment_id=pine)
    message("question", "work", "user", "You", "请核对 **Pine** 与 **Elm** 的原始归属。")
    message("router-relay", "work", "relay", "Router", "系统转达，不携带具名定义。")
    message(pine_run, "work", "run", "Pine", run_id=pine_run)
    message("note-pine", "work", "agent", "Pine", "已核对负责人与任务配置，等待独立评审。",
            run_id=pine_run)
    operation("delegate-review", pine, pine_run, "request_review")
    db.execute("INSERT INTO child_dispatches(task_id,operation_id) VALUES (?, 'delegate-review')", (task_review,))
    message("delegate-review", "review", "dispatch", "Pine", "核对链接不会跳错同名候选。",
            dispatcher_name="Pine")
    operation("forward-review", pine, pine_run, "forward_issue_message",
              child_issue_id="review", message_id="question")
    message("forward-review", "review", "relay", "Pine", "请核对原始归属。", forwarded_from="question")
    message("claim-review", "review", "takeover", "Elm", assignment_id=elm)
    message(elm_run, "review", "run", "Elm", run_id=elm_run)
    operation("deliver-review", elm, elm_run, "deliver_review",
              result={"conclusion": "评审通过。Pine 与 Elm 均打开对应定义。",
                      "evidence": "已区分当前定义、历史分配和另一台主机的同名候选。"})
    message("final-elm", "review", "agent", "Elm", "来源与目录匹配，窄屏和键盘均可使用。",
            run_id=elm_run)
    db.execute("INSERT INTO issue_native_replies(run_id,message_id,user_message_ids,result_id) "
               "VALUES (?,'final-elm','[]','deliver-review')", (elm_run,))
    message("old-elm", "legacy", "agent", "Elm", "旧留言仅保留作者名。", run_id=legacy)
    message(ASTER_MESSAGE, "aster-history", "agent", "Aster",
            "这条留言的署名来自换代前的原分配。", run_id=aster_run)
    message("aster-unproven", "aster-history", "agent", "Aster", "这一行没有可查的原分配。")
    message("aster-wrong-author", "aster-history", "agent", "Pine", "原分配不是这个名字。", run_id=aster_run)
    for index in range(51):
        message(f"aster-later-{index}", "aster-history", "user", "user", f"后续记录 {index + 1}")
    message("system-note", "work", "agent", "系统", "系统记录，没有具名定义。")
    message("final-pine", "work", "agent", "Pine", "本轮已完成归属验证。", run_id="run-pine-final")
    db.execute("INSERT INTO issue_native_replies(run_id,message_id,user_message_ids) "
               "VALUES ('run-pine-final','final-pine','[\"question\"]')")
    operation("rename-pine", pine, pine_run, "rename_issue", issue_id="work", title="完善任务归属与定义导航")
    db.execute("INSERT INTO issue_title_changes(issue_id,operation_id,runner_operation_id,agent_id,old_title,new_title) "
               "VALUES ('work','rename-pine','rename-pine','Pine','补齐 Agent 链接','完善任务归属与定义导航')")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=lambda value: Path(value).resolve())
    parser.add_argument("--web", action="store_true")
    args = parser.parse_args()

    class InspectFixture(BaseHTTPRequestHandler):
        def do_GET(self):
            assert self.path == "/api/v1/runs/run-pine/rollout"
            body = json.dumps({"runner_id": RUNNER, "run_id": "run-pine",
                               "turn": {"id": "turn-pine", "items": [
                                   {"type": "agentMessage", "text": "按原 Run 读取执行过程。"}]}}).encode()
            self.send_response(200)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *_):
            pass

    with tempfile.TemporaryDirectory(prefix="tend-named-agent-links-") as temp:
        root = Path(temp)
        (root / "fixture-codex").mkdir()
        listen = free_port()
        retire_signal = root / "retire-aster"
        env = {**os.environ, "TEND_TOKEN": "named-agent-fixture-token", "TEND_URL": f"http://{listen}",
               "TEND_ASTER_RETIRE_SIGNAL": str(retire_signal),
               "CODEX_HOME": str(root / "fixture-codex")}
        opener = build_opener(ProxyHandler({}))

        def read(path, *, authorized=True):
            headers = {"Authorization": f"Bearer {env['TEND_TOKEN']}"} if authorized else {}
            with opener.open(Request(f"{env['TEND_URL']}/api/v1/{path}", headers=headers), timeout=5) as response:
                return json.load(response)

        def link(agent_id, key):
            return dict(kind="runner", runner_id=RUNNER, agent_id=agent_id, assignment_id=f"claim-{key}")

        def config(profile):
            return {k: profile[k] for k in ("category", "app_server", "model", "reasoning_effort")
                    if profile[k] is not None}

        def preview(source, current=None, runner=RUNNER):
            result = dict(kind="runner", agent_id=source["id"], runner_id=runner,
                          host_id=HOST, source=config(source))
            if current:
                result["current"] = config(current)
            return result

        def aster_message():
            latest = read("issues/188/messages")
            assert ASTER_MESSAGE not in {m["id"] for m in latest["messages"]}
            messages = {m["id"]: m for m in read(f"issues/188/messages?before={latest['next_before']}")["messages"]}
            for key in ("aster-unproven", "aster-wrong-author"):
                assert "agent_link" not in messages[key] and "agent_preview" not in messages[key]
            return messages[ASTER_MESSAGE]

        def retire(db):
            # The same-name successor is registered on the same physical host.
            db.execute("INSERT INTO runner_replacements(predecessor,successor,drained_at,retired_at) "
                       "VALUES (?,?,unixepoch(),unixepoch())", (ASTER_PREDECESSOR, RUNNER))

        def roster():
            return {runner["runner_id"]: runner
                    for runner in read("issues/188/overview?agent_roster=1")["agent_roster"]["runners"]}

        with (HTTPServer(("127.0.0.1", 0), InspectFixture) as inspect,
              server(args.server, root, env, listen=listen, web_dir=WEB / "dist" if args.web else None,
                     router_name=ROUTER, router_model="fixture-router")):
            wait_for(lambda: read("agents")["router"], bool)
            thread = Thread(target=inspect.serve_forever, daemon=True)
            thread.start()
            stop_heartbeats = Event()

            def heartbeat():
                # Leave the fixture's running host observable while browser
                # flows take longer than the live Runner freshness window.
                retired = False
                with sqlite3.connect(root / "server.sqlite") as db:
                    while not stop_heartbeats.wait(2):
                        if retire_signal.exists() and not retired:
                            retire(db)
                            retired = True
                        db.execute("UPDATE runners SET last_seen=unixepoch() WHERE id=?", (RUNNER,))
                        db.commit()

            keep_active = Thread(target=heartbeat, daemon=True)
            try:
                with sqlite3.connect(root / "server.sqlite") as db:
                    seed(db, f"http://127.0.0.1:{inspect.server_port}")
                keep_active.start()
                overview = read("issues/168/overview")
                assert "agent_roster" not in overview
                pine, elm = link("Pine", "pine"), link("Elm", "elm")
                pine_preview, elm_preview = preview(PINE_SOURCE, PINE_CURRENT), preview(ELM_SOURCE, ELM_CURRENT)
                assert overview["owner_agent_link"] == pine
                assert overview["owner_agent_preview"] == pine_preview
                assert read("issues/169/overview")["owner_agent_link"] == elm
                assert "owner_agent_link" not in read("issues/170/overview")
                for history in [overview["title_history"], read("issues/168/title-history")]:
                    assert history["changes"][0]["agent_link"] == pine
                    assert history["changes"][0]["agent_preview"] == pine_preview
                timeline = {m["id"]: m for m in read("issues/168/messages")["messages"]}
                for key in ("claim-work", "run-pine", "note-pine", "delegate-review", "forward-review", "final-pine"):
                    assert timeline[key]["agent_link"] == pine, timeline[key]
                    assert timeline[key]["agent_preview"] == pine_preview, timeline[key]
                for key in ("claim-review", "run-elm", "final-elm"):
                    assert timeline[key]["agent_link"] == elm, timeline[key]
                    assert timeline[key]["agent_preview"] == elm_preview, timeline[key]
                assert timeline["final-elm"]["native_reply"]["primary"] == "review"
                assert timeline["dispatch-root"]["agent_link"] == {"kind": "router", "name": ROUTER}
                assert timeline["dispatch-root"]["agent_preview"] == {
                    "kind": "router", "name": ROUTER, "current": {"category": "router", "app_server": "default", "model": "fixture-router", "reasoning_effort": "low"},
                }
                for key in ("claim-old", "run-old-pine", "dispatch-old", "question", "router-relay", "old-elm", "system-note"):
                    assert "agent_link" not in timeline[key], timeline[key]
                for key in ("claim-old", "run-old-pine"):
                    assert timeline[key]["agent_preview"] == preview(PINE_SOURCE, runner="runner-retired")
                for key in ("dispatch-old", "question", "router-relay", "old-elm", "system-note"):
                    assert "agent_preview" not in timeline[key], timeline[key]
                host = next(h for h in read("execution-hosts")["hosts"] if h["host_id"] == HOST)
                active = next(r for r in host["runners"] if r["runner_id"] == RUNNER)["runs"][0]
                assert active["agent_link"] == pine
                assert active["agent_preview"] == pine_preview
                before = aster_message()
                assert before["agent_link"] == dict(link("Aster", "aster"), runner_id=ASTER_PREDECESSOR)
                assert before["agent_preview"] == preview(ASTER_SOURCE, ASTER_SOURCE, ASTER_PREDECESSOR)
                assert roster()[ASTER_PREDECESSOR]["agents"]["Aster"] == config(ASTER_SOURCE)
                assert "source_assignment" not in read("agents")
                source = read("agents?assignment=claim-elm")["source_assignment"]
                assert (source["host_id"], source["runner_id"], source["agent"]) == (HOST, RUNNER, ELM_SOURCE)
                try:
                    read("agents?assignment=claim-elm", authorized=False)
                except HTTPError as error:
                    assert error.code == 401
                else:
                    raise AssertionError("anonymous Agent snapshot read")
                if args.web:
                    subprocess.run(["node", WEB / "tests/named-agent-links.mjs"], env=env, check=True, timeout=90)
                else:
                    with sqlite3.connect(root / "server.sqlite") as db:
                        retire(db)
                after_aster = aster_message()
                assert after_aster["id"] == before["id"] and after_aster["author"] == before["author"]
                assert "agent_link" not in after_aster
                assert after_aster["agent_preview"] == preview(ASTER_SOURCE, runner=ASTER_PREDECESSOR)
                after_roster = roster()
                assert ASTER_PREDECESSOR not in after_roster
                assert after_roster[RUNNER]["agents"]["Aster"] == config(ASTER_SUCCESSOR)
                if args.web:
                    subprocess.run(["node", WEB / "tests/named-agent-links.mjs"],
                                   env={**env, "TEND_ASTER_RETIRED": "1"}, check=True, timeout=45)

                # Remove only the source definition. The same name on another Runner
                # must not become the new target, even though the snapshot survives.
                with sqlite3.connect(root / "server.sqlite") as db:
                    db.execute("UPDATE runners SET profile=json_remove(profile,'$.agents[1]') WHERE id=?", (RUNNER,))
                after = {m["id"]: m for m in read("issues/168/messages")["messages"]}
                assert after["final-elm"]["author"] == "Elm" and "agent_link" not in after["final-elm"]
                assert after["final-elm"]["agent_preview"] == preview(ELM_SOURCE)
                assert "owner_agent_link" not in read("issues/169/overview")
                assert read("issues/169/overview")["owner_agent_preview"] == preview(ELM_SOURCE)
                assert read("agents?assignment=claim-elm")["source_assignment"] == source
            finally:
                stop_heartbeats.set()
                if keep_active.ident is not None:
                    keep_active.join()
                inspect.shutdown()
                thread.join()

    print("PASS exact Agent attribution, current definition / source snapshot and missing-target fallback")


if __name__ == "__main__":
    main()
