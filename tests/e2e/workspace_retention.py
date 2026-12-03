"""Exercise retention with real local Git, Cargo, CLI, Server and Runner processes."""

import argparse
from contextlib import ExitStack, contextmanager
import http.client
import http.server
import json
import os
from pathlib import Path
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request

from chat import server, wait_for
from issue_chat import free_port, prepare

DAY = 86_400


class Control:
    """A loopback fault boundary for the retention route only."""
    def __init__(self, upstream):
        self.upstream = upstream
        self.before_grant = {}
        self.drop_grant = {}
        self.drop_finish = set()
        self.grants = {}
        self.finishes = {}
        self.granted = {}
        self.failures = []

    @contextmanager
    def start(self):
        state = self

        class Proxy(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def do_POST(self):
                body = self.rfile.read(int(self.headers["Content-Length"]))
                request = json.loads(body) if self.path.endswith("/workspace-retention") else {}
                kind = request.get("kind")
                path = request.get("grant", {}).get("workspace", {}).get("path")
                if kind == "grant":
                    operation = request["grant"]["operation_id"]
                    state.grants.setdefault(path, []).append(operation)
                    if action := state.before_grant.pop(path, None):
                        try:
                            action()
                        except BaseException as exc:
                            state.failures.append(exc)
                try:
                    with urllib.request.urlopen(
                        urllib.request.Request(
                            f"http://{state.upstream}{self.path}", data=body,
                            headers={"Authorization": self.headers["Authorization"],
                                     "Content-Type": "application/json"}),
                        timeout=10,
                    ) as response:
                        code, content = response.status, response.read()
                except urllib.error.HTTPError as error:
                    code, content = error.code, error.read()
                except (OSError, http.client.HTTPException):
                    code, content = 502, b"{}"
                if kind == "grant" and json.loads(content).get("authorized"):
                    state.granted[path] = request["grant"]
                    if path in state.drop_grant:
                        cancelled = state.drop_grant.pop(path)
                        self.connection.shutdown(socket.SHUT_RDWR)
                        if cancelled:
                            try:
                                cancelled()
                            except BaseException as exc:
                                state.failures.append(exc)
                        return
                observation = request.get("observation", {})
                if kind == "finish" and any(row["state"] == "detached"
                                             for row in observation.get("directories", [])):
                    state.finishes.setdefault(path, []).append(request["grant"]["operation_id"])
                    if path in state.drop_finish:
                        state.drop_finish.remove(path)
                        self.connection.shutdown(socket.SHUT_RDWR)
                        return
                self.send_response(code)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(content)))
                self.end_headers()
                try:
                    self.wfile.write(content)
                except OSError:
                    pass

        with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Proxy) as proxy:
            thread = threading.Thread(target=proxy.serve_forever, daemon=True)
            thread.start()
            try:
                yield f"http://127.0.0.1:{proxy.server_port}"
            finally:
                proxy.shutdown()
                thread.join(timeout=5)


