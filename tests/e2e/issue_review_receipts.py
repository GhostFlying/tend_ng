"""Exercise required MR comment receipts through the real Server and Web build."""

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

MR = "https://code.byted.org/example/guide/merge_requests/73"
PR = "https://github.com/example/guide/pull/73"
FIRST = "建议在安装步骤后面补一条离线提示。"
SECOND = "这段可以直接说明首次启动需要联网。\n\n保留 <example> 占位符。"
THIRD = "另请确认断网后重新启动的提示。"
REPLY = "**已在上手指南里补上首次启动和离线提示。**"
PROFILE = {
    "runner_id": "fixture", "host_id": "fixture-host", "repos": [], "agents": [],
    "slot_limit": 2, "running_slots": 0, "available_for_assignment": 0,
    "codebase_review_comments": True,
}


def sync_body(*records):
    return {"protocol": 2, "profile": PROFILE, "receipts": [], "records": records}


def run_records(issue, name, ids, final=None):
    run_id = f"{issue}-{name}"
    start = {
        "event_id": f"{run_id}-started", "assignment_id": f"{issue}-claim",
        "task_id": f"{issue}-task", "run_id": run_id, "thread_id": f"{issue}-thread",
        "turn_id": f"{run_id}-turn", "input_ids": ids, "phase": {"state": "started"},
    }
    stop = {
        **start, "event_id": f"{run_id}-stopped",
        "phase": {"state": "stopped", "outcome": "completed", "waiting_for_external": True},
        "final_reply": final,
    }
    return tuple({"kind": "run", "data": item} for item in (start, stop))


def comment(number, item_id, body, **fields):
    return {
        "id": item_id, "source": "thread_comment", "repository": "example/guide",
        "number": number, "url": MR.removesuffix("73") + str(number),
        "body": body, "created_at": "", **fields,
    }


def seed(root, *, owners_only=False):
    with closing(sqlite3.connect(root / "server.sqlite")) as db, db:
        db.execute("PRAGMA foreign_keys = ON")
        source = db.execute(
            "INSERT INTO chat_messages(id,chat_id,text) VALUES('source','main','示例项目上手指南')"
        ).lastrowid
        for issue, parent, agent, title in [
            ("parent", None, "Laurel", "示例项目上手指南"),
            ("child", "parent", "Cedar", "复核离线启动步骤"),
            ("evidence", None, "Aster", "批次边界"),
        ]:
            db.execute("INSERT INTO issues(id,source_seq,title,objective,parent_issue_id) "
                       "VALUES(?,?,?,'复核安装和离线启动步骤。',?)", (issue, source, title, parent))
            task, claim = f"{issue}-task", f"{issue}-claim"
            db.execute("INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities) "
                       "VALUES(?,?,'implementation','accepted','[]','[]')", (task, issue))
            contract = {
                "placement": {"assignment_id": claim, "runner_id": "fixture", "host_id": "fixture-host",
                              "agent": {"id": agent, "category": "implementation", "revision": "1"}},
                "task_id": task, "issue_id": issue, "source_message_id": "source", "chat_id": "main",
                "work": {"title": title, "objective": "复核安装和离线启动步骤。"},
            }
            db.execute("INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at) "
                       "VALUES(?,?,'fixture',?,'accepted',0)", (claim, task, json.dumps(contract)))
            db.execute("UPDATE tasks SET current_assignment=? WHERE id=?", (claim, task))

        if owners_only:
            return
        first = comment(73, "same-original", FIRST, username="reviewer", created_at="2026-11-30T13:19:06Z")
        second = comment(73, "same-inline", SECOND, display_name="示例评审者",
                         created_at="2026-11-30T13:22:51Z", comment_url=f"{MR}#fixture-comment")
        third = comment(73, "same-reply", THIRD)

        def insert(issue, name, fact, wake=None, flush=None, mode="required"):
            input_id, task = f"{issue}-{name}", f"{issue}-task"
            payload = {
                "input_id": input_id, "child_issue_id": issue, "child_task_id": task,
                "kind": "codebase_review_comment", "mode": mode, "comment": fact, "summary": "Fixture",
            }
            db.execute("INSERT INTO issue_inputs(id,task_id,payload,wake_at) VALUES(?,?,?,?)",
                       (input_id, task, json.dumps(payload), wake))
            if flush is not None:
                db.execute("INSERT INTO issue_input_flushes(input_id,flush_id) VALUES(?,?)", (input_id, flush))

        for issue in ("parent", "child"):
            insert(issue, "first", first, wake=100)
            insert(issue, "second", second, flush=f"{issue}-flush")
            insert(issue, "third", third, flush=f"{issue}-flush")

        # A provider fact has no intake. An offered input has no accepted Run.
        db.execute("INSERT INTO pulls(url,repository,number,provider) VALUES(?,'example/guide',73,'codebase')", (MR,))
        db.execute("INSERT INTO codebase_comment_polls(url,due_at) VALUES(?,9999999999)", (MR,))
        db.execute("INSERT INTO codebase_comment_facts(url,comment_key,fact) VALUES(?,'thread:observed',?)",
                   (MR, json.dumps(comment(73, "observed", "Observed only"))))
        insert("child", "undelivered", comment(73, "queued", "Pending only"))

        insert("evidence", "window1", first, wake=100)
        insert("evidence", "window2", second, wake=200)
        insert("evidence", "window2-peer", third, wake=200)
        insert("evidence", "solo1", first)
        insert("evidence", "solo2", second)
        insert("evidence", "other-mr", comment(74, "other", "Another MR"), wake=200)
        insert("evidence", "optional", comment(73, "optional", "Optional only"), wake=100, mode="optional")
        db.execute("INSERT INTO issue_inputs(id,task_id,payload,wake_at) VALUES('github','evidence-task',?,100)",
                   (json.dumps({"input_id": "github", "child_issue_id": "evidence", "child_task_id": "evidence-task",
                                "kind": "external_fact", "mode": "required", "summary": "Pull status",
                                "watch_id": "watch", "fact_id": "status", "fact": {
                                    "url": PR, "event": "pull", "state": "merged",
                                }}),))


