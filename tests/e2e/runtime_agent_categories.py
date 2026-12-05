"""Exercise hot category and Agent changes without replacing live execution identities."""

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

from chat import lose_first_response, server, wait_for

FIXTURE = Path(__file__).resolve().parents[1] / "fixtures/runtime_agent_categories_app_server.py"


def category(identifier, role="work", top=True, delegated=True, **extra):
    return {"id": identifier, "role": role, "display_name": identifier,
            "description": f"Fixture purpose for {identifier}",
            "top_level": top, "delegated": delegated, **extra}


def agent(identifier, category_id, revision="one", **extra):
    return {"id": identifier, "category": category_id, "revision": revision, **extra}


def exercise(args, root):
    env = {**os.environ, "TEND_TOKEN": "runtime-categories-fixture",
           "CODEX_HOME": str(root / "server-home"),
           "TEND_AGENT_CONFIG_RELOAD_SECONDS": "1"}
    server_pid_file = root / "server.pid"
    catalogue = root / "categories.json"
    hot_config = root / "hot.json"
    old_config = root / "old.json"
    early = category("early-work")
    hot = category("hot-work")
    review = category("hot-review", "review", top=False)
    coordinator = category("hot-coordinator", "coordinator", delegated=False)

    def write(path, value):
        temporary = path.with_suffix(".next")
        temporary.write_text(json.dumps(value))
        temporary.replace(path)

    def settings(name, *agents):
        return {"runner_id": name, "host_id": f"{name}-host", "slot_limit": 4,
                "workspace_root": str(root / f"{name}-workspace"),
                "repos": [], "agents": list(agents)}

    def read(name):
        file = root / f"{name}.json"
        return wait_for(lambda: json.loads(file.read_text()) if file.exists() else None, bool)

    def sql(name, statement, *values):
        file = root / f"{name}.sqlite"
        if not file.exists():
            return []
        with closing(sqlite3.connect(file)) as db:
            return db.execute(statement, values).fetchall()

    def drop_confirmation(reply):
        for assignment in reply.get("assignments", []):
            if assignment["work"]["title"] == "hot-top":
                cutoff["assignment"] = assignment["placement"]["assignment_id"]
        return bool(cutoff.get("assignment") in reply.get("confirmed_receipts", []))

    def hold_old_offer(request, reply):
        delayed = next((a for a in reply.get("assignments", [])
                        if a["work"]["title"] == "delayed-owner"), None)
        if delayed is None:
            return False
        current = next(a for a in request["profile"]["agents"] if a["id"] == "original")
        if current["model"] == "fixture-new":
            return False
        cutoff["delayed"] = delayed["placement"]["assignment_id"]
        return True

    def owner_agent(version):
        # Leave the operator-provided revision and launcher key unchanged.
        return agent("original", "early-work", model=f"fixture-{version}",
                     app_server="owner-launch", reasoning_effort="high" if version == "new" else "low")

    def owner_launcher(version):
        return {"owner-launch": {"program": sys.executable,
                                 "args": [str(FIXTURE), str(root), version],
                                 "codex_home": str(root / f"{version}-home")}}

    write(catalogue, [early])
    owner_settings = settings("hot", owner_agent("original"))
    owner_settings["app_servers"] = owner_launcher("original")
    write(hot_config, owner_settings)
    old_settings = settings("old", agent("old-decoy", "hot-work"),
                            agent("economy", "implementation-economy"))
    write(old_config, old_settings)
    cutoff = {}
    with (
        server(args.server, root, env, router_fixture=FIXTURE, category_config=catalogue,
               pid_file=server_pid_file) as address,
        lose_first_response(address, drop_when=drop_confirmation,
                            hold_response=hold_old_offer) as (proxy, posted),
    ):
        server_pid = int(server_pid_file.read_text())

        def cli(*words):
            return json.loads(subprocess.check_output([args.cli, *words], timeout=8,
                              env={**env, "TEND_URL": f"http://{address}"}))

        def send(name):
            cli("chat", "send", "main", f"category fixture {name}")
            return read(f"route-{name}")

        def directory():
            return {entry["id"]: entry for entry in cli("agent", "categories")["categories"]}

        def profile(runner_id):
            return next((row["profile"] for row in cli("runner", "list")
                         if row["profile"]["runner_id"] == runner_id), None)

        def runner_env(name, target):
            return {**env, "CODEX_HOME": str(root / f"{name}-home"), "TEND_URL": f"http://{target}"}

        def start(binary, name, path, target):
            with (root / f"{name}.log").open("w") as log:
                return subprocess.Popen([
                    binary, "--config", path, "--db", root / f"{name}.sqlite",
                    "--app-server", sys.executable, FIXTURE, root,
                ], env=runner_env(name, target), stderr=log)

        def emulated_old_heartbeat():
            with closing(HTTPConnection(address, timeout=5)) as connection:
                payload = {"protocol": 2, "receipts": [], "records": [],
                           "profile": {**old_settings, "repos": [], "direct_issue_owners": True,
                                       "available_for_assignment": 4, "running_slots": 0}}
                connection.request("POST", "/api/v1/runners/old/sync", json.dumps(payload), {
                    "Content-Type": "application/json",
                    "Authorization": "Bearer " + env["TEND_TOKEN"],
                })
                response = connection.getresponse()
                reply = json.load(response)
                assert response.status == 200 and "agent_categories" not in reply, reply
                assert not reply["assignments"], reply

        runner = start(args.runner, "hot", hot_config, proxy)
        old = start(args.legacy_runner, "old", old_config, address) if args.legacy_runner else None
        try:
            if old is None:
                # CI can exercise the old wire shape without building two versions.
                emulated_old_heartbeat()
            wait_for(lambda: profile("hot"), bool)
            old_profile = wait_for(lambda: profile("old"), bool)
            assert "dynamic_categories" not in old_profile
            assert any(entry["category"] == "hot-work" for entry in old_profile["agents"])
            owner_dispatch = send("owner")["dispatch"]
            owner = read("owner-before")
            owner_decision = owner["assignment"]["delegation_decision"]
            guidance = owner_decision["category_guidance"]
            assert "original delegation" in guidance
            assert "economy" not in guidance.lower()
            assert "complex" not in guidance.lower()
            assert "regular implementation" not in guidance.lower()
            owner_choices = {choice["id"]: choice["description"]
                             for choice in owner_decision["enabled_work_categories"]}
            assert owner_choices["early-work"] == "Fixture purpose for early-work"
            assert "existing pattern" in owner_choices["implementation-economy"]
            warm = send("warm")
            delayed_id = wait_for(lambda: cutoff.get("delayed"), bool)
            assert sql("server", "SELECT state FROM runner_assignments WHERE id=?", delayed_id) == [("issued",)]
            assert sql("hot", "SELECT id FROM received_assignments WHERE id=?", delayed_id) == []
            assert owner_dispatch["task_id"] == owner["assignment"]["task_id"]
            assert "hot-work" not in {entry["id"] for entry in owner["before"]}

            # Invalid input cannot change an existing role or partially publish a catalogue.
            write(catalogue, [{**early, "role": "coordinator", "delegated": False}, hot])
            assert "hot-work" not in directory() and directory()["early-work"]["role"] == "work"
            write(catalogue, [{**early, "enabled": False}, hot, review, coordinator])
            wait_for(directory, lambda entries: entries.get("hot-work") and not entries["early-work"]["enabled"])
            (root / "router-hot.release").touch()
            pending = read("route-no-candidate")
            assert pending["dispatch"]["code"] == "no_matching_configuration"
            assert pending["candidates"]["candidates"] == []
            hot_settings = settings("hot", agent("hot-first", "hot-work", model="fixture-first"),
                                    agent("hot-reviewer", "hot-review"),
                                    agent("hot-coord", "hot-coordinator"), owner_agent("new"))
            hot_settings["agents"] += [
                agent("codex", "implementation", model="shared"),
                agent("ark", "implementation", model="ark-only", app_server="ark", reasoning_effort="low"),
            ]
            hot_settings["app_servers"] = {**owner_launcher("new"), "ark": {
                "program": sys.executable, "args": [str(FIXTURE), str(root), "ark"],
                "codex_home": str(root / "ark-home")}}
            write(hot_config, hot_settings)
            wait_for(lambda: profile("hot"), lambda row: row["agents"][0]["id"] == "hot-first")
            delayed = read("work-delayed-owner")
            assert delayed["assignment"]["placement"]["assignment_id"] == delayed_id
            assert delayed["assignment"]["placement"]["agent"] == owner["assignment"]["placement"]["agent"]
            assert delayed["launcher"] == owner["launcher"]
            (root / "delegate.release").touch()
            delegated = read("owner-delegated")
            assert (owner["pid"], owner["thread"], owner["turn"]) == (
                delegated["pid"], delegated["thread"], delegated["turn"])
            assert [item["id"] for item in delegated["candidates"]["candidates"]] == ["hot-first"]
            assert (delegated["candidates"]["host_id"], delegated["candidates"]["runner_id"]) == ("hot-host", "hot")
            assert delegated["child"]["admission"]["agent"] == delegated["candidates"]["candidates"][0]
            assert [a["id"] for a in delegated["ark_candidates"]["candidates"]] == ["ark"]
            ark_child = read("work-ark-child")
            assert ark_child["effective"] == ["ark-only", "deep"]
            assert ark_child["assignment"]["task_id"] == delegated["ark_child"]["action"]["task_id"]
            assert ark_child["assignment"]["placement"]["agent"]["reasoning_effort"] == "low"
            child = read("work-hot-child")["assignment"]
            reviewer = read("work-child-review")["assignment"]
            for assignment, receipt, role in ((child, delegated["child"], "work"),
                                               (reviewer, delegated["review"], "review")):
                assert assignment["parent_issue_id"] == owner_dispatch["issue_id"]
                assert assignment["task_id"] == receipt["action"]["task_id"]
                assert assignment["placement"]["runner_id"] == "hot"
                assert assignment["placement"]["host_id"] == "hot-host"
                assert assignment["agent_role"] == role
            edited = {**hot, "display_name": "Hot edited", "description": "Updated purpose"}
            write(catalogue, [{**early, "enabled": False}, edited, review, coordinator])
            hot_settings["agents"][0] = agent("hot-second", "hot-work", "two", model="fixture-second")
            write(hot_config, hot_settings)
            wait_for(directory, lambda entries: entries["hot-work"]["display_name"] == "Hot edited")
            wait_for(lambda: profile("hot"), lambda row: row["agents"][0]["id"] == "hot-second")
            (root / "router-top.release").touch()
            assert next(item for item in read("route-edited")["directory"] if item["id"] == hot["id"]) == {
                **edited, "enabled": True}
            top = read("route-hot-top")
            assert [item["agent"]["id"] for item in top["candidates"]["candidates"]] == ["hot-second"]
            [router_candidate] = top["candidates"]["candidates"]
            [http_candidate] = cli("agent", "candidates", "hot-work")["candidates"]
            for candidate in (router_candidate, http_candidate):
                assert (candidate["host_id"], candidate["runner_id"]) == ("hot-host", "hot")
            top_run = read("work-hot-top")["assignment"]
            assert top_run["placement"]["agent"]["revision"] == top["candidates"]["candidates"][0]["agent"]["revision"]
            assert top_run["placement"]["agent"]["model"] == "fixture-second"
            assignment_id = top_run["placement"]["assignment_id"]
            wait_for(lambda: sum(assignment_id in reply.get("confirmed_receipts", [])
                                 for _, _, reply in list(posted)), lambda count: count >= 2)
            assert sql("server", "SELECT id, state FROM runner_assignments WHERE task_id=?",
                       top_run["task_id"]) == [(assignment_id, "accepted")]
            wait_for(lambda: sql("hot", "SELECT id, acknowledged FROM received_assignments WHERE task_id=?",
                                 top_run["task_id"]), lambda rows: rows == [(assignment_id, 1)])

            # Removal is also a disable. Original claimed identities must keep working.
            write(catalogue, [review, coordinator, category("review", "review", top=False, enabled=False)])
            wait_for(directory, lambda entries: not entries["hot-work"]["enabled"])
            (root / "router-disabled.release").touch()
            disabled = read("route-disabled")
            assert "disabled" in disabled["error"] and "disabled" in disabled["start_error"]
            with closing(HTTPConnection(address, timeout=5)) as connection:
                connection.request("POST", f"/api/v1/issues/{disabled['backlog_id']}/start", headers={
                    "Authorization": "Bearer " + env["TEND_TOKEN"],
                })
                response = connection.getresponse()
                assert response.status == 409 and "disabled" in response.read().decode()
            assert sql("server", "SELECT count(*) FROM tasks WHERE issue_id=?", disabled["backlog_id"]) == [(0,)]
            wait_for(lambda: sql("hot", "SELECT catalogue FROM local_agent_categories"),
                     lambda rows: rows and any(not item["enabled"] and item["id"] == "hot-work"
                                                for item in json.loads(rows[0][0])))
            (root / "disable.release").touch()
            waiting = read("owner-waiting")
            assert "disabled" in waiting["disabled"]["error"]
            assert "disabled" in waiting["disabled_review"]["error"], waiting["disabled_review"]
            assert waiting["replayed"] == delegated["child"]
            assert waiting["pid"] == owner["pid"]
            issue, task = owner_dispatch["issue_id"], owner_dispatch["task_id"]
            wait_for(lambda: cli("issue", "read", issue), lambda row: row["status"] == "waiting")
            attention = waiting["attention"]["operation_id"]
            wait_for(lambda: sql("server", "SELECT question_seq FROM attentions WHERE id=?", attention),
                     lambda rows: rows and rows[0][0] is not None)
            cli("issue", "answer", issue, attention, "Continue the original Owner.")
            resumed = read("owner-resumed")
            assert resumed["thread"] == owner["thread"] and resumed["turn"] != owner["turn"]
            decision = "delegation_decision"
            assert {key: value for key, value in resumed["assignment"].items() if key != decision} == {
                key: value for key, value in owner["assignment"].items() if key != decision}
            assert resumed["launcher"] == owner["launcher"]
            before_choices = owner["assignment"][decision]["enabled_work_categories"]
            after_choices = resumed["assignment"][decision]["enabled_work_categories"]
            assert "early-work" in {choice["id"] for choice in before_choices}
            assert {"early-work", "hot-work", "hot-review"}.isdisjoint(
                choice["id"] for choice in after_choices)
            assert resumed["assignment"][decision]["category_guidance"] == guidance
            assert sql("server", "SELECT id FROM tasks WHERE issue_id=?", issue) == [(task,)]
            assert sql("server", "SELECT count(*) FROM issues WHERE title='must-not-create'") == [(0,)]
            assert sql("server", "SELECT count(*) FROM issues WHERE title='hot-child'") == [(1,)]
            assert sql("server", "SELECT count(*) FROM issues WHERE title='no-candidate'") == [(0,)]
            # Re-enable the same category. A newly created Task must launch with
            # the current revision, while the earlier offer and resume used the old one.
            write(catalogue, [early, review, coordinator])
            wait_for(directory, lambda entries: entries["early-work"]["enabled"])
            send("new-owner")
            fresh = read("work-new-owner")
            original = owner["assignment"]["placement"]["agent"]
            current = fresh["assignment"]["placement"]["agent"]
            assert current["id"] == original["id"] and current["revision"] != original["revision"]
            assert current["model"] == fresh["launcher"]["model"] == "fixture-new"
            assert current["reasoning_effort"] == fresh["launcher"]["effort"] == "high"
            hot_settings["agents"][-1]["model"] = "shared"
            write(hot_config, hot_settings)
            wait_for(lambda: profile("hot"), lambda p: p["agents"][-1]["model"] == "shared")

            def matches(**filters):
                response = cli("agent", "candidates", "implementation", json.dumps(filters))
                if not response["candidates"]:
                    assert response["reason"]
                return [item["agent"]["id"] for item in response["candidates"]]

            assert matches() == matches(model="shared") == ["codex", "ark"]
            assert matches(reasoning_effort="deep") == ["ark"]
            assert matches(model="provider-only") == matches(model="shared", reasoning_effort="unsupported") == []
            assert matches(agent_id="codex", reasoning_effort="deep") == []
            assert matches(agent_id="ark", model="shared", reasoning_effort="deep") == ["ark"]
            default_issue = send("model-default")["dispatch"]["issue_id"]
            default = read("default-wait")
            assert default["assignment"]["placement"]["agent"]["id"] == "codex"
            assert default["effective"] == ["shared", "low"]
            default_view = wait_for(lambda: cli("issue", "read", default_issue), lambda r: r["status"] == "waiting")
            assert default_view["placement"]["reasoning_effort"] == "low"
            assert default_view["placement"]["agent"]["reasoning_effort"] is None
            (root / "changed-default").touch()
            default_attention = default["attention"]["operation_id"]
            wait_for(lambda: sql("server", "SELECT question_seq FROM attentions WHERE id=?", default_attention),
                     lambda rows: rows and rows[0][0] is not None)
            cli("issue", "answer", default_issue, default_attention, "Resume")
            resumed_default = read("default-resumed")
            assert resumed_default["assignment"]["task_id"] == default_view["task_id"]
            assert resumed_default["effective"] == ["shared", "low"]
            routed = send("model-root")
            assert [item["agent"]["id"] for item in routed["candidates"]["candidates"]] == ["ark"]
            assert read("work-model-root")["effective"] == ["shared", "deep"]
            saved = send("record-model")["record"]["issue_id"]
            start = ("issue", "start", saved, "explicit-start", "--model", "shared", "--reasoning-effort", "medium")
            assert cli(*start) == cli(*start)
            assert read("work-record-model")["effective"] == ["shared", "medium"]
            create = ("issue", "create", "direct-model", "direct-model-op", "--category", "implementation",
                      "--model", "shared", "--reasoning-effort", "deep")
            direct = cli(*create)
            assert cli(*create) == direct
            actual = read("work-direct-model")
            assert actual["effective"] == ["shared", "deep"]
            assert actual["assignment"]["task_id"] == direct["task_id"]
            assert actual["assignment"]["placement"]["agent"]["id"] == "ark"
            recorded = cli("issue", "create", "direct-unavailable", "direct-record-op", "--backlog",
                           "--category", "implementation", "--model", "provider-only")
            assert recorded["recorded"] and not recorded.get("task_id")
            rejected = subprocess.run([args.cli, "issue", "create", "unavailable", "reject-model-op",
                                       "--category", "implementation", "--model", "provider-only"],
                                      env={**env, "TEND_URL": f"http://{address}"}, capture_output=True, text=True)
            assert rejected.returncode and "provider-only" in rejected.stderr, rejected
            assert sql("server", "SELECT count(*) FROM direct_issue_admissions WHERE operation_id='reject-model-op'") == [(0,)]
            rejected = subprocess.run([args.cli, "issue", "start", recorded["issue_id"], "direct-start"],
                                      env={**env, "TEND_URL": f"http://{address}"}, capture_output=True, text=True)
            assert rejected.returncode and "provider-only" in rejected.stderr, rejected
            assert sql("server", "SELECT count(*) FROM tasks WHERE issue_id=?", recorded["issue_id"]) == [(0,)]
            scope = send("scope")
            assert "Server" in scope["local"] and "does not allow top-level" in scope["review"]
            send("coordinator")
            assert read("work-coordinator")["assignment"]["agent_role"] == "coordinator"
            if old is not None:
                economy = send("economy")
                assert economy["candidates"]["candidates"][0]["runner_id"] == "old"
                assert read("work-economy")["assignment"]["placement"]["runner_id"] == "old"
            else:
                assert cli("agent", "candidates", "implementation-economy")["candidates"][0]["runner_id"] == "old"

            for name in ("owner", "coordinator", "scope"):
                assert read(f"route-{name}")["thread"] == warm["thread"]
            for name in ("no-candidate", "edited", "hot-top", "disabled"):
                event = read(f"route-{name}")
                assert (event["pid"], event["thread"], event["turn"]) == (
                    warm["pid"], warm["thread"], warm["turn"]), event
            assert runner.poll() is None and (old is None or old.poll() is None)
            os.kill(server_pid, 0)
        except Exception:
            for log in root.glob("*.log"):
                print(log.name, log.read_text(), file=sys.stderr)
            raise
        finally:
            for process in [runner] + ([old] if old is not None else []):
                process.terminate()
                process.wait(timeout=5)