class Fixture:
    def __init__(self, stack, root, binaries, days=None):
        self.root = root
        self.workspace = root / "stage"
        self.workspace.mkdir()
        self.server_bin, self.cli_bin, self.runner_bin = binaries
        self.env = {k: v for k, v in os.environ.items()
                    if k not in {"CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR",
                                 "TEND_WORKSPACE_RETENTION_DAYS"}}
        home = root / "codex"
        home.mkdir()
        self.env.update(TEND_TOKEN="workspace-retention-fixture", CODEX_HOME=str(home))
        if days is not None:
            self.env["TEND_WORKSPACE_RETENTION_DAYS"] = str(days)
        prepare(root, free_port())
        example = root / "example"
        (example / "Cargo.toml").write_text(
            '[package]\nname = "retention_fixture"\nversion = "0.1.0"\nedition = "2024"\n')
        (example / ".gitignore").write_text("/target\n/custom-output\n")
        (example / "src").mkdir()
        (example / "src/main.rs").write_text('fn main() { println!("retention fixture"); }\n')
        self.commit(example, "cargo source fixture")
        self.base = self.git(example, "rev-parse", "HEAD")
        self.config = json.loads((root / "runner.json").read_text())
        self.config.pop("inspect")
        self.config.update(slot_limit=0, workspace_root=str(self.workspace))
        self.stack = stack
        self.address = stack.enter_context(server(self.server_bin, root, self.env))
        self.env["TEND_URL"] = f"http://{self.address}"
        self.proxy = Control(self.address)
        self.proxy_url = stack.enter_context(self.proxy.start())
        assert self.seed_process("demo-runner", once=True).wait(timeout=10) == 0

    def sql(self, statement, *values):
        with sqlite3.connect(self.root / "server.sqlite", timeout=5) as db:
            return db.execute(statement, values).fetchall()

    def seed_process(self, name, once=False, standby=False, binary=None):
        config = {**self.config, "runner_id": name, "standby": standby}
        file = self.root / f"{name}.json"
        file.write_text(json.dumps(config))
        log = self.stack.enter_context((self.root / f"{name}.log").open("a+"))
        process = subprocess.Popen([
            binary or self.runner_bin, "--config", file, "--db", self.root / f"{name}.sqlite",
            *(["--once"] if once else []),
        ], env={**self.env, "TEND_URL": self.proxy_url}, stderr=log)

        def settle():
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=10)
            if sys.exc_info()[0]:
                log.seek(0)
                print(log.read(), file=sys.stderr)

        self.stack.callback(settle)
        return process

    def cli(self, *args):
        return json.loads(subprocess.check_output([self.cli_bin, *args], env=self.env, timeout=10))

    def git(self, cwd, *args):
        return subprocess.check_output(["git", "-C", cwd, *args], text=True).strip()

    def commit(self, cwd, title):
        self.git(cwd, "add", "-A")
        self.git(cwd, "-c", "user.name=Fixture", "-c", "user.email=test@example.invalid",
                 "commit", "-qm", title)

    def issue(self, label, days, state="closed", path=None, parent=None, comment_days=None,
              status="completed", review=None, accepted=True):
        seq = self.sql(
            "INSERT INTO chat_messages(id,chat_id,text) VALUES (?,'main',?) RETURNING seq",
            f"source-{label}", label)[0][0]
        self.sql("INSERT INTO issues(id,source_seq,title,objective,state,parent_issue_id) VALUES (?,?,?,?,?,?)",
                 label, seq, label, label, state, parent)
        task = f"task-{label}"
        workspace_key = (path or label) if path != "" else None
        self.sql("INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities,workspace_key)"
                 " VALUES (?,?,'implementation',?,'[\"example\"]','[]',?)", task, label, status, workspace_key)
        if accepted:
            assignment = f"assign-{label}"
            contract = {
                "placement": {"assignment_id": assignment, "runner_id": "demo-runner",
                              "host_id": "demo-host", "agent": self.config["agents"][1]},
                "workspace_key": workspace_key, "parent_issue_id": parent,
                "task_id": task, "issue_id": label, "source_message_id": f"source-{label}",
                "chat_id": "main", "work": {"title": label, "objective": label, "repo_ids": ["example"]},
            }
            if review:
                contract["review"] = {"author_workspace": review, "author_task_id": "task-isolated",
                                      "author_issue_id": "isolated", "request_id": "synthetic-review",
                                      "candidate": self.base, "scope": "fixture"}
            self.sql("INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at)"
                     " VALUES (?,?,'demo-runner',?,'accepted',0)", assignment, task, json.dumps(contract))
            self.sql("UPDATE tasks SET current_assignment=? WHERE id=?", assignment, task)
        # Age the fixture clock without manipulating real wall time or any production ledger.
        self.sql("UPDATE retention_issue_clock SET terminal_at=CASE WHEN ?='open' THEN NULL"
                 " ELSE unixepoch()-? END,activity_at=unixepoch()-? WHERE issue_id=?",
                 state, days * DAY, (days if comment_days is None else comment_days) * DAY, label)
        return self.sql("SELECT number FROM issue_short_numbers WHERE issue_id=?", label)[0][0]

    def worktree(self, key, namespace="workspaces", build=True, custom=False):
        stage = self.workspace / namespace / key
        tree = stage / "repos" / "example"
        tree.parent.mkdir(parents=True)
        source = self.root / "example"
        self.git(source, "worktree", "add", "--quiet", "-b", f"fixture/{key}", str(tree), self.base)
        stat = tree.stat()
        (stage / "mounts.json").write_text(json.dumps([{
            "repo_id": "example", "path": "repos/example", "base": self.base,
            "directory": {"device": stat.st_dev, "inode": stat.st_ino},
        }]))
        if custom:
            (tree / ".cargo").mkdir()
            (tree / ".cargo/config.toml").write_text('[build]\ntarget-dir = "custom-output"\n')
        if build:
            self.build(tree)
        return stage, tree, tree / ("custom-output" if custom else "target")

    def build(self, tree):
        subprocess.run(["cargo", "build", "--quiet", "--offline"], cwd=tree, env=self.env, check=True)

    def preview(self, issue):
        [workspace] = self.cli("workspace", "preview", issue)["workspaces"]
        return workspace

    def observed(self, issue):
        return wait_for(lambda: self.preview(issue), lambda row: row["last_observation"], timeout=30)

    def receipt(self, issue):
        return self.observed(issue)["last_observation"]["scan"]


