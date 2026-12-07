"""Check ordinary withdrawal through the real Owner, sync and read APIs."""
import argparse
from contextlib import ExitStack, nullcontext
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
from threading import Event
import time

from issue_title import Fixture
from main_chat_channels import Channels, eventually, telegram
from chat import lose_first_response, server, wait_for
from issue_chat import TESTS, WEB
from issue_feishu_groups import fixture_process_lifetime, setup_provider

sys.path.insert(0, str(TESTS / "fixtures"))
import attention_withdrawal_app_server as sample

APP_FIXTURE = TESTS / "fixtures/attention_withdrawal_app_server.py"


class Collaborator:
    """Wake an Owner through a real callback without implicitly clearing the question."""

    def __init__(self, fixture):
        self.f = fixture
        root = fixture.root / "discussion"
        root.mkdir()
        _, self.provider, self.config = setup_provider(root, fixture.address)
        config = json.loads(self.config.read_text())
        config.update(app_id="cli_group", intake={"mode": "webhook", "bot_open_id": "ou_tend",
                                                 "verification_token": "fixture-token"})
        self.config.write_text(json.dumps(config))
        (root / "realtime-group-mode").touch()
        with sqlite3.connect(self.provider) as db:
            db.executescript("""
                CREATE TABLE reactions(target PRIMARY KEY,id UNIQUE);
                CREATE TABLE reaction_calls(method,target,path,params);
            """)
        self.rooms = {}
        self.seq = 0

    def start(self, stack, *, main_channels_config=None):
        pass_fds = stack.enter_context(fixture_process_lifetime())
        stack.enter_context(server(
            self.f.args.server, self.f.root, self.f.env, listen=self.f.address, router_name="Tend",
            router_fixture=APP_FIXTURE, main_channels_config=main_channels_config,
            feishu_groups_config=self.config, web_origin="https://tend.example", pass_fds=pass_fds,
            web_dir=WEB / "dist" if self.f.args.web else None))

    def send(self, issue, text):
        if issue not in self.rooms:
            chat = ["oc_group", "oc_group2", "oc_group3"][len(self.rooms)]
            self.f.cli("issue", "feishu-group", issue, "bind", chat, f"bind-collaborator-{chat}")
            wait_for(lambda: self.f.cli("issue", "feishu-group", issue), lambda group: group["state"] == "active")
            self.rooms[issue] = chat
        chat = self.rooms[issue]
        self.seq += 1
        mid = f"om_collaborator_{self.seq}"
        when = int(time.time() * 1000)
        event = {"schema": "2.0", "header": {"event_type": "im.message.receive_v1", "token": "fixture-token",
                 "app_id": "cli_group", "event_id": f"event-{mid}"}, "event": {
                     "sender": {"sender_type": "user", "sender_id": {"open_id": "ou_ada"}},
                     "message": {"message_id": mid, "chat_id": chat, "chat_type": "group",
                                 "message_type": "text", "create_time": str(when),
                                 "mentions": [{"key": "@_user_1", "name": "Tend", "id": {"open_id": "ou_tend"}}],
                                 "content": json.dumps({"text": text})}}}
        self.f.request("/api/v1/feishu/group-events", event)
        [(local,)] = wait_for(lambda: self.f.sql(
            "SELECT local_id FROM issue_group_inbox WHERE provider_id=? AND NOT is_owner", mid), bool)
        with sqlite3.connect(self.provider) as db:
            db.execute("INSERT INTO messages VALUES(?,?,'user','ou_ada','Ada',?,NULL,?)",
                       (mid, when, text, chat))
        return local


def assert_waiting(f, issue, task):
    return wait_for(lambda: f.cli("issue", "read", issue),
                    lambda row: row["task_id"] == task and row["status"] == "waiting"
                    and row["run"]["phase"].get("waiting_for_attention"))


def expect(f, id, state):
    def lookup():
        status = f.request(f"/api/v1/chats/main/attentions/{id}", status=200)
        return status
    wait_for(lookup, lambda fact: fact["state"] == state)
    return f.cli("attention", "read", "main", id)


