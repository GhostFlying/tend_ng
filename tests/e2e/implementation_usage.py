"""Verify migration, indexed implementation counts, CLI and optional real Web rendering."""

import argparse
from datetime import datetime
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import ProxyHandler, Request, build_opener

from chat import server, wait_for
from issue_chat import WEB, free_port

DAY = 86400
REGULAR = "implementation"
ECONOMY = "implementation-economy"
COMPLEX = "implementation-complex"
PATH = "/api/v1/agents/implementation-usage"
TITLES = [
    "优化移动端的执行详情布局", "为项目交付补充状态回读",
    "修复关闭 Issue 后的活动刷新", "完善分支关联与状态提示",
    "补齐跨 Runner 接续的边界测试", "缩短 Issue 时间线的读取路径",
    "统一工作区资源的只读入口", "保留历史派发与领取记录",
]


def insert_issue(db, issue, title, category, time, mode="router", state="accepted", role=None):
    task = f"task-{issue}"
    operation = f"op-{issue}"
    source = "archived" if mode == "archived" else "main"
    parent = "coordination" if mode in ("owner", "review") else None
    chat_seq = db.execute(
        "INSERT INTO chat_messages(id,chat_id,text) VALUES(?,?,?)",
        (f"message-{issue}", source, title),
    ).lastrowid
    db.execute("INSERT INTO issues(id,source_seq,title,objective,parent_issue_id) VALUES(?,?,?,?,?)",
               (issue, chat_seq, title, title, parent))
    db.execute("INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities) "
               "VALUES(?,?,?,'completed','[]','[]')", (task, issue, category))
    if parent:
        action = {"kind": "request_review" if mode == "review" else "delegate",
                  "issue_id": issue, "task_id": task, "category": category}
        db.execute("INSERT INTO runner_operations VALUES(?,'fixture-runner',?)",
                   (operation, json.dumps({"action": action})))
        db.execute("INSERT INTO child_dispatches VALUES(?,?)", (task, operation))
    else:
        db.execute("INSERT INTO router_inputs(seq,message_seq,chat_id,outcome) VALUES(?,?,?,'completed')",
                   (chat_seq, chat_seq, source))
        db.execute("INSERT INTO router_attempts(seq,number,id,thread_id) VALUES(?,1,?,'fixture-thread')",
                   (chat_seq, f"attempt-{issue}"))
        db.execute("INSERT INTO router_dispatches(operation_id,issue_id,task_id,attempt_id,call_id,request,recorded) "
                   "VALUES(?,?,?,?,?,?,?)",
                   (operation, issue, task, f"attempt-{issue}", "fixture-call",
                    json.dumps({"title": title, "objective": title, "category": category}), int(mode == "recorded")))
    db.execute("INSERT INTO issue_messages(id,issue_id,kind,author,text,created_at) "
               "VALUES(?,?,'dispatch','fixture',?,?)", (operation, issue, title, time))
    claim = insert_claim(db, issue, task, category, state, role)
    return task, claim


def insert_claim(db, label, task, category, state, role=None):
    contract = {"placement": {"agent": {"id": "fixture-worker", "category": category}}}
    if role:
        contract["agent_role"] = role
    assignment = f"claim-{label}"
    db.execute("INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at) "
               "VALUES(?,?,'fixture-runner',?,?,0)",
               (assignment, task, json.dumps(contract), state))
    return assignment


def seed_history(db, now):
    profile = {"runner_id": "fixture-runner", "host_id": "preview", "repos": [],
               "slot_limit": 4, "running_slots": 0, "available_for_assignment": 4,
               "agents": [{"id": name, "category": tier, "revision": "1", "model": model}
                          for name, tier, model in [
                              ("Willow", "issue-router", "fixture-router"),
                              ("Cedar", REGULAR, "fixture-standard"),
                              ("Alder", ECONOMY, "fixture-economy"),
                              ("Aspen", COMPLEX, "fixture-complex"),
                          ]]}
    db.execute("INSERT INTO runners(id,host_id,profile,last_seen) VALUES('fixture-runner','preview',?,?)",
               (json.dumps(profile), now))
    insert_issue(db, "coordination", "协调两项独立交付", "issue-router", now - DAY)
    for source, regular_count, recent in [("router", 24, 12), ("owner", 45, 18)]:
        for index in range(regular_count):
            age = DAY if index < recent else 9 * DAY
            # Intentionally share timestamps to exercise the pagination tie-break.
            time = now - age - (0 if source == "router" else 3600)
            task, _ = insert_issue(db, f"{source}-{index}", TITLES[index % len(TITLES)],
                                   REGULAR, time, source)
            if index == 0:
                insert_claim(db, f"{source}-retry", task, REGULAR, "rejected")
                insert_claim(db, f"{source}-reclaim", task, REGULAR, "accepted")
        insert_issue(db, f"{source}-economy", "整理 Agents 页说明与提示",
                     ECONOMY, now - DAY, source)
    insert_issue(db, "archived-chat", "非主 Chat 的旧派发", REGULAR, now - DAY, "archived")
    insert_issue(db, "record-and-start", "原来仅记录待安排", REGULAR, now - DAY, "recorded")
    insert_issue(db, "trial", "试派尚未领取", REGULAR, now - DAY, state="issued")
    insert_issue(db, "rejected", "拒收无实际选用", ECONOMY, now - DAY, "owner", "rejected")
    insert_issue(db, "investigation", "调查路由问题", "investigation", now - DAY)
    insert_issue(db, "review", "原始审阅操作", REGULAR, now - DAY, "review")
    insert_issue(db, "other-role", "不是 Work 角色", COMPLEX, now - DAY, role="review")


