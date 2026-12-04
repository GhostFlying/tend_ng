"""Deterministic Router and Work Agent for a synthetic Feishu investigation."""

import json
from work_turn_input import assignment as work_assignment, context as work_context
from pathlib import Path
import subprocess
import sys
import time
import uuid

REPORT = "源码 src/retry.py 证实，重试预算为 0 时任务会被丢弃。"
ENOUGH = "群线索已包含完整证据，无需读取源码。"
QUESTION = "是否按同一份源码再核对后回报？"
ANSWER = "请再核对原源码，沿原调查报告。"


def read():
    raw = sys.stdin.readline()
    if not raw:
        sys.exit(0)
    return json.loads(raw)


def send(**fields):
    print(json.dumps(fields), flush=True)


def respond(request, result):
    send(id=request["id"], result=result)


def tool(name, arguments, *, success=True, replay=None):
    rpc = uuid.uuid4().hex
    send(id=rpc, method="item/tool/call", params={
        "threadId": thread, "turnId": turn, "callId": replay or rpc,
        "tool": name, "arguments": arguments,
    })
    response = read()
    assert response["id"] == rpc and response["result"]["success"] is success, response
    return json.loads(response["result"]["contentItems"][0]["text"])


def wait_in_git():
    send(id="blocked-mount", method="item/tool/call", params={
        "threadId": thread, "turnId": turn, "callId": "blocked-mount",
        "tool": "tend_mount_repo", "arguments": {"repo_id": "blocked"},
    })
    steer = read()
    assert steer["method"] == "turn/steer" and steer["params"]["threadId"] == thread, steer
    assert steer["params"]["expectedTurnId"] == turn
    assert steer["params"]["input"][0]["text"] == "Continue in the same turn."
    respond(steer, {"turnId": turn})
    interrupt = read()
    assert interrupt["method"] == "turn/interrupt" and interrupt["params"] == {
        "threadId": thread, "turnId": turn,
    }, interrupt
    (root / "mount-interrupted").touch()
    respond(interrupt, {})
    # The Runner stops this process after the Git command is cancelled.
    assert not sys.stdin.readline()
    sys.exit(0)


def start_turn(request):
    settings = request["params"]
    assert settings["threadId"] == thread
    respond(request, {"turn": {"id": turn, "status": "inProgress", "items": []}})
    return settings["input"]


def finish(text):
    item = {"type": "agentMessage", "id": turn + "-final", "phase": "final_answer", "text": text}
    send(method="item/completed", params={"threadId": thread, "turnId": turn, "item": item})
    send(method="turn/completed", params={"threadId": thread,
                                         "turn": {"id": turn, "status": "completed", "items": []}})


def router(text):
    if text.startswith("Tend Issue report for the user's original topic."):
        return json.loads(text.split("\n", 1)[1])["summary"]
    if text.startswith("Tend Attention for the user's original topic."):
        fact = json.loads(text.split("\n", 1)[1])
        assert fact["request"]["question"] == QUESTION
        tool("tend_publish_attention", {"attention_id": fact["attention_id"], "text": QUESTION})
        return "TEND_NO_UPDATE"
    assert "飞书群线索" in text, text
    scenario = next((name for name in ("coordinator", "coordinator-guide", "foreign-worktree",
                                       "failed-checkout", "blocked-git", "crash-git")
                     if f"[{name}]" in text), "materials-only" if "材料已足够" in text else "source-needed")
    tool("tend_dispatch_issue", {
        "title": scenario,
        "objective": text,
        "category": "issue-router" if scenario.startswith("coordinator") else "investigation",
        "repo_ids": [],
    })
    return "已安排原 Issue 调查。"


def git(repo, *args):
    return subprocess.check_output(["git", "-C", repo, *args], text=True).strip()


