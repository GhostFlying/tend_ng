"""Exercise all Tend meter producers, restart, historical overlap and the actual global screen."""
import argparse
from contextlib import ExitStack
from decimal import Decimal
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import time

from chat import lose_first_response, server, wait_for
from issue_chat import TESTS, WEB, free_port, prepare
from issue_token_usage import runner_process
from uuid import uuid4


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for binary in ("server", "cli", "runner"):
        parser.add_argument(binary, type=lambda path: Path(path).resolve())
    parser.add_argument("--legacy-runner", type=lambda path: Path(path).resolve())
    parser.add_argument("--screenshots", type=lambda path: Path(path).resolve())
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="tend-system-usage-") as temp:
        run(args, Path(temp))


def run(args, root):
    addr = free_port()
    prepare(root, free_port())
    discussion_home, assessor_home, assessor_cwd, router_home, runner_home = (
        root / name for name in ("discussion-home", "assessor-home",
                                "assessor-cwd", "router-home", "runner-home"))
    for path in (discussion_home, assessor_home, assessor_cwd, router_home, runner_home):
        path.mkdir()
    for path in (root, assessor_home):
        (path / "system-meter-fixture").touch()

    def install(name, source):
        file = root / name
        file.write_text(f"#!{sys.executable}\n" + (TESTS / "fixtures" / source).read_text())
        file.chmod(0o700)
        return str(file)

    feishu = root / "feishu.json"
    feishu.write_text(json.dumps({
        "owner_open_id": "ou_fixture_owner", "profile": "fixture-user",
        "cli": install("lark-fixture", "feishu_board_cli.py"),
        "agent": {"id": "FeishuFixture", "program": install("assessor-app", "feishu_board_app.py"),
                  "home": str(assessor_home), "cwd": str(assessor_cwd)},
    }))
    date = int(time.time())
    (root / "feishu-scenario.json").write_text(json.dumps({"mode": "empty", "at": date}))
    env = {**os.environ, "CODEX_HOME": str(router_home), "TEND_TOKEN": "isolated-system-usage",
           "TEND_URL": f"http://{addr}"}
    options = dict(listen=addr, feishu_config=feishu,
                   web_dir=WEB / "dist" if args.screenshots else None)
    command = [args.runner, "--config", root / "runner.json", "--db", root / "runner.sqlite",
               "--app-server", sys.executable, TESTS / "fixtures/system_meter_runner.py"]
    runner_env = {**env, "CODEX_HOME": str(runner_home)}

    def cli(*words):
        result = subprocess.run([args.cli, *words], env=env, text=True, capture_output=True, timeout=15)
        assert result.returncode == 0, result.stderr
        return json.loads(result.stdout)

    def overview():
        return cli("token-usage", "overview")

    def sources():
        return {row["source"]: row for row in overview()["sources"]}

    def speak(chat, text):
        msg = cli("chat", "send", chat, text)["message_id"]
        rows = wait_for(lambda: cli("chat", "read", chat)["messages"],
                        lambda rows: any(row["reply_to"] == msg for row in rows))
        return next(row for row in rows if row["id"] == msg)

    def sql(statement, *params):
        with sqlite3.connect(root / "server.sqlite", timeout=5) as conn:
            return conn.execute(statement, params).fetchall()

    def requests(source):
        return sources()[source]["usage"]["reported_requests"]

    def job(job_id):
        receipt = cli("token-usage", "backfill", "--all", "--job", job_id)
        assert receipt["job"]["job_id"] == job_id
        return wait_for(lambda: cli("token-usage", "status", job_id),
                        lambda result: result["state"].startswith("finished"))

    # A settled pre-upgrade Discussion with its original attempt and rollout.
    # Seed the released baseline so the real Server upgrades it on first open.
    legacy_thread, legacy_turn = str(uuid4()), str(uuid4())
    (discussion_home / "sessions").mkdir()
    original_rollout = discussion_home / "sessions" / f"rollout-2026-01-02T03-04-05-{legacy_thread}.jsonl"
    original_rollout.write_text("".join(json.dumps(row) + "\n" for row in [
        {"type":"session_meta", "payload":{"id":legacy_thread}},
        {"type":"turn_context", "payload":{"turn_id":legacy_turn,"model":"gpt-6.2-sol"}},
        {"type":"token_usage_record", "payload":{"thread_id":legacy_thread,"turn_id":legacy_turn,
         "response_id":"historical-discussion-response","thread_token_usage":{"total_tokens":40},"usage":{"input_tokens":31,"output_tokens":9,"total_tokens":40}}},
    ]))
    with sqlite3.connect(root / "server.sqlite") as old:
        baseline = TESTS.parent / "crates/tend-server/src/store/baseline_v97.sql"
        old.executescript(baseline.read_text())
        old.execute("PRAGMA user_version=97")
        old.execute("INSERT INTO discussions(chat_id,operation_id,creation,title) VALUES('legacy','legacy-create','{}','Historical')")
        source = old.execute("INSERT INTO chat_messages(id,chat_id,text,operation_id) VALUES('legacy-message','legacy','Historical owner question','legacy-op')").lastrowid
        seq = old.execute("INSERT INTO router_inputs(chat_id,message_seq,outcome) VALUES('legacy',?,'completed')", (source,)).lastrowid
        old.execute("INSERT INTO router_attempts(seq,number,id,thread_id,turn_id) VALUES(?,1,'legacy-attempt',?,?)",
                    (seq,legacy_thread,legacy_turn))
        old.execute("INSERT INTO token_agent_attempts(id,source,thread,turn,rollout) VALUES('legacy-attempt','discussion',?,?,?)",
                    (legacy_thread,legacy_turn,str(original_rollout)))
        old.execute("INSERT INTO token_agent_turns(thread,turn,source,attempt,observed,legacy) VALUES(?,?,'discussion','legacy-attempt',1,0)",
                    (legacy_thread,legacy_turn))
    history_sql = "SELECT * FROM token_agent_attempts WHERE source='discussion'"
    old_attempts = sql(history_sql)

    with lose_first_response(addr, drop_when=lambda _: False,
                             hold_response=lambda _, reply: bool(reply.get("token_backfill"))) as (proxy, posted), \
            ExitStack() as runners:
        runners.enter_context(runner_process(command, {**runner_env, "TEND_URL": f"http://{proxy}"}, root))
        with server(args.server, root, env, **options):
            wait_for(lambda: cli("feishu-suggestions", "list")["scan"]["phase"], lambda state: state == "idle")
            assert requests("feishu") == 0, "the mechanical scan did not run a model"
            speak("main", "Hello, Tend.")
            speak("main", "Next input.")
            assert requests("router") == 2
            router = sources()["router"]["usage"]
            models = {model["model"]: model for model in router["models"]}
            assert set(models) == {"gpt-6.2-sol", "gpt-6.2-astra"}, router
            assert models["gpt-6.2-sol"]["selected_model_requests"] == 1
            assert models["gpt-6.2-astra"]["response_model_requests"] == 1
            # The unclassified input remainder uses the ordinary input rate.
            assert models["gpt-6.2-sol"]["estimate"] == {"usd": "0.001642", "partial": True, "unpriced_requests": 0}
            assert models["gpt-6.2-astra"]["estimate"] == {"usd": "0.00656", "partial": True, "unpriced_requests": 0}
            assert router["estimate"] == {"usd": "0.008202", "partial": True, "unpriced_requests": 0}
            if args.screenshots:
                subprocess.run(
                    ["node", "tests/system-agent-token-usage.mjs", "2"],
                    cwd=WEB, env={**env, "TEND_SCREENSHOTS": str(args.screenshots)}, check=True, timeout=45)
            [(same_thread, num_turns, num_keys)] = sql(
                "SELECT count(DISTINCT thread),count(DISTINCT turn),count(DISTINCT response) FROM token_agent_requests")
            assert (same_thread, num_turns, num_keys) == (1, 2, 1)

            wait_for(lambda: cli("runner", "list"), bool)
            [issue] = speak("main", "Dispatch from Chat.")["issue_ids"]
            wait_for(lambda: requests("runner"), lambda n: n == 4)
            wait_for(lambda: any(reply.get("token_backfill") for _, _, reply in posted), bool)
            assert [row["model"] for row in sources()["runner"]["usage"]["models"]] == [None]
            [(run_id, job_id, state)] = sql("SELECT run_id, job_id, state FROM token_backfill_items")
            assert job_id == f"stop:{run_id}" and state == "pending"
            runners.close()
            [(root_thread,)] = sql("SELECT thread_id FROM token_runs WHERE run_id=?", run_id)
            [shared] = list(runner_home.rglob(f"rollout-*-{root_thread}.jsonl"))
            with shared.open("a") as output:
                output.write('{"type":"turn_context","payload":{"turn_id":"later","model":"other"}}\n{"type":"response_')
            runners.enter_context(runner_process(command, runner_env, root))
            finished = wait_for(lambda: cli("token-usage", "status", job_id),
                                lambda row: row["state"].startswith("finished"))
            [item] = finished["runs"]
            assert (item["run_id"], item["state"], item["native_keys"]) == (run_id, "active_prefix", 4), item
            with shared.open("a") as output:
                output.write('item","payload":{}}\n')
            [conflict] = [entry for entry in cli("token-usage", "audit", f"stop:{run_id}")["entries"]
                          if entry["response_id"] == "conflicted-only"]
            assert conflict["thread_id"] != root_thread and conflict["root_thread_id"] == root_thread, conflict
            assert conflict["evidence"]["model_conflict"]["source"] == "response_conflict", conflict
            original = cli("issue", "token-usage", issue)
            direct = original["direct"]
            for field, count in (("total_tokens", 10042), ("input_tokens", 9972), ("cached_input_tokens", 304),
                                 ("cache_write_input_tokens", 77), ("output_tokens", 70), ("reasoning_output_tokens", 26)):
                assert direct[field] == {"tokens": str(count), "reported_requests": 4}, direct
            assert direct["reported_requests"] == 5
            models = {row["model"]: row for row in direct["models"]}
            assert set(models) == {None, "gpt-6.2-sol", "gpt-6.2-astra"}, models
            for model, count, tokens, usd in (("gpt-6.2-sol", 1, 8000, "0.0159825"),
                                              ("gpt-6.2-astra", 2, 2000, "0.01586")):
                row = models[model]
                assert row["reported_requests"] == row["selected_model_requests"] == count, row
                for field, units in (("total_tokens", tokens), ("input_tokens", tokens - 20 * count),
                                     ("cached_input_tokens", 100 * count), ("cache_write_input_tokens", 25 * count),
                                     ("output_tokens", 20 * count), ("reasoning_output_tokens", 7 * count)):
                    assert row[field] == {"tokens": str(units), "reported_requests": count}, row
                assert row["estimate"] == {"usd": usd, "partial": False, "unpriced_requests": 0}, row
            assert models[None]["reported_requests"] == 2 and models[None]["estimate"]["usd"] is None
            assert models[None]["total_tokens"] == {"tokens": "42", "reported_requests": 1}
            assert direct["estimate"] == {"usd": "0.0318425", "partial": True, "unpriced_requests": 2}, direct
            assert sql("SELECT count(DISTINCT thread_id), count(DISTINCT turn_id), count(DISTINCT response_id) FROM token_requests") == [(2, 3, 3)]
            [(task,)] = sql("SELECT task_id FROM task_runs WHERE id=?", run_id)
            subprocess.run([*command[:5], "--reconcile", task], env=runner_env, check=True, timeout=15)
            assert sql("SELECT id FROM token_backfill_jobs") == [(job_id,)]
            assert cli("issue", "token-usage", issue) == original

            assert sql(history_sql) == old_attempts
            assert sql("SELECT text FROM chat_messages WHERE id='legacy-message'") == [("Historical owner question",)]
            assert not sql("SELECT name FROM sqlite_schema WHERE name='discussions'")
            assert requests("discussion") == 0

            # Only the isolated fixture clock is advanced. All four @ messages
            # occur after the start of this inbox generation.
            date = int(time.time())
            sql("UPDATE feishu_board_epoch SET cutover=?", date - 120)
            sql("UPDATE feishu_scan SET checkpoint_at=?, last_success_at=?", date - 120, date - 120)
            scenario = root / "next-feishu.json"
            scenario.write_text(json.dumps({"mode": "recover", "at": date}))
            scenario.replace(root / "feishu-scenario.json")
            cli("feishu-suggestions", "sync")
            wait_for(lambda: requests("feishu"), lambda n: n == 4)
            models = sources()["feishu"]["usage"]["models"]
            assert models[0]["model"] == "fixture-confirmed-model" and models[0]["selected_model_requests"] == 4
            assert sources()["feishu"]["usage"]["estimate"]["usd"] is None
            assert sql("SELECT DISTINCT selected_model,codex_home FROM token_feishu_attempt_launch") == [
                ("fixture-confirmed-model", str(assessor_home / ".codex-ark"))]
            wait_for(lambda: sql("SELECT count(*) FROM token_feishu_attempt_launch "
                                 "WHERE turn_completed=1 AND turn_sent_ms > 0"),
                     lambda rows: rows == [(4,)])
            assert sql("""SELECT count(*) FROM token_feishu_attempt_launch f
                          JOIN token_agent_turns t ON f.attempt=t.attempt
                          JOIN token_agent_requests q USING(thread,turn)
                          WHERE json_extract(q.meter, '$.occurrence.millis') >= f.turn_sent_ms
                            AND json_type(q.meter, '$.occurrence.start_source') IS NULL""") == [(4,)]

            # A completed native turn whose startup reply was dropped is
            # recoverable, but its queued meter must not be guessed live.
            before_recovery = requests("router")
            speak("main", "Recover this reply.")
            assert requests("router") == before_recovery
            initial = overview()

        # Remove real, correctly located Feishu fixture rollouts. A missing
        # original must not remove any usage already saved by live metering.
        feishu_rollouts = list((assessor_home / ".codex-ark" / "sessions").glob("rollout-*.jsonl"))
        assert len(feishu_rollouts) == 4
        for path in feishu_rollouts:
            path.unlink()
        replacement = {**env, "CODEX_HOME": str(root / "replacement-router-home")}
        with server(args.server, root, replacement, **options):
            assert overview() == initial
            # The existing attempts retain their old absolute paths after the
            # service is reconfigured. Even a readable bound file must obey
            # the original home's layout before any response can enter usage.
            sessions = router_home / "sessions"
            moved = root / "moved-router-sessions"
            sessions.rename(moved)
            sessions.symlink_to(moved, target_is_directory=True)
            blocked = job("system-history-linked-root")
            [router] = [row for row in blocked["server"] if row["source"] == "router"]
            assert (router["state"], router["detail"], router["native_keys"]) == (
                "gap", "source_unreadable", 0), router
            assert requests("router") == before_recovery
            sessions.unlink()
            moved.rename(sessions)

            archived = router_home / "archived_sessions"
            archived.symlink_to(sessions, target_is_directory=True)
            blocked = job("system-history-linked-sibling")
            [router] = [row for row in blocked["server"] if row["source"] == "router"]
            assert (router["state"], router["detail"], router["native_keys"]) == (
                "gap", "source_unreadable", 0), router
            assert requests("router") == before_recovery
            archived.unlink()

            receipt = job("system-history-first")
            rows = receipt["server"]
            assert any(r["source"] == "router" and r["state"] == "scanned" for r in rows), rows
            assert any(r["source"] == "feishu" and r["detail"] == "source_missing"
                       and r["attempts"] == 4 for r in rows), rows
            assert requests("feishu") == 4
            assert requests("router") == before_recovery + 1
            assert requests("discussion") == 1 and sql(history_sql) == old_attempts, (rows, sql(history_sql))
            assert any(r["source"] == "discussion" and r["state"] == "scanned" and r["native_keys"] == 1
                       for r in rows), rows
            assert sources()["discussion"]["responses_without_usage"] == 0
            assert sources()["discussion"]["usage"]["cache_write_input_tokens"] == {
                "tokens": None, "reported_requests": 0,
            }, "a normalized zero must not override explicitly missing provider fields"
            assert cli("issue", "token-usage", issue) == original, "Runner native child overlap adds no extra usage"
            assert receipt["counts"].get("scanned") == 1, receipt
            assert receipt["runs"][0]["native_keys"] == 4, receipt
            merged = overview()
            assert merged["total"]["reported_requests"] == sum(row["usage"]["reported_requests"] for row in merged["sources"])
            assert int(merged["total"]["total_tokens"]["tokens"]) == sum(
                int(row["usage"]["total_tokens"]["tokens"] or 0) for row in merged["sources"])
            for source in merged["sources"]:
                usage = source["usage"]
                assert usage["reported_requests"] == sum(row["reported_requests"] for row in usage["models"])
                assert int(usage["total_tokens"]["tokens"] or 0) == sum(
                    int(row["total_tokens"]["tokens"] or 0) for row in usage["models"])
                parts = [Decimal(row["estimate"]["usd"]) for row in usage["models"]
                         if row["estimate"]["usd"] is not None]
                assert (Decimal(usage["estimate"]["usd"]) if usage["estimate"]["usd"] is not None else None
                        ) == (sum(parts) if parts else None)
            sol = next(row for row in sources()["router"]["usage"]["models"] if row["model"] == "gpt-6.2-sol")
            assert sol["selected_model_requests"] > 0 and sol["response_model_requests"] > 0
            cli("token-usage", "rebuild", "--all")
            assert overview() == merged
            archived.mkdir()
            for path in sessions.glob("rollout-*.jsonl"):
                path.rename(archived / path.name)
            for job_id in ("system-history-first", "system-history-repeat"):
                repeated = job(job_id)
                assert any(row["source"] == "router" and row["state"] == "scanned"
                           and row["native_keys"] > 0 for row in repeated["server"]), repeated
                assert overview() == merged
            print("PASS bound Router history rejects linked session roots, recovers from the original home after config drift and archive, and never double counts")
    if args.legacy_runner:
        # Reuse only the local database and retained evidence of this isolated
        # fixture, with the actual pre-feature Runner attached to the new Server.
        with server(args.server, root, env, **options), runner_process(
            [args.legacy_runner, *command[1:]], runner_env, root
        ):
            [(run,)] = sql("SELECT run_id FROM token_runs")
            legacy = "history-with-baseline-reader"
            cli("token-usage", "backfill", "--run", run, "--job", legacy)
            result = wait_for(lambda: cli("token-usage", "status", legacy),
                              lambda status: status["state"].startswith("finished"))
            [row] = result["runs"]
            assert row["state"] == "gap" and row["gap"] == "child_reader_unsupported", result
            assert row["native_keys"] == 1 and overview() == merged
        print("PASS actual pre-feature Runner contributes only the root and explicitly reports missing child coverage")
    print("PASS source attribution, upstream identity/replay, same-thread turns, native children, Feishu privacy, persisted restart and full historical overlap")


if __name__ == "__main__":
    main()
