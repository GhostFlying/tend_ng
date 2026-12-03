"""Continue a predecessor's captured Feishu history across a Server upgrade."""
import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import time

from chat import server, wait_for
from fixture_sql import sql
from issue_chat import free_port, prepare
from issue_feishu_groups import fixture_process_lifetime, running_runner, setup_provider
from web_session import call


def run(args, root):
    address = free_port()
    prepare(root, free_port())
    env, _, groups = setup_provider(root, address)
    profile = {**json.loads(groups.read_text()), "app_id": "cli_group"}
    previous_groups = root / "previous-groups.json"
    previous_groups.write_text(json.dumps(profile))
    groups.write_text(json.dumps({**profile,
        "intake": {"bot_open_id": "ou_tend", "verification_token": "fixture-token"}}))
    (root / "queue-mode").touch()
    database = root / "server.sqlite"

    with fixture_process_lifetime() as fds, ExitStack() as runner:
        with server(args.previous_server, root, env, listen=address, feishu_groups_config=previous_groups,
                    web_origin="https://tend.example", pass_fds=fds):
            issue = json.loads(subprocess.check_output(
                [args.cli, "issue", "create", "Continue reading this room after upgrade",
                 "legacy-history", "--category", "implementation"], env=env, timeout=15))
            with sqlite3.connect(database) as db:
                db.execute("PRAGMA foreign_keys=ON")
                db.execute("INSERT INTO discussions(chat_id,operation_id,creation,title) "
                           "VALUES('old-origin','origin-op','{}','Old Feishu source')")
                db.execute("INSERT INTO issue_group_bindings(id,issue_id,chat_id,state) "
                           "VALUES('old-binding',?,'oc_group','active')", (issue["issue_id"],))
                db.execute("INSERT INTO feishu_group_discussions "
                           "VALUES('oc_group','old-origin','cli_group','ou_owner','ou_tend','old-binding',?)",
                           (int(time.time() * 1000),))
                for seq in range(1, 16):
                    message = f"om_original_{seq:02}"
                    content = "数据\n" * 100000 if seq == 1 else "Captured original"
                    body = json.dumps({"message_id": message, "chat_id": "oc_group", "content": content},
                                      ensure_ascii=False)
                    db.execute("INSERT INTO feishu_discussion_originals VALUES(?, 'oc_group', ?, 'oc_group', ?, ?)",
                               (seq, message, body, b"fixture"))
            runner.enter_context(running_runner(args.previous_runner, root, env, pass_fds=fds))
            runner.callback((root / "queue-finish-blocker").touch)
            [(assignment, runner_id, contract)] = wait_for(lambda: sql(database,
                "SELECT a.id,a.runner_id,a.contract FROM runner_assignments a JOIN tasks t ON t.current_assignment=a.id "
                "WHERE a.state='accepted' AND t.status='running'"), bool, timeout=25)
            assert json.loads(contract)["feishu_group_source"]
            route = f"/api/v1/runners/{runner_id}/group-source/{assignment}/history"
            auth = {"Authorization": f"Bearer {env['TEND_TOKEN']}"}

            def page(before, offset):
                status, _, raw = call(address, "GET", f"{route}/{before}/{offset}", auth)
                assert status == 200, (before, offset, status, raw)
                return json.loads(raw)

            first = page(2**63 - 1, 0)
            assert len(first["items"]) == 10 and first["next_before"] == 6, first
            expected = {}
            cursor = (first["next_before"], 0)
            while cursor[0] is not None:
                assert cursor not in expected
                next_page = expected[cursor] = page(*cursor)
                cursor = (next_page["next_before"], next_page["next_offset"] or 0)
            assert len(expected[(6, 0)]["items"]) == 4
            assert any(offset > 0 for _, offset in expected)

        # Keep the previous Runner, assignment and turn. Reuse the exact
        # continuation receipts from the old Server, including byte offsets.
        with server(args.server, root, env, listen=address, feishu_groups_config=groups,
                    web_origin="https://tend.example", pass_fds=fds):
            assert sql(database, "SELECT state FROM runner_assignments WHERE id=?", assignment) == [("accepted",)]
            for cursor, old_page in expected.items():
                assert page(*cursor) == old_page, cursor
            assert not (root / "bot-history-requests").exists()
            live = page(2**63 - 1, 0)
            assert live["fragment"]
            for table in ("issue_group_source_cursors", "issue_group_source_pages"):
                [(first_id,)] = sql(database, f"SELECT min(id) FROM {table}")
                assert first_id > 16, (table, first_id)  # max legacy seq + one fragment cursor
            assert not sql(database, "PRAGMA foreign_key_check")
    print("PASS predecessor Server page two and in-flight UTF-8 fragments survive the Server upgrade")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("server", "cli", "previous-server", "previous-runner"):
        parser.add_argument(name.replace("-", "_"), type=lambda p: Path(p).resolve())
    with tempfile.TemporaryDirectory(prefix="tend-group-cutover-") as temp:
        run(parser.parse_args(), Path(temp))
