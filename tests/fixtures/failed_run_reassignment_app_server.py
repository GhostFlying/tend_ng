"""Script failed terminal turns and capture recovery RPCs without a model provider."""

import json
from pathlib import Path
import sys
import uuid

import issue_title_app_server as app
from work_turn_input import assignment, context


FAILURE = "Synthetic provider failure after model start"
ROUTER_RETRY = "router retry"
ROUTER_SWITCH = "router switch"
OWNER_MESSAGE_FAILURE = "owner message after failure"
FAIL_AGAIN = "Try again with the same simulated provider failure"
PARENT = "reassignment parent"
CHILD = "reassignment child"
POISONED = "poisoned cross-task frontier"
POST_RETIREMENT = "post-retirement delegation"
OLD_CHILD = "child before retirement"
NEW_CHILD = "child after reassignment"
UNPINNED_CHILD = "unnamed child after reassignment"
MODELS = ["fixture-worker", "fixture-alternate", "fixture-remote", "fixture-coordinator"]
FALLBACK_CASES = ("fallback auto", "fallback ordinary", "fallback stage", "fallback published", "fallback quiet")
ROUTER_FAILURE = "429 synthetic Router model failure"
MAIN_ANSWER = "Retry the run whose Router failed"
TOOL_QUESTION = "Question already published by the first Router attempt?"
STAGE_REPORT = "Original stage report for the Router fallback fixture."


def read(name):
    return json.loads((app.root / name).read_text())


def router(text, tools):
    assert "tend_assign_issue" in tools
    if text in FALLBACK_CASES:
        app.save(f"{text}.json", app.call("tend_dispatch_issue", {
            "title": text, "objective": text, "category": "implementation", "agent": {"id": "worker"},
            "create_feishu_group": True,
        }))
    elif text in (ROUTER_RETRY, ROUTER_SWITCH):
        app.save(f"{text}.json", app.call("tend_dispatch_issue", {
            "title": text, "objective": text, "category": "implementation", "agent": {"id": "worker"},
        }))
    elif text.startswith("Tend Attention for"):
        fact = json.loads(text.split("\n", 1)[1])
        original = fact["original_request"]
        if original == "fallback published":
            if not (app.root / "fallback-first-publication.json").exists():
                app.save("fallback-first-publication.json", app.call("tend_publish_attention", {
                    "attention_id": fact["attention_id"], "text": TOOL_QUESTION,
                }))
                # Lose the first App Server before turn/completed, but after
                # the question tool has committed. The recovery turn fails.
                sys.exit(0)
            return True
        if original in FALLBACK_CASES:
            return original != "fallback quiet"
        assert FAILURE in fact["request"]["context"], fact
        app.call("tend_publish_attention", {"attention_id": fact["attention_id"],
                                             "text": fact["request"]["question"]})
    elif text.startswith("Tend Issue report for"):
        assert json.loads(text.split("\n", 1)[1])["summary"] == STAGE_REPORT
        return True  # Exercise the existing stage report fallback before the question.
    elif text == MAIN_ANSWER:
        att = read("router-answer-target.json")
        app.call("tend_answer_attention", {"attention_id": att, "answer": text})
    elif text == "Retry the failed Router Issue":
        att = read("router-answer-target.json")
        app.save("router-answered.json", app.call("tend_answer_attention", {
            "attention_id": att, "answer": "Retry cleanly",
        }))
    elif text == "Switch the failed Router Issue":
        dispatch = read(f"{ROUTER_SWITCH}.json")
        app.save("router-switched.json", app.call("tend_assign_issue", {
            "issue_id": dispatch["issue_id"], "agent_id": "alternate", "model": "fixture-alternate",
            "reasoning_effort": "medium", "prompt": "router switch instructions",
        }))
    else:
        raise AssertionError(text)


