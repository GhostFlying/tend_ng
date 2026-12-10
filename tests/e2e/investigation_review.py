"""Replay a sanitized two-symptom investigation with a single isolated Runner slot."""

import argparse
import json
import urllib.error
import urllib.request
import sqlite3
import time
import subprocess
from contextlib import nullcontext
from pathlib import Path
import tempfile
from threading import Event

from chat import lose_first_response, server, wait_for
from issue_feishu_groups import fixture_process_lifetime, setup_provider
from issue_chat import WEB
from web_session import tls_proxy
from child_windows import expire_child_window
from issue_title import Fixture, TESTS
from runtime_agent_categories import category
import investigation_review_app_server as case


def check_user_close(args, f, issue, first, question, other, initial, origin, env, posted):
    issue_path = f"/api/v1/issues/{issue}"
    view = f.request(issue_path + "/overview")
    assert view["user_close"] == {"status": "available", "attention_id": first["review"]}, (
        view["user_close"], first, view["stage"])

    request = urllib.request.Request(env["TEND_URL"] + issue_path + "/close",
                                     data=json.dumps({"attention_id": first["review"]}).encode(),
                                     headers={"Content-Type": "application/json", "Origin": origin,
                                              "X-Tend-Web": "1"})
    try:
        urllib.request.urlopen(request, timeout=5)
        raise AssertionError("unauthenticated request accepted")
    except urllib.error.HTTPError as error:
        assert error.code == 401
    invalid = f.request(issue_path + "/close", {"attention_id": first["other"]}, status=409)
    assert invalid["user_close"]["status"] == "review_changed"
    wait_for(lambda: f.sql("SELECT count(*) FROM router_inputs WHERE outcome IS NULL"), lambda rows: rows == [(0,)])

    def work_ledger():
        return (
            tuple(f.sql(f"SELECT count(*) FROM {table}")[0][0] for table in
                  ("tasks", "task_runs", "issue_inputs", "router_inputs", "router_attempts",
                   "runner_operations", "task_controls", "issue_reports", "proposal_decisions")),
            f.sql("SELECT count(*) FROM local_runs", database="runner"),
        )

    before = work_ledger()
    if args.screenshot:
        args.screenshot.mkdir(parents=True, exist_ok=True)
        subprocess.run(["node", WEB / "tests/issue-user-close.mjs"], check=True, timeout=60, env={
            **env, "TEND_URL": origin, "TEND_ISSUE": str(view["short_number"]),
            "TEND_ISSUE_ID": issue, "TEND_REVIEW": question["question_message_id"],
            "TEND_OTHER_REVIEW": other["question_message_id"], "TEND_SCREENSHOTS": str(args.screenshot),
        })
    receipt = f.cli("issue", "close", issue, first["review"])
    assert receipt["issue_state"] == "closed"
    assert f.cli("issue", "close", issue, first["review"]) == receipt
    samples = len(posted)
    wait_for(lambda: len(posted), lambda n: n >= samples + 3)
    assert work_ledger() == before, (before, work_ledger())
    closed = f.cli("issue", "read", issue)
    assert closed["issue_state"] == "closed" and closed["status"] == "waiting"
    assert closed["run"] == initial["run"]
    view_after = f.request(issue_path + "/overview")
    assert view_after["stage"] == "done" and view_after["reports"] == view["reports"]
    assert [d["message_id"] for d in view_after["decisions"]] == [other["question_message_id"]]
    review = f.cli("attention", "read", "main", first["review"])
    assert review["state"] == "withdrawn" and review["answer"] is None
    assert f.cli("attention", "read", "main", first["other"])["state"] == "awaiting_user"
    assert f.sql("SELECT id FROM issue_user_closures WHERE issue_id=?", issue) == [(receipt["id"],)]
    events = f.request(issue_path + "/messages?timeline=activity")["delivery_entries"]
    assert [r["event"]["fact"]["operation"] for r in events
            if (r.get("event") or {}).get("fact", {}).get("type") == "user_closed"] == [receipt["id"]]
    assert f.sql("SELECT id FROM issue_inputs WHERE payload->>'kind'='attention_answered'") == []
    print("PASS manual close, unchanged Task/Run/Router/Owner input ledgers, replay and preserved independent Attention")