def legacy_server(args, root):
    env = {**os.environ, "TEND_TOKEN": "legacy-server-fixture", "CODEX_HOME": str(root / "router-home")}
    settings = root / "runner.json"
    settings.write_text(json.dumps({"runner_id": "mixed", "host_id": "mixed-host", "repos": [],
        "workspace_root": str(root / "workspace"), "slot_limit": 2,
        "agents": [agent("named", "implementation", model="shared", reasoning_effort="low")]}))
    with server(args.legacy_server, root, env, router_fixture=FIXTURE, legacy_server=True) as address:
        env["TEND_URL"] = f"http://{address}"
        def cli(*words, check=True):
            return subprocess.run([args.cli, *words], env=env, capture_output=True, check=check, timeout=8)

        def output(name):
            file = root / f"{name}.json"
            wait_for(file.exists, bool)
            return json.loads(file.read_text())

        runner = subprocess.Popen([args.runner, "--config", settings, "--db", root / "runner.sqlite",
            "--app-server", sys.executable, FIXTURE, root], env={**env, "CODEX_HOME": str(root / "runner-home")})
        try:
            wait_for(lambda: json.loads(cli("agent", "candidates", "implementation").stdout)["candidates"], bool)
            cli("chat", "send", "main", "category fixture legacy-parent")
            parent = output("work-legacy-parent")
            child = output("work-legacy-child")
            assert child["assignment"]["task_id"] == parent["child"]["action"]["task_id"]
            assert child["effective"] == parent["effective"] == ["shared", "low"]
            cli("chat", "send", "main", "category fixture record-model")
            saved = output("route-record-model")["record"]["issue_id"]
            assert cli("issue", "start", saved, "--model", "shared", check=False).returncode
            assert cli("agent", "candidates", "implementation", '{"model":"missing"}', check=False).returncode
            assert cli("issue", "create", "direct-model", "must-not-create", "--model", "shared", check=False).returncode
            with closing(sqlite3.connect(root / "server.sqlite")) as db:
                assert db.execute("SELECT count(*) FROM tasks WHERE issue_id=?", (saved,)).fetchone() == (0,)
        finally:
            runner.terminate()
            runner.wait(timeout=5)
    print("PASS new Runner with N-1 Server: original launcher claim and child receipt; constrained CLI rejected before Task creation")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("server", "cli", "runner", "--legacy-runner", "--legacy-server"):
        parser.add_argument(name, type=lambda path: Path(path).resolve())
    args = parser.parse_args()
    if args.legacy_server:
        with tempfile.TemporaryDirectory(prefix="tend-model-legacy-") as temporary:
            legacy_server(args, Path(temporary))
        return
    with tempfile.TemporaryDirectory(prefix="tend-hot-categories-") as temporary:
        exercise(args, Path(temporary))
    print("PASS hot category/Agent updates, delayed claim and resumed Task keep original launcher, "
          "new Task uses updated launcher, legacy Runner compatibility and lost receipt replay")


if __name__ == "__main__":
    main()
