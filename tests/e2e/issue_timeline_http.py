"""Verify timeline folding's activity protocol without a browser or Node."""

import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import shutil
import tempfile
from urllib.parse import urlencode
from urllib.request import Request, urlopen

from chat import server


@contextmanager
def fixture_server(binary, fixture, web_dir=None):
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        home = root / "codex"
        home.mkdir()
        shutil.copyfile(fixture, root / "server.sqlite")
        # The fixture marks these exact versions available. Keep their
        # 12-byte Markdown originals present while the file audit runs.
        artifacts = root / "server.artifacts"
        artifacts.mkdir()
        for issue in ("proposal", "blocked"):
            for edition in (1, 2):
                (artifacts / f"{issue}-file-{edition}").write_bytes(b"# Proposal!\n")
        env = {
            **os.environ,
            "CODEX_HOME": str(home),
            "TEND_TOKEN": "isolated-timeline-folding",
        }
        with server(
            binary, root, env, web_dir=web_dir,
            codebase_cli="/bin/false", github_cli="/bin/false"
        ) as address:
            yield f"http://{address}", env


def revision_sync():
    return {
        "protocol": 2,
        "profile": {
            "runner_id": "runner",
            "host_id": "host",
            "repos": [],
            "agents": [],
            "slot_limit": 1,
            "running_slots": 1,
            "available_for_assignment": 0,
        },
        "receipts": [],
        "records": [{
            "kind": "operation",
            "data": {
                "operation_id": "proposal-revise",
                "assignment_id": "proposal-assign",
                "run_id": "proposal-run",
                "action": {
                    "kind": "ask_attention",
                    "request": {"question": "请审阅更新后的版本"},
                    "proposal": {
                        "replaces": "proposal-ask",
                        "version": 2,
                        "report_id": "proposal-report-2",
                        "artifact_id": "proposal-file-2",
                        "title": "修订版",
                        "highlights": ["新方案"],
                        "action": "批准方案",
                    },
                },
            },
        }],
    }


def key(entry):
    return entry.get("activity_seq", entry["seq"])


def exercise(binary, fixture):
    with fixture_server(binary, fixture) as (url, env):
        def api(path, data=None):
            request = Request(
                f"{url}/api/v1/{path}",
                headers={
                    "Authorization": f"Bearer {env['TEND_TOKEN']}",
                    "Content-Type": "application/json",
                },
                data=None if data is None else json.dumps(data).encode(),
            )
            with urlopen(request, timeout=10) as response:
                return json.load(response)

        def activity(issue, **fields):
            query = urlencode({"timeline": "activity", **fields})
            return api(f"issues/{issue}/messages?{query}")

        contiguous = activity(1, dialogue=1)
        assert "activity_gap" not in contiguous
        assert len(contiguous["delivery_entries"]) == 73
        assert "recent-reply" in {m["id"] for m in contiguous["messages"]}
        legacy = activity(1)
        assert len(legacy["delivery_entries"]) == 50
        assert "recent-reply" not in {m["id"] for m in legacy["messages"]}

        initial = activity(5, dialogue=1)
        snapshot = initial["activity_version"]
        gap = initial["activity_gap"]
        initial_keys = [key(e) for e in initial["delivery_entries"]]
        lower, upper = initial_keys[gap["older_count"] - 1:gap["older_count"] + 1]
        after = initial["delivery_entries"][gap["older_count"] - 1]["position_cursor"]
        older = activity(5, snapshot=snapshot, before=initial["next_before"])
        before, pages, sizes = gap["before"], [], []
        while before is not None:
            page = activity(5, snapshot=snapshot, before=before, after=after)
            ids = [key(e) for e in page["delivery_entries"]]
            assert not set(ids).intersection(initial_keys)
            pages.insert(0, ids)
            sizes.append(len(ids))
            before = page["next_before"]
        assert sizes == [50, 50, 50, 23], sizes
        middle = [entry for page in pages for entry in page]
        assert len(middle) == len(set(middle)) == 173
        assert older == activity(5, snapshot=snapshot, before=initial["next_before"])
        assert "gap-reply-5" in {m["id"] for m in older["messages"]}
        normal = activity(5, snapshot=snapshot)
        all_pages = [[key(e) for e in normal["delivery_entries"]]]
        while normal["next_before"] is not None:
            normal = activity(5, snapshot=snapshot, before=normal["next_before"])
            all_pages.insert(0, [key(e) for e in normal["delivery_entries"]])
        ordered = [entry for page in all_pages for entry in page]
        assert middle == ordered[ordered.index(lower) + 1:ordered.index(upper)]
        bookmark = api(f"issues/5/deliveries/message/gap-event-3?snapshot={snapshot}")
        sought = activity(5, snapshot=snapshot, before=bookmark["before"])
        assert key(sought["delivery_entries"][-1]) in middle
        assert sought["messages"][-1]["id"] == "gap-event-3"
        print("PASS coalesced dialogue, exact 173-row gap, independent older cursor and indexed permalink")

        proposal = activity(6, dialogue=1)
        assert "activity_gap" in proposal
        [prompt] = [e for e in proposal["delivery_entries"] if e.get("prompt")]
        assert prompt["prompt"]["proposal_version"] == 1
        assert key(prompt) not in {key(e) for e in activity(6)["delivery_entries"]}
        ack = api("runners/runner/sync", revision_sync())
        assert "proposal-revise" in ack["confirmed_operations"], ack
        updated = activity(6, since=proposal["activity_version"])
        [revision] = [e for e in updated["delivery_entries"] if key(e) == key(prompt)]
        assert revision["sort_ms"] == prompt["sort_ms"]
        assert revision["prompt"]["proposal_version"] == 2
        assert revision["prompt"]["question"] == "请审阅更新后的版本"
        decision = api("chats/main/attentions/proposal-ask/approve", {"version": 2})
        assert decision["version"] == 2
        settled = activity(6, since=updated["activity_version"])
        assert any(key(e) == key(prompt) and not e.get("prompt") for e in settled["delivery_entries"])
        assert "activity_gap" not in activity(6, dialogue=1)
        blocked = activity(7, dialogue=1)["delivery_entries"][-1]["approval"]
        assert blocked["decision"]["continuation_blocked"]
        print("PASS real Runner revision republishes the anchored prompt, and approval clears membership")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("server", type=Path)
    parser.add_argument("fixture", type=Path)
    args = parser.parse_args()
    exercise(args.server.resolve(), args.fixture)