def historical_owner(args, root, *, handoff=False):
    f = Fixture(args, root, APP_FIXTURE)
    real_baseline = args.old_server is not None
    if handoff:
        f.settings["workspace_root"] = str(root / "runner.runs")
        (root / "runner.json").write_text(json.dumps(f.settings))
        (root / "successor.json").write_text(json.dumps({**f.settings,
                                                        "runner_id": "next-runner", "standby": True}))

    def legacy_reply(reply):
        reply.pop("attention_withdrawal", None)
        return reply

    with f.start_server(args.old_server):
        proxy = nullcontext((None, [])) if real_baseline else lose_first_response(
            f.address, drop_when=lambda _: False, rewrite_reply=legacy_reply)
        with proxy as (address, _), f.run(address, binary=args.old_runner):
            f.owners_ready()
            f.send(sample.LEGACY)
            original = f.read("legacy-owner.json")
            issue, task = (original["contract"][key] for key in ("issue_id", "task_id"))
            stopped = assert_waiting(f, issue, task)["run"]
            assert stopped["thread_id"] == original["thread"]
            question = original["attention"]
            id_ref = f"/api/v1/chats/main/attentions/{question}"
            wait_for(lambda: f.request(id_ref), lambda row: row["state"] == "awaiting_user")
            assignment = original["contract"]["placement"]["assignment_id"]
            old_runs = f.sql("SELECT id, observation FROM task_runs WHERE task_id = ?", task)
            old_messages = f.cli("issue", "messages", issue)["messages"]
    with ExitStack() as stack:
        # Both personal channels start after the historical question was published.
        channels = Channels(root, stack.enter_context(telegram()))
        collaborator = Collaborator(f)
        collaborator.start(stack, main_channels_config=channels.file)
        if handoff:
            stack.enter_context(f.run(binary=args.old_runner))
            stack.enter_context(f.run(instance="successor"))
            wait_for(f.owners_ready, lambda rows: {r["profile"]["runner_id"] for r in rows} == {"demo-runner", "next-runner"})
            f.cli("runner", "replace", "demo-runner", "next-runner")
            landed = wait_for(lambda: f.cli("issue", "read", issue),
                              lambda row: row["status"] == "waiting"
                              and row["placement"]["runner_id"] == "next-runner")
            assert landed["task_id"] == task
            assert landed["placement"]["assignment_id"] != assignment
            assert landed["placement"]["agent"] == original["contract"]["placement"]["agent"]
            expected_assignment = landed["placement"]["assignment_id"]
        else:
            stack.enter_context(f.run())
            expected_assignment = assignment
        wait_for(lambda: f.sql("SELECT name FROM local_server_features WHERE name = 'attention_withdrawal'",
                               database="successor" if handoff else "runner"), bool)
        assert f.sql("SELECT id, observation FROM task_runs WHERE task_id = ?", task) == old_runs
        note = collaborator.send(issue, sample.LEGACY_NOTE)
        new = f.read("legacy-withdrawn.json")
        recorded = expect(f, question, "withdrawn")
        assert new["receipt"]["operation_id"] == recorded["withdrawal"]["operation_id"]
        public_question = recorded["question_message_id"]
        eventually(lambda: f.sql("SELECT count(*) FROM main_channel_events WHERE message=? AND prepared", public_question) == [(2,)])
        assert f.sql("SELECT count(*) FROM main_channel_parts p JOIN main_channel_events e ON p.event=e.seq WHERE e.message=?",
                     public_question) == [(0,)]
        assert not channels.telegram_text("问题已撤回") and not channels.feishu_text("问题已撤回")
        assert recorded["withdrawal"]["feedback_message_id"] == note
        assert new["contract"]["placement"]["assignment_id"] == expected_assignment
        assert not (root / f"resumed-{original['thread']}.json").exists()
        home = root / "codex"
        assert sample.WITHDRAW not in json.loads((home / f"{original['thread']}-tools.json").read_text())
        assert sample.WITHDRAW in json.loads((home / f"{new['new_thread']}-tools.json").read_text())
        wait_for(lambda: f.cli("issue", "read", issue), lambda row: row["status"] == "completed")
        runs = f.sql("SELECT id, observation FROM task_runs WHERE task_id = ? ORDER BY rowid", task)
        assert len(runs) == 2 and runs[:1] == old_runs
        assert f.sql("SELECT id FROM tasks WHERE issue_id = ?", issue) == [(task,)]
        assert {row["id"] for row in old_messages} <= {row["id"] for row in f.cli("issue", "messages", issue)["messages"]}
        print("Existing waiting Owner: old catalog retained, same Issue/Task and frozen Agent, "
              f"new thread used withdrawal after {'same-host handoff' if handoff else 'same-Runner restart'}; "
              f"{'real baseline binaries' if real_baseline else 'capability-off wire fixture'}.")
        print(json.dumps({"issue_id": issue, "task_id": task, "original_assignment": assignment,
                          "current_assignment": expected_assignment,
                          "original_run": stopped["run_id"], "original_thread": original["thread"],
                          "new_run": new["receipt"]["run_id"], "new_thread": new["new_thread"],
                          "attention_id": question, "withdrawal_operation": new["receipt"]["operation_id"]}))