def investigate(items, request):
    cwd = Path.cwd()
    assignment = work_assignment(items)
    task, issue = assignment["task_id"], assignment["issue_id"]
    scenario = assignment["work"]["title"]
    assert "Unused" not in json.dumps(items) and "Other Runner note" not in json.dumps(items)
    if resumed and scenario == "source-needed":
        assert assignment["owner_repo_guidance"] == {"example": "Fixture mount note"}
        assert assignment["repo_guidance_version"] == (root / "guidance-version").read_text()
    else:
        assert "owner_repo_guidance" not in assignment and "Fixture mount note" not in json.dumps(items)
    records = root / f"{issue}.jsonl"
    assert assignment["work"]["repo_ids"] == [] and "parent_issue_id" not in assignment, assignment
    if scenario.startswith("coordinator"):
        assert assignment["placement"]["agent"]["category"] == "issue-router"
        assert cwd == root / "workspaces" / "tasks" / task
    else:
        assert assignment["placement"]["agent"]["category"] == "investigation"
        assert cwd == root / "workspaces" / "workspaces" / issue
    old = json.loads(records.read_text().splitlines()[0]) if records.exists() else None
    evidence = {"task": task, "thread": thread, "turn": turn,
                "run": request["params"]["clientUserMessageId"], "resumed": resumed}
    mount = "tend_mount_repo"
    if scenario == "blocked-git":
        wait_in_git()
    if scenario == "crash-git":
        tool(mount, {"repo_id": "crash"})
        raise AssertionError("checkout unexpectedly returned before the Runner was killed")
    if scenario in {"coordinator", "coordinator-guide", "foreign-worktree", "failed-checkout"}:
        if scenario.startswith("coordinator"):
            assert not (cwd / "repos").exists()
            guide = cwd / "AGENTS.md"
            if scenario == "coordinator-guide":
                guide.write_text("# Existing coordinator instructions\n\nKeep these notes.\n")
            mounted = tool(mount, {"repo_id": "example"})
            assert set(mounted) == {"path", "base", "repo_id"}
            assert Path(mounted["path"]) == cwd / "repos/example"
            assert "return 'dropped'" in (cwd / "repos/example/src/retry.py").read_text()
            if scenario == "coordinator-guide":
                assert guide.read_text().startswith("# Existing coordinator instructions\n\nKeep these notes.\n")
        elif scenario == "foreign-worktree":
            foreign = cwd / "repos/example"
            git(root / "repo-cache", "worktree", "add", "-b", "fixture-manual", foreign, "origin/main")
            (foreign / "ignored-notes.txt").write_text("not Tend's worktree\n")
            rejected = tool(mount, {"repo_id": "example"}, success=False)
            assert rejected["code"] == "unavailable" and "unregistered worktree" in rejected["error"], rejected
            assert json.loads((cwd / "mounts.json").read_text()) == []
        else:
            failed = tool(mount, {"repo_id": "hook"}, success=False)
            assert set(failed) == {"code", "error"}
            assert failed["code"] == "unavailable" and "git worktree failed" in failed["error"], failed
            [pending] = json.loads((cwd / "mounts.json").read_text())
            assert pending["repo_id"] == "hook" and pending["preparing"]
            assert (cwd / "repos/hook/.git").is_file()
            assert "repos/hook" not in (cwd / "AGENTS.md").read_text()
            retry = tool(mount, {"repo_id": "hook"}, success=False)
            assert "previous worktree checkout did not complete" in retry["error"], retry
        result = f"Checked {scenario}."
        tool("tend_close_issue", {"summary": result})
    elif scenario == "materials-only":
        assert not resumed and not list((cwd / "repos").iterdir())
        tool("tend_close_issue", {"summary": ENOUGH})
        result = ENOUGH
    elif old:
        assert resumed and old["task"] == task and old["thread"] == thread, (old, evidence)
        [decision] = work_context(items)["child_inputs"]
        assert decision["kind"] == "attention_answered" and decision["answer"] == ANSWER
        repo = Path(old["mount"]["path"])
        assert (repo / "scratch.txt").read_text() == "local notes\n"
        assert (repo / "src/retry.py").read_text().endswith("# local notes\n")
        assert tool(mount, {"repo_id": "example"}) == old["mount"]
        tool("tend_report_result", {"summary": REPORT})
        tool("tend_close_issue", {"summary": REPORT})
        result = REPORT
    else:
        assert not resumed and not list((cwd / "repos").iterdir())
        manifest = cwd / "mounts.json"
        outer_guide = cwd / "AGENTS.md"
        assert json.loads(manifest.read_text()) == []
        assert tool(mount, {}) == {"registered_repo_ids": ["example", "missing", "offline", "hook", "blocked", "crash"]}
        for arguments, code, message in (
            ({"repo_id": "unknown"}, "not_registered", "not registered"),
            ({"repo_id": "missing"}, "unavailable", "missing"),
            ({"repo_id": "offline"}, "unavailable", "git fetch failed"),
            ({"repo_id": "example", "path": "/tmp"}, "invalid_request", "repo_id"),
        ):
            failure = tool(mount, arguments, success=False)
            assert set(failure) == {"code", "error"}
            assert failure["code"] == code and message in failure["error"], failure
        assert not list((cwd / "repos").iterdir()) and json.loads(manifest.read_text()) == []
        prior_guide = outer_guide.read_text() + "Keep this workspace note.\n"
        outer_guide.write_text(prior_guide)
        arguments = {"repo_id": "example"}
        mounted = tool(mount, arguments, replay="first-mount")
        evidence["mount"] = mounted
        repo = Path(mounted["path"])
        base = (root / "expected-base").read_text().strip()
        assert mounted == {"repo_id": "example", "path": str(cwd / "repos/example"), "base": base,
                           "owner_repo_guidance": "Fixture mount note", "repo_guidance_version": (root / "guidance-version").read_text(),
                           "task_id": task, "guidance_scope": mounted["guidance_scope"]}
        assert "authorization" in mounted["guidance_scope"]
        assert git(repo, "rev-parse", "HEAD") == base
        assert (repo / "AGENTS.md").read_text() == "Read src/retry.py to verify the retry rule.\n"
        source = repo / "src/retry.py"
        source_text = source.read_text()
        assert "if retry_budget == 0:\n        return 'dropped'" in source_text
        assert outer_guide.read_text().startswith(prior_guide) and base in outer_guide.read_text()
        [owner] = json.loads(manifest.read_text())
        assert owner == {"repo_id": "example", "path": "repos/example", "base": base,
                         "directory": {"device": repo.stat().st_dev, "inode": repo.stat().st_ino}}
        source.write_text(source_text + "# local notes\n")
        git(repo, "add", "src/retry.py")
        (repo / "scratch.txt").write_text("local notes\n")
        # An already-mounted repo must not need origin again, even after resuming.
        (root / "origin.git").rename(root / "origin-unavailable.git")
        assert tool(mount, arguments, replay="first-mount") == mounted
        assert tool(mount, arguments) == mounted
        assert source.read_text() == source_text + "# local notes\n"
        assert (repo / "scratch.txt").read_text() == "local notes\n"
        assert git(repo, "status", "--porcelain") == "M  src/retry.py\n?? scratch.txt"
        evidence["source"] = str(source.relative_to(repo))
        result = REPORT
    with records.open("a") as log:
        log.write(json.dumps(evidence) + "\n")
    if evidence.get("source"):
        deadline = time.monotonic() + 20
        while not (root / "finish-first-turn").exists():
            assert time.monotonic() < deadline, "original turn was not released"
            time.sleep(0.02)
        tool("tend_request_attention", {"question": QUESTION})
    return result