def default_case(root, binaries):
    with ExitStack() as stack:
        f = Fixture(stack, root, binaries)
        short = f.issue("ordinary", 30, state="cancelled")
        ordinary = f.worktree("ordinary")
        stage, tree, target = ordinary
        (tree / "README.md").write_text("unpublished commit\n")
        f.commit(tree, "unpublished fixture")
        unpushed = f.git(tree, "rev-parse", "HEAD")
        (tree / "README.md").write_text("tracked work in progress\n")
        (tree / "draft-report.md").write_text("private draft\n")
        (tree / "Cargo.lock").unlink(missing_ok=True)
        (stage / "AGENTS.md").write_text("local instructions\n")
        independent = stage / "independent"
        f.git(stage, "init", "--quiet", str(independent))
        (independent / "personal.txt").write_text("outside managed checkouts\n")
        host_dir = f.workspace / ".tend-host/demo-host"
        for name in ("artifacts", "spool", "rollouts"):
            (host_dir / name).mkdir(exist_ok=True)
            (host_dir / name / "sentinel").write_text(name)

        f.issue("recent", 29)
        recent = f.worktree("recent")
        f.issue("late-activity", 90, comment_days=1)
        late_activity = f.worktree("late-activity")
        f.issue("shared", 90)
        f.issue("shared-child", 10, state="open", path="shared", parent="shared", status="waiting")
        shared = f.worktree("shared")
        f.issue("shared-recent", 90)
        f.issue("shared-recent-child", 29, path="shared-recent", parent="shared-recent")
        shared_recent = f.worktree("shared-recent")
        f.issue("isolated", 90, path="isolated", parent="shared")
        isolated = f.worktree("isolated")
        f.issue("bound-review", 90, path="isolated", parent="shared",
                review="workspaces/isolated")
        f.issue("waiter", 90, status="waiting")
        waiter = f.worktree("waiter")
        f.issue("custom", 30)
        custom = f.worktree("custom", custom=True)
        f.issue("fallback", 30, path="")
        fallback = f.worktree("task-fallback", "tasks")
        f.issue("marker", 30)
        marker = f.worktree("marker", build=False)
        marker[2].mkdir()
        (marker[2] / "draft.md").write_text("not Cargo output\n")
        f.issue("tracked", 30)
        tracked = f.worktree("tracked")
        (tracked[2] / "tracked.md").write_text("protected tracked data\n")
        f.git(tracked[1], "add", "-f", "target/tracked.md")
        f.issue("head-only", 30)
        head = f.worktree("head-only")
        (head[2] / "notes.md").write_text("tracked in HEAD\n")
        f.git(head[1], "add", "-f", "target/notes.md")
        f.commit(head[1], "protect notes in HEAD")
        f.git(head[1], "rm", "--cached", "target/notes.md")
        f.issue("invalid-tag", 30)
        invalid = f.worktree("invalid-tag")
        (invalid[2] / "CACHEDIR.TAG").write_text("not a cache tag\n")
        f.issue("historical-default", 30)
        old_default = f.worktree("historical-default")
        (old_default[1] / ".cargo").mkdir()
        (old_default[1] / ".cargo/config.toml").write_text('[build]\ntarget-dir = "new-output"\n')
        f.issue("other-cache", 30)
        other = f.worktree("other-cache", custom=True)
        other_cache = other[1] / "target"
        other_cache.mkdir()
        (other_cache / "CACHEDIR.TAG").write_bytes((other[2] / "CACHEDIR.TAG").read_bytes())
        f.issue("changed-mount", 30)
        changed = f.worktree("changed-mount")
        manifest = changed[0] / "mounts.json"
        mounts = json.loads(manifest.read_text())
        mounts[0]["directory"]["inode"] += 1
        manifest.write_text(json.dumps(mounts))
        f.issue("nested", 30)
        nested = f.worktree("nested")
        f.git(nested[2], "init", "--quiet")
        f.issue("symlink", 30)
        symlink = f.worktree("symlink")
        outside = root / "outside"
        outside.write_text("outside workspace\n")
        (symlink[2] / "outside").symlink_to(outside)
        f.issue("symlink-root", 30)
        symlink_root = f.worktree("symlink-root", build=False)
        outside_dir = root / "outside-directory"
        outside_dir.mkdir()
        (outside_dir / "sentinel").write_text("must survive")
        symlink_root[2].symlink_to(outside_dir, target_is_directory=True)
        f.issue("untracked-notes", 30)
        draft = f.worktree("untracked-notes")
        (draft[2] / ".rustc_info.json").unlink()
        (draft[2] / "CACHEDIR.TAG").write_bytes(
            b"Signature: 8a477f597d28d172789f06886806bc55\n# local comment\n")
        (draft[1] / ".gitignore").write_text("")
        (draft[2] / "notes.md").write_text("only untracked copy\n")
        assert f.git(draft[1], "ls-files", "--others", "--exclude-standard", "target/notes.md")
        f.issue("opaque-build", 30)
        opaque = f.worktree("opaque-build", build=False)
        (opaque[1] / "build.rs").write_text('fn main() { eprintln!("compiler output"); }\n')
        f.build(opaque[1])
        [build_stderr] = list((opaque[2] / "debug/build").glob("*/stderr"))
        build_stderr.write_text("ordinary local notes in a generated directory\n")

        f.issue("aliased", 30)
        aliased = f.worktree("aliased")
        f.issue("active-alias", 90, state="open", status="waiting")
        alias = f.workspace / "workspaces/active-alias"
        alias.symlink_to(aliased[0], target_is_directory=True)
        assert alias.stat().st_ino == aliased[0].stat().st_ino

        f.issue("historical-canonical", 30)
        historical = f.worktree("historical-canonical")
        f.issue("historical-alias", 90)
        identity = historical[0].stat()
        f.sql("INSERT INTO task_runs(id,assignment_id,task_id,observation) VALUES (?,?,?,?)",
              "historical-stop", "assign-historical-alias", "task-historical-alias", json.dumps({
                  "phase": {"state": "stopped", "outcome": "completed"},
                  "stopped_execution": {"workspace": {
                      "path": str(historical[0]), "device": identity.st_dev, "inode": identity.st_ino,
                  }},
              }))
        f.issue("late-tree-change", 30)
        late_tree = f.worktree("late-tree-change")
        note = late_tree[2] / "debug/unpublished-notes.md"
        inode = late_tree[2].stat().st_ino

        def write_draft_after_probe():
            note.write_text("draft received after the initial probe\n")
            assert late_tree[2].stat().st_ino == inode

        f.proxy.before_grant["workspaces/late-tree-change"] = write_draft_after_probe
        f.issue("late-tree-at-move", 30)
        late_move = f.worktree("late-tree-at-move")
        last_note = late_move[2] / "debug/last-minute-draft.md"

        def before_final_check():
            last_note.write_text("draft written immediately before the final grant\n")

        def schedule_final_change():
            f.proxy.before_grant["workspaces/late-tree-at-move"] = before_final_check

        f.proxy.before_grant["workspaces/late-tree-at-move"] = schedule_final_change
        f.issue("late-index", 30)
        late_index = f.worktree("late-index")
        index_marker = late_index[2] / "CACHEDIR.TAG"

        def schedule_final_index_change():
            f.proxy.before_grant["workspaces/late-index"] = lambda: f.git(
                late_index[1], "add", "-f", "target/CACHEDIR.TAG"
            )

        f.proxy.before_grant["workspaces/late-index"] = schedule_final_index_change
        f.issue("racing-reopen", 30)
        racing = f.worktree("racing-reopen")
        f.proxy.before_grant["workspaces/racing-reopen"] = lambda: f.cli(
            "issue", "reopen", "racing-reopen", "Input arrived before grant")
        f.issue("racing-input", 30)
        racing_input = f.worktree("racing-input")
        f.proxy.before_grant["workspaces/racing-input"] = lambda: f.cli(
            "issue", "message", "racing-input", "New message before grant")
        f.issue("lost-authorization", 30)
        replay = f.worktree("lost-authorization")
        f.proxy.drop_grant["workspaces/lost-authorization"] = None
        f.issue("lost-authorization-reopened", 30)
        reopened = f.worktree("lost-authorization-reopened")
        f.proxy.drop_grant["workspaces/lost-authorization-reopened"] = lambda: f.cli(
            "issue", "reopen", "lost-authorization-reopened", "Reopened after the grant reply was lost")
        f.issue("lost-finish", 30)
        finish = f.worktree("lost-finish")
        f.proxy.drop_finish.add("workspaces/lost-finish")
        f.seed_process("demo-runner")

        for issue, paths in (("ordinary", ordinary), ("isolated", isolated),
                             ("custom", custom), ("fallback", fallback), ("untracked-notes", draft),
                             ("opaque-build", opaque), ("historical-default", old_default),
                             ("other-cache", other),
                             ("lost-authorization", replay), ("lost-finish", finish)):
            scan = f.receipt(issue)
            assert any(row["state"] == "detached" for row in scan["directories"]), (issue, scan)
            assert paths[0].is_dir() and paths[1].is_dir() and not paths[2].exists(), (issue, scan)
        assert not f.proxy.failures, f.proxy.failures
        assert f.cli("workspace", "preview", f"#{short}")["cleanup_days"] == 30
        assert f.git(tree, "rev-parse", "HEAD") == unpushed
        assert f.git(tree, "rev-parse", "--abbrev-ref", "HEAD") == "fixture/ordinary"
        assert (tree / "README.md").read_text() == "tracked work in progress\n"
        assert (tree / "draft-report.md").read_text() == "private draft\n"
        assert not (tree / "Cargo.lock").exists()
        property_file = host_dir / "workspace-retention/properties/workspaces/ordinary.json"
        property = json.loads(property_file.read_text())
        assert property["directories"] == ["repos/example/target"]
        assert (stage / "AGENTS.md").is_file() and (independent / "personal.txt").is_file()
        assert (custom[1] / ".cargo/config.toml").is_file()
        assert all((host_dir / name / "sentinel").read_text() == name
                   for name in ("artifacts", "spool", "rollouts"))
        assert outside.read_text() == "outside workspace\n" and (symlink[2] / "outside").is_symlink()
        assert {row["reason"] for row in f.receipt("marker")["directories"]} == {"no_cargo_cache_markers"}
        for issue, paths, reason in (
            ("tracked", tracked, "tracked_in_index"),
            ("head-only", head, "tracked_in_head"),
            ("invalid-tag", invalid, "invalid_cargo_cache_tag"),
            ("nested", nested, "nested_repository"),
            ("symlink", symlink, "symlink_in_target"),
            ("symlink-root", symlink_root, "symlink_or_non_directory_target"),
        ):
            assert paths[2].is_dir(), issue
            assert reason in {row["reason"] for row in f.receipt(issue)["directories"]}, issue
        for issue, paths, reason in (
            ("recent", recent, "retention_period_not_elapsed"),
            ("late-activity", late_activity, "retention_period_not_elapsed"),
            ("shared", shared, "associated_issue_open"),
            ("shared-recent", shared_recent, "retention_period_not_elapsed"),
            ("waiter", waiter, "task_or_reclaim_occupies_workspace"),
            ("racing-reopen", racing, "associated_issue_open"),
            ("racing-input", racing_input, "task_or_reclaim_occupies_workspace"),
            ("lost-authorization-reopened", reopened, "associated_issue_open"),
        ):
            preview = f.preview(issue)
            assert paths[2].is_dir() and preview["skip_reason"] == reason, (issue, preview)
        assert [len(f.proxy.grants[p]) for p in ("workspaces/racing-reopen", "workspaces/racing-input")] == [1, 1]
        assert f.receipt("aliased")["reason"] == "workspace_has_structural_alias"
        assert f.preview("active-alias")["skip_reason"] == "associated_issue_open"
        assert alias.is_symlink() and aliased[2].is_dir()
        assert not f.proxy.grants.get("workspaces/aliased")
        for issue, paths, reason in (
            ("historical-canonical", historical, "workspace_has_recorded_server_alias"),
            ("late-tree-change", late_tree, "cargo_tree_changed_since_probe"),
            ("late-tree-at-move", late_move, "cargo_tree_changed_restored"),
            ("late-index", late_index, "cargo_tree_changed_restored"),
        ):
            data = f.receipt(issue)
            assert reason in {row["reason"] for row in data["directories"]} and paths[2].is_dir(), (issue, data)
        assert index_marker.is_file()
        assert f.git(late_index[1], "ls-files", "target/CACHEDIR.TAG") == "target/CACHEDIR.TAG"
        assert not build_stderr.exists()
        assert (other_cache / "CACHEDIR.TAG").is_file()
        assert changed[2].is_dir() and f.receipt("changed-mount")["reason"] == "workspace mount directory was replaced"
        assert note.read_text() == "draft received after the initial probe\n"
        assert late_tree[2].stat().st_ino == inode
        assert last_note.read_text() == "draft written immediately before the final grant\n"
        assert len(set(f.proxy.grants["workspaces/lost-authorization"])) == 1
        assert len(f.proxy.grants["workspaces/lost-authorization"]) >= 2
        lost = f.receipt("lost-authorization-reopened")
        assert {row["reason"] for row in lost["directories"]} == {"associated_issue_open"}
        f.build(finish[1])
        regenerated = finish[2].stat().st_ino
        wait_for(lambda: f.proxy.finishes["workspaces/lost-finish"], lambda ids: len(ids) >= 2, timeout=20)
        assert finish[2].stat().st_ino == regenerated
        assert len(set(f.proxy.finishes["workspaces/lost-finish"])) == 1
        assert (outside_dir / "sentinel").read_text() == "must survive"
        print("default, recent/activity, shared/isolated/review, Git/Cargo boundaries, input/reopen, lost grant/finish: passed")


