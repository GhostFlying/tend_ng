"""Race two Web sessions, CLI and the original Owner against an isolated group worker."""
import argparse
import json
from pathlib import Path
import sqlite3
import subprocess
import tempfile

from chat import server, wait_for
from discussions import sql
from issue_chat import REQUEST, WEB, free_port, prepare
from issue_feishu_groups import fixture_process_lifetime, running_runner, setup_provider
from web_session import call, login, tls_proxy, web_headers


def run(args, root, pass_fds):
    address = free_port()
    prepare(root, free_port())
    env, provider, config = setup_provider(root, address)
    ledger = root / "server.sqlite"

    def cli(*words):
        return json.loads(subprocess.check_output([args.cli, *words], env=env, timeout=15))

    subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
                    "-subj", "/CN=tend-fixture", "-keyout", root / "key.pem", "-out", root / "cert.pem"],
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
    (root / "race-group-create").touch()
    (root / "hold-group-create").touch()
    with tls_proxy(root, "cert.pem", "key.pem") as (origin, proxy), \
         server(args.server, root, env, listen=address, web_origin=origin, web_dir=WEB / "dist",
                feishu_config=config, github_cli="/bin/false", codebase_cli="/bin/false",
                cq_cli="/bin/false", pass_fds=pass_fds), \
         running_runner(args.runner, root, env, pass_fds=pass_fds):
        proxy.upstream = address
        wait_for(lambda: cli("runner", "list"), bool)
        cli("chat", "send", "main", REQUEST)
        wait_for(lambda: (root / "owner-ready").exists(), bool)
        issue = cli("issue", "read", "#1")["issue_id"]
        headers = web_headers(origin)
        code, response, _ = login(address, headers, False, token=env["TEND_TOKEN"])
        assert code == 204
        headers["Cookie"] = response["Set-Cookie"].split(";", 1)[0]
        for command in ({"action": "bind", "chat_id": "oc_group"}, {"action": "stop"}):
            code, _, _ = call(address, "POST", f"/api/v1/issues/{issue}/feishu-group", headers,
                              json.dumps({"operation_id": "fixture-denied", **command}))
            assert code == 403
        mrs = [f"https://code.byted.org/lynx/sample/merge_requests/{number}" for number in (17, 18, 19)]
        for mr in mrs:
            cli("pr", "link", "#1", mr)
        with sqlite3.connect(ledger) as db:
            db.execute("PRAGMA foreign_keys=ON")
            db.execute("INSERT INTO issues(id,source_seq,title,objective) "
                       "SELECT 'other',source_seq,'Other issue','Fixture' FROM issues WHERE id=?", (issue,))
            db.execute("INSERT INTO issue_group_bindings(id,issue_id,state,creation_key) "
                       "VALUES('stopped-before-link','other','stopped','stopped-before-link')")
            db.execute("INSERT INTO issue_pulls VALUES('other',?)", (mrs[0],))
            db.execute("INSERT INTO review_group_watches(issue_id,url) VALUES('other',?)", (mrs[0],))
            for target, mr, chat in [(issue, mrs[0], "oc_a"), (issue, mrs[0], "oc_b"),
                                     (issue, mrs[1], "oc_c"), ("other", mrs[0], "oc_other")]:
                db.execute("INSERT INTO issue_group_bindings(id,issue_id,review_url,chat_id,state) "
                           "VALUES(?,?,?,?,'pending')", (chat, target, mr, chat))
        browser_env = {**env, "GROUP_WEB_ORIGIN": origin, "GROUP_CLI": str(args.cli),
                       "GROUP_ROOT": str(root)}
        if args.screenshots:
            args.screenshots.mkdir(exist_ok=True, parents=True)
            browser_env["TEND_SCREENSHOTS"] = str(args.screenshots.resolve())
        subprocess.run(["node", WEB / "tests/issue-group-entry.mjs"], env=browser_env, check=True, timeout=120)
        [(binding,)] = sql(ledger, "SELECT id FROM issue_group_bindings WHERE issue_id=? AND review_url IS NULL", issue)
        ops = sql(ledger, "SELECT id,binding FROM issue_group_operations WHERE issue_id=? AND action='create'", issue)
        assert len(ops) == 4 and all(row[1] == binding for row in ops), ops
        assert ((root / "owner-create-operation").read_text(), binding) in ops
        for operation in (ops[0][0], "stale-tab-create", "stale-tab-create"):
            code, _, body = call(address, "POST", f"/api/v1/issues/{issue}/feishu-group", headers,
                                 json.dumps({"action": "create", "operation_id": operation}))
            result = json.loads(body)
            assert code == 200 and result["state"] == "stopped" and result["binding_id"] == binding
        assert sql(ledger, "SELECT id,state FROM issue_group_bindings WHERE issue_id=? AND review_url IS NULL",
                   issue) == [(binding, "stopped")]
        assert sql(provider, "SELECT count(*) FROM creations") == [(1,)]
        assert sql(ledger, "SELECT count(*) FROM task_runs") == [(1,)]
        assert sql(ledger, "SELECT count(*) FROM issue_inputs") == [(0,)]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("server", "cli", "runner"):
        parser.add_argument(name, type=lambda path: Path(path).resolve())
    parser.add_argument("--screenshots", type=Path)
    with tempfile.TemporaryDirectory(prefix="tend-group-entry-") as directory, fixture_process_lifetime() as fds:
        run(parser.parse_args(), Path(directory), fds)
    print("PASS desktop/mobile group entry, durable pending/open/stopped state, exact MR links, four creates, one group, no extra Owner work")
