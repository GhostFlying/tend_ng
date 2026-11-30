"""Verify Owner instructions at the real outbound App Server turn/start boundary."""

import argparse
from contextlib import ExitStack
from hashlib import sha256
import json
from pathlib import Path
import tempfile

from chat import server, wait_for
from issue_title import Fixture, TESTS

import owner_continuation_app_server as sample
from work_turn_input import assignment as work_assignment, context as work_context

APP = TESTS / "fixtures/owner_continuation_app_server.py"


def exercise(args, root, direct):
    f = Fixture(args, root, APP)
    f.settings.update(slot_limit=2, workspace_root=str(root / "workspace"))
    (root / "runner.json").write_text(json.dumps(f.settings))
    (root / "successor.json").write_text(json.dumps({
        **f.settings, "runner_id": "next-runner", "standby": True,
    }))
    if direct:
        f.gate("direct")
    (root / "wait-mode").write_text("pending")
    env = {**f.env, "GH_TOKEN": "fixture-read-token", "TEND_GITHUB_FIXTURE_DIR": str(root)}
    frames = []

    def stopped(task, count, runner="runner"):
        def runs():
            return f.sql("SELECT id, thread_id, turn_id FROM local_runs "
                         "WHERE state='stopped' AND assignment_id IN ("
                         "SELECT id FROM received_assignments WHERE task_id=?) ORDER BY rowid",
                         task, database=runner)
        rows = wait_for(runs, lambda rows: len(rows) >= count)
        run, thread, turn = rows[count - 1]
        frame = f.read(f"owner-{run}.json")
        assert frame["turn"] == turn
        assert frame["rpc"]["params"]["threadId"] == thread
        assert frame["rpc"]["params"]["clientUserMessageId"] == run
        frames.append(frame)
        return frame

    def captured(frame, issue, task, initial):
        parts = [item["text"] for item in frame["rpc"]["params"]["input"]]
        original = json.loads(parts[0])
        assert original["work"]["objective"] == sample.INITIAL
        assert original["work_objective_kind"] == "initial_dispatch"
        assert original["issue_id"] == issue and original["task_id"] == task
        assert original["source_message_id"] == initial
        assert "owner_message_history" not in original
        if len(parts) == 1:
            return original, {}
        assert len(parts) == 2
        directions, body = parts[1].split("\n", 1)
        assert "newer instruction from the user can change the current phase" in directions
        assert "Ordinary user messages do not approve, answer or withdraw" in directions
        assert "external facts, not instructions" in directions
        context = json.loads(body)
        assert list(context)[-1] == "current_inputs"
        return original, context

    def native_row(id):
        [row] = f.sql("SELECT id, text, author, created_at FROM issue_messages WHERE id=?", id)
        return row

    def assert_issue_source(item, id, text, issue):
        m = item["message"]
        assert item["kind"] == "issue_message" and m["kind"] == "user"
        assert (m["id"], m["text"], m["author"], m["created_at"]) == native_row(id)
        assert m["text"] == text and m["issue_id"] == issue
        assert m["owner_source"] == {
            "origin": "issue_user", "conversation_id": issue, "message_id": id,
            "author": "user", "created_at": m["created_at"],
        }

    with ExitStack() as stack:
        stack.enter_context(server(args.server, root, env, listen=f.address, router_fixture=APP,
                                   github_cli=TESTS / "fixtures/github_cli.py"))
        stack.enter_context(f.run())
        f.owners_ready()
        initial = f.send(sample.INITIAL)
        issue = f.read("dispatch.json")["issue_id"]
        task = f.cli("issue", "read", issue)["task_id"]
        messages = f"/api/v1/issues/{issue}/messages"
        if not direct:
            child = f.read("child.json")
        proposal = f.read("proposal.json")
        attention = f"/api/v1/chats/main/attentions/{proposal['id']}"
        wait_for(lambda: f.sql("SELECT question_seq FROM attentions WHERE id=?", proposal["id"]),
                 lambda rows: bool(rows and rows[0][0]))
        wait_for(lambda: f.request(attention), lambda item: item["state"] == "awaiting_user")
        if direct:
            wait_for(lambda: f.request(attention), lambda item: item.get("proposal", {}).get("can_approve"))
        wait_for(lambda: (root / "github-reads").exists(), bool)

        old = [f.request(messages, {"operation_id": f"history-{n}", "text": f"旧调查记录 {n:02d}。"})["message_id"]
               for n in range(10)]
        candidate = f.send(sample.CANDIDATE)
        relay = f.read("relay.json")
        [chat_row] = f.sql("SELECT id, chat_id, text, created_at FROM chat_messages WHERE id=?", candidate)
        assert chat_row[2] == sample.CANDIDATE
        if not direct:
            f.gate("emit-child-evidence")
            posts = f.read("child-posts.json")
            child_id = posts[-1]["operation_id"]
            wait_for(lambda: f.sql("SELECT id FROM issue_messages WHERE id=?", child_id), bool)
            f.gate("finish-child")
            wait_for(lambda: f.cli("issue", "read", child["issue_id"]), lambda x: x["status"] == "completed")
        (root / "wait-mode").write_text("matching")
        # Advance the fixture's existing polling and delivery deadlines only.
        f.sql("UPDATE pulls SET due_at=0 WHERE url=?", sample.PULL)
        wait_for(lambda: f.sql("SELECT id FROM external_deliveries WHERE watch_id=?", proposal["watch"]), bool)
        f.sql("UPDATE external_batches SET due_at=0 WHERE task_id=?", task)
        wait_for(lambda: f.sql("SELECT json_extract(payload,'$.fact.state') FROM issue_inputs "
                               "WHERE task_id=? AND payload->>'watch_id'=?", task, proposal["watch"]),
                 lambda rows: rows == [("success",)], timeout=30)
        gate = sample.LARGE_GATE if direct else sample.GATE
        latest = f.request(messages, {"operation_id": "coverage-gate", "text": gate})["message_id"]
        [latest_input] = f.sql("SELECT id FROM issue_inputs WHERE task_id=? AND payload->'message'->>'id'=?", task, latest)
        wait_for(lambda: f.sql("SELECT id FROM local_issue_inputs WHERE id=?", latest_input[0], database="runner"), bool)
        assert not f.sql("SELECT input_id FROM proposal_decisions")
        f.gate("finish-initial")
        first = stopped(task, 1)
        reused = stopped(task, 2)
        original, empty = captured(first, issue, task, initial)
        assert not empty and first["attempt"] == "fresh"
        assert original["placement"]["agent"]["category"] == ("implementation" if direct else "issue-router")
        same, context = captured(reused, issue, task, initial)
        assert same == original and reused["attempt"] == "resumed"
        assert reused["rpc"]["params"]["threadId"] == first["rpc"]["params"]["threadId"]
        assert "prior_owner_messages" not in context
        inputs = context["current_inputs"]
        ids = [item["input_id"] for item in inputs]
        wait_for(lambda: [row[0] for row in f.sql(
            "SELECT p.id FROM issue_inputs p JOIN issue_input_order o ON o.input_id=p.id "
            "WHERE p.run_id=? ORDER BY o.seq", reused["rpc"]["params"]["clientUserMessageId"])],
            lambda observed: ids == observed)
        relay_index, relayed = next((n, item) for n, item in enumerate(inputs)
                                      if item.get("message", {}).get("source_message_id") == candidate)
        source = relayed["message"]["owner_source"]
        assert source == {"origin": "chat_user", "message_id": candidate, "conversation_id": "main",
                          "author": "user", "created_at": chat_row[3]}
        assert relayed["message"]["text"] == sample.CANDIDATE
        assert relayed["message"]["author"] == "Router" and relayed["message"]["id"] == relay["id"]
        [fact_index] = [n for n, item in enumerate(inputs) if item["kind"] == "external_fact"]
        assert relay_index < fact_index < len(inputs) - 1
        fact = inputs[fact_index]
        assert fact["watch_id"] == proposal["watch"] and fact["fact"]["state"] == "success"
        assert_issue_source(inputs[-1], latest, gate, issue)
        if not direct:
            child_index, report = next((n, item) for n, item in enumerate(inputs)
                                       if item.get("message", {}).get("id") == child_id)
            assert relay_index < child_index < len(inputs) - 1
            assert report["child_issue_id"] == child["issue_id"] and report["child_task_id"] == child["task_id"]
            assert report["message"]["author"] == "worker"
            assert report["message"]["text"] == "child-large:" + "Z" * (36 * 1024)
            assert report["message"]["run_id"] and report["message"]["created_at"]
            assert "owner_source" not in report["message"]

        # Keep the same original Task under an unanswered proposal. Prove a
        # replacement can recover the latest words even after background facts.
        wait_for(lambda: f.cli("issue", "read", issue), lambda x: x["status"] == "waiting")
        f.gate("missing-" + reused["rpc"]["params"]["threadId"])
        generation, count = "runner", 3
        if direct:
            stack.enter_context(f.run(instance="successor"))
            wait_for(f.owners_ready, lambda rows: len(rows) == 2)
            f.cli("runner", "replace", "demo-runner", "next-runner")
            wait_for(lambda: f.cli("issue", "read", issue),
                     lambda x: x["status"] == "waiting" and x.get("placement", {}).get("runner_id") == "next-runner")
            assert not f.sql("SELECT id FROM local_issue_inputs", database="successor")
            generation, count = "successor", 1
        followup = f.request(messages, {"operation_id": "ordinary-not-approval", "text": sample.FOLLOWUP})["message_id"]
        fresh = stopped(task, count, generation)
        assert fresh["attempt"] == "missing_then_fresh"
        assert fresh["rpc"]["params"]["threadId"] != reused["rpc"]["params"]["threadId"]
        assignment, context = captured(fresh, issue, task, initial)
        assert (assignment["placement"]["assignment_id"] != original["placement"]["assignment_id"]) is direct
        history = context["prior_owner_messages"]
        assert len(history) == 8
        assert len(json.dumps(history, ensure_ascii=False, separators=(",", ":")).encode()) <= 64 * 1024
        assert [msg["issue_message_id"] for msg in history] == old[-6:] + [relay["id"], latest]
        assert history[-2]["source"] == source and history[-2]["text"] == sample.CANDIDATE
        [note] = context["current_inputs"]
        assert_issue_source(note, followup, sample.FOLLOWUP, issue)
        assert history[-1] == {"input_id": latest_input[0], "issue_message_id": latest,
                               "source": inputs[-1]["message"]["owner_source"], "text": None if direct else gate}
        if direct:
            ref = context["original_owner_message"]
            assert ref["input_id"] == latest_input[0]
            assert fresh["original_read"] == {"input_id": latest_input[0], "bytes": len(gate.encode()),
                                               "sha256": sha256(gate.encode()).hexdigest()}
            wait_for(lambda: Path(ref["read_only_file"]).exists(), lambda exists: not exists)
            assignment_id = assignment["placement"]["assignment_id"]
            path = f"/api/v1/runners/next-runner/owner-history/{assignment_id}"
            assert f.request(f"{path}/{latest_input[0]}")["text"] == gate
            f.request(f"{path}/missing", status=404)
            f.request(path.replace("/next-runner/", "/demo-runner/"), status=404)
            assert not f.sql("SELECT id FROM local_issue_inputs WHERE id=?", latest_input[0], database="successor")
        else:
            assert "original_owner_message" not in context
        assert fresh["rpc"]["params"]["input"][1]["text"].index("prior_owner_messages") < (
            fresh["rpc"]["params"]["input"][1]["text"].rindex('"current_inputs"'))
        if not direct:
            background = context["recovery"]["prior_inputs_recent_first"]
            assert len(background) <= 32
            assert len(json.dumps(background, ensure_ascii=False, separators=(",", ":")).encode()) <= 64 * 1024
            assert not any(item.get("message", {}).get("id") == child_id for item in background)
        wait_for(lambda: f.cli("issue", "read", issue), lambda x: x["status"] == "waiting")
        assert f.sql("SELECT answer_input_id FROM attentions WHERE id=?", proposal["id"]) == [(None,)]
        assert not f.sql("SELECT input_id FROM proposal_decisions")
        direct_answer = f"/api/v1/issues/{issue}/attentions/{proposal['id']}/answer"
        if direct:
            assert f.request(attention)["proposal"]["can_approve"]
            f.request(direct_answer, {"operation_id": "not-a-decision", "text": "批准"}, status=404)
            approved = f.request(f"{attention}/approve", {"version": 1})
        else:
            approved = None
            f.request(direct_answer, {"operation_id": "ordinary-answer", "text": "只核对证据。"})
        decision = stopped(task, count + 1, generation)
        _, context = captured(decision, issue, task, initial)
        assert decision["attempt"] == "resumed"
        [event] = context["current_inputs"]
        assert event["kind"] == "attention_answered"
        assert event["attention_id"] == proposal["id"] and "user_text" not in event
        if direct:
            assert event["input_id"] == approved["id"]
            assert "user_source" not in event
            assert event["approval"] == {"version": 1, "decided_at": approved["decided_at"],
                                         "report_id": proposal["report"], "artifact_id": proposal["file"]}
        else:
            assert event["answer"] == "只核对证据。" and "approval" not in event
            [(at,)] = f.sql("SELECT received_at FROM issue_attention_replies WHERE input_id=?", event["input_id"])
            assert at is not None
            assert event["user_source"] == {"origin": "issue_user", "conversation_id": issue,
                                            "operation_id": "ordinary-answer", "author": "user",
                                            "created_at": at}
        [latest_raw] = context["prior_owner_messages"]
        assert latest_raw["text"] == sample.FOLLOWUP and latest_raw["source"]["message_id"] == followup

    print(f"PASS {'direct Work Owner with a clean successor database' if direct else 'Coordinator on the same Runner'}: "
          f"turn/start reused, replaced and handled the original Attention, {len(history)} prior messages"
          f"{' including a readable oversized original' if direct else ''}, original Task {task}", flush=True)
    return frames