def verify_direct_reply(f, state):
    created = f.cli("issue", "create", case.DIRECT_CLOSE, "--category", "investigation")
    issue, task = created["issue_id"], created["task_id"]
    path = f"/api/v1/issues/{issue}"
    review = f.read("direct-close.json")
    original = state(issue, "waiting", runs=1, issue_state="open")
    assert original["task_id"] == task

    def pending():
        view = f.request(path + "/overview")
        assert view["direct_origin"]
        return view, {d["reply"]["attention_id"] for d in view["decisions"] if d.get("reply")}

    before, _ = wait_for(pending, lambda pair: pair[1] == {review["review"], review["other"]})
    assert before["user_close"] == {"status": "available", "attention_id": review["review"]}
    closed = f.cli("issue", "close", issue, review["review"])
    assert closed["issue_state"] == "closed"
    after, still_usable = pending()
    assert after["reports"] == before["reports"]
    assert still_usable == {review["other"]}

    def reply(attention_id, operation, status=200):
        return f.request(path + f"/attentions/{attention_id}/answer",
                         {"operation_id": operation, "text": case.DIRECT_ANSWER}, status=status)

    assert "error" in reply(review["review"], "review-ended", status=409)
    assert state(issue, "waiting", runs=1, issue_state="closed")["run"] == original["run"]
    answer = reply(review["other"], "keep-independent")
    assert answer == reply(review["other"], "keep-independent")
    running = state(issue, "running", issue_state="open")
    assert running["task_id"] == task and running["run"]["run_id"] != original["run"]["run_id"]
    f.gate("direct-reply-finished")
    finished = state(issue, "completed", runs=2, issue_state="open")
    [record] = f.sql("SELECT run_id,payload->>'kind',payload->>'attention_id',payload->>'answer'"
                     " FROM issue_inputs WHERE id=(SELECT answer_input_id FROM attentions WHERE id=?)",
                     review["other"])
    assert record == (finished["run"]["run_id"], "attention_answered", review["other"], case.DIRECT_ANSWER)
    assert f.sql("SELECT operation_id FROM local_attention_withdrawals WHERE attention_id=?",
                 review["review"], database="runner") == [(closed["id"],)]
    assert f.sql("SELECT count(*) FROM router_attempts r JOIN router_inputs i USING(seq)"
                 " WHERE i.chat_id=(SELECT m.chat_id FROM issues i JOIN chat_messages m ON m.seq=i.source_seq"
                 " WHERE i.id=?)", issue) == [(0,)]
    print("PASS direct Issue keeps independent reply available after closure and reopens on its real Run")