def tend_build_case(root, binaries):
    with ExitStack() as stack:
        f = Fixture(stack, root, binaries)
        # Import only the committed Tend source into the fixture repository.
        source = root / "example"
        f.git(source, "fetch", "--quiet", str(Path(__file__).resolve().parents[2]), "HEAD")
        f.base = f.git(source, "rev-parse", "FETCH_HEAD")
        f.issue("tend-build", 31)
        stage, tree, target = f.worktree("tend-build", build=False)
        build = ["cargo", "build", "--workspace", "--locked", "--offline"]
        executables = [target / "debug" / name for name in ("tend", "tend-server", "tend-runner")]

        def build_tend():
            subprocess.run(build, cwd=tree, env=f.env, check=True)
            assert all(os.access(file, os.X_OK) for file in executables)
            assert any((target / "debug/build").glob("*/output"))

        build_tend()
        notes = target / "notes.md"
        notes.write_text("the only hand-written copy\n")
        path = "workspaces/tend-build"
        f.proxy.drop_finish.add(path)
        runner = f.seed_process("demo-runner")
        scan = f.receipt("tend-build")
        assert scan["directories"] == [{"path": "repos/example/target", "state": "detached", "reason": None}], scan
        wait_for(lambda: path in f.proxy.finishes, bool)
        runner.terminate()
        runner.wait(timeout=10)
        [operation] = f.proxy.finishes[path]
        journal = f.workspace / ".tend-host/demo-host/workspace-retention" / operation
        assert (journal / "cache-0/notes.md").read_text() == "the only hand-written copy\n"
        assert stage.is_dir() and tree.is_dir() and not target.exists()
        build_tend()
        regenerated = target.stat().st_ino
        assert regenerated != (journal / "cache-0").stat().st_ino
        f.seed_process("demo-runner")
        wait_for(lambda: not journal.exists(), bool, timeout=30)
        assert f.proxy.finishes[path] == [operation, operation]
        assert target.stat().st_ino == regenerated and not notes.exists()
        for executable in executables:
            subprocess.run([executable, "--help"], env=f.env, stdout=subprocess.DEVNULL, check=True)
        print(f"Tend {f.base}: {' '.join(build)} twice; detached and erased build/ and notes.md; "
              f"receipt {operation} replayed; rebuilt inode {regenerated} and all three binaries survived")


