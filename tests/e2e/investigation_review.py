"""Replay a sanitized two-symptom investigation with a single isolated Runner slot."""

import argparse
import json
from pathlib import Path
import tempfile
from threading import Event

from chat import lose_first_response, wait_for
from child_windows import expire_child_window
from issue_title import Fixture, TESTS
import investigation_review_app_server as case


def exercise(args, root):
    f = Fixture(args, root, TESTS / "fixtures/investigation_review_app_server.py")
    f.settings["agents"][1]["category"] = "investigation"
    (root / "runner.json").write_text(json.dumps(f.settings))
    lost = Event()

    def drop_review_response(request, reply):
        if lost.is_set() or not reply.get("confirmed_operations"):
            return False
        if any(row.get("data", {}).get("action", {}).get("kind") == "ask_stage_attention"
               for row in request.get("records", [])):
            lost.set()
            return True
        return False

    def state(issue, status, *, runs=None):
        def read():
            row = f.cli("issue", "read", issue)
            stopped = f.sql("SELECT r.id FROM local_runs r JOIN received_assignments a "
                            "ON r.assignment_id=a.id WHERE a.task_id=? AND r.state='stopped' ORDER BY r.rowid",
                            row["task_id"], database="runner")
            return row, stopped
        row, _ = wait_for(read, lambda pair: pair[0]["status"] == status and
                          (runs is None or (len(pair[1]) == runs and pair[1][-1][0] == pair[0]["run"]["run_id"])))
        return row

    def attention(id, expected):
        wait_for(lambda: f.sql("SELECT id FROM attentions WHERE id=?", id), bool)
        return wait_for(lambda: f.cli("attention", "read", "main", id), lambda a: a["state"] == expected)

    def delivery(source, version, label):
        question = attention(version["review"], "awaiting_user")
        messages = [m for m in f.cli("chat", "read", "main")["messages"] if m.get("reply_to") == source]
        [report] = [m for m in messages if any(a["name"] == label + ".md" for a in m.get("artifacts", []))]
        assert report["artifacts"][0]["available"]
        assert messages.index(report) < next(i for i, m in enumerate(messages) if m["id"] == question["question_message_id"])
        assert f.sql("SELECT report_id FROM attention_report_dependencies WHERE attention_id=?",
                     version["review"]) == [(version["report"],)]
        return question

    with f.start_server(), lose_first_response(f.address, drop_when=lambda _: False,
                                               hold_response=drop_review_response) as (proxy, posted):
        with f.run(proxy):
            f.owners_ready()
            source = f.send(case.REQUEST)
            issue = f.read(case.REQUEST + ".json")["issue_id"]
            first = f.read("v1.json")
            q = delivery(source, first, "v1")
            other = attention(first["other"], "awaiting_user")
            initial = state(issue, "waiting", runs=1)
            assert initial["issue_state"] == "open" and initial["objective"] == case.GOAL
            assert initial["run"]["phase"]["waiting_for_attention"]
            assert lost.is_set()
            wait_for(lambda: sum(first["review"] in reply.get("confirmed_operations", [])
                                 for _, _, reply in posted), lambda n: n >= 2)
            task = initial["task_id"]
            card = next(c for c in f.request("/api/v1/issue-board")["issues"] if c["id"] == issue)
            assert card["stage"] == "waiting" and card["running"] == 0, card
            assert card["attention"]["chat_id"] == "main"
            assert card["attention"]["question_message_id"] in (q["question_message_id"], other["question_message_id"])
            # The only slot can now run a separate investigation with explicit close-on-delivery.
            immediate_source = f.send(case.CLOSE)
            immediate = f.read(case.CLOSE + ".json")["issue_id"]
            assert state(immediate, "completed")["issue_state"] == "closed"
            assert f.sql("SELECT id FROM attentions WHERE issue_id=?", immediate) == []
            wait_for(lambda: f.cli("chat", "read", "main")["messages"],
                     lambda rows: any(m.get("reply_to") == immediate_source and m.get("artifacts") for m in rows))

        with f.run():
            # A replacement native session recovers the review and its report from the Runner ledger.
            clarification = f.cli("issue", "message", issue, case.QUERY)["message_id"]
            state(issue, "waiting", runs=2)
            answers = f.cli("issue", "messages", issue)["messages"]
            assert any(m.get("reply_to") == clarification and m["text"] == case.V1 for m in answers), answers
            attention(first["review"], "awaiting_user")
            f.send(case.MORE)
            revised = f.read("v2.json")
            delivery(source, revised, "v2")
            state(issue, "waiting", runs=3)
            old = attention(first["review"], "withdrawn")
            assert old["answer"] is None
            attention(first["other"], "awaiting_user")
            assert len(f.sql("SELECT id FROM attentions WHERE issue_id=?", issue)) == 3
            assert revised["report"] != first["report"] and revised["review"] != first["review"]
            f.cli("issue", "answer", issue, first["other"], "保留独立记录。")
            state(issue, "waiting", runs=4)
            f.send(case.ACCEPT)
            closed = state(issue, "completed", runs=5)
            assert closed["issue_state"] == "closed" and closed["task_id"] == task
            assert closed["placement"]["agent"] == initial["placement"]["agent"]
            assert f.sql("SELECT id FROM tasks WHERE issue_id=?", issue) == [(task,)]
            assert f.sql("SELECT id FROM issues WHERE parent_issue_id=?", issue) == []
            parent_source = f.send(case.PARENT)
            parent = f.read(case.PARENT + ".json")["issue_id"]
            [(child,)] = wait_for(lambda: f.sql("SELECT id FROM issues WHERE parent_issue_id=?", parent), bool)
            assert state(child, "completed")["issue_state"] == "closed"
            expire_child_window(root, "artifact_available")
            assert state(parent, "completed")["issue_state"] == "closed"
            wait_for(lambda: f.cli("chat", "read", "main")["messages"],
                     lambda rows: any(m.get("reply_to") == parent_source and m.get("artifacts") for m in rows))
            assert f.sql("SELECT id FROM attentions WHERE issue_id IN (?,?)", parent, child) == []


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for executable in ("server", "cli", "runner"):
        parser.add_argument(executable, type=lambda p: Path(p).resolve())
    with tempfile.TemporaryDirectory(prefix="tend-investigation-review-") as directory:
        exercise(parser.parse_args(namespace=argparse.Namespace(web=False)), Path(directory))
    print("PASS report review publication, released slot, retry, recovery, feedback, revision and parent acceptance")
