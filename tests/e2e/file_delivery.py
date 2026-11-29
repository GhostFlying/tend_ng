"""Check Main Chat original file delivery over the real Tend HTTP API."""

import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
from urllib.error import HTTPError
from urllib.request import Request, urlopen
import uuid

from chat import server, wait_for
from delivery import hold_upload

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "fixtures"))
import file_delivery_app_server as case

CHAT = "/api/v1/chats/main/messages"
ACCEPTANCE = "已受理派发，等待 Agent 接手。"
PNG_SHA256 = "5ee5fd552e0b38ef8c8a1535d3852bd188a9925f8a6e06cc9b8433a8060c331e"


@contextmanager
def runner(binary, root, env, proxy):
    config = root / "runner.json"
    config.write_text(json.dumps({
        "host_id": "file-host", "runner_id": "file-runner", "slot_limit": 1, "repos": [],
        "agents": [
            {"id": "investigator", "category": "investigation", "revision": "one", "model": "fixture"},
            {"id": "artist", "category": "implementation", "revision": "one", "model": "fixture",
             "capabilities": ["image_gen"]},
            {"id": "writer", "category": "implementation-economy", "revision": "one", "model": "fixture"},
        ],
    }))
    log = root / "runner.log"
    with log.open("w") as stderr:
        process = subprocess.Popen([
            binary, "--config", config, "--db", root / "runner.sqlite",
            "--app-server", sys.executable, case.__file__, root, "owner",
        ], env={**env, "TEND_URL": f"http://{proxy}"}, stderr=stderr)
        try:
            yield
        except BaseException:
            print(log.read_text(), file=sys.stderr, end="")
            raise
        finally:
            process.terminate()
            process.wait(timeout=7)