def worker(params, tools, launch, model):
    work = assignment(params["input"], app.thread)
    inputs = context(params["input"]).get("child_inputs", [])
    title = work["work"]["title"]
    placement = work["placement"]
    agent = placement["agent"]["id"]
    cwd = Path.cwd()
    marker = cwd / f"preserved-{work['issue_id']}"
    existed = marker.exists()
    if not existed:
        marker.write_text(str(cwd))
    assert marker.read_text() == str(cwd)
    app.save(f"run-{params['clientUserMessageId']}.json", {
        "launch": launch, "task": work["task_id"], "thread": app.thread, "cwd": str(cwd),
        "placement": placement, "params": {"model": model, "effort": params.get("effort")},
        "marker_existed": existed, "inputs": inputs,
    })
    messages = [i.get("message", {}).get("text") for i in inputs]

    if title in FALLBACK_CASES:
        if inputs:
            return False
        if title == "fallback auto":
            return True
        if title == "fallback ordinary":
            # This case publishes live. The stage case holds the create receipt instead.
            app.wait("fallback-live-group-ready")
        request = {"question": f"Continue {title}?"}
        if title == "fallback stage":
            report = app.call("tend_report_result", {"summary": STAGE_REPORT})
            request["after_report_id"] = report["operation_id"]
        app.call("tend_request_attention", request)
        return False

    if title == PARENT:
        assert "tend_assign_child_issue" in tools
        if not inputs:
            child = app.call("tend_delegate_work", {"title": CHILD, "objective": CHILD,
                                                     "category": "implementation", "agent_id": "worker",
                                                     "isolated_workspace": True})["action"]
            app.save("child.json", child)
        elif any(i["kind"] == "task_stopped" and i["outcome"] == "failed" for i in inputs):
            failure = next(i for i in inputs if i["kind"] == "task_stopped")
            assert all(s in failure["summary"] for s in ("worker", "implementation", "fixture-worker", FAILURE))
            app.save("child-switch.json", app.call("tend_assign_child_issue", {
                "child_issue_id": failure["child_issue_id"], "agent_id": "alternate",
                "model": "fixture-alternate", "prompt": "parent switch instructions",
            }))
        return False
    if title == POISONED:
        if "poison the resumed thread" in messages:
            assert launch == "thread/resume"
            app.call("tend_request_attention", {"question": "Wait on the failed frontier?"})
            return True
        return False
    if title == POST_RETIREMENT:
        if agent == "worker":
            app.save("old-runner-child.json", app.call("tend_delegate_work", {
                "title": OLD_CHILD, "objective": OLD_CHILD, "category": "implementation",
                "agent_id": "worker", "isolated_workspace": True,
            })["action"])
            app.call("tend_close_issue", {"summary": "Close before replacing the original Runner."})
        elif "delegate on the reassigned Runner" in messages:
            for title, pin in ((NEW_CHILD, {"agent_id": "alternate"}), (UNPINNED_CHILD, {})):
                app.save(f"{title}.json", app.call("tend_delegate_work", {
                    "title": title, "objective": title, "category": "implementation",
                    "isolated_workspace": True, **pin,
                })["action"])
        return False
    if title in (OLD_CHILD, NEW_CHILD, UNPINNED_CHILD):
        return False
    if title in ("idle waiting", "failed while waiting") and agent == "worker" and not inputs:
        app.save(f"{title}-attention.json", app.call("tend_request_attention", {"question": "Old idle question?"}))
        return title == "failed while waiting"
    if title == "completed then failed" and not inputs:
        # Start a second Run on the same Task/thread. It must fail at the
        # frontier without allowing the earlier completed Run to resume.
        app.save("first-frontier-run.json", params["clientUserMessageId"])
        app.wait("finish-first-frontier")
        return False
    if title == "completed then failed" and any(i.get("message", {}).get("text") == "fail frontier" for i in inputs):
        assert launch == "thread/resume"
        return True
    if title == OWNER_MESSAGE_FAILURE and FAIL_AGAIN in messages:
        return True
    return agent == "worker" and not inputs


def main():
    arg = Path(sys.argv[1])
    is_router = arg.name == "app.sqlite"
    app.root = arg.parent if is_router else arg
    tools, launch, model = {}, None, None
    for line in sys.stdin:
        req = json.loads(line)
        params = req.get("params", {})
        match req["method"]:
            case "initialize":
                app.reply(req, {})
            case "initialized":
                continue
            case "config/read":
                app.reply(req, {"config": {"model": "fixture-worker", "model_reasoning_effort": "low"}})
            case "account/read":
                app.reply(req, {"account": None, "requiresOpenaiAuth": False})
            case "model/list":
                app.reply(req, {"data": [{"id": m, "model": m, "displayName": m, "defaultReasoningEffort": "low",
                                           "supportedReasoningEfforts": [{"reasoningEffort": "low", "description": "Low"},
                                                                        {"reasoningEffort": "medium", "description": "Medium"}]}
                                          for m in MODELS], "nextCursor": None})
            case "thread/start" | "thread/resume" as method:
                launch = method
                model = params.get("model") or "fixture-worker"
                app.thread = params.get("threadId") or str(uuid.uuid4())
                file = app.root / f"tools-{app.thread}.json"
                if method == "thread/start":
                    tools = {t["name"]: t for t in params["dynamicTools"]}
                    app.save(file.name, tools)
                else:
                    tools = json.loads(file.read_text())
                app.reply(req, {"thread": {"id": app.thread, "status": {"type": "idle"}},
                                "model": model, "reasoningEffort": "low"})
            case "thread/turns/list":
                file = app.root / f"history-{params['threadId']}.json"
                app.reply(req, {"data": [json.loads(file.read_text())] if file.exists() else [], "nextCursor": None})
            case "turn/start":
                app.turn = str(uuid.uuid4())
                app.reply(req, {"turn": {"id": app.turn, "status": "inProgress", "items": []}})
                failed = False
                if is_router:
                    app.send(method="item/started", params={"threadId": app.thread, "turnId": app.turn,
                        "item": {"type": "userMessage", "clientId": params["clientUserMessageId"], "content": []}})
                    failed = router(params["input"][-1]["text"], tools)
                else:
                    failed = worker(params, tools, launch, model)
                terminal = {"id": app.turn, "status": "failed" if failed else "completed", "itemsView": "full",
                            "items": [{"type": "userMessage", "clientId": params["clientUserMessageId"]}]}
                if failed:
                    terminal["error"] = {"message": ROUTER_FAILURE if is_router else FAILURE}
                app.save(f"history-{app.thread}.json", terminal)
                app.send(method="turn/completed", params={"threadId": app.thread, "turn": terminal})
            case _:
                raise AssertionError(req)


if __name__ == "__main__":
    main()
