"""Run the group inbox discovery, partial page retry and overlap with a native CLI fixture."""
import argparse
import json
import os
from pathlib import Path
import shutil
import tempfile
import time

from chat import server, wait_for
from fixture_sql import sql
from issue_feishu_groups import fixture_process_lifetime


def run(binary, root):
    with fixture_process_lifetime() as pass_fds:
        scan_group(binary, root, pass_fds)


def scan_group(binary, root, pass_fds):
    env = {**os.environ, "TEND_TOKEN": "fixture-board", "CODEX_HOME": str(root / "codex")}
    (root / "codex").mkdir()
    db = root / "server.sqlite"
    options = {"pass_fds": pass_fds}
    owner = "ou_inbox_user"
    with server(binary, root, env, **options):
        sql(db, "INSERT INTO feishu_chat_rules(owner,chat_id,ignored_at_ms,version) VALUES(?,?,?,1)",
            owner, "oc_ignored", int(time.time() * 1000))
    provider = root / "provider"
    shutil.copyfile(Path(__file__).resolve().parents[1] / "fixtures" / "feishu_board_scan_provider.py", provider)
    provider.chmod(0o755)
    config = root / "board.json"
    config.write_text(json.dumps({"owner_open_id": owner, "cli": "./provider"}))
    options["feishu_config"] = config
    (root / "partial").touch()
    with server(binary, root, env, **options):
        wait_for(lambda: sql(db, "SELECT token,gap FROM feishu_board_scan_pages WHERE scope=''"),
                 lambda rows: rows == [("next", "incomplete_search")])
        assert sql(db, "SELECT checkpoint_at FROM feishu_scan") == [(None,)]
        assert sql(db, "SELECT message_id FROM feishu_board_inputs") == [("om_ask",)]
    (root / "partial").unlink()
    sql(db, "UPDATE feishu_board_scan_pages SET retry_at=0")
    with server(binary, root, env, **options):
        wait_for(lambda: sql(db, "SELECT phase FROM feishu_scan"),lambda rows: rows == [("idle",)])
        assert sql(db, "SELECT message_id FROM feishu_board_inputs ORDER BY message_id") == [("om_also",), ("om_ask",)]
        assert sql(db, "SELECT chat_id FROM feishu_boards") == [("oc_service",)]
    # Put an open item on the group board and settle its first batch. The subsequent
    # discovery runs without an Agent or any new mention.
    sql(db, "INSERT INTO feishu_board_items VALUES(?,?,?,?,?,0)", owner, "oc_service", "capacity", 1,
        json.dumps({"state": "waiting", "todos": [{"id":"approval","status":"open","assignee":"other","owner_next_step":"验收设备配额"}]}))
    sql(db, "UPDATE feishu_board_inputs SET state='done'")
    for _ in range(2):
        with server(binary, root, env, **options):
            wait_for(lambda: sql(db, "SELECT message_id FROM feishu_board_inputs WHERE state='queued' ORDER BY message_id"),
                     lambda rows: rows == [("om_answer",), ("om_thread",)])
            wait_for(lambda: sql(db, "SELECT COUNT(*) FROM feishu_board_scan_pages"), lambda rows: rows == [(0,)])
    # The group history omits the thread reply and the search overlaps the ordinary
    # reply. Both are enrolled once, with the same fixed five-minute deadline.
    queued = sql(db, "SELECT due_at FROM feishu_board_inputs WHERE state='queued'")
    assert len(queued) == 2 and queued[0] == queued[1]
    assert queued[0][0] > time.time() + 280
    assert sql(db, "SELECT COUNT(*) FROM feishu_suggestions") == [(0,)]

    # An unresolved first @ must not block the healthy rows or the second global page.
    (root / "missing-name").touch()
    sql(db,"INSERT INTO feishu_name_rules(owner,kind,pattern) VALUES(?,'literal','Lab')",owner)
    sql(db,"DELETE FROM feishu_board_inputs WHERE message_id='om_also'")
    with server(binary, root, env, **options):
        wait_for(lambda: sql(db,"SELECT message_id FROM feishu_unresolved_mentions"),lambda r:r==[("om_missing",)])
        wait_for(lambda: sql(db,"SELECT message_id FROM feishu_board_inputs WHERE message_id='om_also'"),bool)
    (root / "missing-name").unlink()
    (root / "resolved").touch()
    sql(db,"UPDATE feishu_unresolved_mentions SET retry_at=0")
    with server(binary,root,env,**options):
        wait_for(lambda:sql(db,"SELECT message_id FROM feishu_board_inputs WHERE chat_id='oc_missing'"),lambda r:r==[("om_missing",)])
        assert not sql(db,"SELECT message_id FROM feishu_unresolved_mentions")
    # An authoritative sample supersedes older titles, including across a restart.
    (root / "canonical-name").write_text("Old room")
    with server(binary,root,env,**options):
        wait_for(lambda:sql(db,"SELECT chat_name FROM feishu_chat_rules WHERE chat_id='oc_service'"),lambda r:r==[("Old room",)])
    (root / "count-only").touch()
    sql(db,"INSERT INTO feishu_name_rules(owner,kind,pattern) VALUES(?,'literal','Capacity')",owner)
    sql(db,"UPDATE feishu_scan SET phase='starting'")
    with server(binary,root,env,**options):
        wait_for(lambda:sql(db,"SELECT phase FROM feishu_scan"),lambda r:r==[("idle",)])
        assert sql(db,"SELECT chat_name,name_excluded FROM feishu_chat_rules WHERE chat_id='oc_service'")==[("Old room",0)]
        assert sql(db,"SELECT state FROM feishu_board_inputs WHERE message_id='om_also'")==[("queued",)]
    # Only a new ordinary message carries the rename. The provider timestamps in whole seconds.
    rename_at = int(time.time()) + 1
    (root / "ordinary-rename").write_text(str(rename_at))
    time.sleep(max(0, rename_at + 1 - time.time()))
    with server(binary,root,env,**options):
        wait_for(lambda:sql(db,"SELECT chat_name,name_excluded FROM feishu_chat_rules WHERE chat_id='oc_service'"),
                 lambda r:r==[("Capacity",1)])
        assert not sql(db,"SELECT seq FROM feishu_board_inputs WHERE chat_id='oc_service' AND state='queued'")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=lambda path: Path(path).resolve())
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="feishu-board-scan-") as directory:
        run(args.server, Path(directory))
    print("group discovery and retry replay passed")