def exercise(args, root):
    f = Fixture(args, root, TESTS / "fixtures/investigation_review_app_server.py")
    selected = "research-lab" if args.custom_category else "investigation"
    f.settings["agents"][1]["category"] = selected
    (root / "runner.json").write_text(json.dumps(f.settings))
    catalogue = None
    if args.custom_category:
        catalogue = root / "categories.json"
        entries = [
            category("research-lab", description="Read-only investigation and evidence gathering."),
            {"id": "investigation", "display_name": "Investigation",
             "description": "Built-in category disabled by the custom investigation fixture.",
             "role": "work", "top_level": True, "delegated": True, "enabled": False},
        ]
        temporary = catalogue.with_suffix(".next")
        temporary.write_text(json.dumps(entries))
        temporary.replace(catalogue)
    lost = Event()
    env, _, config = setup_provider(root, f.address)
    env["TEND_FIXTURE_CATEGORY"] = selected
    if args.user_close:
        env["TEND_FIXTURE_USER_CLOSE"] = "1"
    f.env = env
    (root / "lose-report-receipt").write_text("交付报告")
    (root / "group-counts.json").write_text('{"user_count":"2"}')

    def drop_review_response(request, reply):
        if lost.is_set() or not reply.get("confirmed_operations"):
            return False
        if any(row.get("data", {}).get("action", {}).get("kind") == "ask_stage_attention"
               for row in request.get("records", [])):
            lost.set()
            return True
        return False

    def state(issue, status, *, runs=None, issue_state=None):
        def read():
            row = f.cli("issue", "read", issue)
            stopped = f.sql("SELECT r.id FROM local_runs r JOIN received_assignments a "
                            "ON r.assignment_id=a.id WHERE a.task_id=? AND r.state='stopped' ORDER BY r.rowid",
                            row["task_id"], database="runner")
            return row, stopped
        row, _ = wait_for(read, lambda pair: pair[0]["status"] == status and
                          (issue_state is None or pair[0]["issue_state"] == issue_state) and
                          (runs is None or (len(pair[1]) == runs and pair[1][-1][0] == pair[0]["run"]["run_id"])))
        return row

    def attention(id, expected):
        wait_for(lambda: f.sql("SELECT id FROM attentions WHERE id=?", id), bool)
        return wait_for(lambda: f.cli("attention", "read", "main", id), lambda a: a["state"] == expected)

    def delivery(source, version, body):
        question = attention(version["review"], "awaiting_user")
        messages = f.cli("chat", "read", "main")["messages"]
        [report] = [m for m in messages if m["text"] == body]
        assert report["id"] == version["report"] and report["reply_to"] == source
        [asked] = [m for m in messages if m["id"] == question["question_message_id"]]
        assert asked["reply_to"] == report["id"] and messages.index(report) < messages.index(asked)
        assert f.sql("SELECT report_id FROM attention_report_dependencies WHERE attention_id=?",
                     version["review"]) == [(report["id"],)]
        return question

    browser = nullcontext((env["TEND_URL"] if args.user_close else "https://tend.example", None))
    if args.screenshot and not args.user_close:
        subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
                        "-subj", "/CN=tend-fixture", "-keyout", root / "key.pem", "-out", root / "cert.pem"],
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
        browser = tls_proxy(root, "cert.pem", "key.pem")
    with browser as (origin, tls), fixture_process_lifetime() as fds, server(
                args.server, root, env, pass_fds=fds, listen=f.address, feishu_config=config,
                web_origin=None if args.user_close else origin,
                web_dir=WEB / "dist" if args.screenshot else None,
                router_fixture=f.app_fixture, category_config=catalogue,
                github_cli="/bin/false", codebase_cli="/bin/false"), lose_first_response(
                f.address, drop_when=lambda _: False, hold_response=drop_review_response) as (proxy, posted):
        if tls:
            tls.upstream = f.address
        with f.run(proxy):
            f.owners_ready()
            if args.custom_category:
                categories = {entry["id"]: entry for entry in f.cli("agent", "categories")["categories"]}
                assert categories["research-lab"]["enabled"] and not categories["investigation"]["enabled"]
            source = f.send(case.REQUEST)
            issue = f.read(case.REQUEST + ".json")["issue_id"]
            if not args.user_close:
                f.cli("issue", "feishu-group", issue, "create", "fixture-dedicated")
            state(issue, "running")
            assert f.read("initial-ready.json")["issue"] == issue
            early = f.send(case.EARLY)
            wait_for(lambda: f.sql("SELECT id FROM issue_messages WHERE source_message_id=? AND kind='relay'", early), bool)
            f.gate("initial-ended")
            [(early_reply,)] = wait_for(lambda: f.sql(
                "SELECT a.id FROM issue_messages a JOIN issue_messages q ON q.id=a.reply_to "
                "WHERE q.source_message_id=? AND a.text=?", early, case.EARLY_ANSWER), bool)
            assert f.sql("SELECT message_id FROM investigation_conclusions WHERE issue_id=?", issue) == []
            assert f.sql("SELECT id FROM chat_messages WHERE reply_to=? AND text=?", early, case.EARLY_ANSWER) == [(early_reply,)]
            f.gate("publish-now")
            first = f.read("v1.json")
            state(issue, "running")
            wait_for(lambda: f.sql("SELECT id FROM issue_reports WHERE id=?", first["report"]), bool)
            if args.user_close:
                attention(first["review"], "awaiting_user")
                blocked = f.request(f"/api/v1/issues/{issue}/close",
                                    {"attention_id": first["review"]}, status=409)
                assert blocked["user_close"]["status"] == "running"
            during = f.cli("issue", "message", issue, case.DURATION)["message_id"]
            q = delivery(source, first, case.V1)
            assert f.sql("SELECT id FROM chat_messages WHERE reply_to=? AND text=?", early, case.EARLY_ANSWER) == [(early_reply,)]
            other = attention(first["other"], "awaiting_user")
            initial = state(issue, "waiting", runs=2)
            assert initial["issue_state"] == "open" and initial["objective"] == case.GOAL
            assert initial["run"]["phase"]["waiting_for_attention"]
            assert lost.is_set()
            wait_for(lambda: sum(first["review"] in reply.get("confirmed_operations", [])
                                 for _, _, reply in posted), lambda n: n >= 2)
            task = initial["task_id"]
            answers = f.cli("issue", "messages", issue)["messages"]
            assert [m["id"] for m in answers if case.V1 in m["text"]] == [first["report"]]
            assert any(m.get("reply_to") == during and m["text"] == case.STANDALONE_RECORD + "\n\n" + case.DURATION_ANSWER for m in answers)
            assert f.sql("SELECT run_id FROM issue_inputs WHERE id=?", during) == [(initial["run"]["run_id"],)]
            card = next(c for c in f.request("/api/v1/issue-board")["issues"] if c["id"] == issue)
            assert card["stage"] == "waiting" and card["running"] == 0, card
            assert card["attention"]["chat_id"] == "main"
            assert card["attention"]["question_message_id"] in (q["question_message_id"], other["question_message_id"])
            if args.user_close:
                check_user_close(args, f, issue, first, q, other, initial, origin, env, posted)
                f.send(case.QUERY)
                resumed = state(issue, "completed", runs=3, issue_state="open")
                assert resumed["task_id"] == task
                assert f.sql("SELECT operation_id FROM local_attention_withdrawals WHERE attention_id=?",
                             first["review"], database="runner")
                assert f.cli("issue", "close", issue, first["review"])["issue_state"] == "open"
                assert f.cli("issue", "read", issue)["issue_state"] == "open"
                verify_direct_reply(f, state)
                return
            # The only slot can now run a separate investigation with explicit close-on-delivery.
            immediate_source = f.send(case.CLOSE)
            immediate = f.read(case.CLOSE + ".json")["issue_id"]
            assert state(immediate, "completed", issue_state="closed")["issue_state"] == "closed"
            assert f.sql("SELECT id FROM attentions WHERE issue_id=?", immediate) == []
            wait_for(lambda: f.cli("chat", "read", "main")["messages"],
                     lambda rows: any(m.get("reply_to") == immediate_source and m.get("artifacts") for m in rows))

        with f.run():
            # A replacement native session recovers the review and its report from the Runner ledger.
            clarification = f.send(case.QUERY)
            state(issue, "waiting", runs=3)
            answers = f.cli("issue", "messages", issue)["messages"]
            assert [m["id"] for m in answers if case.V1 in m["text"]] == [first["report"]]
            [relay] = [m for m in answers if m.get("source_message_id") == clarification]
            assert attention(first["other"], "withdrawn")["withdrawal"]["feedback_message_id"] == relay["id"]
            attention(first["review"], "awaiting_user")
            assert any(m.get("reply_to") == relay["id"] and m["text"] == case.QUERY_ANSWER for m in answers)
            assert f.sql("SELECT text FROM chat_messages WHERE reply_to=? AND text=?", clarification,
                         case.QUERY_ANSWER) == [(case.QUERY_ANSWER,)]
            assert f.sql("SELECT id FROM issue_reports WHERE issue_id=?", issue) == [(first["report"],)]
            assert f.sql("SELECT id FROM artifacts WHERE issue_id=?", issue) == []
            assert len(f.sql("SELECT id FROM attentions WHERE issue_id=?", issue)) == 2
            assert any(m["text"] == case.STANDALONE_RECORD + "\n\n" + case.CONTINUATION for m in answers)
            if args.screenshot:
                subprocess.run(["node", WEB / "tests/inline-investigation.mjs"], check=True, timeout=40, env={
                    **env, "TEND_URL": origin, "TEND_ISSUE": issue, "TEND_MESSAGE": first["report"],
                    "TEND_SCREENSHOT": str(args.screenshot)})
            f.send(case.DOCUMENT)
            state(issue, "waiting", runs=4)
            [(document,)] = f.sql("SELECT id FROM artifacts WHERE issue_id=? AND name='evidence.md'", issue)
            wait_for(lambda: f.sql("SELECT m.text FROM chat_artifacts a JOIN chat_messages m ON m.id=a.message_id"
                                   " WHERE a.artifact_id=?", document), bool)
            assert first["report"] in (root / "server.artifacts" / document).read_text()
            attention(first["review"], "awaiting_user")
            [(file_report,)] = f.sql("SELECT report_id FROM report_artifacts WHERE artifact_id=?", document)
            f.cli("report", "backfill", first["report"], file_report, error="inline investigation revisions")
            f.send(case.MORE)
            revised = f.read("v2.json")
            delivery(first["report"], revised, case.V2)
            state(issue, "waiting", runs=5)
            assert f.sql("SELECT reply_to FROM issue_messages WHERE id=?", revised["report"]) == [(first["report"],)]
            assert f.sql("SELECT previous_report_id FROM report_revisions WHERE report_id=?",
                         revised["report"]) == [(first["report"],)]
            assert f.sql("SELECT artifact_id FROM chat_artifacts WHERE message_id=?", revised["report"])
            old = attention(first["review"], "withdrawn")
            assert old["answer"] is None
            attention(revised["other"], "awaiting_user")
            assert len(f.sql("SELECT id FROM attentions WHERE issue_id=?", issue)) == 4
            assert revised["report"] != first["report"] and revised["review"] != first["review"]
            formal = f.send(case.FORMAL_QUERY)
            state(issue, "waiting", runs=6)
            assert f.sql("SELECT text FROM chat_messages WHERE reply_to=?", formal) == [(case.FORMAL_ANSWER,)]
            assert len(f.sql("SELECT id FROM attentions WHERE issue_id=?", issue)) == 4
            f.send(case.ACCEPT)
            closed = state(issue, "completed", runs=7, issue_state="closed")
            assert closed["issue_state"] == "closed" and closed["task_id"] == task
            assert closed["placement"]["agent"] == initial["placement"]["agent"]
            assert f.sql("SELECT id FROM tasks WHERE issue_id=?", issue) == [(task,)]
            assert f.sql("SELECT id FROM issues WHERE parent_issue_id=?", issue) == []
            parent_source = f.send(case.PARENT)
            parent = f.read(case.PARENT + ".json")["issue_id"]
            [(child,)] = wait_for(lambda: f.sql("SELECT id FROM issues WHERE parent_issue_id=?", parent), bool)
            assert state(child, "completed", issue_state="closed")["issue_state"] == "closed"
            expire_child_window(root, "artifact_available")
            assert state(parent, "completed", issue_state="closed")["issue_state"] == "closed"
            wait_for(lambda: f.cli("chat", "read", "main")["messages"],
                     lambda rows: any(m.get("reply_to") == parent_source and m.get("artifacts") for m in rows))
            assert f.sql("SELECT id FROM attentions WHERE issue_id IN (?,?)", parent, child) == []
            wait_for(lambda: f.sql("SELECT provider_id FROM issue_group_outbox WHERE source=? AND kind='report_parts'",
                                   first["report"]), lambda r: r and r[0][0], timeout=90)
            assert f.sql("SELECT count(*) FROM messages WHERE instr(text,?)>0 AND chat='oc_group2'",
                         "旋转后尺寸晚了一帧", database="provider") == [(1,)]
            assert f.sql("SELECT count(*),count(DISTINCT key) FROM attempts WHERE instr(text,?)>0",
                         "旋转后尺寸晚了一帧", database="provider") == [(2, 1)]
            f.send(case.GROUP)
            group_issue = f.read(case.GROUP + ".json")["issue_id"]
            f.cli("issue", "feishu-group", group_issue, "create", "create-second")
            chat = wait_for(lambda: f.cli("issue", "feishu-group", group_issue),
                            lambda row: row["state"]=="active")["chat_id"]
            f.gate("group-bound")
            group_review = f.read("group-review.json")["id"]
            # The local tool receipt precedes sync of the native turn. Wait
            # until the Server can target the running turn for the first steer.
            attention(group_review, "awaiting_user")
            for n, question in enumerate((case.DURATION, case.QUERY), 1):
                source = f.cli("issue", "message", group_issue, question)["message_id"]
                state(group_issue, "waiting", runs=n)
                assert f.sql("SELECT text FROM issue_messages WHERE reply_to=? AND kind='agent'", source) == [(case.SHORT_ANSWER,)]
            assert f.sql("SELECT count(*) FROM issue_messages WHERE issue_id=? AND text=?",
                         group_issue, case.SHORT_BODY) == [(1,)]
            [(card_id,)] = wait_for(lambda: f.sql(
                "SELECT provider_id FROM issue_group_outbox WHERE kind='attention' AND source=? AND provider_id IS NOT NULL",
                group_review), bool, timeout=90)
            incoming = "om_formal_followup"
            with sqlite3.connect(root / "provider.sqlite") as db:
                db.execute("INSERT INTO messages VALUES(?,?,'user','ou_owner','Owner',?,?,?)",
                           (incoming, int(time.time() * 1000), case.GROUP_QUERY, card_id, chat))
            delivered = wait_for(lambda: f.sql("SELECT parent,chat FROM messages WHERE author_type='app' AND instr(text,?)>0",
                                              case.GROUP_ANSWER, database="provider"), bool, timeout=90)
            assert delivered == [(None, chat)]
            assert f.sql("SELECT f.provider_id FROM issue_messages m JOIN issue_group_inbox f ON f.local_id=m.reply_to "
                         "WHERE m.text=?", case.GROUP_ANSWER) == [(incoming,)]
            assert len(f.sql("SELECT id FROM attentions WHERE issue_id=?", group_issue)) == 1


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for executable in ("server", "cli", "runner"):
        parser.add_argument(executable, type=lambda p: Path(p).resolve())
    parser.add_argument("--screenshot", type=lambda path: Path(path).resolve())
    parser.add_argument("--custom-category", action="store_true")
    parser.add_argument("--user-close", action="store_true")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="tend-investigation-review-") as directory:
        exercise(args, Path(directory))
    print("PASS manual closure and genuine follow-up" if args.user_close else
          "PASS report review publication, released slot, retry, recovery, feedback, revision and parent acceptance")