is_router = Path(sys.argv[1]).name == "app.sqlite"
root = Path(sys.argv[1]).parent if is_router else Path(sys.argv[1])
resumed = False
for request in iter(read, None):
    method = request["method"]
    params = request.get("params", {})
    if method == "initialize":
        respond(request, {})
    elif method == "initialized":
        pass
    elif method == "config/read":
        respond(request, {"config": {"model": "fixture-model", "model_provider": "fixture", "model_reasoning_effort": "low"}})
    elif method == "thread/start":
        thread = uuid.uuid4().hex
        tools = {spec["name"] for spec in params["dynamicTools"]}
        assert ("tend_mount_repo" in tools) != is_router
        if not is_router:
            instructions = params["developerInstructions"]
            if params["model"] == "fixture-coordinator":
                assert "the materials for your current investigation already suffice" in instructions
                assert "Do not create a child just to read source" in instructions
            else:
                assert "skip mounting if the supplied evidence is sufficient" in instructions
                assert "without creating a child just to read source" in instructions
            assert Path(params["cwd"]) == Path.cwd()
        respond(request, {"thread": {"id": thread}})
    elif method == "thread/resume":
        thread = params["threadId"]
        resumed = True
        if not is_router:
            records = root / f"{Path.cwd().name}.jsonl"
            previous = json.loads(records.read_text().splitlines()[-1])
            assert previous["thread"] == thread
        respond(request, {"thread": {"id": thread, "status": {"type": "idle"}}})
    elif method == "thread/turns/list":
        assert not is_router and params["itemsView"] == "full"
        records = root / f"{Path.cwd().name}.jsonl"
        if not records.exists():
            respond(request, {"data": [], "nextCursor": None})
            continue
        previous = json.loads(records.read_text().splitlines()[-1])
        assert previous["thread"] == params["threadId"]
        respond(request, {"data": [{
            "id": previous["turn"], "status": "completed",
            "items": [{"type": "userMessage", "clientId": previous["run"]}],
        }], "nextCursor": None})
    elif method == "turn/start":
        turn = uuid.uuid4().hex
        items = start_turn(request)
        finish(router(items[-1]["text"]) if is_router else investigate(items, request))
    else:
        raise AssertionError(request)