def exercise(args, root):
    f = Fixture(args, root, APP_FIXTURE)
    offline, hold_coordinator = Event(), Event()
    with ExitStack() as resources, telegram() as tg, lose_first_response(
        f.address, drop_when=lambda reply: bool(reply.get("applied_attention_withdrawals")),
        block_requests=lambda _: offline.is_set(),
        hold_response=lambda _, reply: hold_coordinator.is_set() and bool(reply.get("applied_attention_withdrawals")),
    ) as (proxy, posted):
        channels = Channels(root, tg)
        collaborator = Collaborator(f)
        collaborator.start(resources, main_channels_config=channels.file)
        resources.enter_context(f.run(proxy))
        profile = f.owners_ready()[0]["profile"]

        def start(title, name):
            f.send(title)
            dispatch = f.read(f"{title}-dispatch.json")
            questions = f.read(name)
            issue, task = dispatch["issue_id"], dispatch["task_id"]
            assert_waiting(f, issue, task)
            return issue, task, questions

        other, other_task, other_question = start(sample.COORDINATE, "coordinator-question.json")
        issue, task, ids = start(sample.WORK, "work-questions.json")
        proposal_issue, proposal_task, proposal = start(sample.PROPOSE, "proposal-question.json")
        first = expect(f, ids["first"], "awaiting_user")
        tg_question, _ = eventually(lambda: channels.telegram_text(sample.FIRST))
        fs_question = eventually(lambda: channels.feishu_text(sample.FIRST))
        for name in ("keep", "race"):
            expect(f, ids[name], "awaiting_user")
        expect(f, other_question, "awaiting_user")
        old_proposal = expect(f, proposal, "awaiting_user")["proposal"]
        assert old_proposal["version"] == 1 and not old_proposal.get("decision")

        def overview(target=issue):
            return f.request(f"/api/v1/issues/{target}/overview")

        def decisions():
            return {row["reply"]["attention_id"] for row in overview()["decisions"] if row.get("reply")
                    and row["reply"].get("answer") is None}

        def card(target=issue):
            return next(row for row in f.cli("issue", "list", "--scope=roots")["issues"] if row["id"] == target)

        def timeline(target=issue):
            return f.cli("issue", "messages", target)["messages"]

        def operation_count(op):
            return f.sql("SELECT count(*) FROM runner_operations WHERE id = ?", op)[0][0]

        assert decisions() == set(ids.values())
        assert card()["attention"]["question_message_id"] == first["question_message_id"]
        assert card()["stage"] == "waiting" and card()["waiting_for"] == "reply"
        assert overview()["stage"] == "waiting"
        preclaim = {"operation_id": "not-a-claimed-owner", "assignment_id": "not-claimed",
                    "run_id": "not-a-run", "action": {"kind": "withdraw_attention",
                    "request": {"attention_id": ids["first"]}}}
        f.sync(profile, status=409, records=[{"kind": "operation", "data": preclaim}])
        assert operation_count(preclaim["operation_id"]) == 0
        assert f.cli("attention", "list", "main")
        def no_effect(origin, attention_id, receipt, **arguments):
            native = wait_for(lambda: f.cli("issue", "read", origin),
                              lambda row: row["status"] == "running")
            original_run = native["run"]["run_id"]
            [(assignment,)] = f.sql("SELECT assignment_id FROM task_runs WHERE id = ?", original_run)
            action = {"kind": "withdraw_attention", "request": {"attention_id": attention_id, **arguments}}
            record = {"kind": "operation", "data": {"operation_id": receipt, "assignment_id": assignment,
                                                       "run_id": original_run, "action": action}}
            for _ in range(2):
                result = f.sync(profile, records=[record])
                assert result["confirmed_operations"] == [receipt]
                assert not result.get("applied_attention_withdrawals")
            assert operation_count(receipt) == 1

        f.cli("issue", "withdraw-attention", issue, ids["first"], error="Usage:")
        f.request(f"/api/v1/chats/main/attentions/{ids['first']}", {}, status=405)

        browser = None
        if args.web:
            browser = subprocess.Popen(
                ["node", WEB / "tests/attention-withdrawal.mjs"],
                env={**f.env, "TEND_FIXTURE_DIR": str(root), "TEND_ISSUE": issue,
                     "TEND_QUESTION_MESSAGE": first["question_message_id"]})
            wait_for((root / "browser-ready").exists, bool, timeout=30)

        feedback = collaborator.send(issue, sample.NOTE)
        assert decisions() == set(ids.values())
        no_effect(issue, other_question, "foreign-question")
        assert expect(f, other_question, "awaiting_user")["answer"] is None
        f.gate("call-first-withdrawal")
        one, duplicate = f.read("first-operations.json")
        withdrawals = lambda req: [record["data"]["operation_id"] for record in req.get("records", [])
                                   if record["kind"] == "operation"
                                   and record["data"]["action"]["kind"] == "withdraw_attention"]
        def replayed(op):
            return [(request, status, reply) for request, status, reply in posted if op in withdrawals(request)]
        op = one["operation_id"]
        wait_for(lambda: replayed(op), lambda events: len(events) >= 2)
        assert all(status == 200 and reply["applied_attention_withdrawals"] == [op]
                   for _, status, reply in replayed(op))
        assert operation_count(op) == operation_count(duplicate["operation_id"]) == 1
        fact = expect(f, ids["first"], "withdrawn")
        assert fact["question_message_id"] == first["question_message_id"] and fact["answer"] is None
        metadata = fact["withdrawal"]
        assert metadata["operation_id"] == op and metadata["feedback_message_id"] == feedback
        assert metadata["agent_id"] == "worker" and metadata["reason"] == sample.REASON
        tg_updated, tg_fields = eventually(lambda: channels.telegram_text(sample.REASON))
        fs_updated = eventually(lambda: channels.feishu_text(sample.REASON))
        assert tg_updated["message_id"] == tg_question["message_id"] and sample.FIRST in tg_fields["rich_message"]["markdown"]
        assert fs_updated["message_id"] == fs_question["message_id"] and fs_updated["msg_type"] == "post"
        assert sample.FIRST in json.loads(fs_updated["body"]["content"])["zh_cn"]["content"][0][0]["text"]
        [history] = [row for row in timeline() if row.get("attention_withdrawal")]
        assert history["attention_withdrawal"] == metadata and history["reply_to"] == feedback
        assert history["text"] == sample.FIRST and history["run_id"] == one["run_id"]
        assert "native_reply" not in history
        [final] = wait_for(lambda: [row for row in timeline() if row["text"] == sample.FINAL_REPLY], bool)
        assert final["native_reply"]["primary"] == "native" and final["reply_to"] == feedback
        assert decisions() == {ids["keep"], ids["race"]}
        assert card()["attention"]["question_message_id"] != first["question_message_id"]
        assert_waiting(f, issue, task)
        f.cli("issue", "answer", issue, ids["first"], "not an answer", "late-test",
              error="409")
        rejected_quote = f.cli("chat", "send", "main", "Quoted after withdrawal", "--reply-to",
                               first["question_message_id"])["message_id"]
        assert f.read("router-refused.json") == ids["first"]
        f.settled_router(rejected_quote)
        if browser is not None:
            assert browser.wait(timeout=30) == 0

        f.cli("issue", "message", proposal_issue, sample.PROPOSAL_NOTE)
        f.read("proposal-unchanged.json")
        no_effect(proposal_issue, proposal, "structured-question")
        f.gate("finish-proposal-recheck")
        assert_waiting(f, proposal_issue, proposal_task)
        assert f.cli("attention", "read", "main", proposal)["proposal"] == old_proposal

        collaborator.send(issue, sample.SECOND_NOTE)
        f.read("race-run.json")
        wait_for(lambda: f.cli("issue", "read", issue), lambda row: row["status"] == "running")
        offline.set()
        try:
            answer = f.cli("issue", "answer", issue, ids["race"], sample.ANSWER, "race-answer")
            assert answer["answer"] == sample.ANSWER
            f.gate("call-racing-withdrawals")
            operations = f.read("race-operations.json")
            wait_for(lambda: f.sql("SELECT state FROM local_runs WHERE id = ?", operations["race"]["run_id"],
                                   database="runner"), lambda rows: rows == [("stopped",)])
        finally:
            offline.clear()
        assert f.read("delivered-answer.json")["task_id"] == task
        expect(f, ids["keep"], "withdrawn")
        assert expect(f, ids["race"], "delivered")["answer"] == sample.ANSWER
        unpublished = operations["unpublished"]["action"]["request"]["attention_id"]
        assert expect(f, unpublished, "withdrawn")["question_message_id"] is None
        wait_for(lambda: f.cli("issue", "read", issue), lambda row: row["status"] == "completed")
        assert not decisions() and not card().get("attention")
        idle = card()
        assert (idle["issue_state"], idle["stage"], idle["running"]) == ("open", "waiting", 0)
        assert idle["waiting_for"] == "continuation"
        assert overview()["stage"] == "waiting" and overview()["owner_agent_id"] == "worker"
        assert f.sql("SELECT count(*) FROM issue_inputs WHERE task_id = ? AND run_id IS NULL", task) == [(0,)]
        assert f.sql("SELECT id FROM tasks WHERE issue_id = ?", issue) == [(task,)]
        assert f.sql("SELECT count(*) FROM task_runs WHERE task_id = ?", task) == [(4,)]
        assert f.sql("SELECT payload->>'attention_id' FROM issue_inputs "
                     "WHERE task_id = ? AND payload->>'kind' = 'attention_answered'", task) == [(ids["race"],)]
        assert operation_count(operations["race"]["operation_id"]) == 1

        collaborator.send(other, sample.COORDINATOR_NOTE)
        f.read("coordinator-run.json")
        no_effect(other, other_question, "foreign-feedback", feedback_message_id=feedback)
        hold_coordinator.set()
        try:
            f.gate("call-coordinator-withdrawal")
            coordinator_op = f.read("coordinator-operation.json")
            coord_run = coordinator_op["run_id"]
            expect(f, other_question, "withdrawn")
            wait_for(lambda: f.cli("issue", "read", other), lambda row: row["status"] == "completed")
            phase = f.sql("SELECT observation->'$.phase.waiting_for_attention' FROM runner_run_events "
                          "WHERE observation->>'$.run_id' = ? AND observation->>'$.phase.state' = 'stopped'", coord_run)
            assert phase == [("true",)], phase
            assignment = coordinator_op["assignment_id"]
            assert f.sql("SELECT execution_state FROM received_assignments WHERE id = ?", assignment,
                         database="runner") == [("waiting",)]
        finally:
            hold_coordinator.clear()
        wait_for(lambda: f.sql("SELECT execution_state FROM received_assignments WHERE id = ?", assignment,
                               database="runner"), lambda rows: rows == [("finished",)])
        assert f.sql("SELECT count(*) FROM task_runs WHERE task_id = ?", other_task) == [(2,)]
        assert not card(other).get("attention")
        assert f.cli("attention", "read", "main", proposal)["proposal"] == old_proposal

        auto_issue, auto_task, auto_questions = start(sample.AUTO, "auto-questions.json")
        original_cards = []
        for attention, question in zip(auto_questions, (sample.AUTO_FIRST, sample.AUTO_SECOND)):
            expect(f, attention, "awaiting_user")
            tg_original, _ = eventually(lambda: channels.telegram_text(question))
            fs_original = eventually(lambda: channels.feishu_text(question))
            original_cards.append((tg_original["message_id"], fs_original["message_id"]))
        assert card(auto_issue)["waiting_for"] == "reply"
        offline.set()
        queued = f.cli("issue", "message", auto_issue, sample.AUTO_NOTE)["message_id"]
        try:
            for attention in auto_questions:
                cleared = expect(f, attention, "withdrawn")
                assert cleared["answer"] is None and cleared["withdrawal"]["feedback_message_id"] == queued
            assert not card(auto_issue).get("attention") and card(auto_issue)["stage"] == "todo"
            [entry] = [m for m in timeline(auto_issue) if m["id"] == queued]
            assert entry["kind"] == "user" and "attention_withdrawal" not in entry
            assert not any(m.get("attention_withdrawal") for m in timeline(auto_issue))
            assert operation_count(queued) == 0
            for question, (tg_id, fs_id) in zip((sample.AUTO_FIRST, sample.AUTO_SECOND), original_cards):
                def updates():
                    tg_update = channels.telegram_text(question)
                    fs_update = channels.feishu_text(question)
                    if (tg_update and "问题已撤回" in
                            (tg_update[1].get("text") or tg_update[1].get("rich_message", {}).get("markdown", ""))
                            and fs_update and "问题已撤回" in fs_update["body"]["content"]):
                        return tg_update, fs_update
                    return None

                (tg_updated, _), fs_updated = eventually(updates)
                assert (tg_updated["message_id"], fs_updated["message_id"]) == (tg_id, fs_id)
        finally:
            offline.clear()
        assert f.read("auto-cleared.json") == auto_questions
        wait_for(lambda: card(auto_issue),
                 lambda row: row["stage"] == "waiting" and row.get("waiting_for") == "continuation")
        assert f.sql("SELECT id FROM tasks WHERE issue_id=?", auto_issue) == [(auto_task,)]

        # Freeze the Runner's heartbeat and drive the scheduler with its
        # fixture profile. First an online, full Runner, then a free slot.
        offline.set()
        free = {**profile, "available_for_assignment": profile["slot_limit"], "running_slots": 0}
        full = {**free, "available_for_assignment": 0, "running_slots": free["slot_limit"]}
        assert free["available_for_assignment"] > 0
        f.sync(full)
        history = {row["id"] for row in timeline()}
        old_entry = f.sql("SELECT board_entered_at FROM issues WHERE id = ?", issue)[0][0]
        f.cli("issue", "message", issue, "请继续核对下一版指南。", "explicit-next-step")
        queued = card()
        assert (queued["stage"], queued["task_state"], queued["running"]) == ("todo", "awaiting_assignment", 0)
        assert f.cli("issue", "list", "--scope=roots")["issues"][0]["id"] == issue
        entry = f.sql("SELECT board_entered_at FROM issues WHERE id = ?", issue)[0][0]
        assert entry > old_entry
        assert history < {row["id"] for row in timeline()}
        assert overview()["stage"] == "todo" and overview()["owner_agent_id"] == "worker"
        f.sync(free)
        reserved = wait_for(card, lambda row: row["task_state"] == "reserved")
        assert reserved["stage"] == "todo" and reserved["running"] == 0
        [claim] = f.sync(free)["assignments"]
        assert claim["issue_id"] == issue and claim["task_id"] != task
        assert f.sql("SELECT previous_task_id FROM tasks WHERE id = ?", claim["task_id"]) == [(task,)]
        sent = card()
        assert (sent["stage"], sent["task_state"]) == ("todo", "awaiting_receipt")
        assert f.sql("SELECT board_entered_at FROM issues WHERE id = ?", issue) == [(entry,)]
        print("Public board and overview: awaiting reply, waiting for continuation, explicit follow-up at full capacity, "
              "and real reservation and dispatch without resetting the Todo entry.")
        print("Owner scope, exact replay, offline wait convergence, answer race, unpublished history, "
              "other questions and structured proposal checked.")


