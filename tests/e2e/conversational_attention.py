"""Compare unquoted Web Issue and bound-group feedback in isolated Owner recovery turns."""
import argparse
import json
from pathlib import Path
import sqlite3
import tempfile
import time

from chat import server, wait_for
from child_windows import expire_child_window
from issue_feishu_groups import fixture_process_lifetime, setup_provider
from issue_title import Fixture, TESTS
import conversational_attention_app_server as sample

APP = TESTS / "fixtures/conversational_attention_app_server.py"
CASES = [
    ("issue_user", "重试", "Android"), ("issue_user", "先重试 macOS", "macOS"),
    ("feishu_owner", "重试", "Android"), ("feishu_owner", "先重试 macOS", "macOS"),
    ("feishu_participant", "重试", None),
]


def exercise(args, root, origin, words, expected):
    live = bool(getattr(args, "codex_home", None))
    f = Fixture(args, root, APP)
    provider_dir = root / "group"
    provider_dir.mkdir()
    _, provider, config = setup_provider(provider_dir, f.address)
    if live:
        f.env["CODEX_HOME"] = str(args.codex_home)
        worker = f.settings["agents"][1]
        worker.update(model=args.owner_model, reasoning_effort="low")
    (root / "runner.json").write_text(json.dumps(f.settings))
    with fixture_process_lifetime() as pass_fds, server(
            args.server, root, f.env, listen=f.address, router_fixture=APP,
            feishu_config=config, web_origin="https://tend.example",
            github_cli="/bin/false", codebase_cli="/bin/false", pass_fds=pass_fds), f.run():
        f.owners_ready()
        f.send(sample.WORK)
        issue = f.read("dispatch.json")["issue_id"]
        seed = f.read("seed.json")
        attention = seed["attention"]
        read = lambda: f.cli("attention", "read", "main", attention)
        wait_for(lambda: f.sql("SELECT question_seq FROM attentions WHERE id=?", attention),
                 lambda rows: bool(rows and rows[0][0]))
        original = wait_for(read, lambda a: a["state"] == "awaiting_user")
        stopped = lambda: f.sql("SELECT id, thread_id FROM local_runs WHERE state='stopped' ORDER BY rowid",
                                database="runner")
        wait_for(stopped, bool)
        if live:
            (root / "live-followup").touch()
        if origin == "issue_user":
            message = f.request(f"/api/v1/issues/{issue}/messages",
                                {"operation_id": "web-feedback", "text": words})["message_id"]
        else:
            f.cli("issue", "feishu-group", issue, "bind", "oc_group", "bind")
            author = "ou_owner" if origin == "feishu_owner" else "ou_ada"
            with sqlite3.connect(provider) as db:
                db.execute("INSERT INTO messages VALUES('om_feedback',?,'user',?,?,?,NULL,'oc_group')",
                           (int(time.time() * 1000), author, "Owner" if author == "ou_owner" else "Ada", words))
            rows = wait_for(lambda: f.cli("issue", "messages", issue)["messages"],
                            lambda rows: any(m["text"] == words for m in rows), timeout=50)
            message = next(m["id"] for m in rows if m["text"] == words)
            expire_child_window(root, "issue_message")

        [_, (run, thread)] = wait_for(stopped, lambda rows: len(rows) >= 2, timeout=240)
        [(outcome, waiting)] = wait_for(lambda: f.sql(
            "SELECT observation->>'$.phase.outcome', observation->>'$.phase.waiting_for_attention' "
            "FROM task_runs WHERE id=?", run), lambda rows: bool(rows and rows[0][0]))
        assert outcome == "completed"
        assert (waiting == 1) == (expected != "Android")
        if live:
            # Inspect the native user input actually received on the replacement thread.
            [rollout] = args.codex_home.glob(f"sessions/**/*-{thread}.jsonl")
            events = [json.loads(line) for line in rollout.read_text().splitlines()]
            [body] = [part["text"] for e in events if e["type"] == "response_item"
                      and e["payload"].get("role") == "user" for part in e["payload"]["content"]
                      if part.get("text", "").startswith("Read these durable coordination records")]
            records = json.loads(body.rsplit("\n", 1)[1])
            [item] = records["current_inputs"]
            pending = records["recovery"].get("pending_owned_attentions", [])
            prompt = {"message": item["message"], "pending": pending}
        else:
            prompt = f.read("prompt.json")
        m = prompt["message"]
        assert m["text"] == words and m["id"] == message and not m.get("reply_to"), m
        assert m["owner_source"]["origin"] == origin
        assert m["owner_source"]["message_id"] == (message if origin == "issue_user" else "om_feedback")
        if expected is None:
            assert prompt["pending"] == [
                {"attention_id": attention, "kind": "ordinary", "question": sample.QUESTION}]
            assert not m.get("cleared_attentions"), m
        else:
            assert not prompt["pending"], prompt
            assert m["cleared_attentions"] == [{"attention_id": attention, "question": sample.QUESTION}]
            [summary] = f.sql("SELECT payload->>'$.summary' FROM issue_inputs WHERE payload->>'$.message.id'=?",
                              message)[0]
            assert "call tend_request_attention again" in summary
            assert f.sql("SELECT attention_id FROM local_attention_withdrawals", database="runner") == [(attention,)]
        ops = f.sql("SELECT id, operation->'$.action.request' FROM local_work_operations "
                    "WHERE run_id=? AND operation->>'$.action.kind'='withdraw_attention'", run, database="runner")
        assert ops == [], ops
        state = "withdrawn" if expected else "awaiting_user"
        fact = wait_for(read, lambda a: a["state"] == state)
        assert fact["question_message_id"] == original["question_message_id"] and fact["answer"] is None
        if state == "withdrawn":
            assert fact["withdrawal"]["operation_id"] == message
            assert fact["withdrawal"]["feedback_message_id"] == message

        def pending_ids():
            decisions = f.request(f"/api/v1/issues/{issue}/overview")["decisions"]
            return [d["reply"]["attention_id"] for d in decisions if d.get("reply") and not d["reply"].get("answer")]

        if expected == "macOS":
            [new] = wait_for(pending_ids, bool)
            assert new != attention
            new_question = f.cli("attention", "read", "main", new)
            assert new_question["state"] == "awaiting_user"
            if not live:
                assert new_question["request"]["question"] == sample.UPDATED_QUESTION
        else:
            assert pending_ids() == ([attention] if expected is None else [])
        actual = sorted(p.stem for p in Path(seed["cwd"]).rglob("*.retried"))
        if expected:
            assert actual == [expected], (actual, expected)
        else:
            # macOS was already assigned independently of the participant's suggestion.
            assert "Android" not in actual, actual
        assert all(m["text"] != words for m in f.cli("chat", "read", "main")["messages"])
        print(json.dumps(dict(origin=origin, words=words, attention=attention, feedback_message_id=message,
                              run=run, thread=thread, state=state, retried=actual),
                         ensure_ascii=False), flush=True)


def run_cases(args):
    for case in CASES:
        with tempfile.TemporaryDirectory(prefix="tend-feedback-") as folder:
            exercise(args, Path(folder), *case)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for component in ("server", "cli", "runner"):
        parser.add_argument(component, type=lambda v: Path(v).resolve())
    run_cases(parser.parse_args())
