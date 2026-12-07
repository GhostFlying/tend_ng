"""Check independent Web board pages and search against a real isolated Server."""

import argparse
from contextlib import closing
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
from urllib.parse import urlencode

from chat import server
from issue_chat import WEB


def seed(db):
    db.execute("INSERT INTO chat_messages (id, chat_id, text) VALUES ('fixture', 'main', '合成看板验收数据')")
    db.execute("INSERT INTO chat_messages (id, chat_id, text) VALUES ('question', 'main', '是否采用新版发布流程？')")

    def issue(issue_id, title, stage, entry, repo, parent=None, status="completed", ready=None):
        state = {"done": "closed", "cancelled": "cancelled"}.get(stage, "open")
        db.execute(
            "INSERT INTO issues (id, source_seq, title, objective, state, parent_issue_id, "
            "board_stage, board_entered_at, board_ready_at) VALUES (?, 1, ?, '合成看板验收', ?, ?, ?, ?, ?)",
            (issue_id, title, state, parent, stage, entry, ready),
        )
        db.execute(
            "INSERT INTO tasks (id, issue_id, category, status, repo_ids, required_capabilities) "
            "VALUES (?, ?, 'implementation', ?, ?, '[]')",
            (f"task-{issue_id}", issue_id, status, json.dumps([repo])),
        )
        if stage == "backlog":
            # These fixtures have admitted Tasks, so Backlog requires parking.
            db.execute("INSERT INTO issue_parks(issue_id) VALUES (?)", (issue_id,))

    for n in range(1, 222):
        # Two tied entries across the first page boundary. Number allocation
        # disagrees with entry order for the two newest cards.
        entry = None if n == 1 else 3000 + (172 if n == 171 else n)
        if n == 220:
            entry = 9000
        title = f"发布巡检 · 待安排批次 {n:03}"
        if n >= 217:
            title = {
                221: "发布巡检 · 补充跨时区回归",
                220: "发布巡检 · 核对发布清单",
                219: "发布巡检 · 梳理变更依赖",
                218: "发布巡检 · 更新回滚说明",
                217: "发布巡检 · 整理开发环境",
            }[n]
        issue(f"backlog-{n:03}", title, "backlog", entry, "atlas")
    for n in range(1, 63):
        issue(f"done-{n:03}", f"发布巡检 · 已验收批次 {n:03}", "done", 5000 + n, "atlas" if n > 50 else "beacon")
    for n, title in enumerate(["检查发布包完整性", "校对文档示例", "验证历史配置迁移"], 1):
        issue(f"running-{n}", title, "in_progress", 6000 + n, "beacon", status="running")
    for n, title in enumerate(["梳理用量报表", "确认候选版本"], 1):
        issue(f"todo-{n}", title, "todo", 8000 + n, "beacon", status="reserved")
    issue("due", "合并窗口已到期", "waiting", 1000, "beacon", status="waiting", ready=8500)
    db.execute("INSERT INTO issue_inputs (id, task_id, payload, wake_at) VALUES ('due-input', 'task-due', '{}', 8500)")
    issue("waiting", "等待发布流程确认", "waiting", 6010, "atlas", status="waiting")
    issue("cancelled", "停止旧版打包方案", "cancelled", 6015, "beacon")
    issue("child", "发布巡检 · 核对签名子项 100%_literal", "waiting", 500, "child-only", "waiting", "waiting")
    issue("sibling", "发布巡检 · 同级子项", "backlog", 300, "atlas", "waiting")
    db.execute("INSERT INTO runners (id, host_id, profile, last_seen) VALUES ('fixture', 'host', '{}', 0)")
    db.execute("INSERT INTO runner_operations (id, runner_id, operation) VALUES ('attention', 'fixture', '{}')")
    db.execute(
        "INSERT INTO attentions (id, issue_id, task_id, source_seq, request, question_seq) "
        "VALUES ('attention', 'child', 'task-child', 1, '{}', 2)"
    )
    return dict(db.execute("SELECT issue_id, number FROM issue_short_numbers WHERE issue_id IN ('child', 'waiting')"))


