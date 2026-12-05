"""Exercise Issue timeline receipts through an isolated Server and Runner sync."""
import argparse
from contextlib import closing
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile

from chat import server
from issue_chat import WEB

FIRST = "已补上上一轮复核记录，请一起看。"
LATER = [
    "新的安装步骤已跑通，我把使用的版本记下来了。",
    "首次运行的示例输出也核对过了。",
    "请再看一下离线时的提示文案。",
]
WEB_INPUT = "请确认文档里保留离线的处理步骤。"


def exercise(address, root, token, web, screenshots):
    def api(method, path, data=None):
        with closing(HTTPConnection(address, timeout=5)) as connection:
            connection.request(method, "/api/v1/" + path,
                               None if data is None else json.dumps(data), {
                                   "Authorization": f"Bearer {token}", "Content-Type": "application/json",
                               })
            with connection.getresponse() as response:
                result = json.load(response)
                assert response.status == 200, (path, response.status, result)
                return result

    profile = {"runner_id": "fixture", "host_id": "fixture-host", "repos": [], "agents": [],
               "slot_limit": 1, "running_slots": 1, "available_for_assignment": 0}

    def sync(*records):
        return api("POST", "runners/fixture/sync", {
            "protocol": 2, "profile": profile, "receipts": [], "records": list(records),
        })

    def write(sql, params=()):
        with closing(sqlite3.connect(root / "server.sqlite")) as db, db:
            return db.execute(sql, params).fetchall()

    def timeline(issue="parent", before=None):
        return api("GET", f"issues/{issue}/messages" + (f"?before={before}" if before else ""))

    def batches(issue="parent"):
        return timeline(issue).get("receipts", {}).get("batches", [])

    sync()
    with closing(sqlite3.connect(root / "server.sqlite")) as db, db:
        db.execute("PRAGMA foreign_keys = ON")
        objective = "整理示例项目的上手指南，并核对安装与离线步骤。"
        source = db.execute("INSERT INTO chat_messages(id,chat_id,text) VALUES('source','main',?)",
                            (objective,)).lastrowid
        for issue, parent, name, title in [
            ("parent", None, "Laurel", "示例项目上手指南"),
            ("child", "parent", "Cedar", "核对安装步骤"),
            ("leaf", "child", "Aster", "复核运行样例"),
        ]:
            db.execute("INSERT INTO issues(id,source_seq,title,objective,parent_issue_id) "
                       "VALUES(?,?,?,?,?)", (issue, source, title, objective, parent))
            task, claim = f"{issue}-task", f"{issue}-claim"
            db.execute("INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities) "
                       "VALUES(?,?,'implementation','accepted','[]','[]')", (task, issue))
            contract = {
                "placement": {"assignment_id": claim, "runner_id": "fixture", "host_id": "fixture-host",
                              "agent": {"id": name, "category": "implementation", "revision": "1"}},
                "task_id": task, "issue_id": issue, "parent_issue_id": parent,
                "source_message_id": "source", "chat_id": "main",
                "work": {"title": title, "objective": objective},
            }
            db.execute("INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at) "
                       "VALUES(?,?,'fixture',?,'accepted',0)", (claim, task, json.dumps(contract)))
            db.execute("UPDATE tasks SET current_assignment=? WHERE id=?", (claim, task))
        db.execute("INSERT INTO issue_messages(id,issue_id,kind,author,text,source_message_id) "
                   "VALUES('dispatch','parent','dispatch','Router',?,'source')", (objective,))

    def run(issue, suffix, phase, input_ids=()):
        return {"kind": "run", "data": {
            "event_id": f"{issue}-{suffix}-{phase['state']}", "assignment_id": f"{issue}-claim",
            "task_id": f"{issue}-task", "run_id": f"{issue}-{suffix}", "thread_id": f"{issue}-thread",
            "turn_id": f"{issue}-{suffix}-turn", "phase": phase, "input_ids": list(input_ids),
        }}

    question = api("POST", "issues/child/messages", {
        "operation_id": "child-question", "text": "离线时该提醒读者什么？",
    })
    [child_input] = [i["input_id"] for i in sync()["inputs"] if i["assignment_id"] == "child-claim"]
    started = {"state": "started"}
    sync(run("child", "initial", started, [child_input]), run("leaf", "initial", started))

    def post(note_id, issue, text, reply_to=None, run_suffix="initial"):
        result = sync({"kind": "operation", "data": {
            "operation_id": note_id, "run_id": f"{issue}-{run_suffix}",
            "assignment_id": f"{issue}-claim",
            "action": {"kind": "post_issue_message", "text": text, "reply_to": reply_to},
        }})
        assert result["confirmed_operations"] == [note_id], result

    post("earlier", "child", FIRST)
    [earlier] = batches()
    assert earlier["state"] == "delayed" and earlier["after_message_id"] == "earlier", earlier
    api("POST", "issues/parent/messages", {"operation_id": "release-earlier",
                                           "text": "先保留这份复核记录。"})
    for index, text in enumerate(LATER):
        reply_to = question["message_id"] if index == len(LATER) - 1 else None
        post(f"sample-{index}", "child", text, reply_to)
        live = next(batch for batch in batches() if batch["state"] == "delayed")
        if index == 0:
            deadline = live["due_at_ms"]
            assert live["batch_id"] != earlier["batch_id"]
        assert live["due_at_ms"] == deadline and live["message_count"] == index + 1, live
        assert live["after_message_id"] == f"sample-{index}"

    [queued, delayed] = sorted(batches(), key=lambda batch: batch["message_count"])
    assert queued == {**earlier, "state": "queued"}
    assert delayed["task_id"] == "parent-task" and delayed["recipient_name"] == "Laurel"
    assert sorted(batches(), key=lambda batch: batch["message_count"]) == [queued, delayed]

    stopped = run("child", "initial", {
        "state": "stopped", "outcome": "completed", "waiting_for_children": True,
    }, [child_input])
    stopped["data"]["final_reply"] = "首次运行要联网，之后可以按离线步骤操作。"
    assert sync(stopped)["confirmed_runs"] == ["child-initial-stopped"]
    merged = next(m for m in timeline()["messages"] if m["id"] == "sample-2")
    assert merged["native_reply"]["primary"] == "message"
    assert merged["native_reply"]["user_message_ids"] == [question["message_id"]]
    assert delayed in batches(), "Merging the reply does not hand off the parent input"

    if web:
        env = {**os.environ, "TEND_URL": f"http://{address}", "TEND_TOKEN": token,
               "TEND_RECEIPTS_ISSUE": str(timeline()["short_number"]),
               "TEND_RECEIPTS_WEB_INPUT": WEB_INPUT}
        if screenshots:
            env["TEND_SCREENSHOTS"] = str(screenshots)
        subprocess.run(["node", WEB / "tests/issue-input-receipts.mjs"], env=env, check=True, timeout=90)
    else:
        api("POST", "issues/parent/messages", {"operation_id": "release-later", "text": WEB_INPUT})
    assert sorted(batches(), key=lambda batch: batch["message_count"]) == [
        queued, {**delayed, "state": "queued"},
    ], "An immediate Web input releases the prefix but is not a delayed member"

    # Each Agent message goes one hop up. Both pending batches are visible in the subtree.
    continuation = api("POST", "issues/child/messages", {
        "operation_id": "continue", "text": "请更新复核进度。",
    })
    resumed = sync(run("child", "update", started, [continuation["message_id"]]))
    assert resumed["confirmed_runs"] == ["child-update-started"]
    post("child-progress", "child", "正在核对离线步骤。", run_suffix="update")
    post("leaf-update", "leaf", "已核对运行样例。")
    fresh = [batch for batch in batches() if batch["state"] == "delayed"]
    assert {b["task_id"]: (b["recipient_name"], b["after_message_id"]) for b in fresh} == {
        "parent-task": ("Laurel", "child-progress"), "child-task": ("Cedar", "leaf-update"),
    }
    assert len(fresh) == len({b["batch_id"] for b in fresh}) == 2
    assert [b for b in batches("child") if b["state"] == "delayed"] == fresh

    # The temporary ledger advances both the scheduling field and the original
    # observed deadline for this new cohort. No Runner polls during this state.
    write("UPDATE issue_inputs SET wake_at=1,message_due_at=1 "
          "WHERE message_batch_id=? AND task_id='parent-task'",
          (next(b["batch_id"] for b in fresh if b["task_id"] == "parent-task"),))
    write("UPDATE runners SET last_seen=0 WHERE id='fixture'")
    offline = batches()
    assert [b["state"] for b in offline if b["task_id"] == "parent-task"] == ["queued"] * 3
    assert not any(m["kind"] == "run" and m["run_id"] == "parent-handoff" for m in timeline()["messages"])
    offered = [i["input_id"] for i in sync()["inputs"] if i["assignment_id"] == "parent-claim"]
    assert len(offered) == 7, offered  # 5 delayed facts, 2 immediate Web messages
    assert batches() == offline, "Offering input to a full Runner is not a Run binding"
    profile.update(running_slots=0, available_for_assignment=1)
    accepted = sync(run("parent", "handoff", started, offered))
    assert accepted["confirmed_runs"] == ["parent-handoff-started"], accepted
    assert len(batches()) == 1 and batches()[0]["task_id"] == "child-task"
    assert any(m["kind"] == "run" and m["run_id"] == "parent-handoff" for m in timeline()["messages"])

    # All outstanding anchors remain in the poll response even if older
    # than the newest page or reached by a direct message anchor.
    with closing(sqlite3.connect(root / "server.sqlite")) as db, db:
        db.executemany("INSERT INTO issue_messages(id,issue_id,kind,author,text) "
                       "VALUES(?,'parent','agent','Fixture','History filler')",
                       [(f"filler-{index}",) for index in range(60)])
    latest = timeline()
    assert latest["next_before"] and not any(m["id"] == "leaf-update" for m in latest["messages"])
    older = timeline(before=latest["next_before"])
    assert any(m["id"] == "leaf-update" for m in older["messages"])
    assert latest["receipts"]["batches"] == older["receipts"]["batches"] == batches()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=lambda value: Path(value).resolve())
    parser.add_argument("--web", action="store_true")
    parser.add_argument("--screenshots", type=lambda value: Path(value).resolve())
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="tend-issue-receipts-") as temp:
        root = Path(temp)
        home = root / "fixture-codex"
        home.mkdir()
        token = "isolated-issue-receipts-fixture"
        env = {**os.environ, "CODEX_HOME": str(home), "TEND_TOKEN": token}
        web = WEB / "dist" if args.web else None
        with server(args.server, root, env, web_dir=web, github_cli="/bin/false",
                    codebase_cli="/bin/false") as address:
            exercise(address, root, token, web, args.screenshots)
    print("PASS delayed Issue receipts, isolation, fixed deadline, early flush, offline/full Runner, real Run binding and pagination")


if __name__ == "__main__":
    main()
