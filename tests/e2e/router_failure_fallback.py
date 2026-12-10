"""Check main Chat failure fallback using real Server/Runner and a fake Feishu provider."""

import argparse
import json
from pathlib import Path
import tempfile
import time

from chat import server, wait_for
from fixture_sql import sql
from issue_feishu_groups import fixture_process_lifetime, setup_provider
from issue_title import Fixture, TESTS
from failed_run_reassignment_app_server import (
    FALLBACK_CASES, FAILURE, MAIN_ANSWER, ROUTER_FAILURE, STAGE_REPORT, TOOL_QUESTION,
)

LIVE_QUESTION = "待你决定"
HISTORY_QUESTION = "历史记录 · 待决定问题"


def exercise(args, root, pass_fds):
    app = TESTS / "fixtures/failed_run_reassignment_app_server.py"
    f = Fixture(args, root, app)
    f.env, provider, groups = setup_provider(root, f.address)
    settings = json.loads(groups.read_text())
    settings.update(app_id="cli_group", intake={"mode": "webhook", "bot_open_id": "ou_tend",
                                                "verification_token": "fixture-token"})
    groups.write_text(json.dumps(settings))
    (root / "realtime-group-mode").touch()
    sql(provider, "CREATE TABLE reactions(target PRIMARY KEY,id UNIQUE)")
    sql(provider, "CREATE TABLE reaction_calls(method,target,path,params)")

    def card(issue):
        return next(row for row in f.cli("issue", "list")["issues"] if row["id"] == issue)

    def active_group(issue):
        return wait_for(lambda: f.cli("issue", "feishu-group", issue),
                        lambda row: row["state"] == "active", timeout=20)["chat_id"]

    def group_delivery(issue, attention):
        return f.sql("""SELECT b.state,b.chat_id,o.provider_id FROM issue_group_outbox o
                        JOIN issue_group_bindings b ON b.id=o.binding
                        WHERE b.issue_id=? AND o.kind='attention' AND o.source=? AND NOT o.skipped""",
                     issue, attention)

    def answer_in_group(chat, parent, text):
        mid = "om_stage_answer"
        when = int(time.time() * 1000)
        sql(provider, "INSERT INTO messages VALUES (?,?,'user','ou_owner','Owner',?,?,?)",
            mid, when, text, parent, chat)
        assert f.request("/api/v1/feishu/group-events", {
            "schema": "2.0", "header": {"event_type": "im.message.receive_v1", "token": "fixture-token",
                                        "app_id": "cli_group", "event_id": f"event-{mid}"},
            "event": {"sender": {"sender_id": {"open_id": "ou_owner"}, "sender_type": "user"},
                      "message": {"message_id": mid, "chat_id": chat, "chat_type": "group",
                                  "create_time": str(when), "message_type": "text", "parent_id": parent,
                                  "root_id": parent, "content": json.dumps({"text": text})}},
        }) == {}

    with server(args.server, root, f.env, listen=f.address, router_fixture=app,
                feishu_groups_config=groups, web_origin="https://tend.example",
                github_cli="/bin/false", codebase_cli="/bin/false", pass_fds=pass_fds), f.run():
        f.owners_ready()
        for title in FALLBACK_CASES:
            historical = title == "fallback stage"
            live = title == "fallback ordinary"
            if historical:
                f.gate("delay-group-create-receipt")
            source = f.send(title)
            issue = f.read(f"{title}.json")["issue_id"]
            if historical:
                wait_for((root / "group-create-receipt-waiting").exists, bool)
            else:
                group = active_group(issue)
                if live:
                    f.gate("fallback-live-group-ready")
            [(att, seq, outcome, error)] = wait_for(lambda: f.sql("""
                SELECT a.id,i.seq,i.outcome,i.error FROM router_inputs i JOIN attentions a ON a.id=i.attention_id
                WHERE a.issue_id=? AND i.outcome IS NOT NULL""", issue), bool, timeout=30)
            if historical:
                # Hold the receipt until the exact fallback question is queued.
                assert group_delivery(issue, att) == [("pending", None, None)]
                f.gate("release-group-create-receipt")
                group = active_group(issue)
                (root / "delay-group-create-receipt").unlink()
            fact = f.cli("attention", "read", "main", att)
            first = f.cli("issue", "read", issue)
            if title == "fallback quiet":
                assert outcome == "completed" and fact["state"] == "pending"
                assert fact["question_message_id"] is None and "attention" not in card(issue)
                assert not group_delivery(issue, att)
                assert not any(set(body.splitlines()) & {LIVE_QUESTION, HISTORY_QUESTION}
                               for body, in sql(provider, "SELECT text FROM messages WHERE chat=? AND author_type='app'",
                                                group))
                continue

            assert outcome == "failed" and error == ROUTER_FAILURE
            assert fact["state"] == "awaiting_user" and fact["source_message_id"] == source
            [question] = [m for m in f.cli("chat", "read", "main")["messages"]
                          if m["id"] == fact["question_message_id"]]
            assert question["reply_to"] == source
            expected = fact["request"]["question"]
            if title == "fallback published":
                assert question["id"] == f.read("fallback-first-publication.json")["question_message_id"]
                assert f.sql("SELECT number FROM router_attempts WHERE seq=? ORDER BY number", seq) == [(1,), (2,)]
                expected = TOOL_QUESTION
            assert question["text"] == expected
            [(state, delivered_group, group_question)] = wait_for(
                lambda: group_delivery(issue, att), lambda rows: any(row[2] for row in rows), timeout=20)
            assert (state, delivered_group) == ("active", group)
            [(body,)] = sql(provider, "SELECT text FROM messages WHERE chat=? AND id=? AND author_type='app'",
                            group, group_question)
            # The provider fixture flattens a rich post's title onto its first line.
            heading, _, rest = body.removeprefix("Issue\n").partition("\n")
            assert heading in (LIVE_QUESTION, HISTORY_QUESTION) and rest.startswith(expected + "\n"), body
            if historical:
                assert heading == HISTORY_QUESTION, body
            if live:
                assert heading == LIVE_QUESTION, body
            [decision] = f.request(f"/api/v1/issues/{issue}/overview")["decisions"]
            assert decision["reply"]["attention_id"] == att and card(issue)["attention"]

            if title == "fallback auto":
                assert att == "run-failed-" + first["run"]["run_id"] and FAILURE in expected
                answer = MAIN_ANSWER
                (root / "router-answer-target.json").write_text(json.dumps(att))
                f.cli("chat", "send", "main", answer, "--reply-to", question["id"])
            elif title == "fallback stage":
                [(report_text,)] = f.sql("""
                    SELECT report.text FROM attention_report_dependencies d
                    JOIN issue_report_publications p ON p.report_id=d.report_id
                    JOIN chat_messages report ON report.id=p.message_id
                    JOIN chat_messages question ON question.id=?
                    WHERE d.attention_id=? AND report.seq<question.seq""", question["id"], att)
                assert STAGE_REPORT in report_text
                answer = "Continue after reading the exact stage report"
                answer_in_group(group, group_question, answer)
            else:
                assert f.sql("SELECT id FROM chat_messages WHERE reply_to=? AND text IN (?,?)",
                             source, expected, fact["request"]["question"]) == [(question["id"],)]
                continue

            resumed = wait_for(lambda: f.cli("issue", "read", issue), lambda row: row["status"] == "completed"
                               and row["run"]["run_id"] != first["run"]["run_id"], timeout=20)
            [record] = f.read(f"run-{resumed['run']['run_id']}.json")["inputs"]
            assert record["kind"] == "attention_answered" and record["attention_id"] == att
            assert record["answer"] == answer and not card(issue).get("attention")

    print("PASS Router failure fallback to main Chat, Feishu and board; exact report and decision resume; "
          "first-attempt publication deduplication and quiet completed turn")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for argument in ("server", "cli", "runner"):
        parser.add_argument(argument, type=lambda path: Path(path).resolve())
    with tempfile.TemporaryDirectory(prefix="tend-router-fallback-") as temp, fixture_process_lifetime() as pass_fds:
        exercise(parser.parse_args(), Path(temp), pass_fds)