def exercise(address, root, token, web, screenshots):
    def api(path, body=None):
        with closing(HTTPConnection(address, timeout=5)) as connection:
            connection.request("GET" if body is None else "POST", "/api/v1/" + path,
                               None if body is None else json.dumps(body), {
                                   "Authorization": f"Bearer {token}", "Content-Type": "application/json",
                               })
            with connection.getresponse() as response:
                result = json.load(response)
                assert response.status == 200, (path, response.status, result)
                return result

    def timeline(issue, before=None):
        return api(f"issues/{issue}/messages" + (f"?before={before}" if before is not None else ""))

    def receipts(page):
        return {m["id"]: m["review_comment_receipts"] for m in page["messages"] if "review_comment_receipts" in m}

    def accept(*records):
        result = api("runners/fixture/sync", sync_body(*records))
        assert result.get("confirmed_runs", []) == [item["data"]["event_id"] for item in records], result
        return result

    accept()
    seed(root)
    offered = accept()["inputs"]
    assert any(item["input_id"] == "child-undelivered" for item in offered)
    assert {"evidence-window1", "evidence-window2", "evidence-window2-peer"} <= {
        item["input_id"] for item in offered
    }
    assert receipts(timeline("parent")) == {}

    accept(*run_records("parent", "old", ["parent-first"]))
    child_started = run_records("child", "old", ["child-first"])
    accept(*child_started)
    accept(*child_started)  # Runner replay must not duplicate the timeline.

    with closing(sqlite3.connect(root / "server.sqlite")) as db, db:
        db.executemany(
            "INSERT INTO issue_messages(id,issue_id,kind,author,text) VALUES(?,'parent','agent','Laurel','历史记录')",
            [(f"history-{index}",) for index in range(49)],
        )
        db.execute("UPDATE issue_messages SET created_at=NULL WHERE id='child-old'")
    accept(*run_records("parent", "new", ["parent-second", "parent-third"], REPLY))
    # The Runner has already fixed the Run inputs from two ready windows. A
    # newer Queue message flushes them on the Server before the Started ACK.
    queued = api("issues/evidence/messages", {
        "operation_id": "queue-after-offer", "text": "下一轮补充核对步骤。",
    })
    assert queued["message_id"]
    with closing(sqlite3.connect(root / "server.sqlite")) as db:
        flush = db.execute(
            "SELECT count(*),count(DISTINCT f.flush_id),count(i.wake_at) "
            "FROM issue_inputs i JOIN issue_input_flushes f ON f.input_id=i.id "
            "WHERE i.id IN ('evidence-window1','evidence-window2','evidence-window2-peer')"
        ).fetchone()
        assert flush == (3, 1, 0)
    accept(*run_records("evidence", "boundary", [
        "evidence-window1", "evidence-window2", "evidence-window1", "evidence-other-mr",
        "evidence-window2-peer", "evidence-solo1", "evidence-solo2", "evidence-optional", "github",
    ]))

    latest = timeline("parent")
    older = timeline("parent", latest["next_before"])
    assert not older["next_before"]
    assert set(receipts(latest)) == {"parent-new"}
    [parent_latest] = receipts(latest)["parent-new"]
    assert [row["body"] for row in parent_latest["comments"]] == [SECOND, THIRD]
    assert parent_latest["comments"][1] == {"input_id": "parent-third", "body": THIRD}
    assert set(receipts(older)) == {"child-old", "parent-old"}
    assert receipts(timeline("child")) == {"child-old": receipts(older)["child-old"]}
    for issue, agent in (("parent", "Laurel"), ("child", "Cedar")):
        anchor = next(row for row in older["messages"] if row["id"] == f"{issue}-old")
        [receipt] = anchor["review_comment_receipts"]
        assert anchor["author"] == agent and anchor["issue_id"] == issue
        assert receipt["comments"] == [{
            "input_id": f"{issue}-first", "body": FIRST, "username": "reviewer",
            "created_at": "2026-11-30T13:19:06Z",
        }]
    with closing(sqlite3.connect(root / "server.sqlite")) as db, db:
        db.execute(
            "INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at) "
            "SELECT 'replacement',task_id,runner_id,json_set(contract,'$.placement.agent.id','Next',"
            "'$.placement.assignment_id','replacement'),state,expires_at "
            "FROM runner_assignments WHERE id='evidence-claim'"
        )
        db.execute("UPDATE tasks SET current_assignment='replacement' WHERE id='evidence-task'")
    evidence = timeline("evidence")
    [boundary_run] = [row for row in evidence["messages"] if row["id"] == "evidence-boundary"]
    assert boundary_run["author"] == "Aster"
    boundary = receipts(evidence)["evidence-boundary"]
    assert [(batch["mr_number"], [row["input_id"] for row in batch["comments"]]) for batch in boundary] == [
        (73, ["evidence-window1"]), (73, ["evidence-window2", "evidence-window2-peer"]), (74, ["evidence-other-mr"]),
        (73, ["evidence-solo1"]), (73, ["evidence-solo2"]),
    ]

    followup = run_records("child", "new", ["child-second", "child-third"], REPLY)
    if web:
        env = {
            **os.environ, "TEND_URL": f"http://{address}", "TEND_TOKEN": token,
            "TEND_REVIEW_PARENT": str(latest["short_number"]),
            "TEND_REVIEW_CHILD": str(timeline("child")["short_number"]),
            "TEND_REVIEW_SYNC": json.dumps(sync_body(*followup)),
        }
        if screenshots:
            env["TEND_SCREENSHOTS"] = str(screenshots)
        subprocess.run(["node", WEB / "tests/issue-review-receipts.mjs"],
                       env=env, check=True, timeout=90)
    else:
        accept(*followup)
    refreshed = timeline("parent")
    child = timeline("child")
    assert set(receipts(refreshed)) == {"parent-new", "child-new"}
    assert set(receipts(child)) == {"child-old", "child-new"}
    assert receipts(refreshed)["child-new"] == receipts(child)["child-new"]
    all_ids = [row["input_id"] for page in (older, refreshed) for batches in receipts(page).values()
               for batch in batches for row in batch["comments"]]
    assert len(all_ids) == len(set(all_ids)) == 6


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=lambda path: Path(path).resolve())
    parser.add_argument("--web", action="store_true")
    parser.add_argument("--screenshots", type=lambda path: Path(path).resolve())
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="tend-review-receipts-") as temp:
        root = Path(temp)
        home = root / "fixture-codex"
        home.mkdir()
        token = "isolated-review-receipts-fixture"
        env = {**os.environ, "CODEX_HOME": str(home), "TEND_TOKEN": token}
        web = WEB / "dist" if args.web else None
        with server(args.server, root, env, web_dir=web, github_cli="/bin/false", codebase_cli="/bin/false") as address:
            exercise(address, root, token, web, args.screenshots)
    print("PASS delivered review receipts, independent batches, timeline pagination and refresh")


if __name__ == "__main__":
    main()