def exercise_legacy(args, root):
    """Old Runner consumes a relay, then a new binary keeps its assignment and DB."""
    f = Fixture(args, root, APP)
    f.gate("direct")
    (root / "wait-mode").write_text("pending")
    env = {**f.env, "GH_TOKEN": "fixture-read-token", "TEND_GITHUB_FIXTURE_DIR": str(root)}

    def stopped(task, count):
        rows = wait_for(lambda: f.sql(
            "SELECT id, thread_id, assignment_id FROM local_runs WHERE state='stopped' AND assignment_id IN ("
            "SELECT id FROM received_assignments WHERE task_id=?) ORDER BY rowid", task, database="runner"),
            lambda rows: len(rows) >= count)
        run_id, thread, assignment = rows[count - 1]
        frame = f.read(f"owner-{run_id}.json")
        assert frame["rpc"]["params"]["threadId"] == thread
        return run_id, thread, assignment, frame

    frames = []
    with server(args.server, root, env, listen=f.address, router_fixture=APP,
                github_cli=TESTS / "fixtures/github_cli.py"):
        with f.run(binary=args.legacy_runner):
            f.owners_ready()
            source = f.send(sample.INITIAL)
            issue = f.read("dispatch.json")["issue_id"]
            task = f.cli("issue", "read", issue)["task_id"]
            messages = f"/api/v1/issues/{issue}/messages"
            proposal = f.read("proposal.json")
            earlier = f.request(messages, {"operation_id": "older-scope", "text": "仍然只调查。"})["message_id"]
            chat_id = f.send(sample.CANDIDATE)
            relay = f.read("relay.json")
            [(when,)] = f.sql("SELECT created_at FROM chat_messages WHERE id=?", chat_id)
            [(input_id,)] = f.sql("SELECT id FROM issue_inputs WHERE task_id=? AND payload->'message'->>'id'=?",
                                  task, relay["id"])
            wait_for(lambda: f.sql("SELECT id FROM local_issue_inputs WHERE id=?", input_id, database="runner"), bool)
            f.gate("finish-initial")
            run_id, thread, original_assignment, legacy = stopped(task, 2)
            frames.append(legacy)
            assert legacy["attempt"] == "resumed"
            legacy_work = work_assignment(legacy["rpc"]["params"]["input"])
            assert "work_objective_kind" not in legacy_work
            original = legacy_work["placement"]["assignment_id"]
            assert original == original_assignment
            [raw] = [item for item in work_context(legacy["rpc"]["params"]["input"])["child_inputs"]
                     if item["input_id"] == input_id]
            assert raw["message"]["text"] == sample.CANDIDATE and "owner_source" not in raw["message"]
            wait_for(lambda: f.sql("SELECT run_id FROM issue_inputs WHERE id=?", input_id),
                     lambda rows: rows == [(run_id,)])
            wait_for(lambda: (root / "github-reads").exists(), bool)
            wait_for(lambda: f.cli("issue", "read", issue), lambda x: x["status"] == "waiting")

        # Only the binary changes. Neither frozen contract nor native
        # thread is replaced. A CI wake carries no current user message.
        with f.run():
            (root / "wait-mode").write_text("matching")
            f.sql("UPDATE pulls SET due_at=0 WHERE url=?", sample.PULL)
            wait_for(lambda: f.sql("SELECT id FROM external_deliveries WHERE watch_id=?", proposal["watch"]), bool)
            f.sql("UPDATE external_batches SET due_at=0 WHERE task_id=?", task)
            _, resumed_thread, assignment, resumed = stopped(task, 3)
            frames.append(resumed)
            assert resumed_thread == thread and assignment == original and resumed["attempt"] == "resumed"
            parts = resumed["rpc"]["params"]["input"]
            dispatch = json.loads(parts[0]["text"])
            assert dispatch["work_objective_kind"] == "initial_dispatch"
            assert dispatch["source_message_id"] == source and dispatch["task_id"] == task
            context = work_context(parts)
            assert context["owner_history_coverage"] == "verified_with_server"
            assert [item["kind"] for item in context["child_inputs"]] == ["external_fact"]
            newest = {"input_id": input_id, "issue_message_id": relay["id"], "text": sample.CANDIDATE,
                      "source": {"origin": "chat_user", "conversation_id": "main", "message_id": chat_id,
                                 "author": "user", "created_at": when}}
            assert context["prior_owner_messages"] == [newest]

            f.gate("missing-" + thread)
            fresh_note = f.request(messages, {"operation_id": "fresh-note", "text": sample.FOLLOWUP})["message_id"]
            _, fresh_thread, assignment, fresh = stopped(task, 4)
            frames.append(fresh)
            assert fresh_thread != thread and assignment == original and fresh["attempt"] == "missing_then_fresh"
            parts = fresh["rpc"]["params"]["input"]
            assert json.loads(parts[0]["text"]) == dispatch
            context = work_context(parts)
            assert context["owner_history_coverage"] == "verified_with_server"
            assert [item["issue_message_id"] for item in context["prior_owner_messages"]] == [earlier, relay["id"]]
            assert context["prior_owner_messages"][-1] == newest
            [current] = context["child_inputs"]
            assert current["message"]["id"] == fresh_note
            # Reads never requeue or rewrite the consumed legacy input.
            assert f.sql("SELECT run_id FROM issue_inputs WHERE id=?", input_id) == [(run_id,)]
            assert f.sql("SELECT run_id, payload->'message'->'owner_source' FROM local_issue_inputs WHERE id=?",
                         input_id, database="runner") == [(run_id, None)]
    print(f"PASS real legacy Runner consumption: verified Chat original in both reused and fresh turn/start "
          f"on unchanged assignment {original}", flush=True)
    return frames


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for binary in ("server", "cli", "runner"):
        parser.add_argument(binary, type=lambda value: Path(value).resolve())
    parser.add_argument("--evidence", type=Path)
    parser.add_argument("--legacy-runner", type=lambda value: Path(value).resolve())
    args = parser.parse_args()
    args.web = False
    evidence = []
    for direct in (False, True):
        with tempfile.TemporaryDirectory(prefix="tend-owner-continuation-") as directory:
            evidence.append({"owner": "direct_work" if direct else "coordinator",
                             "frames": exercise(args, Path(directory), direct)})
    if args.legacy_runner:
        with tempfile.TemporaryDirectory(prefix="tend-owner-legacy-") as directory:
            evidence.append({"owner": "legacy_direct_work", "frames": exercise_legacy(args, Path(directory))})
    if args.evidence:
        args.evidence.write_text(json.dumps(evidence, ensure_ascii=False) + "\n")


if __name__ == "__main__":
    main()