def exercise(args, root):
    env = {**os.environ, "CODEX_HOME": str(root / "codex"), "TEND_TOKEN": "tend-original-delivery-fixture"}

    def api(path, body=None, *, status=200, raw=False):
        request = Request(f"http://{address}{path}", data=json.dumps(body).encode() if body else None,
                          headers={"Authorization": f"Bearer {env['TEND_TOKEN']}",
                                   "Content-Type": "application/json"})
        try:
            with urlopen(request, timeout=5) as response:
                assert response.status == status, path
                return response.read() if raw else json.load(response)
        except HTTPError as error:
            with error:
                assert error.code == status, (path, error.code, error.read())
                return json.load(error)

    def send(text):
        return api(CHAT, {"operation_id": str(uuid.uuid4()), "text": text})["message_id"]

    def topic(source):
        rows = api(CHAT)["messages"]
        return (next(m for m in rows if m["id"] == source),
                [m for m in rows if m.get("reply_to") == source])

    def issue(id):
        return api(f"/api/v1/issues/{id}")

    def discussion():
        origin = send(case.DISCUSSION)
        source, [reply] = wait_for(lambda: topic(origin), lambda pair: pair[0]["router_state"] == "completed")
        assert not source.get("issue_ids") and not reply.get("artifacts"), (source, reply)
        assert reply["text"] == case.DIRECT_ANSWER, reply

    with server(args.server, root, env, router_fixture=case.__file__) as address:
        design = send(case.DESIGN)
        source, [ack] = wait_for(lambda: topic(design), lambda pair: bool(pair[1]))
        [design_issue] = ack["issue_ids"]
        assert source["router_state"] == "awaiting_turn", source
        assert source["issue_ids"] == [design_issue] and ack["text"] == ACCEPTANCE, (source, ack)
        before = issue(design_issue)
        assert before["source_message_id"] == design and before["objective"] == case.DESIGN_GOAL, before
        assert before["category"] == "investigation" and before["required_capabilities"] == [], before
        assert "run" not in before and not before.get("placement") and not ack.get("artifacts"), (before, ack)
        (root / "release-dispatch").touch()
        assert wait_for(lambda: topic(design), lambda pair: pair[0]["router_state"] == "completed")[1] == [ack]

        with hold_upload(address) as (proxy, release, uploads), runner(args.runner, root, env, proxy):
            wait_for(lambda: list((root / "server.artifacts").glob("*.part")), bool)
            waiting = wait_for(lambda: issue(design_issue), lambda row: row["status"] == "waiting")
            [png] = waiting["artifacts"]
            assert png["name"] == "concept.png" and not png["available"], png
            assert waiting["placement"]["agent"]["id"] == "investigator", waiting
            assert waiting["task_id"] == before["task_id"] and waiting["issue_state"] == "open", waiting
            download = f"/api/v1/artifacts/{png['id']}"
            api(download, status=409)
            # A live turn completes while the report and its decision are waiting for the original.
            discussion()
            assert topic(design)[1] == [ack]

            release.set()
            _, [same_ack, report, question] = wait_for(lambda: topic(design),
                                                       lambda pair: any(m.get("attention") for m in pair[1]))
            assert same_ack == ack and report["text"] == case.STAGE_REPORT, report
            assert report["artifacts"] == [{**png, "available": True}], report
            assert question["text"] == case.QUESTION and not question.get("artifacts"), question
            assert hashlib.sha256(api(download, raw=True)).hexdigest() == PNG_SHA256
            assert issue(design_issue)["status"] == "waiting" and issue(design_issue)["issue_state"] == "open"

            original = send(case.FILE)
            _, [file_ack, file_report] = wait_for(lambda: topic(original),
                                                 lambda pair: any(m.get("artifacts") for m in pair[1]))
            assert file_ack["text"] == ACCEPTANCE and file_report["text"].endswith(case.FILE_REPORT), file_report
            [file] = file_report["artifacts"]
            assert file["name"] == "checklist.txt" and file["available"], file
            assert api(f"/api/v1/artifacts/{file['id']}", raw=True) == b"one\ntwo\n"
            [file_issue] = file_ack["issue_ids"]
            closed = wait_for(lambda: issue(file_issue), lambda row: row["issue_state"] == "closed")
            assert closed["source_message_id"] == original and closed["placement"]["agent"]["id"] == "writer"

            def repeat_finished():
                with sqlite3.connect(root / "server.sqlite") as db:
                    return db.execute("SELECT i.outcome FROM router_inputs i JOIN issue_reports r ON r.id=i.report_id "
                                      "WHERE r.issue_id=? AND r.summary=?", (file_issue, case.REPEAT_REPORT)).fetchone()

            wait_for(repeat_finished, lambda value: value == ("completed",))
            assert topic(original)[1] == [file_ack, file_report]
            assert uploads == [(f"/api/v1/runners/file-runner/artifacts/{id}", 200)
                               for id in (png["id"], file["id"])], uploads

            native = send(case.NATIVE_DESIGN)
            _, [native_ack, pending] = wait_for(lambda: topic(native),
                                                lambda pair: pair[0]["router_state"] == "completed")
            [native_issue] = native_ack["issue_ids"]
            blocked = issue(native_issue)
            assert native_ack["text"] == ACCEPTANCE and pending["text"] == case.NATIVE_PENDING
            assert not pending.get("artifacts") and not pending.get("attention"), pending
            assert blocked["category"] == "investigation" and blocked["required_capabilities"] == ["image_gen"], blocked
            assert blocked["status"] == "awaiting_assignment" and blocked.get("assignment_reason"), blocked
            assert not blocked.get("placement") and not blocked.get("run"), blocked


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for component in ("server", "runner"):
        parser.add_argument(component, type=lambda value: Path(value).resolve())
    with tempfile.TemporaryDirectory(prefix="tend-file-delivery-") as folder:
        exercise(parser.parse_args(), Path(folder))
    print("PASS Main Chat receipt, direct investigation PNG review, missing image capability, and original file download")


if __name__ == "__main__":
    main()