def verify(address, token, numbers):
    def get(code=200, auth=True, **params):
        with closing(HTTPConnection(address, timeout=5)) as conn:
            conn.request("GET", "/api/v1/issue-board/view?" + urlencode(params),
                         headers={"Authorization": f"Bearer {token}"} if auth else {})
            result = conn.getresponse()
            assert result.status == code, (params, result.status, result.read())
            return json.loads(result.read())

    counts = {"backlog": 221, "todo": 3, "in_progress": 3, "waiting": 1, "done": 62, "cancelled": 1}
    assert get(view="counts") == {"counts": counts}
    assert get(view="counts", repo="atlas")["counts"] == dict.fromkeys(counts, 0) | {"backlog": 221, "done": 12, "waiting": 1}
    assert get(view="counts", decision=1)["counts"] == dict.fromkeys(counts, 0) | {"waiting": 1}
    assert get(view="counts", stage="done", repo="atlas")["counts"] == dict.fromkeys(counts, 0) | {"done": 12}
    assert get(view="repositories")["repositories"] == ["atlas", "beacon", "child-only"]
    get(401, auth=False, view="counts")
    get(400, view="column", stage="dupe")
    get(400, view="column", stage="done", limit=51)
    get(400, view="column", stage="done", before="50")
    get(400, view="column", stage="done", limit="all", before="v1.0.done-001")
    assert [i["id"] for i in get(view="column", stage="todo")["issues"]] == ["due", "todo-2", "todo-1"]
    assert [i["id"] for i in get(view="column", stage="waiting", decision=1)["issues"]] == ["waiting"]

    def ids(page):
        return [i["id"] for i in page["issues"]]

    for n in ("50", "100", "200", "all"):
        expected = 221 if n == "all" else int(n)
        found = get(view="column", stage="backlog", limit=n)
        assert len(ids(found)) == expected, (n, len(ids(found)))
        assert all(card["stage"] == "backlog" for card in found["issues"])
        assert ids(found)[:3] == ["backlog-220", "backlog-221", "backlog-219"]
        assert bool(found["next_before"]) == (n != "all")
    first = get(view="column", stage="backlog")
    other = get(view="column", stage="done")
    assert first["next_before"] == "v1.3172.backlog-172"
    second = get(view="column", stage="backlog", before=first["next_before"])
    assert ids(second)[0] == "backlog-171" and len(set(ids(first) + ids(second))) == 100
    assert ids(get(view="column", stage="done", before=other["next_before"])) == [f"done-{n:03}" for n in range(12, 0, -1)]

    child = get(view="search", q=f"#{numbers['child']}")["issues"]
    assert ids({"issues": child}) == ["child"]
    assert child[0]["parent"] == {"id": "waiting", "title": "等待发布流程确认", "short_number": numbers["waiting"]}
    assert ids(get(view="search", q="100%_LITERAL")) == ["child"]
    assert ids(get(view="search", q="发布巡检", repo="child-only", decision=1, stage="waiting")) == ["child"]
    assert ids(get(view="search", q="发布巡检", repo="atlas", decision=1)) == []
    assert ids(get(view="search", q=numbers["waiting"], decision=1, stage="waiting")) == ["waiting"]
    for n in ("50", "100", "200", "all"):
        found = get(view="search", q="发布巡检", limit=n)
        assert len(ids(found)) == (285 if n == "all" else int(n)), n
        assert ids(found)[:2] == ["sibling", "child"]
        assert bool(found["next_before"]) == (n != "all")
    first = get(view="search", q="发布巡检")
    second = get(view="search", q="发布巡检", before=first["next_before"])
    all_matches = get(view="search", q="发布巡检", limit="all")
    assert ids(first) + ids(second) == ids(all_matches)[:100]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=lambda value: Path(value).resolve())
    parser.add_argument("--web", action="store_true")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="tend-board-browse-") as directory:
        root = Path(directory)
        token = "board-browse-fixture"
        env = {**os.environ, "CODEX_HOME": str(root / "fixture-codex"), "TEND_TOKEN": token}
        with server(args.server, root, env):
            pass
        with closing(sqlite3.connect(root / "server.sqlite")) as db, db:
            numbers = seed(db)
        with server(args.server, root, env, web_dir=WEB / "dist" if args.web else None) as address:
            verify(address, token, numbers)
            if args.web:
                subprocess.run(
                    ["node", WEB / "tests/board-browse.mjs"], check=True, timeout=140,
                    env={**env, "TEND_URL": f"http://{address}", "TEND_BOARD_NUMBERS": json.dumps(numbers),
                         "TEND_BOARD_FIXTURE_DB": str(root / "server.sqlite")},
                )
    print("PASS board API counts, bounded and all column pages, keysets, filters, and all-level search")


if __name__ == "__main__":
    main()