def start_stop_case(f, *, delegated):
    # A top-level failure without a queued owner instruction deliberately
    # blocks collaborator inputs. Test the same withdrawal and successor
    # receipts on a child when a failed stop leaves no open question.
    title = sample.STOP_PARENT if delegated else sample.STOP_RACE
    f.send(title)
    dispatch = f.read("stop-child.json" if delegated else f"{title}-dispatch.json")
    issue, task = dispatch["issue_id"], dispatch["task_id"]
    if delegated:
        parent = f.read(f"{title}-dispatch.json")["issue_id"]
        wait_for(lambda: f.sql("SELECT parent_issue_id FROM issues WHERE id=?", issue),
                 lambda rows: rows == [(parent,)])
    question = f.read("stop-question.json")
    assert_waiting(f, issue, task)
    if delegated:
        wait_for(lambda: f.sql("SELECT question_seq FROM attentions WHERE id=?", question),
                 lambda rows: bool(rows and rows[0][0]))
    expect(f, question, "awaiting_user")
    return issue, task, question


def stop_race(args, root, *, success, ack_late, input_late=False, no_effect=False):
    f = Fixture(args, root, APP_FIXTURE)
    hold_ack, input_in_flight, release_input = Event(), Event(), Event()

    def delay(request, reply):
        if input_late and not release_input.is_set() and any(
            delivery.get("message", {}).get("text") == sample.FOLLOWUP
            for delivery in reply.get("inputs", [])
        ):
            # This heartbeat obtained the real input before any withdrawal
            # operation. The response reaches the Runner after native stop.
            assert not any(r.get("data", {}).get("action", {}).get("kind") == "withdraw_attention"
                           for r in request.get("records", [])), request
            input_in_flight.set()
            assert release_input.wait(8)
        if not hold_ack.is_set():
            return False
        return bool(reply.get("applied_attention_withdrawals")) or any(
            r.get("data", {}).get("action", {}).get("kind") == "withdraw_attention"
            for r in request.get("records", []))

    if not success:
        f.gate("failed-stop")
    if no_effect:
        f.gate("no-effect")
    with ExitStack() as stack:
        collaborator = Collaborator(f)
        collaborator.start(stack)
        proxy, posted = stack.enter_context(lose_first_response(
            f.address, drop_when=lambda _: False, hold_response=delay))
        stack.enter_context(f.run(proxy))
        f.owners_ready()
        issue, task, question = start_stop_case(f, delegated=not success and not no_effect)
        collaborator.send(issue, sample.STOP_NOTE)
        active = f.read("stop-active.json")
        assignment = active["placement"]["assignment_id"]
        wait_for(lambda: f.cli("issue", "read", issue), lambda row: row["status"] == "running")
        feedback = collaborator.send(issue, sample.FOLLOWUP)

        def local_delivery():
            return f.sql("SELECT assignment_id, run_id FROM local_issue_inputs "
                         "WHERE payload->>'$.message.id' = ?", feedback, database="runner")

        def local_runs():
            return f.sql("SELECT id, state FROM local_runs WHERE assignment_id = ? ORDER BY rowid",
                         assignment, database="runner")

        def local_fence():
            return f.sql("SELECT run_id FROM local_attention_stop_fences WHERE assignment_id = ?",
                         assignment, database="runner")

        try:
            if input_late:
                assert input_in_flight.wait(6) and not local_delivery()
            else:
                wait_for(local_delivery, lambda rows: rows == [(assignment, None)])
            if ack_late:
                hold_ack.set()
            f.gate("call-stop-withdrawal")
            receipt = f.read("stop-withdrawal.json")
            op, run = receipt["operation_id"], receipt["run_id"]
            if not input_late:
                wait_for(lambda: f.sql("SELECT id FROM runner_operations WHERE id = ?", op), bool)
                expect(f, question, "awaiting_user" if no_effect else "withdrawn")
            if not ack_late:
                wait_for(lambda: f.sql("SELECT acknowledged FROM run_outbox WHERE id = ?", op,
                                       database="runner"), lambda rows: rows == [(1,)])
            f.gate("finish-stop-withdrawal")
            wait_for(local_runs, lambda rows: (run, "stopped") in rows)
            if input_late:
                assert not local_delivery()
                release_input.set()
                wait_for(local_delivery, lambda rows: rows == [(assignment, None)])
                expect(f, question, "withdrawn")
            if ack_late and (not success or input_late):
                assert local_fence() == [(run,)]
                assert local_delivery() == [(assignment, None)]
                assert len(local_runs()) == 2 and not (root / "actual-followup.json").exists()
            if ack_late and success and not input_late:
                assert f.read("actual-followup.json")["task_id"] == task
        finally:
            release_input.set()
            hold_ack.clear()

        followup = f.read("actual-followup.json")
        assert followup["message_id"] == feedback
        same_task = (success and not input_late) or no_effect
        assert (followup["task_id"] == task) == same_task, followup
        if not same_task:
            assert f.sql("SELECT previous_task_id FROM tasks WHERE id = ?", followup["task_id"]) == [(task,)]
        delivery = wait_for(lambda: f.sql(
            "SELECT i.task_id, i.run_id, r.observation->>'$.turn_id' FROM issue_inputs i "
            "JOIN task_runs r ON r.id = i.run_id WHERE i.payload->>'$.message.id' = ?", feedback), bool)
        [(delivered_task, continued_run, native_turn)] = delivery
        assert (delivered_task, native_turn) == (followup["task_id"], followup["turn_id"])
        assert local_delivery()[0][1] == continued_run
        expected_outcome = "completed" if success else "failed"
        [(raw,)] = f.sql("SELECT observation->'$.phase' FROM runner_run_events "
                         "WHERE observation->>'$.run_id' = ? AND observation->>'$.phase.state' = 'stopped'", run)
        raw = json.loads(raw)
        assert raw["outcome"] == expected_outcome
        assert bool(raw.get("waiting_for_attention")) == ack_late
        assert bool(raw.get("queued_input")) == (success and not input_late)
        wait_for(lambda: not local_fence(), bool)
        for target in sorted({task, followup["task_id"]}):
            f.reconcile(target, proxy)
        assert all(status == 200 for _, status, _ in posted), posted
        assert f.sql("SELECT task_id, run_id FROM issue_inputs WHERE payload->>'$.message.id' = ?",
                     feedback) == [(delivered_task, continued_run)]
        assert not f.sql("SELECT id FROM issue_inputs WHERE payload->>'kind' = 'attention_answered'")
        print(f"stop={expected_outcome}, ack_late={ack_late}, input_late={input_late}, no_effect={no_effect}: "
              f"original_task={task}, real_followup_task={delivered_task}, input={feedback}, native_run={continued_run}")

