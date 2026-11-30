"""Verify Feishu scans, isolation, recovery and explicit transfers with local fixtures."""
import argparse
from datetime import datetime
import errno
import json
import os
from pathlib import Path
import selectors
import signal
import sqlite3
import subprocess
import sys
import tempfile
import time
from zoneinfo import ZoneInfo

from chat import lose_first_response, server, wait_for
from discussions import sql
from issue_chat import TESTS, WEB, free_port


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=lambda s: Path(s).resolve())
    parser.add_argument("cli", type=lambda s: Path(s).resolve())
    parser.add_argument("--screenshots", type=lambda s: Path(s).resolve())
    args = parser.parse_args()
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="tend-feishu-fixture-") as directory:
        run(args, Path(directory))
    if args.screenshots:
        with tempfile.TemporaryDirectory(prefix="tend-feishu-visual-") as directory:
            run(args, Path(directory), design=True)
    with tempfile.TemporaryDirectory(prefix="tend-feishu-continuity-") as directory:
        run(args, Path(directory), continuity=True)
    with tempfile.TemporaryDirectory(prefix="tend-feishu-rule-races-") as directory:
        run(args, Path(directory), rule_races=True)
    if sys.platform == "linux":
        for stop in (signal.SIGTERM, signal.SIGKILL):
            with tempfile.TemporaryDirectory(prefix="tend-feishu-provider-stop-") as directory:
                run(args, Path(directory), provider_shutdown=stop)