def bind_mount_case(root, binaries):
    # Explicit scenario for a private mount namespace with bind-mount support.
    with ExitStack() as stack:
        f = Fixture(stack, root, binaries)
        f.issue("mounted", 31)
        _, _, target = f.worktree("mounted")
        external = root / "mounted-source"
        external.mkdir()
        (external / "notes.md").write_text("mounted notes\n")
        mountpoint = target / "mounted"
        mountpoint.mkdir()
        subprocess.run(["mount", "--bind", external, mountpoint], check=True)
        stack.callback(subprocess.run, ["umount", mountpoint], check=True)
        f.seed_process("demo-runner")
        scan = f.receipt("mounted")
        assert {row["reason"] for row in scan["directories"]} == {"target_mount_boundary"}, scan
        assert (mountpoint / "notes.md").read_text() == "mounted notes\n"
        assert not f.proxy.grants.get("workspaces/mounted")
        print("same-device bind mount inside target: skipped before grant")


def stats_case(root, binaries):
    with ExitStack() as stack:
        f = Fixture(stack, root, binaries, days=200)
        f.issue("ninety", 91)
        ninety = f.worktree("ninety")
        f.issue("statistics", 181)
        old = f.worktree("statistics")
        f.issue("under-180", 179)
        new = f.worktree("under-180")
        f.issue("custom-due", 200)
        removed = f.worktree("custom-due")
        f.seed_process("demo-runner")
        stat = wait_for(lambda: f.cli("workspace", "stats"),
                        lambda body: body["candidates"] == 2 and body["measured"] == 2, timeout=30)
        assert stat["allocated_bytes"] > 0 and stat["unknown_size"] == 0
        for issue, paths in (("ninety", ninety), ("statistics", old), ("under-180", new)):
            assert f.cli("workspace", "preview", issue)["cleanup_days"] == 200
            assert paths[2].is_dir(), issue
        assert not removed[2].exists() and removed[1].is_dir()
        print("configured threshold and 180-day size-only observation: passed")