def out_of_order_delivery(args, root):
    f = Fixture(args, root, APP_FIXTURE)
    # Sync-only runs queue the parent notification without executing it.
    # Leave a slot for the child's replacement Task while the parent is queued.
    f.settings["slot_limit"] = 2
    (root / "runner.json").write_text(json.dumps(f.settings))
    offline, captured, release_old = Event(), Event(), Event()

    with ExitStack() as stack:
        collaborator = Collaborator(f)
        collaborator.start(stack)
        with lose_first_response(f.address, drop_when=lambda _: False,
                                 block_requests=lambda _: offline.is_set()) as (proxy, _), f.run(proxy):
            f.owners_ready()
            issue, task, question = start_stop_case(f, delegated=True)
            collaborator.send(issue, sample.STOP_NOTE)
            active = f.read("stop-active.json")
            old_assignment = active["placement"]["assignment_id"]
            wait_for(lambda: f.cli("issue", "read", issue), lambda row: row["status"] == "running")
            offline.set()
            feedback = collaborator.send(issue, sample.FOLLOWUP)
            f.gate("failed-stop")
            f.gate("call-stop-withdrawal")
            receipt = f.read("stop-withdrawal.json")
            f.gate("finish-stop-withdrawal")
            wait_for(lambda: f.sql("SELECT run_id FROM local_attention_stop_fences WHERE assignment_id = ?",
                                   old_assignment, database="runner"),
                     lambda rows: rows == [(receipt["run_id"],)])

        def local_delivery():
            return f.sql("SELECT assignment_id, run_id FROM local_issue_inputs "
                         "WHERE payload->>'$.message.id' = ?", feedback, database="runner")

        def hold_original_reply(_, response):
            if not release_old.is_set() and any(
                d["assignment_id"] == old_assignment and d.get("message", {}).get("id") == feedback
                for d in response.get("inputs", [])
            ):
                # Hold a genuine Server snapshot, without rewriting the payload or its recipient.
                captured.set()
                assert release_old.wait(12)
            return False

        def fresh_delivery():
            # --once runs the ordered sync only. The successor will not start
            # until the deliberately delayed Task-scoped response has landed.
            subprocess.run(f.command("--once"), env=f.env, check=True, timeout=8)
            rows = f.sql("SELECT id, task_id FROM received_assignments WHERE task_id != ? "
                         "AND contract->>'issue_id' = ?", task, issue,
                         database="runner")
            return rows if rows and local_delivery() == [(rows[0][0], None)] else []

        assert not local_delivery()
        with lose_first_response(f.address, drop_when=lambda _: False,
                                 hold_response=hold_original_reply) as (proxy, posted):
            delayed = subprocess.Popen(f.command("--reconcile", task),
                                       env={**f.env, "TEND_URL": f"http://{proxy}"},
                                       stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            try:
                assert captured.wait(7), "Expected the original Assignment in Task-scoped sync"
                [(new_assignment, new_task)] = wait_for(fresh_delivery, bool)
                assert f.sql("SELECT previous_task_id FROM tasks WHERE id = ?", new_task) == [(task,)]
                assert f.sql("SELECT execution_state FROM received_assignments WHERE id = ?",
                             old_assignment, database="runner") == [("finished",)]
            finally:
                release_old.set()
                out, err = delayed.communicate(timeout=12)
                assert delayed.returncode == 0, (out, err)
            assert posted and all(status == 200 for _, status, _ in posted)

        assert local_delivery() == [(new_assignment, None)]
        assert f.sql("SELECT task_id, run_id FROM issue_inputs WHERE payload->>'$.message.id' = ?",
                     feedback) == [(new_task, None)]
        assert not f.sql("SELECT id FROM attentions WHERE task_id = ? AND id GLOB 'run-failed-*'", task)
        assert f.sql("SELECT execution_state FROM received_assignments WHERE id = ?",
                     new_assignment, database="runner") == [("queued",)]
        with lose_first_response(f.address, drop_when=lambda _: False,
                                 block_requests=lambda _: offline.is_set()) as (proxy, posted), f.run(proxy):
            try:
                # No redelivery is available to repair the local row before this native start.
                actual = f.read("actual-followup.json")
                assert (actual["task_id"], actual["message_id"]) == (new_task, feedback)
                [(actual_run,)] = f.sql("SELECT id FROM local_runs WHERE assignment_id = ?",
                                        new_assignment, database="runner")
                assert local_delivery() == [(new_assignment, actual_run)]
            finally:
                offline.clear()
            wait_for(lambda: f.sql("SELECT task_id, run_id FROM issue_inputs WHERE payload->>'$.message.id' = ?",
                                   feedback), lambda rows: rows == [(new_task, actual_run)])
            for target in (task, new_task):
                f.reconcile(target, proxy)
            assert all(status == 200 for _, status, _ in posted)
            assert f.sql("SELECT id, observation->>'$.turn_id' FROM task_runs WHERE task_id = ?",
                         new_task) == [(actual_run, actual["turn_id"])]
            assert local_delivery() == [(new_assignment, actual_run)]
            assert f.sql("SELECT id FROM attentions WHERE issue_id = ?", issue) == [(question,)]
            assert f.read("stop-question.json") == question
            expect(f, question, "withdrawn")
            print(f"out-of-order: original={old_assignment}, successor={new_assignment}, "
                  f"input={feedback}, first_and_only_run={actual_run}")

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    def executable(value):
        return Path(value).resolve()
    for name in ("server", "cli", "runner"):
        parser.add_argument(name, type=executable)
    parser.add_argument("--old-server", type=executable)
    parser.add_argument("--old-runner", type=executable)
    parser.add_argument("--web", action="store_true")
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--only-stop-races", action="store_true")
    modes.add_argument("--only-out-of-order", action="store_true")
    args = parser.parse_args()
    assert bool(args.old_server) == bool(args.old_runner)
    if not args.only_stop_races:
        with tempfile.TemporaryDirectory(prefix="tend-withdraw-out-of-order-") as temp:
            out_of_order_delivery(args, Path(temp))
    if args.only_out_of_order:
        return
    if not args.only_stop_races:
        with tempfile.TemporaryDirectory(prefix="tend-attention-withdraw-legacy-") as temp:
            historical_owner(args, Path(temp))
        with tempfile.TemporaryDirectory(prefix="tend-attention-withdraw-handoff-") as temp:
            historical_owner(args, Path(temp), handoff=True)
        with tempfile.TemporaryDirectory(prefix="tend-attention-withdraw-") as temp:
            exercise(args, Path(temp))
    for success, ack_late, input_late, no_effect in (
        (True, False, False, False), (True, True, False, False), (True, True, True, False),
        (False, False, False, False), (False, True, False, False),
        (False, True, True, False), (False, True, False, True),
    ):
        with tempfile.TemporaryDirectory(prefix="tend-withdraw-stop-") as temp:
            stop_race(args, Path(temp), success=success, ack_late=ack_late,
                      input_late=input_late, no_effect=no_effect)


if __name__ == "__main__":
    main()