def run(args, root, *, rule_races=False, provider_shutdown=None, design=False, continuity=False):
    at = int(time.time())
    address = free_port()
    env = {**os.environ, "CODEX_HOME": str(root / "fixture-codex"), "TEND_TOKEN": "test-only-feishu", "TEND_URL": f"http://{address}"}
    db = root / "server.sqlite"
    (root / "assessor-home").mkdir()
    (root / "assessor-cwd").mkdir()
    if not (rule_races or provider_shutdown):
        (root / "assessor-home" / "inbox-meter-fixture").touch()
    (root / "discussion-home").mkdir()
    (root / "discussion-cwd").mkdir()
    (root / "discussion-home" / "synthetic-key").write_text("configured-discussion-key\n")

    def executable(out, source):
        path = root / out
        path.write_text(f"#!{sys.executable}\n" + (TESTS / "fixtures" / source).read_text())
        path.chmod(0o700)
        return path

    lark = executable("lark-fixture", "feishu_cli.py")
    # The test fixture has the real default program name so model/effort defaults are exercised.
    executable("codex-ark", "feishu_app_server.py")
    executable("discussion-fixture", "discussion_app_server.py")
    feishu = root / "feishu.json"
    cli_config = {"cli": "./lark-fixture"} if rule_races or provider_shutdown else {}
    env["PATH"] = f"{root}:{env['PATH']}"
    if not cli_config:
        # Match the official npm installation with a PATH link to the shim.
        # A successful scan must launch the installed reader, not the shim.
        package = root / "node_modules" / "@larksuite" / "cli"
        (package / "scripts").mkdir(parents=True)
        (package / "bin").mkdir()
        shim = package / "scripts" / "run.js"
        shim.write_text("#!/bin/sh\nexit 91\n")
        shim.chmod(0o700)
        (root / "lark-cli").symlink_to(shim)
        (package / "bin" / "lark-cli").symlink_to(lark)
        shadow_path = root / "shadow-bin"
        shadow_path.mkdir()
        shadow = shadow_path / "lark-cli"
        shadow.touch()
        shadow.chmod(0o001)
        # For an ordinary owner the other-execute bit does not grant access.
        # Root can execute such a file, so use mode 000 in that CI setup.
        if os.access(shadow, os.X_OK):
            shadow.chmod(0)
        assert not os.access(shadow, os.X_OK)
        env["PATH"] = f"{shadow_path}:{env['PATH']}"
    feishu.write_text(json.dumps({
        "owner_open_id": "ou_fixture_owner", "profile": "fixture-user", **cli_config,
        "agent": {"id": "FeishuFixture", "home": "./assessor-home", "cwd": "./assessor-cwd", "timeout_seconds": 8},
    }))
    if rule_races:
        executable("timeout", "feishu_timeout.py")
    discussion = root / "discussion.json"
    discussion.write_text(json.dumps({
        "host_id": "fixture-host", "program": "./discussion-fixture",
        "codex_home": "./discussion-home", "cwd": "./discussion-cwd",
        "model_api_keys": {"FIXTURE_API_KEY": "discussion-home/synthetic-key"},
    }))
    assessor_log = root / "assessor-home" / "assessed.jsonl"

    def set_state(mode, **kwargs):
        path = root / "next-scenario"
        path.write_text(json.dumps({"mode": mode, "at": at, **kwargs}))
        path.replace(root / "feishu-scenario.json")

    def cli(*words, upstream=address, error=None):
        reply = subprocess.run([args.cli, *map(str, words)], env={**env, "TEND_URL": f"http://{upstream}"},
                               capture_output=True, text=True, timeout=20)
        if error:
            assert reply.returncode and error in reply.stderr, reply.stderr
            return None
        assert reply.returncode == 0, reply.stderr
        return json.loads(reply.stdout)

    def feed(*words):
        return cli("feishu-suggestions", "list", *words)

    def use(*words, **kwargs):
        return cli("feishu-suggestions", *words, **kwargs)

    def card(anchor):
        return next((row for row in feed()["suggestions"] if row["evidence"]["anchor"]["id"] == anchor), None)

    def wait_scan(phase, *, gap=None):
        deadline = time.monotonic() + 12
        while True:
            result = feed()
            scan = result["scan"]
            if (scan["phase"], scan["gap"]) == (phase, gap):
                return result
            if time.monotonic() >= deadline:
                raise AssertionError(f"expected Feishu scan phase={phase!r}, gap={gap!r}; last scan={scan!r}")
            time.sleep(0.05)

    def set_checkpoints(statement, *parameters):
        with sqlite3.connect(db, timeout=5) as connection:
            connection.execute(statement, parameters)

    def list_calls():
        return [json.loads(line) for line in (root / "feishu-cli-calls.jsonl").read_text().splitlines()]

    def search_calls(start):
        items = []
        for c in list_calls()[start:]:
            if "/open-apis/im/v1/messages/search" in c:
                items.append((json.loads(c[c.index("--params") + 1]), json.loads(c[c.index("--data") + 1])))
        return items

    def status(id, revision):
        return use("handoff-status", id, revision)

    options = dict(listen=address, feishu_config=feishu, discussion_config=discussion,
                   web_dir=WEB / "dist" if args.screenshots else None)
    if design:
        local = datetime.now(ZoneInfo("Asia/Shanghai"))
        day = int(local.replace(hour=0, minute=0, second=0, microsecond=0).timestamp())
        if at < day + 12 * 3600:
            day -= 86400
        rows = json.loads((TESTS / "fixtures/feishu_suggestion_inbox.json").read_text())

        def state(progress):
            set_state("design", design_rows=rows, design_day=day, progress=progress)

        state(False)
        with server(args.server, root, env, **options):
            wait_for(lambda: feed()["suggestions"],
                     lambda cards: len(cards) == 7 and all(c["assessment_status"] == "assessed" for c in cards))
            id = card("om_design_android")["evidence"]["id"]
            assert use("read", id)["assessment_usage"]["input"] == "3100"
            state(True)
            set_checkpoints("UPDATE feishu_suggestions SET checked_at=0 WHERE id=?", id)
            use("sync")
            current = wait_for(lambda: use("read", id),
                               lambda c: c["evidence"]["assessment"] and c["assessment_usage"]["input"] == "8200")
            assert len(current["evidence"]["replies"]) == 2
            assert len(current["assessment_usage"]["rounds"]) == 2
            subprocess.run(["node", WEB / "tests/feishu-suggestions.mjs"], env={
                **env, "TEND_SCREENSHOTS": str(args.screenshots), "TEND_FEISHU_DESIGN": id,
                "TEND_FEISHU_CLOCK": str((day + 12 * 3600) * 1000),
            }, check=True, timeout=45)
        return
    if continuity:
        verify_assessment_continuity(args, root, db, env, options, cli, use, card, set_state, set_checkpoints)
        return
    if rule_races:
        verify_rule_races(args, root, db, env, options, use, card, wait_scan, list_calls, set_state)
        return
    if provider_shutdown:
        set_state("recover", rule_race="read", hang_provider=True)
        verify_provider_shutdown(args, root, env, options, provider_shutdown)
        return

    with server(args.server, root, env, listen=address):
        [(current_schema,)] = sql(db, "PRAGMA user_version")
        assert current_schema >= 67
        assert feed()["scan"]["phase"] == "disabled" and not feed()["suggestions"]
        use("sync", error="HTTP 409")

    set_checkpoints("DROP TABLE feishu_assessment_sessions")
    set_checkpoints("PRAGMA user_version=66")
    with server(args.server, root, env, listen=address):
        assert sql(db, "PRAGMA user_version") == [(current_schema,)]
        assert sql(db, "SELECT count(*) FROM feishu_assessment_sessions") == [(0,)]
        assert sql(db, "SELECT count(*) FROM feishu_assessment_attempts") == [(0,)]
    set_checkpoints("DROP TABLE feishu_chat_rules")
    set_checkpoints("PRAGMA user_version=59")
    with server(args.server, root, env, listen=address):
        assert sql(db, "PRAGMA user_version") == [(current_schema,)]
        assert sql(db, "SELECT count(*) FROM feishu_chat_rules") == [(0,)]
        assert sql(db, "SELECT count(*) FROM feishu_assessment_sessions") == [(0,)]
        assert sql(db, "SELECT count(*) FROM feishu_assessment_attempts") == [(0,)]

    # Simulate schema 56: chat archives, maintenance and Issue title history
    # exist, but auxiliary Feishu evidence expiry does not.
    set_checkpoints("DROP INDEX feishu_suggestions_aux_expiry")
    set_checkpoints("ALTER TABLE feishu_suggestions DROP COLUMN aux_first_at")
    set_checkpoints("PRAGMA user_version=56")
    set_state("empty")
    with server(args.server, root, env, **options):
        assert sql(db, "PRAGMA user_version") == [(current_schema,)]
        assert sql(db, "SELECT count(*) FROM feishu_chat_rules") == [(0,)]
        assert sql(db, "SELECT name FROM sqlite_schema WHERE name IN ('archived_chats','maintenance_notes','issue_title_changes','feishu_suggestions_aux_expiry') ORDER BY name") == [
            ("archived_chats",), ("feishu_suggestions_aux_expiry",), ("issue_title_changes",), ("maintenance_notes",),
        ]
        initial = wait_scan("idle")["scan"]
        assert initial["last_success_at"] >= at and initial["checkpoint_at"] >= at
        assert not feed()["suggestions"] and not assessor_log.exists()
        assert cli("chat", "read", "main")["messages"] == []
        assert feed()["assessor"] == {"id": "FeishuFixture", "category": "feishu-router"}
        assert not [c for c in list_calls() if c[:3] == ["api", "GET", "/open-apis/im/v1/messages"]]

    # Reproduce the LDD failure shape: process restarted, previous attempt still marked running,
    # and the last successful cursor eight days old. Page one succeeds then page two fails.
    outage = at - 8 * 86400
    set_checkpoints("UPDATE feishu_scan SET phase='running',checkpoint_at=?,last_success_at=?", outage, outage)
    set_state("failure")
    failure_start = len(list_calls())
    with server(args.server, root, env, **options):
        failed = wait_scan("failed", gap="provider_unavailable")
        assert failed["scan"]["checkpoint_at"] == outage and failed["scan"]["last_success_at"] == outage
        assert not failed["suggestions"]
        assert not assessor_log.exists()
        failed_calls = search_calls(failure_start)
        assert len(failed_calls) == 2 and "page_token" in failed_calls[1][0]

        set_state("gap")
        use("sync")
        gap = wait_scan("failed", gap="incomplete_search")
        assert gap["scan"]["checkpoint_at"] == outage and not gap["suggestions"]

    # The next scenario fails with the same gap. Keep it, but mark the
    # previous scan interrupted so the persisted outcome cannot satisfy this wait.
    set_checkpoints("UPDATE feishu_scan SET phase='interrupted'")
    set_state("missing-detail")
    missing_start = len(list_calls())
    with server(args.server, root, env, **options):
        failed = wait_scan("failed", gap="incomplete_search")
        assert failed["scan"]["checkpoint_at"] == outage
        assert len(search_calls(missing_start)) == 1
        assert any("/open-apis/im/v1/messages/mget" in args for args in list_calls()[missing_start:])
        assert not failed["suggestions"]

    set_state("wrong-user")
    start = len(list_calls())
    with server(args.server, root, env, **options):
        # A restart can expose the prior failed/incomplete_search until
        # this scan verifies the identity.
        wait_scan("failed", gap="identity")
        assert list_calls()[start:] == [["whoami"]]

    set_state("recover")
    hold = root / "assessor-home" / "hold-qa-assessment"
    hold.touch()
    start = len(list_calls())
    with server(args.server, root, env, **options):
        recovered = wait_scan("idle")
        assert recovered["scan"]["last_success_at"] >= at
        assert recovered["scan"]["checkpoint_at"] >= at and recovered["scan"]["gap"] is None
        calls = search_calls(start)
        bounds = [(body["filter"]["time_range"]["start_time"], body["filter"]["time_range"]["end_time"])
                  for params, body in calls if "page_token" not in params]
        assert len(bounds) >= 8
        assert datetime.fromisoformat(bounds[0][0]).timestamp() == outage - 900
        assert bounds[0][0] == failed_calls[0][1]["filter"]["time_range"]["start_time"]
        assert all(datetime.fromisoformat(end).timestamp() - 900 == datetime.fromisoformat(start).timestamp()
                   for (_, end), (start, _) in zip(bounds, bounds[1:]))
        # Recovery produced one row per topic, not per hit. @all, self, plain text, old and failed pages are absent.
        assert {c["evidence"]["anchor"]["id"] for c in recovered["suggestions"]} == {
            "om_qa_anchor", "om_other_topic", "om_docs_anchor", "om_release_anchor",
        }
        assert sql(db, "SELECT count(*) FROM feishu_mentions") == [(5,)]
        assert not cli("chat", "read", "main")["messages"]
        assert sql(db, "SELECT count(*) FROM issues") == [(0,)]
        assert sql(db, "SELECT count(*) FROM runner_assignments") == [(0,)]
        print("PASS empty scan, eight-day running-row restart, failed page rollback, gap, pinned identity and segmented checkpoint recovery", flush=True)

        def judged(anchor):
            return wait_for(lambda: card(anchor), lambda c: c and c["evidence"]["assessment"])

        wait_for((root / "assessor-home" / "qa-assessment-has-input").exists, bool)
        before = card("om_qa_anchor")["evidence"]
        assert before["assessment"] is None
        assert use("ignore", before["id"], before["revision"])["ignored"]
        existing = cli("discussion", "create", "已有的验收讨论")["chat_id"]
        with lose_first_response(address) as (proxy, posts):
            assert use("discuss", before["id"], before["revision"], existing, upstream=proxy)["chat_id"] == existing
            assert len(posts) == 2 and posts[0][0] == posts[1][0]
        hold.unlink()
        qa = judged("om_qa_anchor")
        assert qa["evidence"]["revision"] > before["revision"] and qa["ignored"]
        assert before["references"] == [{"id": "om_qa_parent", "relation": "reply_to", "status": "unavailable"}]
        assert qa["evidence"]["assessed_references"] == [{"id": "om_qa_parent", "relation": "reply_to", "status": "available"}]
        assert "direct_reference_unavailable" not in qa["evidence"]["assessed_observation"]["gaps"]
        assert qa["evidence"]["assessed_observation"]["read_from"] < before["observation"]["read_from"]
        assert "om_qa_parent" in qa["evidence"]["assessment"]["card"]["request_ids"]
        use("handoff", before["id"], before["revision"], error="HTTP 409")
        documents = card("om_docs_anchor")["evidence"]["id"]
        resolved = judged("om_docs_anchor")
        release = judged("om_release_anchor")
        rounded_anchor = judged("om_other_topic")
        assert not rounded_anchor["evidence"]["anchor"]["source"]["created_minute_precision"]
        assert [m["id"] for m in rounded_anchor["evidence"]["replies"]] == ["om_other_later"]
        assert rounded_anchor["evidence"]["context_status"] == "partial"
        assert [m["id"] for m in qa["evidence"]["replies"]] == ["om_qa_reply"]
        assert qa["evidence"]["anchor"]["created_at"] % 60 == 30
        assert qa["evidence"]["replies"][0]["created_at"] == qa["evidence"]["anchor"]["created_at"] + 15
        assert qa["evidence"]["context_status"] == "partial"
        assert resolved["evidence"]["anchor"]["created_at"] % 60 == 30
        assert resolved["evidence"]["replies"][0]["created_at"] == resolved["evidence"]["anchor"]["created_at"] + 15
        assert resolved["evidence"]["context_status"] == "ready"
        assert resolved["evidence"]["assessment"]["disposition"] == "resolved"
        assert [m["id"] for m in release["evidence"]["mentions"]] == ["om_release_anchor", "om_release_update"]
        id, revision = qa["evidence"]["id"], qa["evidence"]["revision"]
        assert use("ignore", id, revision)["ignored"]
        assert use("read", id)["ignored"]
        one_thread = use("discuss", id, revision)["chat_id"]
        assert use("discuss", id, revision)["chat_id"] == one_thread
        assert use("discuss", id, revision, existing)["chat_id"] == existing
        assert use("discuss", id, before["revision"], existing)["chat_id"] == existing
        assert next(a for a in use("read", id)["discussions"] if a["chat_id"] == existing)["revision"] == revision
        saved = sql(db, "SELECT revision,evidence FROM feishu_discussion_snapshots WHERE chat_id=? ORDER BY revision", existing)
        assert [n for n,_ in saved] == [before["revision"], revision]
        assert json.loads(saved[0][1])["assessment"] is None and json.loads(saved[1][1])["assessment"]
        assert not cli("chat", "read", existing)["messages"]
        assert not cli("chat", "read", "main")["messages"]
        assert {a["chat_id"] for a in use("read", id)["discussions"]} == {one_thread, existing}

        # Simulate the passage of the context poll interval. A new reply is
        # deliberately NOT an @mention and must still advance the same card.
        set_state("recover", progress=True, provisional_only=True)
        set_checkpoints("UPDATE feishu_suggestions SET checked_at=0 WHERE id=?", id)
        use("sync")
        provisional = judged("om_release_final")
        assert [m["id"] for m in provisional["evidence"]["replies"]] == ["om_release_deleted"]
        provisional_id, provisional_rev = provisional["evidence"]["id"], provisional["evidence"]["revision"]
        prior_discussion = use("discuss", provisional_id, provisional_rev)["chat_id"]
        use("handoff", provisional_id, provisional_rev)
        prior_handoff = wait_for(lambda: status(provisional_id, provisional_rev),
                                 lambda r: r and r["request"]["status"] == "sent")
        release_id = release["evidence"]["id"]
        set_state("recover", progress=True, deep_context=True)
        set_checkpoints("UPDATE feishu_suggestions SET checked_at=0 WHERE id IN (?,?)", release_id, documents)
        use("sync")
        advanced = wait_for(lambda: use("read", id),
                            lambda c: c["evidence"]["revision"] > revision and c["evidence"]["assessment"])
        updated = advanced["evidence"]["revision"]
        usage = advanced["assessment_usage"]
        assert (usage["input"], usage["cached"], usage["output"]) == ("8200", "6100", "420"), usage
        assert {r["revision"] for r in usage["rounds"]} == {before["revision"], updated - 1}, usage
        assert all(r["turn_confirmed"] and r["requests"] == 1 for r in usage["rounds"]), usage
        assert len(usage["rounds"]) == 2
        assert sql(db, """SELECT count(DISTINCT a.thread),count(DISTINCT a.turn),
                                  count(DISTINCT f.material_revision),min(f.chat_rule_version)
                           FROM feishu_assessment_attempts f JOIN token_agent_attempts a ON a.id=f.attempt
                           WHERE f.suggestion_id=?""", id) == [(1, 2, 2, 0)]
        assert all("assessment_usage" not in c for c in feed()["suggestions"])
        assert advanced["ignored"] is False and "Android 12" in advanced["evidence"]["assessment"]["overview"]
        assert [m["id"] for m in advanced["evidence"]["replies"]] == ["om_qa_reply", "om_qa_next"]
        assert next(d for d in advanced["discussions"] if d["chat_id"] == existing)["revision"] == revision
        use("ignore", id, revision, error="HTTP 409")
        assert use("discuss", id, updated, existing)["chat_id"] == existing
        assert use("discuss", id, revision, existing)["chat_id"] == existing
        assert next(a for a in use("read", id)["discussions"] if a["chat_id"] == existing)["revision"] == updated
        nested = wait_for(lambda: use("read", release_id), lambda c: len(c["evidence"]["mentions"]) == 3)
        assert [m["id"] for m in nested["evidence"]["mentions"]] == ["om_release_anchor", "om_release_update", "om_release_final"]
        assert [m["id"] for m in nested["evidence"]["replies"]] == ["om_release_parent"]
        assert len(feed()["suggestions"]) == 4
        assert use("read", provisional_id)["evidence"]["id"] == release_id
        assert nested["aliases"] == [provisional_id]
        merged_usage = use("read", provisional_id)["assessment_usage"]
        original_attempts = {a for a, in sql(db, """SELECT attempt FROM feishu_assessment_attempts
            WHERE suggestion_id IN (?, ?)""", release_id, provisional_id)}
        assert merged_usage["rounds"] and {r["attempt"] for r in merged_usage["rounds"]} == original_attempts
        assert merged_usage["cached"] is None and merged_usage["input"] is not None
        assert next(d for d in nested["discussions"] if d["suggestion_id"] == provisional_id)["chat_id"] == prior_discussion
        assert next(h for h in nested["handoffs"] if h["suggestion_id"] == provisional_id)["handoff"] == prior_handoff
        assert use("discuss", provisional_id, provisional_rev)["chat_id"] == prior_discussion
        assert status(provisional_id, provisional_rev) == prior_handoff
        assert use("handoff", provisional_id, provisional_rev) == prior_handoff
        assert cli("discussion", "read", prior_discussion)["references"][0]["suggestion_id"] == provisional_id
        originals = sql(db, "SELECT evidence FROM feishu_discussion_snapshots WHERE suggestion_id=? ORDER BY chat_id", provisional_id)
        assert len(originals) == 2 and all("om_release_deleted" in evidence for evidence, in originals)
        print("PASS deletion read during fold is absent from current advice but both selected old snapshots remain unchanged", flush=True)
        assert sql(db, "SELECT suggestion_id FROM feishu_mentions WHERE message_id='om_release_final'") == [(release_id,)]
        assert not sql(db, "SELECT thread FROM feishu_assessment_sessions WHERE suggestion_id=?", provisional_id)
        assert sql(db, "SELECT count(*) FROM feishu_assessment_attempts WHERE suggestion_id=?", provisional_id) == [(1,)]
        print("PASS native topic parent, verified ordering, and assessed reference convergence; a late-discovered non-mention parent folds its @ child into the original card without rewriting receipts", flush=True)

        # The first poll reached its budget. The next scan must reuse the
        # original window and actually request its fifth provider page.
        wait_for(lambda: use("read", documents), lambda c: c["evidence"]["context_status"] == "partial")
        first_window = sql(db, "SELECT context_cursor FROM feishu_suggestions WHERE id=?", documents)[0][0]
        cursor = json.loads(first_window)
        assert cursor["token"] == "doc-page-5"
        use("sync")
        continued = wait_for(lambda: use("read", documents), lambda c: c["evidence"]["context_status"] == "ready"
                             and c["evidence"]["assessment"] and len(c["evidence"]["replies"]) == 2)
        assert [m["id"] for m in continued["evidence"]["replies"]] == ["om_docs_reply", "om_docs_followup"]
        assert continued["evidence"]["assessment"]["disposition"] == "resolved"
        latest_page = next(c for c in list_calls() if any("doc-page-5" in arg for arg in c))
        assert int(json.loads(latest_page[latest_page.index("--params") + 1])["end_time"]) == cursor["through"]
        assert len([line for line in assessor_log.read_text().splitlines() if "om_qa_anchor" in line]) == 2
        print("PASS direct @ filter, topic aggregation, later non-mention reply, resolved suggestion, ignore/restore semantics and no Runner use", flush=True)
        print("PASS two measured revisions on one suggestion, native key deduplication, alias ownership, unknown cache and detail-only usage", flush=True)

        if args.screenshots:
            subprocess.run(["node", WEB / "tests/feishu-suggestions.mjs"], env={
                **env, "TEND_SCREENSHOTS": str(args.screenshots), "TEND_FEISHU_CARD": id,
                "TEND_FEISHU_ALIAS": provisional_id, "TEND_FEISHU_PRIOR_CHAT": prior_discussion,
                "TEND_FEISHU_PRIOR_MESSAGE": prior_handoff["request"]["message_id"],
                "TEND_FEISHU_CACHED_DETAIL": json.dumps(provisional, ensure_ascii=False),
            }, check=True, timeout=80)

        offline = root / "offline.sqlite"
        with sqlite3.connect(db) as source, sqlite3.connect(offline) as copy:
            source.backup(copy)
            copy.execute("DELETE FROM feishu_assessment_sessions WHERE suggestion_id=?", (id,))
            deleted = copy.execute("DELETE FROM feishu_assessment_attempts WHERE suggestion_id=?",
                                   (id,)).rowcount
            assert deleted == 2
            copy.commit()
        with sqlite3.connect(offline) as copy:
            before_ledger = copy.execute("SELECT * FROM token_agent_requests ORDER BY thread,turn,response").fetchall()
        reconcile = [args.server, "reconcile-feishu-usage", "--db", offline]
        preview = json.loads(subprocess.check_output(reconcile, text=True))
        assert preview == {"applied": False, "attempts": {"eligible": 2}}, preview
        assert not sql(offline, "SELECT 1 FROM feishu_assessment_attempts WHERE suggestion_id=?", id)
        linked = json.loads(subprocess.check_output([*reconcile, "--apply"], text=True))
        assert linked == {"applied": True, "attempts": {"linked": 2}}, linked
        assert json.loads(subprocess.check_output([*reconcile, "--apply"], text=True))["attempts"] == {}
        assert sql(offline, """SELECT revision,material_revision,chat_rule_version FROM feishu_assessment_attempts
            WHERE suggestion_id=? ORDER BY revision""", id) == [(before["revision"], None, None), (updated - 1, None, None)]
        assert sql(offline, "SELECT * FROM token_agent_requests ORDER BY thread,turn,response") == before_ledger
        print("PASS explicit local dry run and idempotent offline repair using original ID/revision; ledger unchanged", flush=True)

        consult = cli("chat", "send", existing, "仅记录用户补充：回滚阈值保留待确认，不实施。")["message_id"]
        wait_for(lambda: cli("chat", "read", existing)["messages"],
                 lambda rows: any(r["author"] == "discussion" and r["reply_to"] == consult for r in rows))
        assert status(id, updated) is None
        visible_before = cli("discussion", "list")["discussions"]
        with lose_first_response(address) as (proxy, posts):
            queued = use("handoff", id, updated, upstream=proxy)
            assert len(posts) == 2 and posts[0][0] == posts[1][0]
            assert queued["operation_id"] == posts[0][2]["operation_id"]
        direct = wait_for(lambda: status(id, updated), lambda r: r and r["request"]["status"] == "sent")
        assert use("handoff", id, updated) == direct
        assert cli("discussion", "list")["discussions"] == visible_before
        sent = direct["request"]["message_id"]
        messages = wait_for(lambda: cli("chat", "read", "main")["messages"],
                            lambda rows: any(m["id"] == sent and m["router_state"] == "completed" for m in rows))
        [direct_message] = [m for m in messages if m["id"] == sent]
        assert "不是新的实施授权" in direct_message["text"]
        assert "applink.feishu.cn" in direct_message["text"] and "测试范围" in direct_message["text"]
        assert "用户补充" not in direct_message["text"]
        assert sql(db, "SELECT count(*) FROM router_dispatches") == [(0,)]

        via = cli("discussion", "handoff-now", existing)["operation_id"]
        received = wait_for(lambda: cli("discussion", "handoff-status", existing, via),
                            lambda r: r["request"]["status"] == "sent")
        via_message_id = received["request"]["message_id"]
        messages = wait_for(lambda: cli("chat", "read", "main")["messages"],
                            lambda rows: any(m["id"] == via_message_id and m["router_state"] == "completed" for m in rows))
        [via_message] = [m for m in messages if m["id"] == via_message_id]
        assert "用户补充" in via_message["text"] and "不实施" in via_message["text"]
        for message_id, expected in ((sent, 1), (via_message_id, 0)):
            [(attempt,)] = sql(db, """SELECT a.id FROM router_attempts a
                JOIN router_inputs i ON i.seq=a.seq JOIN chat_messages m ON m.seq=i.message_seq
                WHERE m.id=?""", message_id)
            assert sql(root / "app.sqlite", "SELECT routing_only FROM start_requests WHERE client_id=?", attempt) == [(expected,)]
        assert use("read", id)["handoffs"][0]["handoff"] == direct
        assert sql(db, "SELECT count(*) FROM router_dispatches") == [(0,)]
        print("PASS CLI and Web reference path, immutable revision, lost response, original Main Chat message, and #117 source authorization", flush=True)
        print("PASS direct Feishu bridge retains restricted Router; user-clicked Discussion with attached Feishu evidence uses the normal Router", flush=True)

        # Consume a rich QA prompt with a child that acknowledges thread/start
        # then stops reading its 4 KiB stdin pipe. Queue another existing
        # material while it is stuck and verify that job actually finishes.
        path = root / "assessor-home"
        (path / "stall-next").touch()
        set_state("recover", progress=True, deep_context=True, big_payload=True)
        set_checkpoints("UPDATE feishu_suggestions SET checked_at=0 WHERE id=?", id)
        use("sync")
        wait_for((path / "stalled").exists, bool)
        pid, capacity = map(int, (path / "stalled").read_text().split())
        oversized = use("read", id)["evidence"]
        assert len(json.dumps(oversized, ensure_ascii=False).encode()) > capacity * 4
        completions = assessor_log.read_text().count("om_release_anchor")
        set_checkpoints("UPDATE feishu_suggestions SET assessment_state='pending',assessed_at=0 WHERE id=?", release_id)
        wait_for(lambda: use("read", id), lambda c: c["assessment_status"] == "failed")
        wait_for(lambda: assessor_log.read_text().count("om_release_anchor"), lambda n: n > completions)
        try:
            os.kill(pid, 0)
        except OSError as exc:
            assert exc.errno == errno.ESRCH, exc
        else:
            raise AssertionError(f"expired assessor {pid} was not stopped and reaped")
        print("PASS a subprocess that stops reading a full pipe expires and the next assessment completes", flush=True)

        release_result = wait_for(lambda: use("read", release_id), lambda c: c["assessment_status"] == "assessed")
        use("ignore", release_id, release_result["evidence"]["revision"])

        # Approved same-group example. Missing first-packet citation is read
        # by ID, same-name authors remain distinct, and a late judgment may
        # not become current after the user's reply entered material.
        old_hold = path / "hold-spec-assessment"
        new_hold = path / "hold-spec-new-result"
        old_hold.touch()
        new_hold.touch()
        set_state("recover", relationship=True, stage="hold", progress=True, deep_context=True)
        set_checkpoints("UPDATE feishu_scan SET checkpoint_at=?", at-900)
        use("sync")
        wait_for((path / "spec-assessment-has-input").exists, bool)
        prior = card("om_spec_ask")["evidence"]
        assert prior["assessment"] is None
        assert {m["id"] for m in prior["direct"]} == set()
        assert {r["id"] for r in prior["references"]} == {"om_spec_table", "om_spec_private", "om_spec_unknown_quote"}
        spec_id = prior["id"]
        before_threads = len(cli("chat", "read", "main")["messages"])
        assert use("ignore", spec_id, prior["revision"])["ignored"]

        set_state("recover", relationship=True, stage="answered", progress=True, deep_context=True)
        set_checkpoints("UPDATE feishu_suggestions SET checked_at=1 WHERE id=?", spec_id)
        use("sync")
        replacement = wait_for(lambda: card("om_spec_ask"), lambda c: c["evidence"]["revision"] > prior["revision"])
        assert not replacement["ignored"] and replacement["evidence"]["assessment"] is None
        assert {"om_spec_table", "om_spec_owner"} <= set(replacement["evidence"]["changed"])
        assert [m["id"] for m in replacement["evidence"]["direct"]] == ["om_spec_table"]
        old_hold.unlink()
        wait_for((path / "spec-new-result-has-input").exists, bool)
        assert card("om_spec_ask")["evidence"]["assessment"] is None, "stale completion was published"
        new_hold.unlink()
        answered = judged("om_spec_ask")["evidence"]
        assert answered["assessment"]["card"]["relationship"] == "answered"
        assert answered["assessment"]["card"]["current_ids"] == ["om_spec_owner", "om_spec_handover"]
        assert answered["assessed_observation"]["through"] <= answered["observation"]["through"]
        assert {r["id"]: r["status"] for r in answered["assessed_references"]} == {
            "om_spec_table": "available", "om_spec_private": "unavailable", "om_spec_unknown_quote": "out_of_window",
        }
        assert {"direct_reference_unavailable", "direct_reference_outside_observation",
                "version_not_proven_at_cutoff"} <= set(answered["assessed_observation"]["gaps"])
        fyi, demo = judged("om_spec_fyi")["evidence"], judged("om_spec_demo")["evidence"]
        assert len({fyi["id"], demo["id"], spec_id}) == 3
        assert fyi["assessment"]["card"]["relationship"] == "for_information"
        assert demo["assessment"]["card"]["relationship"] == "requested_of_you"
        assert "不应进入任一研判" not in json.dumps([answered, fyi, demo], ensure_ascii=False)
        original_chat = use("discuss", spec_id, answered["revision"])["chat_id"]
        [(snapshot,)] = sql(db, "SELECT evidence FROM feishu_discussion_snapshots WHERE chat_id=?", original_chat)
        ignored = use("ignore", spec_id, answered["revision"])
        assert ignored["ignored"]

        attempts = assessor_log.read_text().count("om_spec_ask")
        set_state("recover", relationship=True, stage="rename", progress=True, deep_context=True)
        set_checkpoints("UPDATE feishu_scan SET checkpoint_at=?", at-900)
        set_checkpoints("UPDATE feishu_suggestions SET checked_at=1 WHERE id=?", spec_id)
        use("sync")
        renamed = wait_for(lambda: card("om_spec_ask"), lambda c: c["evidence"]["owner"]["name"] == "林星")
        assert renamed["ignored"] and renamed["evidence"]["revision"] == answered["revision"]
        assert assessor_log.read_text().count("om_spec_ask") == attempts
        assert renamed["evidence"]["anchor"]["source"]["author_id"] == "ou_chen"

        if args.screenshots:
            subprocess.run(["node", WEB / "tests/feishu-suggestions.mjs"], env={
                **env, "TEND_SCREENSHOTS": str(args.screenshots),
                "TEND_FEISHU_RELATIONSHIP": spec_id,
            }, check=True, timeout=45)

        false_completion = root / "assessor-home" / "fixture-unsupported-completion"
        false_completion.touch()
        set_checkpoints("UPDATE feishu_suggestions SET assessment_state='pending',assessed_at=0 WHERE id=?", spec_id)
        bad_candidate = wait_for(lambda: card("om_spec_ask"), lambda c: c["assessment_status"] == "failed")
        assert bad_candidate["evidence"]["assessment"]["card"]["relationship"] == "answered"
        false_completion.unlink()

        set_state("recover", relationship=True, stage="edited", progress=True, deep_context=True)
        set_checkpoints("UPDATE feishu_suggestions SET checked_at=1 WHERE id=?", spec_id)
        use("sync")
        edited = wait_for(lambda: card("om_spec_ask"),
                          lambda c: c["evidence"]["revision"] > answered["revision"] and c["evidence"]["assessment"])
        assert not edited["ignored"] and "验收表" in edited["evidence"]["anchor"]["text"]
        assert "om_spec_ask" in edited["evidence"]["changed"]

        set_state("recover", relationship=True, stage="withdrawn", progress=True, deep_context=True)
        set_checkpoints("UPDATE feishu_suggestions SET checked_at=1 WHERE id=?", spec_id)
        use("sync")
        withdrawn = wait_for(lambda: card("om_spec_ask"),
                              lambda c: (c["evidence"]["assessment"] or {}).get("card", {}).get("relationship") == "withdrawn")
        assert withdrawn["evidence"]["id"] == spec_id
        assert withdrawn["evidence"]["anchor"]["source"]["withdrawn"]
        assert "验收表" not in withdrawn["evidence"]["anchor"]["text"]
        assert use("discuss", spec_id, answered["revision"])["chat_id"] == original_chat
        assert sql(db, "SELECT evidence FROM feishu_discussion_snapshots WHERE chat_id=?", original_chat) == [(snapshot,)]
        assert len(cli("chat", "read", "main")["messages"]) == before_threads
        retained = [f.read_text() for f in (path / ".codex-ark" / "sessions").glob("rollout-*.jsonl")]
        assert any("om_spec_ask" in roll and "fixture_tool" in roll and "fixture_answer" in roll for roll in retained)
        assert all("不应进入任一研判" not in roll for roll in retained)
        print("PASS separate nearby @s, same-name participant IDs, direct reference deduplication, both tools, fixed cutoff, material edits, withdrawal, no rename rerun, stale-result fence and private retained rollout", flush=True)

        def edge_scan(stage, **overrides):
            set_state("recover", relationship=True, stage="withdrawn", progress=True,
                      deep_context=True, edges=stage, **overrides)
            set_checkpoints("UPDATE feishu_scan SET checkpoint_at=?", at-1200)
            use("sync")

        edge_scan("initial")
        transition_cards = {key: judged(f"om_{key}_anchor") for key in ("transition", "scantransition")}
        old_topic_snapshots = {}
        for key, pending_thread in transition_cards.items():
            evidence = pending_thread["evidence"]
            assert evidence["assessment"]["card"]["relationship"] == "requested_of_you"
            assert evidence["assessment"]["card"]["current_ids"] == [f"om_{key}_old_group"]
            old_chat = use("discuss", evidence["id"], evidence["revision"])["chat_id"]
            [(raw,)] = sql(db, "SELECT evidence FROM feishu_discussion_snapshots WHERE chat_id=?", old_chat)
            assert f"om_{key}_old_group" in raw
            old_topic_snapshots[key] = (old_chat, evidence["revision"], raw)
            [(topic, cursor)] = sql(db, "SELECT topic,context_cursor FROM feishu_suggestions WHERE id=?", evidence["id"])
            assert topic == f"om_{key}_anchor" and json.loads(cursor)["token"].startswith("old-chat-")
            assert json.loads(cursor)["thread"] is None
        chain = judged("om_chain_anchor")["evidence"]
        assert len(chain["replies"]) == 5 and len(chain["related_replies"]) == 5
        assert chain["assessment"]["card"]["current_ids"] == ["om_chain_5"]
        assert chain["assessment"]["card"]["relationship"] == "completed"
        promotion = judged("om_promotion_anchor")["evidence"]
        assert not promotion["replies"] and promotion["assessment"]["card"]["relationship"] == "completed"
        assert promotion["assessment"]["card"]["current_ids"] == ["om_promotion_5"]

        roles = judged("om_roles_anchor")["evidence"]
        assert roles["assessment"]["card"]["current"] == "当前轮到你发版。"
        role_id = roles["id"]
        assert use("ignore", role_id, roles["revision"])["ignored"]

        def cursor_number(key):
            row_id = transition_cards[key]["evidence"]["id"]
            [(raw,)] = sql(db, "SELECT context_cursor FROM feishu_suggestions WHERE id=?", row_id)
            return int(json.loads(raw)["token"].removeprefix("old-chat-"))

        initial_cursors = {key: cursor_number(key) for key in transition_cards}
        edge_scan("labels")
        labels = wait_for(lambda: card("om_roles_anchor"),
                          lambda row: row and "@林星" in row["evidence"]["anchor"]["text"])
        assert labels["ignored"] and labels["evidence"]["revision"] == roles["revision"]
        assert labels["evidence"]["anchor"]["source"]["content_key"] == roles["anchor"]["source"]["content_key"]
        # The display name updates at search commit, before the refresh
        # finishes. Settle that pass before asserting the new pass's calls.
        wait_for(lambda: all(cursor_number(key) > value for key, value in initial_cursors.items()), bool)
        call_start = len(list_calls())
        edge_scan("topic_empty")
        empty_topics = {}
        for key, former in transition_cards.items():
            current = wait_for(lambda: card(f"om_{key}_anchor"), lambda row: row and
                               (row["evidence"]["assessment"] or {}).get("card", {}).get("current") == "此话题还未看到验收回复。")
            e = current["evidence"]
            assert e["id"] == former["evidence"]["id"] and e["revision"] > former["evidence"]["revision"]
            assert e["observation"]["after_status"] == "checked_empty" and not e["replies"]
            assert e["assessment"]["disposition"] == "open"
            assert e["assessment"]["card"]["request_ids"] == [f"om_{key}_anchor", f"om_{key}_reference"]
            assert [m["id"] for m in e["direct"]] == [f"om_{key}_reference"]
            assert f"om_{key}_old_group" not in json.dumps(use("read", e["id"])["evidence"])
            assert sql(db, "SELECT suggestion_id FROM feishu_mentions WHERE message_id=?",
                       f"om_{key}_old_group") == [(e["id"],)]
            assert sql(db, "SELECT topic,context_cursor FROM feishu_suggestions WHERE id=?",
                       e["id"]) == [(f"omt_{key}", None)]
            old_chat, old_revision, old_snapshot = old_topic_snapshots[key]
            assert use("discuss", e["id"], e["revision"])["chat_id"] == old_chat
            assert use("discuss", e["id"], old_revision)["chat_id"] == old_chat
            assert sql(db, "SELECT evidence FROM feishu_discussion_snapshots WHERE chat_id=? AND revision=?",
                       old_chat, old_revision) == [(old_snapshot,)]
            [(now_snapshot,)] = sql(db, "SELECT evidence FROM feishu_discussion_snapshots WHERE chat_id=? AND revision=?",
                                    old_chat, e["revision"])
            assert f"om_{key}_old_group" not in now_snapshot and f"om_{key}_reference" in now_snapshot
            empty_topics[key] = e
        if args.screenshots:
            subprocess.run(["node", WEB / "tests/feishu-suggestions.mjs"], env={
                **env, "TEND_SCREENSHOTS": str(args.screenshots),
                "TEND_FEISHU_TOPIC": empty_topics["transition"]["id"],
            }, check=True, timeout=45)

        bad_topic = root / "assessor-home" / "fixture-use-old-topic-citation"
        bad_topic.touch()
        for e in empty_topics.values():
            set_checkpoints("UPDATE feishu_suggestions SET assessment_state='pending',assessed_at=0 WHERE id=?", e["id"])
        for key in empty_topics:
            result = wait_for(lambda: card(f"om_{key}_anchor"),
                              lambda row: row and row["assessment_status"] == "failed")
            assert result["evidence"]["assessment"]["disposition"] == "open"
            assert result["evidence"]["revision"] == empty_topics[key]["revision"]
        bad_topic.unlink()

        edge_scan("oldedit")
        for key, e in empty_topics.items():
            def raw_card():
                return sql(db, "SELECT evidence FROM feishu_suggestions WHERE id=?", e["id"])[0][0]
            wait_for(raw_card, lambda raw: "旧群聊验收补充了情况" in json.dumps(json.loads(raw), ensure_ascii=False))
            assert use("read", e["id"])["evidence"]["revision"] == e["revision"]
        print("PASS both thread cutovers reject ordinary-group mentions for coverage, reads and closure; preserve direct reference, dedup and old snapshot", flush=True)

        for e in empty_topics.values():
            set_checkpoints("UPDATE feishu_suggestions SET checked_at=1 WHERE id=?", e["id"])
        edge_scan("new")
        for key, former in transition_cards.items():
            now_thread = wait_for(lambda: card(f"om_{key}_anchor"), lambda row: row and
                                  (row["evidence"]["assessment"] or {}).get("card", {}).get("relationship") == "completed")
            assert now_thread["evidence"]["id"] == former["evidence"]["id"]
            assert now_thread["evidence"]["revision"] > former["evidence"]["revision"]
            assert now_thread["evidence"]["observation"]["after_status"] == "read"
            assert now_thread["evidence"]["assessment"]["card"]["current_ids"] == [f"om_{key}_done"]
            assert sql(db, "SELECT topic,context_cursor FROM feishu_suggestions WHERE id=?",
                       now_thread["evidence"]["id"]) == [(f"omt_{key}", None)]
        containers = [json.loads(words[words.index("--params")+1]).get("container_id")
                      for words in list_calls()[call_start:] if words[:3] == ["api", "GET", "/open-apis/im/v1/messages"]]
        assert {"omt_transition", "omt_scantransition"} <= set(containers)
        assert not {"oc_transition", "oc_scantransition"} & set(containers)
        swapped = wait_for(lambda: card("om_roles_anchor"), lambda row: row and
                           (row["evidence"]["assessment"] or {}).get("card", {}).get("current") == "当前轮到你审批。")
        new_role = swapped["evidence"]
        assert not swapped["ignored"] and new_role["revision"] > roles["revision"]
        assert new_role["anchor"]["text"] == labels["evidence"]["anchor"]["text"]
        assert new_role["anchor"]["source"]["content_key"] != roles["anchor"]["source"]["content_key"]
        assert [binding["id"] for binding in new_role["anchor"]["source"]["mention_bindings"]] == [
            "ou_same_name", "ou_fixture_owner"]
        expansions = {}
        for key in ("expandpos", "expandmeta", "expandreply"):
            row = judged(f"om_{key}_anchor")
            evidence = row["evidence"]
            assert evidence["assessment"]["disposition"] == "resolved"
            assert evidence["assessment"]["card"]["current_ids"] == [f"om_{key}_done"]
            assert "version_not_proven_at_cutoff" in evidence["assessed_observation"]["gaps"]
            cite = next(m for m in evidence["cited"] if m["id"] == f"om_{key}_done")
            assert cite["created_at"] == evidence["anchor"]["created_at"]
            assert not cite["source"]["truncated"] and cite["text"].endswith("验收凭据：签字项齐全。")
            source = cite["source"]
            assert source["position"] == 9 and source["thread_id"] == f"omt_{key}"
            assert source["reply_to"] == source["root_id"] == evidence["anchor"]["id"]
            assert source["quote_ids"] == [evidence["anchor"]["id"]] and not source["chat_link_only"]
            assert "openthreadid=omt_" + key in cite["href"] and "thread_position=9" in cite["href"]
            assert "position=356" not in cite["href"]
            expansions[key] = (evidence, cite)
            set_checkpoints("UPDATE feishu_suggestions SET checked_at=1 WHERE id=?", evidence["id"])

        edge_scan("new")
        for key, (evidence, cite) in expansions.items():
            wait_for(lambda: sql(db, "SELECT checked_at FROM feishu_suggestions WHERE id=?", evidence["id"])[0][0],
                     lambda at: at > 1)
            refreshed = use("read", evidence["id"])["evidence"]
            assert refreshed["revision"] == evidence["revision"]
            assert [c for c in refreshed["cited"] if c["id"] == f"om_{key}_done"] == [cite]
        print("PASS all three sparse exact-read shapes preserve same-second source and closure, reject nine conflicting reads, and keep cited provenance after background refresh", flush=True)

        expansion_anchors = {e["anchor"]["id"] for e, _ in expansions.values()}

        def expansion_attempts():
            return sum(json.loads(line)[0] in expansion_anchors
                       for line in assessor_log.read_text().splitlines())

        attempts_before_conflict = expansion_attempts()
        for evidence, _ in expansions.values():
            set_checkpoints("UPDATE feishu_suggestions SET checked_at=1 WHERE id=?", evidence["id"])
        edge_scan("new", conflicting_batch_locator=True)
        for key, (evidence, cite) in expansions.items():
            wait_for(lambda: sql(db, "SELECT checked_at FROM feishu_suggestions WHERE id=?", evidence["id"])[0][0],
                     lambda at: at > 1)
            refreshed = use("read", evidence["id"])["evidence"]
            assert refreshed["assessment"] == evidence["assessment"]
            assert refreshed["revision"] == evidence["revision"]
            assert [c for c in refreshed["cited"] if c["id"] == f"om_{key}_done"] == [cite]
            [listed] = [m for m in refreshed["replies"] if m["id"] == f"om_{key}_done"]
            assert listed["source"]["position"] == 9 and listed["href"] == cite["href"]
        probes = [json.loads(line) for line in (root / "fixture-batch-locator-probes.jsonl").read_text().splitlines()]
        assert {probe["id"] for probe in probes} == {cite["id"] for _, cite in expansions.values()}
        assert all(probe["batch"] > 1 for probe in probes)
        assert any(probe["id"] == "om_expandpos_done" and probe["position"] == "9" and
                   "thread_position=999" in probe["href"] for probe in probes)
        assert expansion_attempts() == attempts_before_conflict
        print("PASS conflicting batch reply links cannot rewrite published same-version citations, list locations or assessment state", flush=True)

        assert len(cli("chat", "read", "main")["messages"]) == before_threads
        print("PASS topic changes through exact lookup and discovery discard old cursors; same-name roles swap despite identical display, labels alone do not invalidate; verified five-link closure and body-free promotion across pages", flush=True)
        if args.screenshots:
            subprocess.run(["node", WEB / "tests/feishu-suggestions.mjs"], env={
                **env, "TEND_SCREENSHOTS": str(args.screenshots), "TEND_FEISHU_ROLES": role_id,
            }, check=True, timeout=45)
            subprocess.run(["node", WEB / "tests/feishu-suggestions.mjs"], env={
                **env, "TEND_SCREENSHOTS": str(args.screenshots),
                "TEND_FEISHU_EXPANDED": expansions["expandpos"][0]["id"],
            }, check=True, timeout=45)

    # Simulate elapsed time while Tend was stopped. Keep an active card with
    # one expired origin as well as a fully expired suggestion whose explicit
    # snapshots survive. The provider is now persistently failing identity.
    expired = at - 8 * 86400
    set_checkpoints("UPDATE feishu_suggestions SET first_at=?,last_at=? WHERE id=?", expired, expired, id)
    with sqlite3.connect(db) as conn:
        raw = conn.execute("SELECT evidence FROM feishu_suggestions WHERE id=?", (release_id,)).fetchone()[0]
        evidence = json.loads(raw)
        evidence["anchor"]["created_at"] = expired
        evidence["mentions"][0]["created_at"] = expired
        conn.execute("UPDATE feishu_suggestions SET evidence=?,first_at=? WHERE id=?",
                     (json.dumps(evidence), expired, release_id))
        conn.execute("UPDATE feishu_mentions SET created_at=? WHERE message_id='om_release_anchor'", (expired,))
        raw = conn.execute("SELECT evidence FROM feishu_suggestions WHERE id=?", (spec_id,)).fetchone()[0]
        evidence = json.loads(raw)
        [old_quote] = evidence["direct"]
        old_quote["created_at"] = expired
        conn.execute("UPDATE feishu_suggestions SET evidence=?,aux_first_at=? WHERE id=?",
                     (json.dumps(evidence), expired, spec_id))
    set_state("wrong-user")
    with server(args.server, root, env, **options):
        wait_scan("failed", gap="identity")
        use("read", id, error="HTTP 404")
        assert sql(db, "SELECT count(*) FROM feishu_suggestions WHERE id=?", id) == [(0,)]
        assert sql(db, "SELECT count(*) FROM feishu_mentions WHERE message_id='om_release_anchor'") == [(0,)]
        active = use("read", release_id)
        assert active["evidence"]["anchor"]["id"] == "om_release_update" and active["ignored"]
        assert status(id, updated) == direct
        assert use("discuss", id, before["revision"], existing)["chat_id"] == existing
        current_spec = use("read", spec_id)["evidence"]
        assert current_spec["id"] == spec_id and current_spec["direct"] == []
        [(clean_raw, original_version)] = sql(db, """SELECT e.evidence,s.evidence
          FROM feishu_suggestions e,feishu_discussion_snapshots s
          WHERE e.id=? AND s.chat_id=?""", spec_id, original_chat)
        assert not json.loads(clean_raw)["direct"] and original_version == snapshot
        print("PASS provider-independent retention trims active/expired material but preserves explicit old receipts and snapshots", flush=True)

    muted, normal = "oc_rule_muted", "oc_rule_normal"
    rules_base = int(time.time())
    set_state("recover", chat_rules="initial", rules_base=rules_base)
    # Leave one real card pending, with context available but no assessor
    # configured. It must not start when the assessor is enabled on restart.
    config = json.loads(feishu.read_text())
    feishu.write_text(json.dumps({key: value for key, value in config.items() if key != "agent"}))
    with server(args.server, root, env, **options):
        history = wait_for(lambda: card("om_rule_history"),
                           lambda row: row and row["evidence"]["chat_name"] == "发布值班协作")
        hist = history["evidence"]["id"]
        rev = history["evidence"]["revision"]
        pending_rule = wait_for(lambda: card("om_rule_pending"),
                                lambda row: row and row["evidence"]["context_status"] != "pending")
        assert pending_rule["assessment_status"] == "pending"
        use("handoff", hist, rev)
        receipt = wait_for(lambda: status(hist, rev), lambda r: r and r["request"]["status"] == "sent")
        use("ignore-chat", "发布值班协作", error="stable Feishu oc_ chat ID")
        assert use("ignore-chat", "oc_not_seen_yet")["ignored"]
        [unknown] = use("ignored-chats")["ignored_chats"]
        assert unknown["chat_id"] == "oc_not_seen_yet" and unknown["chat_name"] is None
        assert not use("restore-chat", "oc_not_seen_yet")["ignored"]
        assert use("ignore-chat", muted) == {"chat_id": muted, "ignored": True}
        [rule] = use("ignored-chats")["ignored_chats"]
        assert use("ignore-chat", muted)["ignored"] and use("ignored-chats")["ignored_chats"] == [rule]
        assert rule["chat_name"] == "发布值班协作" and rule["chat_id"] == muted
        assert card("om_rule_history") is None and card("om_rule_pending") is None
        assert card("om_rule_peer")["chat_id"] == normal
        assert use("read", hist)["chat_ignored"] and status(hist, rev) == receipt
        snapshot = sql(db, "SELECT evidence FROM feishu_discussion_snapshots WHERE suggestion_id=?", hist)
        during = rule["ignored_at_ms"] + 1
        previous = wait_scan("idle")["scan"]["checkpoint_at"]

    feishu.write_text(json.dumps(config))
    set_state("recover", chat_rules="mixed", rules_base=rules_base, during_at_ms=during)
    wait_for(lambda: int(time.time()), lambda seconds: seconds > max(previous, during // 1000 + 1))
    calls_before = len(list_calls())
    with server(args.server, root, env, **options):
        def assessed(anchor):
            return wait_for(lambda: card(anchor), lambda row: row and row["assessment_status"] == "assessed")

        fresh = assessed("om_rule_normal_new")
        assert fresh["evidence"]["chat_name"] == rule["chat_name"] and fresh["chat_id"] == normal
        assert wait_scan("idle")["scan"]["checkpoint_at"] > previous
        assert use("ignored-chats")["ignored_chats"] == [rule]
        hydrations = [json.loads(c[c.index("--params") + 1])["message_ids"] for c in list_calls()[calls_before:]
                      if c[:3] == ["api", "GET", "/open-apis/im/v1/messages/mget"]]
        assert any({"om_rule_missing_meta", "om_rule_normal_new"} <= set(ids) for ids in hydrations)
        assert not any({"om_rule_muted_mention", "om_rule_history", "om_rule_pending"} & set(ids) for ids in hydrations)
        assert use("read", pending_rule["evidence"]["id"])["assessment_status"] == "pending"
        assert use("read", hist)["evidence"] == history["evidence"]
        assert not any("om_rule_history" in line or "om_rule_pending" in line
                       for line in assessor_log.read_text().splitlines())

        assert use("restore-chat", muted) == {"chat_id": muted, "ignored": False}
        assert use("ignored-chats")["ignored_chats"] == []
        [(resumed,)] = sql(db, "SELECT resumed_at_ms FROM feishu_chat_rules WHERE chat_id=?", muted)
        use("restore-chat", muted)
        assert sql(db, "SELECT resumed_at_ms FROM feishu_chat_rules WHERE chat_id=?", muted) == [(resumed,)]
        assert not use("read", hist)["chat_ignored"]
        set_state("recover", chat_rules="restored", rules_base=rules_base, during_at_ms=during,
                  resumed_at_ms=resumed)
        wait_for(lambda: int(time.time()), lambda seconds: seconds > (resumed + 1) // 1000)
        set_checkpoints("UPDATE feishu_suggestions SET checked_at=0 WHERE id=?", hist)
        use("sync")
        after = assessed("om_rule_resumed")["evidence"]
        assert not after["direct"] and "chat_resume_boundary" in after["observation"]["gaps"]
        assert not sql(db, """SELECT message_id FROM feishu_mentions WHERE message_id IN
            ('om_rule_muted_mention','om_rule_missing_meta','om_rule_just_before','om_rule_muted_reply')""")
        reread = wait_for(lambda: use("read", hist)["evidence"],
                          lambda ev: any(m["id"] == "om_rule_after_reply" for m in ev["replies"]))
        assert [m["id"] for m in reread["replies"]] == ["om_rule_after_reply"]
        assert status(hist, rev) == receipt
        assert sql(db, "SELECT evidence FROM feishu_discussion_snapshots WHERE suggestion_id=?", hist) == snapshot
        print("PASS persistent same-name chat rules, mixed single-page discovery, early hydration skip, paused jobs, receipt retention and millisecond restore boundary", flush=True)

        if args.screenshots:
            subprocess.run(["node", WEB / "tests/feishu-suggestions.mjs"], env={
                **env, "TEND_SCREENSHOTS": str(args.screenshots),
                "TEND_FEISHU_CHAT_RULE": hist,
            }, check=True, timeout=45)


def verify_assessment_continuity(args, root, db, env, options, cli, use, card, set_state, update):
    private = root / "assessor-home"
    sessions = private / ".codex-ark" / "sessions"
    stubborn = private / "invalid-basis-om_qa_anchor"
    stubborn.write_text("always")
    hold_first = private / "hold-qa-assessment"
    hold_first.touch()
    (private / "invalid-basis-om_qa_independent").write_text("once")
    (private / "system-meter-fixture").touch()
    (root / "fixture-qa-read-parent").touch()
    set_state("recover", same_topic_independent=True)

    def status(anchor, expected):
        return wait_for(lambda: card(anchor), lambda c: c and c["assessment_status"] == expected)

    def attempts(id):
        return sql(db, """SELECT a.thread,a.turn,f.material_revision,f.chat_rule_version,l.selected_model,
                                  (SELECT COUNT(*) FROM token_agent_requests r WHERE r.thread=a.thread AND r.turn=a.turn)
                           FROM feishu_assessment_attempts f JOIN token_agent_attempts a ON a.id=f.attempt
                           JOIN token_feishu_attempt_launch l ON l.attempt=f.attempt
                           WHERE f.suggestion_id=? AND f.owner='ou_fixture_owner' ORDER BY f.attempt""", id)

    def rollout(thread, directory=sessions):
        return directory / f"rollout-2026-01-01T00-00-00-{thread}.jsonl"

    def native(thread, kind="fixture_input", *, directory=sessions):
        return [row["payload"] for row in map(json.loads, rollout(thread, directory).read_text().splitlines())
                if row["type"] == kind]

    def retry(id):
        update("UPDATE feishu_suggestions SET assessed_at=1 WHERE id=?", id)

    def fail_turn(id, mode, edit):
        fault = private / "abort-turn-om_qa_anchor"
        fault.write_text(mode)
        rescan(id, progress=True, continuity_edit=edit)
        wait_for(fault.exists, lambda exists: not exists)
        status("om_qa_anchor", "failed")

    def rescan(id, **state):
        set_state("recover", same_topic_independent=True, **state)
        update("UPDATE feishu_suggestions SET checked_at=1 WHERE id=?", id)
        use("sync")
        wait_for(lambda: sql(db, "SELECT checked_at FROM feishu_suggestions WHERE id=?", id)[0][0], lambda t: t > 1)

    with server(args.server, root, env, **options):
        wait_for((private / "qa-assessment-has-input").exists, bool)
        id = card("om_qa_anchor")["evidence"]["id"]
        # Downgrade coverage after the full-coverage first turn has started
        # but before its invalid answer and the correction are settled.
        update("""UPDATE feishu_suggestions
                   SET context_cursor=NULL,evidence=json_set(evidence,'$.context_status','unavailable',
                   '$.observation.after_status','unavailable',
                   '$.observation.gaps',json('["source_unavailable"]')) WHERE id=?""", id)
        hold_first.unlink()
        original = status("om_qa_anchor", "failed")["evidence"]
        independent = status("om_qa_independent", "assessed")["evidence"]
        id = original["id"]
        assert id != independent["id"]
        assert original["anchor"]["source"]["thread_id"] == independent["anchor"]["source"]["thread_id"] == "omt_qa"
        own = attempts(id)
        other = attempts(independent["id"])
        assert len(own) == len(other) == 2
        thread, = {row[0] for row in own}
        separate, = {row[0] for row in other}
        assert thread != separate
        assert {row[2] for row in own} == {own[0][2]}
        assert len({row[1] for row in own + other}) == 4
        assert all(row[3:] == (0, "fixture-confirmed-model", 1) for row in own + other)
        initial, correction = native(thread)
        assert initial["anchor"]["id"] == "om_qa_anchor"
        assert "om_qa_independent" not in {m["id"] for m in [*initial["before"], *initial["after"]]}
        assert correction["kind"] == "delta" and correction["upsert"] == [] and correction["removed_ids"] == []
        assert correction["validation_feedback"]["code"] == "question_basis"
        assert native(separate)[0]["anchor"]["id"] == "om_qa_independent"
        assert native(separate)[1]["validation_feedback"]["code"] == "question_basis"
        assert initial["observation"]["after_status"] == "read"
        assert correction["observation_changes"]["after_status"] == "unavailable"
        retry(id)

    # Restart, overlap scan, recovery of previously known coverage and an expired retry timer must not wake a blocked revision.
    with server(args.server, root, env, **options):
        rescan(id)
        time.sleep(2.2)
        assert card("om_qa_anchor")["assessment_status"] == "failed"
        assert attempts(id) == own
        stubborn.unlink()

        # Real new evidence reopens it. A temporary resume error retains the thread
        # and does not even register a model attempt.
        (private / f"transient-resume-{thread}").touch()
        rescan(id, progress=True)
        wait_for(lambda: (private / f"transient-resume-{thread}").exists(), lambda exists: not exists)
        status("om_qa_anchor", "failed")
        assert attempts(id) == own and native(thread) == [initial, correction]
        update("UPDATE feishu_suggestions SET assessed_at=1 WHERE id=?", id)
        status("om_qa_anchor", "assessed")
        third = native(thread)[-1]
        assert len(attempts(id)) == 3
        assert [m["id"] for m in third["upsert"]] == ["om_qa_next"] and not third["removed_ids"]
        assert "validation_feedback" not in third
        assert third["from_material_revision"] == own[0][2] < third["material_revision"]

        # A transport loss after admission retains the native input.
        fail_turn(id, "after-input", 1)
        edit = native(thread)[-1]
        assert [m["id"] for m in edit["upsert"]] == ["om_qa_next"]
        assert "第 1 版" in edit["upsert"][0]["text"]
        assert len(attempts(id)) == 4
        retry(id)

    with server(args.server, root, env, **options):
        status("om_qa_anchor", "assessed")
        recovered = native(thread)[-1]
        assert len(attempts(id)) == 5
        assert recovered["from_material_revision"] == recovered["material_revision"] == edit["material_revision"]
        assert recovered["upsert"] == [] and recovered["removed_ids"] == []
        assert {row[0] for row in attempts(id)} == {thread}

        # These failures allocate a turn ID but do not retain the input.
        # Full native history may even contain a placeholder for the client ID.
        for edit, mode in [(2, "empty-completion"), (3, "empty-after-ack")]:
            fail_turn(id, mode, edit)
            rejected = native(thread, "fixture_rejected_input")[-1]
            retry(id)
            status("om_qa_anchor", "assessed")
            resent = native(thread)[-1]
            assert resent["upsert"] == rejected["upsert"]
            assert resent["material_revision"] == rejected["material_revision"]
            assert resent["from_material_revision"] < resent["material_revision"]
            [row] = resent["upsert"]
            assert row["id"] == "om_qa_next" and f"第 {edit} 版" in row["text"]

        # The original attempt got no live turn ID, but its input and
        # response are in native history. Recover the same metering key.
        fail_turn(id, "lost-start", 4)
        [unbound] = [row for row in attempts(id) if row[1] is None]
        assert unbound[0] == thread
        original_native = native(thread, "fixture_turn")[-1]
        old_attempt = original_native["items"][0]["clientId"]
        original_turn = original_native["id"]
        retry(id)
        status("om_qa_anchor", "assessed")
        assert native(thread)[-1]["upsert"] == []
        assert sql(db, "SELECT turn FROM token_agent_attempts WHERE id=?", old_attempt) == [(original_turn,)]
        for job in ("fixture-feishu-historical-first", "fixture-feishu-historical-repeat"):
            cli("token-usage", "backfill", "--all", "--job", job)
            wait_for(lambda: cli("token-usage", "status", job), lambda result: result["state"].startswith("finished"))
            assert sql(db, "SELECT detail,responses FROM token_agent_backfill WHERE job=? AND attempt=?",
                       job, old_attempt) == [(None, 1)]
            assert sql(db, """SELECT count(*) FROM token_agent_requests
                            WHERE thread=? AND turn=? AND response='fixture-recovered-response'""",
                       thread, original_turn) == [(1,)]

        # A false negative with an intact original cannot fork the card.
        before = attempts(id)
        false_missing = private / f"missing-resume-{thread}"
        false_missing.touch()
        rescan(id, progress=True, continuity_edit=5)
        wait_for(false_missing.exists, lambda exists: not exists)
        status("om_qa_anchor", "failed")
        assert attempts(id) == before

        # Nor can absence be inferred when the original home cannot be
        # authoritatively searched, even if no active rollout is visible.
        offline = private / "saved-fixture-rollout.jsonl"
        rollout(thread).rename(offline)
        bad_root = sessions.parent / "archived_sessions"
        bad_root.write_text("fixture unreadable session layout")
        retry(id)
        wait_for(lambda: sql(db, "SELECT assessed_at FROM feishu_suggestions WHERE id=?", id)[0][0],
                 lambda t: t > 1)
        assert attempts(id) == before
        bad_root.unlink()
        offline.rename(rollout(thread))
        retry(id)
        status("om_qa_anchor", "assessed")
        assert {row[0] for row in attempts(id)} == {thread}
        assert [m["id"] for m in native(thread)[-1]["upsert"]] == ["om_qa_next"]


    # On restart Tend may prepare an empty home at the same canonical path.
    # The prior directory and its native record are still intact elsewhere.
    home = sessions.parent
    original_home = private / "temporarily-detached-home"
    saved_stamp, = sql(db, "SELECT home_stamp FROM feishu_assessment_sessions WHERE suggestion_id=?", id)
    before = attempts(id)
    old_inode = home.stat().st_ino
    home.rename(original_home)
    with server(args.server, root, env, **options):
        assert home.stat().st_ino != old_inode
        rescan(id, progress=True, continuity_edit=6)
        status("om_qa_anchor", "failed")
        assert attempts(id) == before
        assert sql(db, "SELECT home_stamp FROM feishu_assessment_sessions WHERE suggestion_id=?", id) == [saved_stamp]
        assert (original_home / "sessions" / rollout(thread).name).is_file()
    home.rename(private / "empty-replacement-home")
    original_home.rename(home)
    assert home.stat().st_ino == old_inode
    with server(args.server, root, env, **options):
        retry(id)
        status("om_qa_anchor", "assessed")
        assert len(attempts(id)) == len(before) + 1 and {row[0] for row in attempts(id)} == {thread}
        [latest_edit] = native(thread)[-1]["upsert"]
        assert latest_edit["id"] == "om_qa_next" and "第 6 版" in latest_edit["text"]

        # A confirmed loss in a readable home sends only the current full packet.
        rollout(thread).unlink()
        rescan(id, progress=True, continuity_edit=7)
        status("om_qa_anchor", "assessed")
        replacement, = {row[0] for row in attempts(id)} - {thread}
        first, = native(replacement)
        assert first.get("kind") != "delta" and first["anchor"]["id"] == "om_qa_anchor"
        assert any("第 7 版" in m["text"] for m in first["after"])
        assert not any("第 6 版" in m["text"] for m in first["after"])

        # A real first completion of partial coverage, with no new message
        # version on that scan, is still allowed to advance a blocked card.
        stubborn.write_text("always")
        rescan(id, progress=True, continuity_edit=8, continuity_partial=True)
        status("om_qa_anchor", "failed")
        first_partial, partial_correction = native(replacement)[-2:]
        assert first_partial["observation_changes"]["after_status"] == "partial"
        stubborn.unlink()
        rescan(id, progress=True, continuity_edit=8)
        status("om_qa_anchor", "assessed")
        complete = native(replacement)[-1]
        assert complete["upsert"] == [] and complete["observation_changes"]["after_status"] == "read"
        assert complete["material_revision"] > partial_correction["material_revision"]
        all_attempts = attempts(id)
        assert len({row[1] for row in all_attempts}) == len(all_attempts)
        # Store the old response on disk, but do not deliver its startup
        # receipt or any live notifications. Then stop and change homes
        # without allowing a same-home retry.
        fail_turn(id, "lost-start", 9)
        old_native = native(replacement, "fixture_turn")[-1]
        lost_attempt = old_native["items"][0]["clientId"]
        lost_turn = old_native["id"]
        assert sql(db, "SELECT turn FROM token_agent_attempts WHERE id=?", lost_attempt) == [(None,)]
    # Explicitly changing the configured path is a different case from
    # finding a new inode behind unchanged configuration. The original
    # rollout and each old launch binding must stay where they were.
    old_record = rollout(replacement).read_bytes()
    old_launches = sql(db, """SELECT f.attempt,a.thread,a.turn,l.codex_home
                          FROM feishu_assessment_attempts f JOIN token_agent_attempts a ON a.id=f.attempt
                          JOIN token_feishu_attempt_launch l ON l.attempt=f.attempt
                          WHERE f.suggestion_id=? ORDER BY f.attempt""", id)
    feishu_config = options["feishu_config"]
    config = json.loads(feishu_config.read_text())
    next_private = root / "configured-next-assessor-home"
    next_private.mkdir()
    (next_private / "system-meter-fixture").touch()
    config["agent"]["home"] = str(next_private)
    feishu_config.write_text(json.dumps(config))
    next_home = next_private / ".codex-ark"
    next_sessions = next_home / "sessions"
    with server(args.server, root, env, **options):
        rescan(id, progress=True, continuity_edit=10)
        status("om_qa_anchor", "assessed")
        rotated, = {row[0] for row in attempts(id)} - {thread, replacement}
        full, = native(rotated, directory=next_sessions)
        assert full.get("kind") != "delta" and full["anchor"]["id"] == "om_qa_anchor"
        assert any("第 10 版" in m["text"] for m in full["after"])
        assert not any("第 9 版" in m["text"] for m in full["after"])
        rescan(id, progress=True, continuity_edit=11)
        status("om_qa_anchor", "assessed")
        _, delta = native(rotated, directory=next_sessions)
        [current_edit] = delta["upsert"]
        assert delta["kind"] == "delta" and "第 11 版" in current_edit["text"]
        assert rollout(replacement).read_bytes() == old_record
        launches = sql(db, """SELECT f.attempt,a.thread,a.turn,l.codex_home
                           FROM feishu_assessment_attempts f JOIN token_agent_attempts a ON a.id=f.attempt
                           JOIN token_feishu_attempt_launch l ON l.attempt=f.attempt
                           WHERE f.suggestion_id=? ORDER BY f.attempt""", id)
        assert [row for row in launches if row[1] != rotated] == old_launches
        assert [row[3] for row in launches if row[1] == rotated] == [str(next_home)] * 2
        assert [row[-1] for row in attempts(id) if row[0] == rotated] == [1, 1]
        [(saved,)] = sql(db, "SELECT home_stamp FROM feishu_assessment_sessions WHERE suggestion_id=?", id)
        assert json.loads(saved)["stamp"]["inode"] == next_home.stat().st_ino
        # Only explicit history repair binds the old response. The latest
        # session is already on a different thread and cannot provide it.
        assert sql(db, "SELECT turn FROM token_agent_attempts WHERE id=?", lost_attempt) == [(None,)]
        assert sql(db, "SELECT thread FROM feishu_assessment_sessions WHERE suggestion_id=?", id) == [(rotated,)]
        # Even a matching copy at the old path cannot establish identity
        # when it is not the original directory.
        detached = private / "detached-original-after-rotation"
        home.rename(detached)
        sessions.mkdir(parents=True)
        rollout(replacement).write_bytes(old_record)
        job = "fixture-feishu-rotated-unverified-home"
        cli("token-usage", "backfill", "--all", "--job", job)
        wait_for(lambda: cli("token-usage", "status", job), lambda result: result["state"].startswith("finished"))
        assert sql(db, "SELECT detail,responses FROM token_agent_backfill WHERE job=? AND attempt=?",
                   job, lost_attempt) == [("source_unreadable", 0)]
        assert sql(db, "SELECT turn FROM token_agent_attempts WHERE id=?", lost_attempt) == [(None,)]
        home.rename(private / "unverified-copy-after-rotation")
        detached.rename(home)
        for job in ("fixture-feishu-rotated-first", "fixture-feishu-rotated-repeat"):
            cli("token-usage", "backfill", "--all", "--job", job)
            wait_for(lambda: cli("token-usage", "status", job), lambda result: result["state"].startswith("finished"))
            assert sql(db, """SELECT a.thread,a.turn,l.codex_home,l.turn_completed
                              FROM token_agent_attempts a JOIN token_feishu_attempt_launch l ON l.attempt=a.id
                              WHERE a.id=?""", lost_attempt) == [(replacement, lost_turn, str(home), 1)]
            assert sql(db, "SELECT detail,responses FROM token_agent_backfill WHERE job=? AND attempt=?",
                       job, lost_attempt) == [(None, 1)]
            assert sql(db, """SELECT count(*) FROM token_agent_requests
                              WHERE thread=? AND turn=? AND response='fixture-recovered-response'""",
                       replacement, lost_turn) == [(1,)]
        assert rollout(replacement).read_bytes() == old_record
    print("PASS explicit home path transition sends a current full packet, then a delta, and two backfills recover the original unacknowledged response exactly once after rotation", flush=True)
    print("PASS per-card threads, exact deltas, coverage recovery without wake loops, verified native input recovery, lost-start backfill and original-home identity fencing", flush=True)


def verify_provider_shutdown(args, root, env, options, stop):
    server_pid = root / "server-pid"
    entered = root / "hung-provider-pids"
    with server(args.server, root, env, **options, pid_file=server_pid):
        wait_for(entered.exists, bool)
        pids = json.loads(entered.read_text())
        pids = [os.pidfd_open(pid) for pid in pids]
        try:
            with selectors.DefaultSelector() as pending:
                for pid in pids:
                    pending.register(pid, selectors.EVENT_READ)
                os.kill(int(server_pid.read_text()), stop)
                deadline = time.monotonic() + 10
                while pending.get_map():
                    ready = pending.select(max(0, deadline - time.monotonic()))
                    assert ready, "timed out waiting for the CLI process group after Server exit"
                    for key, _ in ready:
                        pending.unregister(key.fd)
        finally:
            for pid in pids:
                try:
                    signal.pidfd_send_signal(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                finally:
                    os.close(pid)
    print(f"PASS TERM-resistant CLI and descendant expire after Server {stop.name}", flush=True)


def verify_rule_races(args, root, db, env, options, use, card, wait_scan, list_calls, set_state):
    home = root / "assessor-home"

    def read_if_present(path):
        try:
            return path.read_text()
        except FileNotFoundError:
            return ""

    (home / "hold-race-rollout").touch()
    set_state("recover", rule_race="launch")
    with server(args.server, root, env, **options):
        entered = home / "entered-race-rollout"
        pid_text, path = wait_for(lambda: read_if_present(entered), lambda text: text.endswith("\n")).splitlines()
        pid = int(pid_text)
        [(thread,)] = wait_for(
            lambda: sql(db, "SELECT thread FROM token_agent_attempts WHERE source='feishu' AND process_pid=?", pid),
            bool,
        )
        assert path.endswith(f"-{thread}.jsonl")
        assert use("ignore-chat", "oc_race_launch")["ignored"]

        def release_rollout():
            try:
                writer = os.open(path, os.O_WRONLY | os.O_NONBLOCK)
            except OSError as exc:
                if exc.errno == errno.ENXIO:
                    return False
                raise
            os.close(writer)
            return True

        def stopped():
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                return True
            return False

        wait_for(release_rollout, bool)
        wait_for(stopped, bool)
        assert not (home / "race-starts.jsonl").exists()
        assert sql(db, "SELECT turn FROM token_agent_attempts WHERE thread=?", thread) == [(None,)]
        print("PASS ignore after metering but before turn/start never sends the original material", flush=True)

        for mode in ("identity", "read"):
            chat_id = f"oc_race_{mode}"
            start = len(list_calls())
            if mode == "read":
                (root / "hold-race-read").touch()
                (root / "hold-race-timeout").touch()
            set_state("recover", rule_race=mode)
            use("sync")
            actual = root / f"entered-race-{mode}"
            wrapped = root / "entered-race-timeout"
            wait_for(lambda: actual.exists() or wrapped.exists(), bool)
            was_wrapped = wrapped.exists()
            if was_wrapped:
                # The old wrapper can run and return from spawn without the
                # CLI itself having started. Release it only after ignore.
                assert mode == "read" and not actual.exists()
            assert use("ignore-chat", chat_id)["ignored"]
            if was_wrapped:
                (root / "hold-race-timeout").unlink()
                wait_for(actual.exists, bool)
            (root / f"hold-race-{mode}").unlink()
            output = home / f"om_race_{mode}-tool-result.json"
            assert json.loads(wait_for(lambda: read_if_present(output), lambda text: text.endswith("]"))) == [
                False, {"gap": "source_unavailable"},
            ]
            dynamic_pages = [json.loads(c[c.index("--params") + 1]) for c in list_calls()[start:]
                             if c[:3] == ["api", "GET", "/open-apis/im/v1/messages"]]
            started = [q for q in dynamic_pages if q["page_size"] == "12" and q["container_id"] == chat_id]
            assert len(started) == int(mode == "read" and not was_wrapped), started
            assert sql(db, "SELECT assessment_state FROM feishu_suggestions WHERE chat_id=?", chat_id) == [("pending",)]
        print("PASS ignore stops not-yet-launched dynamic provider reads and drops in-flight material before the tool reply", flush=True)

        previous = wait_scan("idle")["scan"]["checkpoint_at"]
        wait_for(lambda: int(time.time()), lambda now: now > previous)
        (root / "hold-race-hydrate").touch()
        set_state("recover", rule_race="hydrate")
        use("sync")
        wait_for((root / "entered-race-hydrate").exists, bool)
        assert use("ignore-chat", "oc_race_hydrate")["ignored"]
        (root / "hold-race-hydrate").unlink()
        wait_for(lambda: card("om_race_normal"), bool)
        assert wait_scan("idle")["scan"]["checkpoint_at"] > previous
        assert not sql(db, "SELECT message_id FROM feishu_mentions WHERE message_id='om_race_hydrate'")
        print("PASS a known missing hydration row ignored mid-batch cannot hold other chats or the scan checkpoint", flush=True)


if __name__ == "__main__":
    main()