def handoff_case(root, binaries, previous_runner=None):
    with ExitStack() as stack:
        f = Fixture(stack, root, binaries)
        f.issue("handoff-cache", 30)
        paths = f.worktree("handoff-cache")
        # A phase-one journal records the empty top-level tmp directory.
        (paths[2] / "tmp").mkdir(exist_ok=True)
        path = "workspaces/handoff-cache"
        successor = f.seed_process("successor", standby=True)
        wait_for(lambda: f.sql("SELECT runner FROM retention_runner_roots WHERE runner='successor'"), bool)
        # The authorization response is lost after durable grant. The new
        # generation can only use the original local journal and operation ID.
        f.proxy.drop_grant[path] = None
        predecessor = f.seed_process("demo-runner", binary=previous_runner)
        wait_for(lambda: f.proxy.granted.get(path), bool, timeout=20)
        denied = subprocess.run([f.cli_bin, "workspace", "reclaim", "handoff-cache", "manual-race"],
                                env=f.env, capture_output=True, text=True, timeout=5)
        assert denied.returncode and "409" in denied.stderr, denied
        assert paths[2].is_dir()
        f.cli("runner", "replace", "demo-runner", "successor")
        wait_for(lambda: f.sql("SELECT drained_at FROM runner_replacements WHERE predecessor='demo-runner'"),
                 lambda rows: rows and rows[0][0], timeout=20)
        predecessor.wait(timeout=10)
        scan = f.receipt("handoff-cache")
        assert any(row["state"] == "detached" for row in scan["directories"]), scan
        assert not paths[2].exists() and successor.poll() is None
        [fact] = f.sql("SELECT id,origin_runner,reader FROM retention_operations")
        assert fact == (f.proxy.granted[path]["operation_id"], "demo-runner", "successor"), fact
        print("same-host replacement while an original grant response was lost: passed")


