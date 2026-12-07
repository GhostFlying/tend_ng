"""Exercise failed frontiers, blocking Attention and same-workspace Agent switching."""

import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import tempfile

from chat import server, wait_for
from fixture_sql import sql
from issue_feishu_groups import fixture_process_lifetime, setup_provider
from issue_title import Fixture, TESTS
from failed_run_reassignment_app_server import (FAIL_AGAIN, FAILURE, NEW_CHILD, OWNER_MESSAGE_FAILURE,
                                                PARENT, POISONED, POST_RETIREMENT, ROUTER_RETRY,
                                                ROUTER_SWITCH, UNPINNED_CHILD)


def exercise(args, root, pass_fds):
    app = TESTS / "fixtures/failed_run_reassignment_app_server.py"
    f = Fixture(args, root, app)
    f.env, provider, groups = setup_provider(root, f.address)
    groups.write_text(json.dumps({**json.loads(groups.read_text()), "app_id": "cli_group",
                                  "intake": {"bot_open_id": "ou_tend", "verification_token": "fixture-token"}}))
    f.settings.update(slot_limit=3, workspace_root=str(root / "workspace"))
    (root / "runner.json").write_text(json.dumps(f.settings))
    for runner, host, directory, agent in [
        ("alternate", "demo-host", root / "workspace", "alternate"),
        ("remote", "remote-host", root / "remote-workspace", "remote"),
    ]:
        (root / f"{runner}.json").write_text(json.dumps({
            **f.settings, "runner_id": runner, "host_id": host, "workspace_root": str(directory),
            "agents": [{"id": agent, "category": "implementation", "revision": "one",
                        "model": f"fixture-{agent}"}],
        }))
    (root / "replacement.json").write_text(json.dumps({
        **f.settings, "runner_id": "replacement", "standby": True,
    }))
    (root / "alternate-next.json").write_text(json.dumps({
        **json.loads((root / "alternate.json").read_text()), "runner_id": "alternate-next", "standby": True,
    }))

    def detail(issue, status, previous=None):
        return wait_for(lambda: f.cli("issue", "read", issue),
                        lambda d: d.get("status") == status and d["task_id"] != previous, timeout=30)

    def overview(issue):
        return f.request(f"/api/v1/issues/{issue}/overview")

    def card(issue):
        return next(row for row in f.cli("issue", "list")["issues"] if row["id"] == issue)

    def failure(issue):
        failed = detail(issue, "failed")
        assert failed["run"].get("turn_id"), failed
        initial = f.read(f"run-{failed['run']['run_id']}.json")
        attention = "run-failed-" + failed["run"]["run_id"]
        wait_for(lambda: f.sql("SELECT question_seq FROM attentions WHERE id=?", attention),
                 lambda rows: bool(rows and rows[0][0]), timeout=30)
        board = overview(issue)
        entry = card(issue)
        assert entry["stage"] == "waiting" and entry["waiting_for"] == "reply" and entry["attention"], entry
        assert FAILURE in board["decisions"][0]["text"], board
        return failed, initial, attention

    def recovered(issue, previous, initial, *, agent="worker", prompt=None, answered=None):
        resumed = detail(issue, "completed", previous["task_id"])
        frame = f.read(f"run-{resumed['run']['run_id']}.json")
        assert frame["launch"] == "thread/start" and frame["thread"] != initial["thread"], frame
        assert frame["marker_existed"] and frame["cwd"] == initial["cwd"], frame
        assert frame["placement"]["host_id"] == "demo-host" and frame["placement"]["agent"]["id"] == agent, frame
        if prompt:
            [message] = [i["message"] for i in frame["inputs"] if i["kind"] == "issue_message"]
            assert message["text"] == prompt
        if answered:
            [answer] = [i for i in frame["inputs"] if i["kind"] == "attention_answered"]
            assert answer["attention_id"] == answered
        return frame

    def replace_and_retire(old, old_process, successor):
        stack.enter_context(f.run(instance=successor))
        wait_for(lambda: f.sql("SELECT id FROM runners WHERE id=?", successor), bool)
        f.cli("runner", "replace", old, successor)
        wait_for(lambda: f.cli("runner", "retirement", old), lambda r: r.get("drained_at"), timeout=30)
        assert old_process.wait(timeout=10) == 0
        f.cli("runner", "retire", old)
        assert f.cli("runner", "retirement", old)["retired_at"]

    with ExitStack() as stack:
        stack.enter_context(server(args.server, root, f.env, listen=f.address, router_fixture=app,
                                   feishu_groups_config=groups, web_origin="https://tend.example", pass_fds=pass_fds))
        original_runner = stack.enter_context(f.run())
        f.owners_ready()
        direct = f.cli("issue", "create", "direct failure", "direct", "--feishu-group", "--model", "fixture-worker")
        issue = direct["issue_id"]
        failed, initial, attention = failure(issue)
        decision = overview(issue)["decisions"][0]
        assert decision["reply"]["attention_id"] == attention
        assert "fixture-worker" in decision["context"] and "effort" in decision["context"]
        wait_for(lambda: sql(provider, "SELECT id FROM messages WHERE author_type='app' AND text LIKE ?", f"%{FAILURE}%"),
                 lambda rows: len(rows) == 1, timeout=30)
        f.cli("issue", "answer", f"#{direct['short_number']}", attention, "Retry cleanly", "direct-answer")
        recovered(issue, failed, initial, answered=attention)
        assert "attention" not in card(issue)
        assert not f.sql("SELECT seq FROM chat_messages WHERE chat_id='main'")

        issue = f.cli("issue", "create", OWNER_MESSAGE_FAILURE, "owner-message-failure",
                      "--model", "fixture-worker")["issue_id"]
        failed, initial, attention = failure(issue)
        [(question,)] = f.sql("SELECT request->>'question' FROM attentions WHERE id=?", attention)
        prompt = "Continue with the same Owner without a formal answer"
        message = f.cli("issue", "message", issue, prompt, "owner-message-retry")["message_id"]
        continued = recovered(issue, failed, initial, prompt=prompt)
        [item] = continued["inputs"]
        assert item["message"]["id"] == message
        assert item["message"]["cleared_attentions"] == [{"attention_id": attention, "question": question}]
        assert f.sql("SELECT cleared_by_message_id, withdrawal_operation_id, answer_input_id "
                     "FROM attentions WHERE id=?", attention) == [(message, None, None)]
        assert "attention" not in card(issue)

        # The old, cleared question cannot suppress a later failure question.
        f.cli("issue", "message", issue, FAIL_AGAIN, "fail-again")
        _, _, next_attention = failure(issue)
        assert next_attention != attention
        assert overview(issue)["decisions"][0]["reply"]["attention_id"] == next_attention

        alternate_runner = stack.enter_context(f.run(instance="alternate"))
        stack.enter_context(f.run(instance="remote"))
        wait_for(lambda: f.cli("runner", "list"), lambda rows: len(rows) == 3, timeout=30)
        for route in (ROUTER_RETRY, ROUTER_SWITCH):
            f.send(route)
            issue = f.read(f"{route}.json")["issue_id"]
            failed, initial, attention = failure(issue)
            path = f"/api/v1/chats/main/attentions/{attention}"
            assert f.request(path)["state"] == "awaiting_user"
            if route == ROUTER_RETRY:
                (root / "router-answer-target.json").write_text(json.dumps(attention))
                f.send("Retry the failed Router Issue")
                f.read("router-answered.json")
                recovered(issue, failed, initial, answered=attention)
            else:
                f.send("Switch the failed Router Issue")
                f.read("router-switched.json")
                frame = recovered(issue, failed, initial, agent="alternate", prompt="router switch instructions")
                assert frame["params"]["model"] == "fixture-alternate" and frame["params"]["effort"] == "medium"
                assert f.request(path)["state"] == "withdrawn"

        cli = f.cli("issue", "create", "cli failure", "cli-issue", "--model", "fixture-worker")
        issue = cli["issue_id"]
        failed, initial, attention = failure(issue)
        refused = f.request(f"/api/v1/issues/{issue}/assign", {
            "operation_id": "remote-only", "agent_id": "remote", "model": "fixture-remote",
        }, status=409)
        assert refused["code"] == "no_matching_configuration" and "demo-host" in refused["error"], refused
        assert f.cli("issue", "read", issue)["task_id"] == failed["task_id"]
        assert card(issue)["attention"]
        command = ("issue", "assign", f"#{cli['short_number']}", "switch-cli", "--agent", "alternate",
                   "--model", "fixture-alternate")
        change = f.cli(*command)
        assert f.cli(*command) == change
        recovered(issue, failed, initial, agent="alternate")
        assert f.sql("SELECT withdrawal_operation_id IS NOT NULL FROM attentions WHERE id=?", attention) == [(1,)]

        # Recorded Issue editing, explicit deferred configuration and an idle
        # assignment's durable Stop all use the same assignment operation.
        saved = f.cli("issue", "create", "recorded assignment", "record", "--backlog")
        issue = saved["issue_id"]
        assert not f.cli("issue", "assign", issue, "configure", "--agent", "alternate", "--prompt",
                         "saved prompt", "--no-start").get("task_id")
        assert not f.cli("issue", "read", issue).get("task_id")
        f.cli("issue", "start", issue)
        completed = detail(issue, "completed")
        assert completed["placement"]["agent"]["id"] == "alternate"
        [prompt] = f.read(f"run-{completed['run']['run_id']}.json")["inputs"]
        assert prompt["message"]["text"] == "saved prompt"

        idle = f.cli("issue", "create", "idle waiting", "idle", "--model", "fixture-worker")["issue_id"]
        waiting = detail(idle, "waiting")
        initial = f.read(f"run-{waiting['run']['run_id']}.json")
        f.cli("issue", "assign", idle, "switch-idle", "--agent", "alternate")
        recovered(idle, waiting, initial, agent="alternate")
        assert f.sql("SELECT status FROM tasks WHERE id=?", waiting["task_id"]) == [("cancelled",)]
        assert f.sql("SELECT state FROM runner_assignments WHERE task_id=?", waiting["task_id"]) == [("accepted",)]
        idle_task = waiting["task_id"]
        assert "attention" not in card(idle)

        waiting = f.cli("issue", "create", "failed while waiting", "fail-while-waiting", "--model", "fixture-worker")
        issue = waiting["issue_id"]
        original = detail(issue, "waiting")
        assert original["run"]["phase"]["outcome"] == "failed"
        initial = f.read(f"run-{original['run']['run_id']}.json")
        attention = f.read("failed while waiting-attention.json")["operation_id"]
        wait_for(lambda: overview(issue)["decisions"], bool)
        assert f.sql("SELECT id FROM attentions WHERE issue_id=?", issue) == [(attention,)]
        f.cli("issue", "answer", issue, attention, "Continue the original Task", "answer-failed-wait")
        final = detail(issue, "completed")
        assert final["task_id"] == original["task_id"]
        fresh = f.read(f"run-{final['run']['run_id']}.json")
        assert fresh["launch"] == "thread/start" and fresh["thread"] != initial["thread"]
        assert fresh["cwd"] == initial["cwd"] and fresh["marker_existed"]

        parked = f.cli("issue", "create", "parked failure", "park-me", "--model", "fixture-worker")
        issue = parked["issue_id"]
        old, initial, attention = failure(issue)
        f.cli("issue", "backlog", issue, "park-failure")
        assert "attention" not in card(issue)
        saved = f.cli("issue", "assign", issue, "parked-selection", "--agent", "alternate")
        assert saved["start_now"] is False and card(issue)["stage"] == "backlog"
        command = ("issue", "start", issue, "unpark-with-selection", "--agent", "alternate", "--category", "implementation")
        started = f.cli(*command)
        assert started["start_now"] and f.cli(*command) == started
        recovered(issue, old, initial, agent="alternate")

        f.cli("issue", "create", PARENT, "parent", "--category", "investigation")
        child = f.read("child.json")
        issue = child["issue_id"]
        f.read("child-switch.json")
        [(old_run,)] = f.sql("SELECT id FROM task_runs WHERE task_id=?", child["task_id"])
        old = f.read(f"run-{old_run}.json")
        recovered(issue, child, old, agent="alternate", prompt="parent switch instructions")
        assert not f.sql("SELECT 1 FROM attentions WHERE issue_id=?", issue)

        frontier = f.cli("issue", "create", "completed then failed", "frontier", "--model", "fixture-worker")
        issue = frontier["issue_id"]
        first_run = f.read("first-frontier-run.json")
        stopped_required = f.request(f"/api/v1/issues/{issue}/assign", {
            "operation_id": "too-early", "agent_id": "alternate",
        }, status=409)
        assert "stop or wait" in stopped_required["error"]
        f.cli("issue", "message", issue, "fail frontier", "queued-frontier")
        wait_for(lambda: f.sql("SELECT id FROM local_issue_inputs WHERE payload->'message'->>'text'='fail frontier'",
                               database="runner"), bool, timeout=30)
        f.gate("finish-first-frontier")
        failed, poisoned, attention = failure(issue)
        assert f.read(f"run-{first_run}.json")["thread"] == poisoned["thread"]
        f.cli("issue", "answer", issue, attention, "Retry the poisoned frontier", "frontier-answer")
        recovered(issue, failed, poisoned, answered=attention)

        poison = f.cli("issue", "create", POISONED, "poisoned-followup", "--model", "fixture-worker")["issue_id"]
        first = detail(poison, "completed")
        f.cli("issue", "message", poison, "poison the resumed thread", "poison-followup")
        failed = detail(poison, "waiting", first["task_id"])
        assert failed["run"]["phase"]["outcome"] == "failed"
        assert failed["run"]["thread_id"] == first["run"]["thread_id"]
        assert failed["run"]["turn_id"] != first["run"]["turn_id"]
        poisoned = f.read(f"run-{failed['run']['run_id']}.json")
        f.cli("issue", "assign", poison, "poison-to-peer", "--agent", "alternate")
        recovered(poison, failed, poisoned, agent="alternate")
        peer = detail(poison, "completed", failed["task_id"])

        parent = f.cli("issue", "create", POST_RETIREMENT, "retirement-parent", "--model", "fixture-worker")["issue_id"]
        original = detail(parent, "completed")
        assert original["issue_state"] == "closed"
        original_frame = f.read(f"run-{original['run']['run_id']}.json")
        old_child = f.read("old-runner-child.json")["issue_id"]
        old_child_task = detail(old_child, "completed")

        # The idle Stop proof is still acknowledged by the predecessor's
        # drain. No historical execution is copied to the replacement DB.
        replace_and_retire("demo-runner", original_runner, "replacement")
        assert f.sql("SELECT proof->'context'->>'phase' FROM runner_handoff_proofs "
                     "WHERE predecessor='demo-runner' AND proof->>'task_id'=?", idle_task) == [("finished",)]
        assert not f.sql("SELECT id FROM local_runs", database="replacement")
        f.cli("issue", "assign", poison, "poison-back-to-worker", "--agent", "worker")
        clean = recovered(poison, peer, poisoned)
        assert clean["placement"]["runner_id"] == "replacement"
        assert not f.sql("SELECT 1 FROM runner_assignments WHERE task_id=? "
                         "AND json_array_length(contract->'followup'->'native_candidates') > 0", clean["task"])

        # Reassign a closed Issue whose old tree binding now points to the
        # replacement. A new turn and two child admissions must stay on C.
        assert f.sql("SELECT runner_id FROM handoff_roots WHERE root_id=?", parent) == [("replacement",)]
        f.cli("issue", "assign", parent, "post-retirement-switch", "--agent", "alternate")
        rebound = recovered(parent, original, original_frame, agent="alternate")
        assert rebound["placement"]["runner_id"] == "alternate"
        f.cli("issue", "message", parent, "Continue with the reassigned Owner", "reassigned-owner-followup")
        followup = detail(parent, "completed", rebound["task"])
        assert followup["placement"]["runner_id"] == "alternate"
        f.cli("issue", "message", parent, "delegate on the reassigned Runner", "post-retirement-followup")
        continued = detail(parent, "waiting", followup["task_id"])
        assert continued["placement"]["runner_id"] == "alternate"
        children = [f.read(f"{title}.json")["issue_id"] for title in (NEW_CHILD, UNPINNED_CHILD)]
        to_continue = []
        for child in children:
            done = detail(child, "completed")
            assert done["placement"]["runner_id"] == "alternate"
            to_continue.append((child, done["task_id"]))

        # C's own replacement chain is independent of the tree's A -> B binding.
        replace_and_retire("alternate", alternate_runner, "alternate-next")
        for child, previous in [*to_continue, (old_child, old_child_task["task_id"])]:
            f.cli("issue", "message", child, "Continue on the bound Runner", f"continue-{child}")
            expected = "replacement" if child == old_child else "alternate-next"
            assert detail(child, "completed", previous)["placement"]["runner_id"] == expected
        assert f.sql("SELECT runner_id FROM handoff_roots WHERE root_id=?", parent) == [("replacement",)]

    print("PASS post-start failure Attention in Feishu, Issue and Main Chat, clean same-workspace retry, "
          "CLI/Router/Parent switch, cross-Host denial, recorded and idle wait reassignment")
    print("PASS superseded Stop drains and retires, poisoned cross-Task frontier starts fresh on replacement, "
          "reassigned follow-ups and children use their own replacement chain")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("server", "cli", "runner"):
        parser.add_argument(name, type=lambda p: Path(p).resolve())
    with tempfile.TemporaryDirectory(prefix="tend-failed-run-") as temp, fixture_process_lifetime() as pass_fds:
        exercise(parser.parse_args(), Path(temp), pass_fds)