def counts(view):
    return {r["category"]: (r["router"]["count"], r["owner"]["count"]) for r in view["tiers"]}


def declare(id, name, enabled=True):
    return dict(id=id, display_name=name, description="Fixture implementation group",
                role="work", top_level=True, delegated=True, enabled=enabled)


def exercise(server_bin, cli_bin, root, screenshots):
    env = {**os.environ, "CODEX_HOME": str(root / "codex"), "TEND_TOKEN": "implementation-usage-fixture"}
    path = root / "server.sqlite"
    config = path.with_suffix(".agent-categories.json")
    config.write_text(json.dumps([declare(COMPLEX, "Implementation Complex")]))
    # Build schema, then emulate the exact v62 source tables. The production
    # fixture counts come only from synthetic original dispatch + claim rows.
    with server(server_bin, root, env):
        pass
    now = int(datetime.now().timestamp())
    with sqlite3.connect(path) as db:
        db.executescript(
            "DROP TABLE additional_work_claims;"
            "DROP TABLE router_category_choices;"
            "DROP TABLE implementation_selections;"
            "DROP TABLE token_feishu_rejected_native_keys;"
            "DROP INDEX token_agent_attempts_turn;"
            "ALTER TABLE token_feishu_attempt_launch DROP COLUMN turn_sent_ms;"
            "ALTER TABLE token_feishu_attempt_launch DROP COLUMN turn_completed;"
            "PRAGMA user_version=62;"
        )
        seed_history(db, now)
    address = free_port()
    url = f"http://{address}"
    env["TEND_URL"] = url
    env["TEND_AGENT_CONFIG_RELOAD_SECONDS"] = "1"
    opener = build_opener(ProxyHandler({}))

    def get(auth=True, status=200, **query):
        headers = {"Authorization": f"Bearer {env['TEND_TOKEN']}"} if auth else {}
        try:
            with opener.open(Request(url + PATH + "?" + urlencode(query), headers=headers), timeout=5) as reply:
                assert reply.status == status
                return json.load(reply)
        except HTTPError as error:
            assert error.code == status, error

    def cli(*words):
        return json.loads(subprocess.check_output([cli_bin, "agent", "implementation-usage", *words],
                                                  env=env, timeout=5))

    with server(server_bin, root, env, listen=address, web_dir=WEB / "dist" if screenshots else None):
        get(auth=False, status=401)
        get(status=400, range="week")
        get(status=400, source="router")
        get(status=400, before="1.1", source="router", category=REGULAR)
        get(status=400, as_of=now, source="router", category=REGULAR)
        overview = get(range="all", as_of=now)
        assert overview == cli("--range", "all", "--as-of", str(now))
        assert overview["additional_delegations"] == {"count": 0, "through": 0}
        assert list(counts(overview)) == [REGULAR, ECONOMY, COMPLEX]
        assert counts(overview) == {REGULAR: (24, 45), ECONOMY: (1, 1), COMPLEX: (0, 0)}, overview
        assert [overview["tiers"][0][source]["share"] for source in ("router", "owner")] == [24 / 25, 45 / 46]
        assert overview["window"]["time_zone"] == "Asia/Shanghai"
        recent = get(as_of=now)
        recent_window = recent["window"]
        recent_query = {key: recent_window[key] for key in ("range", "as_of", "through")}
        recent_issues = get(**recent_query, source="router", category=REGULAR)
        assert recent_window["range"] == "last_7_days"
        assert recent_issues["window"] == recent_window
        assert {issue["issue_id"] for issue in recent_issues["issues"]} == {f"router-{n}" for n in range(12)}
        assert recent_issues["next_before"] is None
        assert recent == get(range="last_7_days", as_of=now) == cli("--as-of", str(now))
        assert recent_issues == cli("--range", recent_query["range"], "--source", "router", "--category", REGULAR,
                                    "--as-of", str(recent_query["as_of"]), "--through", str(recent_query["through"]))
        assert recent["window"]["starts_at"] == now - 7 * DAY
        assert counts(recent) == {REGULAR: (12, 18), ECONOMY: (1, 1), COMPLEX: (0, 0)}, recent
        edge = get(range="last_7_days", as_of=now - 2 * DAY)
        assert counts(edge)[REGULAR] == (12, 0)  # Exact start counted, owner sits just before it.
        assert edge["tiers"][0]["owner"] == {"count": 0, "share": None}
        assert edge["tiers"][1]["router"] == {"count": 0, "share": 0.0}
        query = dict(range="all", source="owner", category=REGULAR, as_of=now, through=overview["window"]["through"])
        first = get(**query)
        assert first["window"] == overview["window"] and len(first["issues"]) == 30
        more = get(**query, before=first["next_before"])
        assert len(more["issues"]) == 15 and more["next_before"] is None
        assert {issue["issue_id"] for issue in first["issues"] + more["issues"]} == {f"owner-{n}" for n in range(45)}
        assert not get(**{**query, "category": COMPLEX})["issues"]
        assert cli("--range", "all", "--source", "owner", "--category", REGULAR,
                   "--as-of", str(now), "--through", str(query["through"]), "--before", first["next_before"]) == more

        if screenshots:
            subprocess.run(["node", WEB / "tests/implementation-usage.mjs"], check=True, cwd=WEB,
                           env={**env, "TEND_SCREENSHOTS": str(screenshots), "TEND_USAGE_EDGE": str(now - 2 * DAY)})

        # Live catalogue controls zero rows, not historical membership.
        new_tier = "implementation-special"
        config.write_text(json.dumps([declare(new_tier, "Special Work Tier"), declare(REGULAR, "Regular", False)]))
        refreshed = wait_for(lambda: get(range="all"), lambda body: new_tier in counts(body))
        assert counts(refreshed)[new_tier] == (0, 0) and COMPLEX not in counts(refreshed)
        regular = next(row for row in refreshed["tiers"] if row["category"] == REGULAR)
        assert not regular["enabled"] and regular["router"]["count"] == 24

        with sqlite3.connect(path) as db:
            assert db.execute("PRAGMA user_version").fetchone()[0] >= 64
            assert "turn_sent_ms" in {column[1] for column in db.execute("PRAGMA table_info(token_feishu_attempt_launch)")}
            overview_plan = db.execute(
                "EXPLAIN QUERY PLAN SELECT category,source,count(*) FROM implementation_selections "
                "WHERE dispatched_at BETWEEN ? AND ? AND seq <= ? GROUP BY category,source",
                (now - DAY, now, query["through"])).fetchall()
            assert "SEARCH implementation_selections USING COVERING INDEX implementation_selections_time" in str(overview_plan)
            drill_plan = db.execute(
                "EXPLAIN QUERY PLAN SELECT issue_id FROM implementation_selections "
                "WHERE source='owner' AND category='implementation' AND dispatched_at BETWEEN 0 AND ? "
                "AND seq <= ? AND (dispatched_at,seq) < (?,?) "
                "ORDER BY dispatched_at DESC,seq DESC LIMIT 31",
                (now, query["through"], now, query["through"])).fetchall()
            assert "USING INDEX implementation_selections_cell" in str(drill_plan)
            db.execute("UPDATE issues SET title='最新 Issue 标题' WHERE id=?", (first["issues"][0]["issue_id"],))
            # Simulate a late receipt projection after the user opened the summary.
            db.execute("INSERT INTO implementation_selections(issue_id,source,category,dispatched_at) "
                       "VALUES('trial','owner',?,?)", (REGULAR, now - 2 * 3600))
        pinned = get(**query)
        assert pinned["issues"][0]["title"] == "最新 Issue 标题"
        assert pinned["issues"][0]["issue_id"] == first["issues"][0]["issue_id"]
        assert len(get(**recent_query, source="owner", category=REGULAR)["issues"]) == 18
        assert counts(get(range="last_7_days"))[REGULAR] == (12, 19)
        assert counts(get(range="all"))[REGULAR] == (24, 46)
    with server(server_bin, root, env, listen=address):
        assert counts(get(range="all"))[REGULAR] == (24, 46)
    print("PASS schema-62 history, exclusions, range edges, percentages, pagination, indexed reads, snapshot, auth, CLI and live catalogue")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=lambda p: Path(p).resolve())
    parser.add_argument("cli", type=lambda p: Path(p).resolve())
    parser.add_argument("--screenshots", type=lambda p: Path(p).resolve())
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="tend-implementation-usage-") as temp:
        exercise(args.server, args.cli, Path(temp), args.screenshots)