def interrupted_case(root, binaries, missing=False):
    with ExitStack() as stack:
        f = Fixture(stack, root, binaries)
        f.issue("interrupted", 30)
        paths = f.worktree("interrupted")
        path = "workspaces/interrupted"
        interrupted = threading.Event()
        saved = {}

        def journal_temporarily_unreadable():
            operation = f.proxy.granted[path]["operation_id"]
            journal = f.workspace / ".tend-host/demo-host/workspace-retention" / operation / "journal.json"
            saved.update(path=journal, original=journal.read_bytes(), operation=operation)
            if missing:
                journal.unlink()
            else:
                journal.write_text("{")
            interrupted.set()

        f.proxy.drop_grant[path] = journal_temporarily_unreadable
        runner = f.seed_process("demo-runner")
        assert interrupted.wait(15), f.proxy.failures
        runner.terminate()
        runner.wait(timeout=10)
        assert paths[2].is_dir() and f.preview("interrupted")["cleanup_in_progress"]

        # Restart from the same on-disk state before a second workspace is
        # inspected. Missing or unreadable journals must not monopolize Poll.
        f.issue("independent", 30)
        independent = f.worktree("independent")
        f.seed_process("demo-runner")
        scan = f.receipt("independent")
        assert any(row["state"] == "detached" for row in scan["directories"]), scan
        assert not independent[2].exists()
        assert paths[2].is_dir() and f.preview("interrupted")["cleanup_in_progress"]
        assert f.sql("SELECT receipt FROM retention_operations WHERE id=?", saved["operation"]) == [(None,)]

        restored = saved["path"].with_suffix(".restore")
        restored.write_bytes(saved["original"])
        restored.replace(saved["path"])
        scan = f.receipt("interrupted")
        assert any(row["state"] == "detached" for row in scan["directories"]), scan
        assert not paths[2].exists() and len(set(f.proxy.grants[path])) == 1
        mode = "missing" if missing else "unreadable"
        print(f"{mode} journal does not block daily scan or lose its original operation: passed")


