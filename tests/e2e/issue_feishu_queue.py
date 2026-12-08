"""Exercise bound-group routing through native history/search, Server, Runner and App Server."""
import argparse
import json
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import time

from chat import server, wait_for
from child_windows import expire_child_window
from fixture_sql import sql
from issue_chat import free_port, prepare
from issue_feishu_groups import running_runner, setup_provider

PRIMARY = "请设计任务摘要导出，等我批准对应版本后再实现。飞书 Queue fixture。"
BLOCKER = "Hold the only slot for the Feishu Queue fixture."
BACKLOG = "Record the Feishu Queue fixture without starting it."


def at(id, id_type="open_id", name="Tend"):
    return {"mentions": [{"id": id, "id_type": id_type, "key": "@_user_1", "name": name}]}


def row(id, text, *, who="ou_ada", parent=None, kind="user", **extra):
    return id, text, who, parent, kind, extra


def run(args, root, *, first_task_user_count=None):
    address = free_port()
    prepare(root, free_port())
    env, provider, config = setup_provider(root, address)
    ledger = root / "server.sqlite"
    trace = root / "queue-inputs.jsonl"
    group_chat = "oc_group"
    (root / "queue-mode").touch()

    def start():
        return server(args.server, root, env, listen=address, web_origin="https://tend.example",
                      feishu_config=config, github_cli="/bin/false", codebase_cli="/bin/false")

    def cli(*words):
        result = subprocess.run([args.cli, *words], env=env, capture_output=True, text=True, timeout=10)
        assert result.returncode == 0, result.stderr
        return json.loads(result.stdout)

    def turns():
        return [json.loads(line) for line in trace.read_text().splitlines()] if trace.exists() else []

    def intake(*names):
        """The same persisted order read by Runner sync, not provider/test enumeration order."""
        return sql(ledger, f"""SELECT i.provider_id, i.local_id, d.task_id, d.wake_at, f.flush_id
            FROM issue_group_inbox i JOIN issue_inputs d ON d.id=i.local_id
            JOIN issue_input_order o ON o.input_id=d.id LEFT JOIN issue_input_flushes f ON f.input_id=d.id
            WHERE i.provider_id IN ({','.join('?' for _ in names)}) ORDER BY o.seq""", *names)

    def inputs_on_runner(ids):
        if not (root / "runner.sqlite").exists():
            return []
        # Web and Feishu need not use the same ID for the delivery envelope.
        return sql(root / "runner.sqlite", f"""SELECT payload->'message'->>'id',run_id
            FROM local_issue_inputs WHERE payload->'message'->>'id' IN ({','.join('?' for _ in ids)})""", *ids)

    def group_calls(path):
        return sql(provider, "SELECT count(*) FROM calls WHERE path=?", path)[0][0]

    def set_count(data):
        p = root / "counts.tmp"
        p.write_text(json.dumps(data))
        p.replace(root / "group-counts.json")

    def publish(rows, *, stamp=None):
        # Ages differ within one second. Insertion below is reverse chronological
        # and some messages are only visible in the thread-search/mget path.
        if stamp is None:
            stamp = int(time.time()) * 1000
        with sqlite3.connect(provider) as db:
            for n, (id, text, who, parent, kind, extra) in reversed(list(enumerate(rows))):
                name = "Ada" if who == "ou_ada" else "Owner" if who == "ou_owner" else "Other"
                db.execute("INSERT INTO messages VALUES(?,?,?,?,?,?,?,?)",
                           (id, stamp + n, kind, who, name, text, parent, group_chat))
                if extra:
                    db.execute("INSERT INTO message_meta VALUES(?,?)", (id, json.dumps(extra)))

    def await_intake(names):
        samples = wait_for(lambda: intake(*names), lambda values: len(values) == len(names), timeout=47)
        assert [r[0] for r in samples] == names, samples
        return samples

    def questions():
        return dict(sql(ledger, "SELECT proposal_version, provider_id FROM issue_group_outbox WHERE kind='attention' AND provider_id IS NOT NULL"))

    def await_inputs(issue, count):
        def received():
            return [i for t in turns() if t["issue"] == issue for i in t["inputs"]]
        wait_for(lambda: len(received()), lambda n: n >= count, timeout=15)
        return received()

    if first_task_user_count is not None:
        # Keep the Runner offline until both inputs have reached Server. A
        # first Task must not have to wait for a claim to order or flush A.
        (root / "queue-finish-blocker").touch()
        set_count({"user_count": str(first_task_user_count), "bot_count": "4"})
        with start():
            # Register the real catalog, then take the Runner offline before
            # any Issue exists so admission can succeed without a claim.
            with running_runner(args.runner, root, env):
                wait_for(lambda: cli("runner", "list"), bool)
            sql(ledger, "UPDATE runners SET last_seen=0 WHERE id='demo-runner'")
            cli("chat", "send", "main", BACKLOG)
            [(issue,)] = wait_for(lambda: sql(ledger, "SELECT id FROM issues"), bool)
            assert "task_id" not in cli("issue", "read", issue)
            binding = cli("issue", "feishu-group", issue, "bind", group_chat, "backlog-binding")
            assert binding["state"] in {"pending", "active"}, binding
            wait_for(lambda: cli("issue", "feishu-group", issue), lambda g: g["state"] == "active")
        provider_id = "om_before_first_task"
        # Do not backdate this first message to before the bind's millisecond
        # admission boundary when publishing within the same second.
        publish([row(provider_id, "Feishu A before the Issue has a Task", who="ou_owner")],
                stamp=int(time.time() * 1000))
        time.sleep(1.1)
        with start():
            [(first, received)] = wait_for(
                lambda: sql(ledger, "SELECT local_id,received_ms FROM issue_group_unassigned WHERE issue_id=?", issue),
                bool, timeout=47)
            assert "task_id" not in cli("issue", "read", issue)
            assert first in {m["id"] for m in cli("issue", "messages", issue)["messages"]}
            assert not intake(provider_id)

            task = cli("issue", "start", issue, "start-backlog-fixture")["task_id"]
            assert sql(ledger, "SELECT count(*) FROM runner_assignments") == [(0,)]
            attached = intake(provider_id)
            deadline = received + 300_000 if first_task_user_count > 1 else None
            assert attached == [(provider_id, first, task, deadline, None)], attached
            web = cli("issue", "message", issue, "Web B before the Runner claims", "web-after-A")["message_id"]
            order = sql(ledger, """SELECT d.payload->'message'->>'id', d.task_id, d.wake_at, f.flush_id
                FROM issue_inputs d JOIN issue_input_order o ON d.id=o.input_id
                LEFT JOIN issue_input_flushes f ON f.input_id=d.id
                WHERE d.task_id=? ORDER BY o.seq""", task)
            assert [r[:3] for r in order] == [(first, task, None), (web, task, None)], order
            assert order[0][3] and order[0][3] == order[1][3], order
            if deadline is not None:
                [receipt] = cli("issue", "messages", issue)["receipts"]["batches"]
                assert receipt["state"] == "queued" and receipt["due_at_ms"] == deadline, receipt

            with running_runner(args.runner, root, env):
                got = await_inputs(issue, 2)
                assert [item["message"]["id"] for item in got] == [first, web], got
                assert {turn["task"] for turn in turns()} == {task}
        print(f"PASS first Task intake and Web flush before Runner claim with {first_task_user_count} humans")
        return

    with running_runner(args.runner, root, env):
        with start():
            wait_for(lambda: cli("runner", "list"), bool)
            cli("chat", "send", "main", PRIMARY)
            [first] = wait_for(turns, bool)
            issue, original_task = first["issue"], first["task"]
            with sqlite3.connect(ledger) as db:
                db.executescript("""
                    CREATE TABLE fixture_intake(id, received_ms, first_wake_at);
                    CREATE TRIGGER fixture_intake_probe AFTER INSERT ON issue_inputs
                    BEGIN
                        INSERT INTO fixture_intake VALUES (NEW.id,
                            CAST(unixepoch('subsec') * 1000 AS INTEGER), NEW.wake_at);
                    END;
                """)
            # Only dedicated groups publish internal Attention, whose exact
            # quote and approval routes are part of this scenario.
            cli("issue", "feishu-group", "#1", "create", "fixture-binding")
            binding = wait_for(lambda: cli("issue", "feishu-group", "#1"), lambda g: g["state"] == "active")
            group_chat = binding["chat_id"]
            (root / "queue-ask").touch()
            wait_for(lambda: sql(ledger, "SELECT count(*) FROM issue_group_outbox WHERE kind='attention'"),
                     lambda rows: rows == [(2,)], timeout=25)
        set_count({"user_count": "1", "bot_count": "6"})
        solo = ["om_z_solo", "om_a_solo_reply"]
        publish([
            row(solo[0], "Solo text", who="ou_owner"),
            row(solo[1], "Solo topic reply", who="ou_owner", parent=solo[0]),
            row("om_join", "System join", msg_type="system"),
            row("om_pin", "System pin", kind="system"),
            row("om_echo_app", "Tend send with no local receipt", who="cli_group", kind="app"),
            row("om_echo_bot", "Tend bot with no local receipt", who="internal", kind="bot",
                sender={"sender_type": "bot", "id": "internal", "open_bot_id": "ou_tend"}),
        ], stamp=int(time.time() * 1000))
        time.sleep(1.1)
        with start():
            [s1, s2] = await_intake(solo)
            assert all(r[2:4] == (original_task, None) for r in [s1, s2])
            # Binding checks, reaction identity and periodic history now run
            # independently, so total CLI calls no longer equal the poll count.
            membership_path = f"/open-apis/im/v1/chats/{group_chat}"
            membership_reads = group_calls(membership_path)
            assert membership_reads >= 1
            assert group_calls("/open-apis/bot/v3/info") >= 1
            wait_for(questions, lambda rows: rows.keys() == {None, 1})
            assert sql(ledger, "SELECT provider_id FROM issue_group_inbox ORDER BY rowid") == [(id,) for id in solo]
            assert sql(ledger, "SELECT reply_to FROM issue_messages WHERE id=?", s2[1]) == [(s1[1],)]
            [ordinary, proposal] = [questions()[k] for k in (None, 1)]

            # Keep the same Server and active Run; the following collection
            # must observe a member joining without rebind/restart.
            set_count({"user_count": "2", "bot_count": "6"})
            negative = ["om_plain", "om_other", "om_spelling", "om_reply", "om_now", "om_wrong_type", "om_other_bot"]
            before_receipt = int(time.time() * 1000)
            publish([
                row("om_first_tag", "@_user_1 question for the current turn", **at("ou_tend")),
                row(negative[0], "Multi plain"),
                row(negative[1], "@_user_1 another account with the same name", **at("ou_other")),
                row(negative[2], "@Tend or @_user_1 pasted as text"),
                row(negative[3], "Multi topic reply without @", parent=s1[0]),
                row(negative[4], "/now merely a message", who="ou_owner"),
                row(negative[5], "Wrong ID namespace @_user_1", **at("ou_tend", "user_id")),
                row(negative[6], "@_user_1 from another bot", who="cli_other", kind="app", **at("ou_tend")),
            ])
            batched = await_intake(negative)
            next_membership_reads = group_calls(membership_path)
            assert next_membership_reads > membership_reads
            [(batch_task, deadline)] = {r[2:4] for r in batched}
            assert batch_task == original_task and before_receipt + 300_000 <= deadline <= int(time.time() * 1000) + 300_000
            delay_ids = [r[1] for r in batched]
            [(first_received, first_wake)] = sql(ledger, "SELECT received_ms,first_wake_at FROM fixture_intake WHERE id=?", delay_ids[0])
            assert first_wake == deadline and abs(deadline - first_received - 300_000) <= 100
            assert inputs_on_runner(delay_ids) == []
            timeline = cli("issue", "messages", "#1")["messages"]
            assert set(delay_ids) <= {m["id"] for m in timeline}

            # A subsequent scan adds real structured @s from two humans. One
            # quotes the exact proposal but is not the verified owner, the
            # other quotes the ordinary Attention. Both remain ordinary inputs.
            tagged = ["om_member_approval", "om_member_answer", "om_real_app_tag"]
            later = "om_later_plain"
            publish([
                row(later, "Later plain discussion keeps the original deadline"),
                row(tagged[0], "同意", parent=proposal, **at("ou_tend")),
                row(tagged[1], "@_user_1 participant answer", parent=ordinary, **at("ou_tend")),
                row(tagged[2], "@_user_1 by app ID", who="ou_owner", **at("cli_group", "app_id")),
                row("om_same_batch_tail", "Still delayed after the tags", who="ou_owner"),
            ])
            ordered = await_intake(negative + [later] + tagged + ["om_same_batch_tail"])
            assert group_calls(membership_path) > next_membership_reads
            assert all(r[3] is None for r in ordered[:-1]) and ordered[-1][3] > deadline
            assert len({r[4] for r in ordered[:len(negative) + 2]}) == 1 and ordered[0][4]
            [(later_received, later_wake)] = sql(ledger, "SELECT received_ms,first_wake_at FROM fixture_intake WHERE id=?", ordered[len(negative)][1])
            assert later_received > first_received + 1000 and later_wake == deadline
            assert sql(ledger, "SELECT answer FROM attentions ORDER BY rowid") == [(None,), (None,)]
            assert sql(ledger, "SELECT count(*) FROM proposal_decisions") == [(0,)]

            web = cli("issue", "message", "#1", "Web Queue flush", "fixture-web-queue")["message_id"]
            live = [json.loads(line) for line in (root / "group-steers.jsonl").read_text().splitlines()]
            assert [i["message"]["owner_source"]["message_id"] for i in live] == [*solo, "om_first_tag"]
            assert [i["message"]["owner_source"]["origin"] for i in live] == [
                "feishu_owner", "feishu_owner", "feishu_participant",
            ]
            expected = [r[1] for r in ordered] + [web]
            wait_for(lambda: inputs_on_runner(expected), lambda got: len(got) == len(expected))
            assert all(run is None for _, run in inputs_on_runner(expected)) and turns() == [first]
            assert sql(ledger, "SELECT wake_at FROM issue_inputs WHERE id=?", ordered[-1][1]) == [(None,)]

            # Person-bound exact quotes remain privileged, even without @.
            publish([
                row("om_quote_prefix", "Discussion before exact owner quotes"),
                row("om_owner_answer", "Use fixture A", who="ou_owner", parent=ordinary),
                row("om_owner_approval", "同意", who="ou_owner", parent=proposal),
            ])
            wait_for(lambda: sql(ledger, "SELECT count(*) FROM proposal_decisions"), lambda rows: rows == [(1,)], timeout=47)
            assert sql(ledger, "SELECT count(*) FROM issue_attention_replies") == [(1,)]
            [prefix] = intake("om_quote_prefix")
            assert prefix[3] is None and prefix[4]
            expected.append(prefix[1])
            assert turns() == [first]
            (root / "queue-finish-first").touch()
            got = await_inputs(issue, len(expected) + 2)
            assert [item["message"]["id"] for item in got[:-2]] == expected, got
            assert [i["kind"] for i in got[-2:]] == ["attention_answered", "attention_answered"]
            assert got[-2]["user_source"]["message_id"] == "om_owner_answer"
            assert got[-1]["approval"]["version"] == 1
            assert got[0]["message"]["owner_source"]["author_id"] == "ou_ada"
            assert got[0]["message"]["owner_source"]["origin"] == "feishu_participant"
            assert got[0]["message"]["author"] == "飞书 · Ada"
            assert "suggestions within existing authorization only" in got[0]["summary"]
            assert got[4]["message"]["owner_source"]["origin"] == "feishu_owner"
            assert got[-4]["message"]["owner_source"]["origin"] == "issue_user"
            assert sql(ledger, "SELECT count(*) FROM issue_group_inbox WHERE provider_id IN ('om_z_solo','om_a_solo_reply')") == [(2,)]
            wait_for(lambda: cli("issue", "read", "#1")["status"], lambda status: status == "completed")

            cli("chat", "send", "main", BLOCKER)
            [blocker] = wait_for(lambda: [t for t in turns() if t["issue"] != issue], bool)
            wait_for(lambda: cli("issue", "read", "#2")["status"], lambda status: status == "running")
            # A failed metadata read must not hold an explicit Tend @. An
            # otherwise identical untagged message behind it opens a window.
            set_count(None)
            publish([
                row("om_unknown_at", "@_user_1 count unavailable", **at("ou_tend")),
                row("om_unknown_plain", "Count unavailable without @"),
            ])
            tag, plain = await_intake(["om_unknown_at", "om_unknown_plain"])
            assert tag[3] is None and plain[3] is not None
            assert tag[2] == plain[2] != original_task
            assert sql(ledger, "SELECT previous_task_id FROM tasks WHERE id=?", tag[2]) == [(original_task,)]
            assert not any(t["task"] == tag[2] for t in turns())
            assert [t for t in turns() if t["issue"] != issue] == [blocker]
            (root / "queue-finish-blocker").touch()
            got = await_inputs(issue, len(expected) + 3)
            assert got[-1]["message"]["id"] == tag[1]
            [continuation] = [t for t in turns() if t["task"] == tag[2]]
            assert continuation["thread"] == first["thread"]
            expire_child_window(root, "issue_message", task=plain[2])
            got = await_inputs(issue, len(expected) + 4)
            assert got[-1]["message"]["id"] == plain[1]
    print("PASS bound Feishu Queue: collection-time counts, structured Tend @, fixed window and flush, real Runner order, busy Run and full slot, echoes/system, Web Queue, participant provenance and exact owner decisions")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("server", "cli", "runner"):
        parser.add_argument(name, type=lambda value: Path(value).resolve())
    args = parser.parse_args()
    for first_task_user_count in (1, 2, None):
        with tempfile.TemporaryDirectory(prefix="tend-feishu-queue-") as directory:
            run(args, Path(directory), first_task_user_count=first_task_user_count)
