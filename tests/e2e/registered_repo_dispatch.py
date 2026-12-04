"""Check Router repo context and direct dispatch with a fixed App Server."""

import argparse
from contextlib import closing
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile

from chat import check_answer, seed_archived_input, server, wait_for

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "fixtures"))
import repo_ownership as ownership

REVIEW = "review Lynx MR !75573"
OBJECTIVE = "Review Lynx MR !75573 read-only. Report review findings and stop. Do not modify or merge the MR."
REPOS = "Tend registered repository IDs: "


def exercise(args, root, env):
    gh = root / "gh"
    gh.write_text("#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$FIXTURE_GITHUB_LOG\"\nexit 1\n")
    gh.chmod(0o700)
    github_log = root / "github.log"
    env = {**env, "FIXTURE_GITHUB_LOG": str(github_log), "PATH": f"{root}:{env['PATH']}"}

    def cli(address, *words):
        return json.loads(subprocess.check_output(
            [args.cli, *words], env={**env, "TEND_URL": f"http://{address}"}, timeout=10,
        ))

    def register(address, runner, repos):
        payload = {
            "protocol": 2, "receipts": [], "records": [],
            "profile": {
                "runner_id": runner, "host_id": "fixture-host", "repos": repos, "direct_issue_owners": True,
                "agents": [{"id": kind, "category": kind, "revision":"one"} for kind in ("implementation", "investigation")],
                "slot_limit": 1, "running_slots": 0, "available_for_assignment": 1,
                "workspace_root": str(root / "workspaces"),
            },
        }
        with closing(HTTPConnection(address, timeout=5)) as connection:
            connection.request("POST", f"/api/v1/runners/{runner}/sync", json.dumps(payload), {
                "Authorization": f"Bearer {env['TEND_TOKEN']}",
                "Content-Type": "application/json",
            })
            response = connection.getresponse()
            body = json.load(response)
            assert response.status == 200, (response.status, body)

    def exchange(address, chat, text, answer, *options):
        receipt = (cli(address, "chat", "send", chat, text, *options) if chat == "main"
                   else seed_archived_input(root, chat, text))
        rows = wait_for(
            lambda: cli(address, "chat", "read", chat)["messages"],
            lambda messages: messages and messages[-1]["text"] == answer
            and messages[-1]["reply_to"] == receipt["message_id"],
        )
        exchange = [next(row for row in rows if row["id"] == receipt["message_id"]), rows[-1]]
        check_answer(exchange, receipt, text, answer)
        return exchange

    descriptions = root / "server.repo-descriptions.json"
    labels = {"lynx": "Krypton renderer and XElement components.",
              "host-app": "Host integration with the renderer.", "removed": "Retired description."}
    descriptions.write_text(json.dumps(labels))
    with server(args.server, root, env, github_cli=gh) as address:
        exchange(address, "empty", "Another chat.", "The other chat can continue.")
        register(address, "runner-a", ["lynx"])
        register(address, "runner-b", ["lynx", "host-app", "catalog-canary"])
        register(address, "runner-old", ["removed"])
        cli(address, "runner", "replace", "runner-old", "runner-b")
        _, hello = exchange(address, "main", "Hello, Tend.", "Hello from the Router.")

    # A new App Server connection must resume the saved thread for the review.
    with server(args.server, root, env, github_cli=gh) as address:
        review, _ = exchange(address, "main", REVIEW, "I’ve queued the read-only review.")
        for prompt in (ownership.COMPONENT, ownership.INTEGRATION, ownership.RECORD, ownership.AMBIGUOUS):
            exchange(address, "main", prompt, ownership.ANSWERS[prompt])
        _, followup = exchange(address, "main", ownership.FOLLOWUP, ownership.ANSWERS[ownership.FOLLOWUP],
                               "--reply-to", hello["id"])
        replay, _ = exchange(address, "main", "Replay once.", "The second attempt answered.",
                             "--reply-to", followup["id"])

        def check_directory(expected, *, warned=False):
            rows = [{"id": repo, "description": desc} for repo, desc in expected]
            answer = json.dumps({"repositories": rows, "warned": warned}, sort_keys=True)
            exchange(address, "directory", ownership.DIRECTORY, answer)

        check_directory([("catalog-canary", None), ("host-app", labels["host-app"]), ("lynx", labels["lynx"])])
        register(address, "runner-b", ["another"])
        descriptions.write_text(json.dumps({"removed": None, "lynx": labels["lynx"], "another": 42}))
        check_directory([("another", None), ("lynx", labels["lynx"])], warned=True)
        descriptions.write_text("{")
        check_directory([("another", None), ("lynx", None)], warned=True)
        descriptions.write_text(json.dumps({"lynx": "Updated ownership."}))
        check_directory([("another", None), ("lynx", "Updated ownership.")])
        descriptions.unlink()
        check_directory([("another", None), ("lynx", None)])

    with closing(sqlite3.connect(root / "app.sqlite")) as app:
        rows = app.execute(
            "SELECT thread_id, input, context FROM start_requests WHERE input != ? ORDER BY rowid",
            (ownership.DIRECTORY,)
        ).fetchall()
        empty, normal, direct, *work, follow, first, retry = rows
        assert empty[2] is None, empty
        assert [row[1] for row in (normal, direct, *work, follow, first, retry)] == [
            "Hello, Tend.", REVIEW, ownership.COMPONENT, ownership.INTEGRATION, ownership.RECORD,
            ownership.AMBIGUOUS, ownership.FOLLOWUP, "Replay once.", "Replay once.",
        ]
        thread = normal[0]
        assert all(row[0] == thread for row in (direct, *work, follow, first))
        assert retry[0] != thread
        assert (thread,) in app.execute("SELECT thread_id FROM resumes").fetchall()
        for _, _, context in rows:
            for private in (REPOS, "catalog-canary", *labels.values()):
                assert private not in (context or ""), context
        assert hello["text"] in follow[2] and hello["id"] in follow[2], follow
        assert followup["text"] in retry[2] and followup["id"] in retry[2], retry
        replay_record = json.loads(retry[2].splitlines()[-1])
        assert replay_record["source_message_id"] == replay["id"], replay_record
        assert replay_record["kind"] == "replay" and replay_record["committed_dispatches"] == []
        instructions, tools = app.execute("SELECT instructions, tools FROM threads WHERE id = ?", (thread,)).fetchone()
        for private in ("catalog-canary", *labels.values()):
            assert private not in tools + instructions
        [query] = [tool for tool in json.loads(tools) if tool["name"] == "tend_query_repositories"]
        assert query["inputSchema"]["required"] == ["intent"]
        for rule in (
            "prioritize the user's explicit target",
            "call tend_query_repositories with the full task intent",
            "Ask only if remaining ambiguity would materially change the work",
            "Skip repository discovery for ordinary conversation and routine existing-Issue follow-ups",
            "for record-only requests use tend_record_issue",
            "obtain one successful tend_dispatch_issue receipt",
            "canonical repo_ids",
            "do not call tend_agent_candidates",
            "look up or verify the MR or PR",
            "pin an Agent or Runner",
            "Leave base_refs unset unless the user explicitly provides them",
            "Pass through the named MR or PR and requested outcome",
            "Work Agent uses its own repository access and permissions",
            "Preserve the user's original goal, named targets, explicit limits, and stopping point",
            "Do not add operational restrictions the user did not specify.",
            "State an implicit stopping point as the requested outcome",
            "without adding push, test, or merge restrictions the user did not specify",
            "Leave repository-specific steps needed to preserve dependencies",
            "to the Work Agent's judgment and execution within scope",
            "the actual effect would materially expand the user's goal or authorization",
            "explain the evidence for that expansion",
            "make the objective read-only",
            "stop after reporting findings without modifying or merging the MR or PR",
        ):
            assert rule in instructions, rule
        calls = app.execute("SELECT turn_id, tool FROM tool_calls WHERE thread_id = ? ORDER BY rowid",
                            (thread,)).fetchall()
        assert [tool for _, tool in calls] == [
            "tend_dispatch_issue",  # explicit review, no lookup
            "tend_query_repositories", "tend_dispatch_issue",  # component
            "tend_dispatch_issue",  # explicitly named host
            "tend_query_repositories", "tend_record_issue",
            "tend_query_repositories",  # material ambiguity
            "tend_list_issues", "tend_read_issue",  # follow-up
        ], calls
        turn_id = calls[0][0]

    with closing(sqlite3.connect(root / "server.sqlite")) as db:
        [saved] = db.execute(
            "SELECT m.id, m.text, d.request, i.objective, t.repo_ids, t.base_refs, "
            "t.requested_agent, t.pinned_agent_id, t.pinned_runner_id, a.turn_id, t.category "
            "FROM router_dispatches d JOIN issues i ON i.id = d.issue_id "
            "JOIN chat_messages m ON m.seq = i.source_seq JOIN tasks t ON t.id = d.task_id "
            "JOIN router_attempts a ON a.id = d.attempt_id WHERE m.id = ?", (review["id"],)
        ).fetchall()
        assert saved[:2] == (review["id"], REVIEW), saved
        request = json.loads(saved[2])
        assert request["objective"] == saved[3] == OBJECTIVE, saved
        assert request["repo_ids"] == json.loads(saved[4]) == ["lynx"], saved
        assert "agent" not in request and "base_refs" not in request, request
        assert json.loads(saved[5]) == {} and saved[6:9] == (None, None, None), saved
        assert saved[9:] == (turn_id, "investigation"), saved
        assert request["category"] == "investigation", request
        work = db.execute(
            "SELECT i.objective, d.recorded, json_extract(d.request, '$.repo_ids'), t.repo_ids "
            "FROM router_dispatches d JOIN issues i ON i.id = d.issue_id "
            "LEFT JOIN tasks t ON t.issue_id = i.id ORDER BY d.rowid"
        ).fetchall()
        assert work == [
            (OBJECTIVE, 0, '["lynx"]', '["lynx"]'),
            (ownership.COMPONENT, 0, '["lynx"]', '["lynx"]'),
            (ownership.INTEGRATION, 0, '["host-app"]', '["host-app"]'),
            (ownership.RECORD, 1, '["lynx"]', None),
        ], work
    assert not github_log.exists(), github_log.read_text() if github_log.exists() else ""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for executable in ("server", "cli"):
        parser.add_argument(executable, type=lambda value: Path(value).resolve())
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="tend-registered-repo-") as temp:
        root = Path(temp)
        exercise(args, root, {**os.environ, "TEND_TOKEN": "registered-repo-fixture",
                              "CODEX_HOME": str(root / "codex")})
    print("PASS on-demand repository ownership, direct dispatch, backlog, ambiguity, and follow-up")


if __name__ == "__main__":
    main()