def stats_load_case(root, binaries):
    with ExitStack() as stack:
        f = Fixture(stack, root, binaries, days=200)
        rows = 10_000
        with sqlite3.connect(root / "server.sqlite") as db:
            db.executescript(f"""
                BEGIN;
                CREATE TEMP TABLE seed (id TEXT PRIMARY KEY);
                INSERT INTO seed WITH RECURSIVE n(id) AS (
                  VALUES(1) UNION ALL SELECT id+1 FROM n WHERE id<{rows}
                ) SELECT 'stats-'||id FROM n;
                INSERT INTO chat_messages(id,chat_id,text) SELECT 'source-'||id,'main','sample' FROM seed;
                INSERT INTO issues(id,source_seq,title,objective,state)
                  SELECT s.id,m.seq,'sample','sample','closed' FROM seed s
                  JOIN chat_messages m ON m.id='source-'||s.id;
                INSERT INTO tasks(id,issue_id,category,status,repo_ids,required_capabilities,workspace_key)
                  SELECT 'task-'||id,id,'implementation','completed','[]','[]',id FROM seed;
                INSERT INTO runner_assignments(id,task_id,runner_id,contract,state,expires_at)
                  SELECT 'assignment-'||id,'task-'||id,'demo-runner',json_object('workspace_key',id),'accepted',0 FROM seed;
                UPDATE retention_issue_clock SET terminal_at=unixepoch()-{181*DAY},activity_at=unixepoch()-{181*DAY};
                COMMIT;
            """)

        sent = threading.Event()
        done = threading.Event()
        stats = {}

        def request_stats():
            conn = http.client.HTTPConnection(f.address, timeout=20)
            try:
                conn.request("GET", "/api/v1/workspace-retention/stats",
                             headers={"Authorization": "Bearer " + f.env["TEND_TOKEN"]})
                sent.set()
                response = conn.getresponse()
                stats.update(code=response.status, body=json.loads(response.read()))
            finally:
                conn.close()
                done.set()

        thread = threading.Thread(target=request_stats, daemon=True)
        thread.start()
        assert sent.wait(5)
        start = time.monotonic()
        issue = f.cli("workspace", "preview", "stats-1")
        assert issue["issue_id"] == "stats-1"
        assert not done.is_set(), "workspace statistics delayed the ordinary preview read"
        print(f"ordinary preview returned during a {rows}-workspace statistics read ({time.monotonic()-start:.3f}s)")
        thread.join(timeout=20)
        assert stats["code"] == 200, stats
        assert stats["body"]["candidates"] == rows and stats["body"]["unknown_size"] == rows, stats


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binaries", nargs=3, type=lambda value: Path(value).resolve())
    routine = {
        "default": default_case,
        "stats": stats_case,
        "handoff": handoff_case,
        "interrupted": interrupted_case,
        "missing": lambda root, binaries: interrupted_case(root, binaries, missing=True),
        "stats-load": stats_load_case,
    }
    scenarios = {**routine, "tend-build": tend_build_case, "bind-mount": bind_mount_case}
    parser.add_argument("--scenario", choices=scenarios)
    parser.add_argument("--previous-runner", type=lambda value: Path(value).resolve(),
                        help="predecessor executable for a cross-version handoff scenario")
    args = parser.parse_args()
    if args.previous_runner:
        if args.scenario != "handoff":
            parser.error("--previous-runner requires --scenario handoff")
        scenarios["handoff"] = lambda root, binaries: handoff_case(root, binaries, args.previous_runner)
    for name in ([args.scenario] if args.scenario else routine):
        with tempfile.TemporaryDirectory(prefix=f"workspace-retention-{name}-") as directory:
            scenarios[name](Path(directory), args.binaries)


if __name__ == "__main__":
    main()
