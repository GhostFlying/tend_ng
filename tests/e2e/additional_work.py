"""Verify native category decisions, original Task reuse and actual re-delegation claims."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile
from threading import Event
from urllib.parse import urlencode

from chat import lose_first_response, wait_for
from issue_title import Fixture, TESTS, WEB
from runtime_agent_categories import category

import additional_work_app_server as sample

PATH = "/api/v1/agents/implementation-usage"
ECONOMY = "implementation-economy"
OLD_ONLY = "retiring-work"
TOP_ONLY = "top-only"
DISABLED = "disabled-work"
APP = TESTS / "fixtures/additional_work_app_server.py"


def exercise(args, root, verify_browser=None):
    f = Fixture(args, root, APP)
    f.env["TEND_AGENT_CONFIG_RELOAD_SECONDS"] = "1"
    f.settings["slot_limit"] = 6
    f.settings["agents"].extend([
        {"id": "economy", "category": ECONOMY, "revision": "one", "model": "fixture-economy"},
        {"id": "complex", "category": sample.COMPLEX, "revision": "one", "model": "fixture-complex"},
        {"id": "partner", "category": sample.PARTNER, "revision": "one", "model": "fixture-partner"},
        {"id": "reviewer", "category": "review", "revision": "one", "model": "fixture-reviewer"},
    ])
    config = root / "runner.json"
    config.write_text(json.dumps(f.settings))
    catalogue = root / "server.agent-categories.json"

    def publish(entries):
        pending = catalogue.with_suffix(".new")
        pending.write_text(json.dumps(entries))
        pending.replace(catalogue)

    unchanged = [category(TOP_ONLY, delegated=False), category(DISABLED, enabled=False)]
    publish([*unchanged, category(OLD_ONLY)])
    paused = Event()
    recorded_drop = Event()
    raised_claim = None

    def drop_once(reply):
        nonlocal raised_claim
        for assignment in reply.get("assignments", []):
            if assignment["work"]["title"] == sample.CHILDREN["raised"][0]:
                raised_claim = assignment["placement"]["assignment_id"]
        if not raised_claim or raised_claim not in reply.get("confirmed_receipts", []):
            return False
        recorded_drop.set()
        return True

    def overview():
        return f.request(PATH)

    def count():
        return overview()["additional_delegations"]["count"]

    def ids(entries):
        assert all(entry["description"].strip() for entry in entries)
        return {entry["id"] for entry in entries}

    def descriptions(entries):
        assert all(entry["description"].strip() for entry in entries)
        return {entry["id"]: entry["description"] for entry in entries}

    def generic_guidance(guidance):
        assert "original delegation" in guidance
        assert "category IDs and descriptions provided for this decision" in guidance
        assert "do not assume any other category or tier exists" in guidance
        lowered = guidance.lower()
        assert "economy" not in lowered and "complex" not in lowered and "regular implementation" not in lowered

    def schema_property(tools, tool_name, property_name):
        tool = next(entry for entry in tools if entry["name"] == tool_name)
        return tool["inputSchema"]["properties"][property_name]

    def work_runs(task, minimum):
        rows = wait_for(lambda: f.sql(
            "SELECT r.id,r.thread_id,r.native_context FROM local_runs r JOIN received_assignments a "
            "ON a.id=r.assignment_id WHERE a.task_id=? AND r.thread_id IS NOT NULL ORDER BY r.rowid",
            task, database="runner"), lambda rows: len(rows) >= minimum)
        return [(f.read(f"work-{run}.json"), run, thread, key) for run, thread, key in rows[:minimum]]

    def send_issue(issue, message):
        m = f.cli("issue", "message", issue, message)["message_id"]
        wait_for(lambda: f.sql("SELECT run_id FROM local_issue_inputs WHERE payload->'message'->>'id'=?",
                              m, database="runner"), bool)

    with f.start_server(), lose_first_response(
        f.address, drop_when=drop_once, block_requests=lambda _: paused.is_set(),
    ) as (proxy, posted), f.run(proxy):
        f.owners_ready()
        empty = overview()
        assert empty["additional_delegations"] == {"count": 0, "through": 0}
        # Simulate an upgrade with a v27 Router thread that the App Server
        # would successfully resume if Tend selected it. Its persisted Chat
        # transcript remains available to the new version.
        (root / f"tools-{sample.LEGACY_ROUTER}.json").write_text("{}")
        f.sql("INSERT INTO router_threads (chat_id,thread_id,tool_revision,model) VALUES ('main',?,27,NULL)",
              sample.LEGACY_ROUTER)
        f.sql("INSERT INTO chat_messages (id,chat_id,text) VALUES ('prior-message','main',?)", sample.PRIOR_MESSAGE)
        f.sql("INSERT INTO router_inputs (seq,message_seq,chat_id,outcome) "
              "SELECT seq,seq,'main','completed' FROM chat_messages WHERE id='prior-message'")
        original_msg = f.send(sample.OLD)
        original = f.read(f"dispatch-{sample.OLD}.json")
        issue, task = original["issue_id"], original["task_id"]
        [(first, first_run, thread, resume_key)] = work_runs(task, 1)
        first_router = f.read(f"router-{sample.OLD}.json")
        assert first_router["thread"] != sample.LEGACY_ROUTER and not first_router["prior_message"]
        assert not (root / "legacy-router-resumed.json").exists()
        launch = f.read("router-launch.json")
        instructions = launch["developerInstructions"]
        assert "Use the category decision context for this input and its stable IDs" in instructions
        assert "After any rebase or conflict resolution" in instructions
        assert "that review's conclusion" in instructions
        assert "For a deployment-specific category, use tend_agent_candidates" not in instructions
        assert "issue-router" not in instructions
        assert "top-level coordination category from the category decision context" in instructions
        assert OLD_ONLY not in instructions and OLD_ONLY not in json.dumps(launch["dynamicTools"])
        [(migrated, revision)] = f.sql("SELECT thread_id,tool_revision FROM router_threads WHERE chat_id='main'")
        assert migrated == first_router["thread"] and revision == 0
        assert f.sql("SELECT length(fingerprint) FROM router_session_bindings WHERE thread_id=?", migrated) == [(64,)]
        assert f.sql("SELECT text FROM chat_messages WHERE id='prior-message'") == [(sample.PRIOR_MESSAGE,)]
        assert any(tool["name"] == "tend_read_chat_history" for tool in launch["dynamicTools"])
        router_category = schema_property(launch["dynamicTools"], "tend_dispatch_issue", "category")
        assert "this input's category decision context" in router_category["description"]
        assert "candidate directory" not in router_category["description"]
        router_candidates = schema_property(launch["dynamicTools"], "tend_agent_candidates", "category")
        assert "check availability or a named configuration" in router_candidates["description"]
        assert {OLD_ONLY, TOP_ONLY, ECONOMY, "issue-router"} <= ids(first_router["choices"])
        assert {DISABLED, "review", sample.COMPLEX, "router"}.isdisjoint(ids(first_router["choices"]))
        generic_guidance(first_router["guidance"])
        router_descriptions = descriptions(first_router["choices"])
        assert router_descriptions[OLD_ONLY] == "Fixture purpose for retiring-work"
        assert "more specific implementation" in router_descriptions["implementation"]
        assert "existing pattern" in router_descriptions[ECONOMY]
        assert "location, approach and acceptance" in router_descriptions[ECONOMY]
        decision = first["assignment"]["delegation_decision"]
        initial_choices = decision["enabled_work_categories"]
        assert {OLD_ONLY, ECONOMY, "investigation"} <= ids(initial_choices)
        assert {TOP_ONLY, "review", "issue-router", DISABLED}.isdisjoint(ids(initial_choices))
        owner_descriptions = descriptions(initial_choices)
        assert owner_descriptions[OLD_ONLY] == router_descriptions[OLD_ONLY]
        assert owner_descriptions[ECONOMY] == router_descriptions[ECONOMY]
        assert decision["category_guidance"] == first_router["guidance"]
        assert decision["selection_scope"].startswith(
            "These are the only enabled delegated Work categories available for new work from this Run.")
        assert first["assignment"]["placement"]["agent"]["model"] == "fixture-economy"
        start = f.read(f"start-{thread}.json")
        assert OLD_ONLY not in start["developerInstructions"]
        assert OLD_ONLY not in json.dumps(start["dynamicTools"])
        owner_category = schema_property(start["dynamicTools"], "tend_delegate_work", "category")
        assert "Run's delegation_decision" in owner_category["description"]
        assert "tend_agent_candidates" not in owner_category["description"]
        owner_candidates = schema_property(start["dynamicTools"], "tend_agent_candidates", "category")
        assert "check availability or a named configuration" in owner_candidates["description"]
        old_choices = f.sql("SELECT choices FROM router_category_choices c JOIN router_inputs r "
                            "ON r.seq=c.input_seq JOIN chat_messages m ON m.seq=r.message_seq WHERE m.id=?",
                            original_msg)
        assert json.loads(old_choices[0][0])["categories"] == first_router["choices"]

        publish([*unchanged, category(ECONOMY, enabled=False), category(sample.COMPLEX),
                 category(sample.PARTNER, top=False), category(sample.UNCLAIMED, top=False)])
        agent = next(agent for agent in f.settings["agents"] if agent["category"] == ECONOMY)
        agent.update(model="fixture-reconfigured-economy", revision="two")
        reload = config.with_suffix(".new")
        reload.write_text(json.dumps(f.settings))
        reload.replace(config)
        wait_for(lambda: f.sql("SELECT catalogue FROM local_agent_categories", database="runner"),
                 lambda rows: bool(rows and sample.COMPLEX in rows[0][0]))
        wait_for(lambda: f.owners_ready()[0]["profile"]["agents"],
                 lambda agents: any(agent.get("model") == "fixture-reconfigured-economy" for agent in agents))
        f.send(sample.NEW)
        new = f.read(f"dispatch-{sample.NEW}.json")
        [(new_work, *_)] = work_runs(new["task_id"], 1)
        new_router = f.read(f"router-{sample.NEW}.json")
        assert new_router["thread"] == first_router["thread"]
        assert {sample.COMPLEX, TOP_ONLY} <= ids(new_router["choices"])
        assert {OLD_ONLY, ECONOMY, sample.PARTNER, sample.UNCLAIMED}.isdisjoint(ids(new_router["choices"]))
        generic_guidance(new_router["guidance"])
        refreshed_router = descriptions(new_router["choices"])
        assert refreshed_router[sample.COMPLEX] == "Fixture purpose for implementation-complex"
        assert refreshed_router[TOP_ONLY] == "Fixture purpose for top-only"
        assert refreshed_router[sample.COMPLEX] != router_descriptions[OLD_ONLY]
        assert new_work["assignment"]["placement"]["agent"]["model"] == "fixture-complex"
        assert f.sql("SELECT choices FROM router_category_choices c JOIN router_inputs r ON r.seq=c.input_seq "
                     "JOIN chat_messages m ON m.seq=r.message_seq WHERE m.id=?", original_msg) == old_choices

        send_issue(issue, sample.SMALL)
        f.gate("finish-old-first")
        _, (small, small_run, small_thread, small_key) = work_runs(task, 2)
        assert (small_thread, small_key) == (thread, resume_key)
        assert small["assignment"]["placement"] == first["assignment"]["placement"]
        assert "Keep small additions" in small["assignment"]["delegation_decision"]["additional_work_guidance"]
        current = small["assignment"]["delegation_decision"]["enabled_work_categories"]
        assert {sample.COMPLEX, sample.PARTNER, sample.UNCLAIMED} <= ids(current)
        assert {OLD_ONLY, TOP_ONLY, ECONOMY, DISABLED, "review"}.isdisjoint(ids(current))
        current_descriptions = descriptions(current)
        assert current_descriptions[sample.COMPLEX] == "Fixture purpose for implementation-complex"
        assert current_descriptions[sample.PARTNER] == "Fixture purpose for partner-specialist"
        assert small["assignment"]["delegation_decision"]["category_guidance"] == first_router["guidance"]
        assert f.sql("SELECT choices->'categories' FROM run_category_choices WHERE run_id=?",
                     first_run, database="runner") == [(json.dumps(initial_choices, separators=(",", ":"), ensure_ascii=False),)]
        assert not f.sql("SELECT id FROM issues WHERE parent_issue_id=?", issue)

        send_issue(issue, sample.ADDED)
        paused.set()
        f.gate("finish-old-small")
        # The Runner has both durable admissions but cannot publish or receive claims.
        ops = {label: f.read(f"delegated-{label}.json") for label in sample.CHILDREN}
        review = f.read("review.json")
        assert count() == 0
        assert f.sql("SELECT id FROM issues WHERE parent_issue_id=?", issue) == []
        paused.clear()
        wait_for(count, lambda total: total == 2, timeout=30)
        wait_for(recorded_drop.is_set, bool, timeout=10)
        wait_for(lambda: sum(raised_claim in reply.get("confirmed_receipts", [])
                             for _, _, reply in list(posted)),
                 lambda copies: copies >= 2, timeout=15)
        _, _, (later, later_run, later_thread, later_key) = work_runs(task, 3)
        assert later_thread == thread and later_key == resume_key and later_run != small_run
        assert later["assignment"]["placement"] == first["assignment"]["placement"]
        assert f.sql("SELECT id FROM tasks WHERE issue_id=?", issue) == [(task,)]
        assert ops["unclaimed"]["code"] == "no_matching_configuration"
        assert not f.sql("SELECT id FROM issues WHERE title=?", sample.CHILDREN["unclaimed"][0])
        wait_for(lambda: f.sql("SELECT result_input_id FROM tend_reviews WHERE review_issue_id=?",
                              review["action"]["issue_id"]),
                 lambda rows: bool(rows and rows[0][0]), timeout=25)
        wait_for(lambda: f.sql("SELECT count(*) FROM issue_messages WHERE kind='agent' AND text LIKE '新增难点：%'"),
                 lambda rows: rows[0][0] > 0)

        summary = overview()
        query = dict(range=summary["window"]["range"], as_of=summary["window"]["as_of"],
                     through=summary["additional_delegations"]["through"], source="additional")
        results = f.request(PATH + "?" + urlencode(query))
        assert results == f.cli("agent", "implementation-usage", "--range", query["range"],
                                "--source", "additional", "--as-of", str(query["as_of"]),
                                "--through", str(query["through"]))
        f.request(PATH + "?source=additional&category=implementation", status=400)
        actual = {row["new_category"]: row for row in results["delegations"]}
        assert set(actual) == {sample.COMPLEX, sample.PARTNER}
        for label, expected in (("raised", True), ("unknown", None)):
            row = actual[sample.CHILDREN[label][1]]
            assert row["original"]["issue_id"] == issue and row["original"]["title"] == sample.OLD
            assert row["child"]["issue_id"] == ops[label]["action"]["issue_id"]
            assert row["child"]["title"] == sample.CHILDREN[label][0]
            assert row["previous_category"] == ECONOMY and row["raised"] is expected
        assert f.request(PATH + "?" + urlencode({**query, "through": 0}))["delegations"] == []
        assert summary["totals"]["router"]["count"] == 2
        assert summary["totals"]["owner"]["count"] == 2  # Existing first-selection convention.
        assert f.sql("SELECT count(*) FROM additional_work_claims") == [(2,)]
        assert f.sql("SELECT assignment_id FROM additional_work_claims WHERE child_issue_id=?",
                     ops["raised"]["action"]["issue_id"]) == [(raised_claim,)]
        if verify_browser:
            verify_browser(f.env)
        elif args.screenshots:
            subprocess.run(["node", WEB / "tests/additional-work.mjs"], cwd=WEB, check=True,
                           env={**f.env, "TEND_SCREENSHOTS": str(args.screenshots)})


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("server", "cli", "runner"):
        parser.add_argument(name, type=lambda value: Path(value).resolve())
    parser.add_argument("--screenshots", type=lambda value: Path(value).resolve())
    args = parser.parse_args()
    args.web = args.screenshots is not None
    with tempfile.TemporaryDirectory(prefix="tend-additional-work-") as tmp:
        exercise(args, Path(tmp))
    print("PASS Router prompt upgrade with Chat history, native choices, hot catalogue/agent edits, original Task/session/cache key, supplemental claims, replay, review exclusion and drill-down")
