"""One isolated Runner turn with direct, causal descendant and unrelated responses."""
import json
import os
from pathlib import Path
import sys
import uuid

home = Path(os.environ["CODEX_HOME"])
root = str(uuid.uuid4())
child = str(uuid.uuid4())
unrelated = str(uuid.uuid4())
folder = home / "sessions/2026/01/02"
folder.mkdir(parents=True, exist_ok=True)
trailing = []


def record(thread, kind, **payload):
    path = folder / f"rollout-2026-01-02T03-04-05-{thread}.jsonl"
    with path.open("a") as output:
        print(json.dumps({"type": kind, "payload": payload}), file=output)
    return str(path)


def send(method, **params):
    print(json.dumps({"method": method, "params": params}), flush=True)


def result(request, body):
    print(json.dumps({"id": request["id"], "result": body}), flush=True)


for line in sys.stdin:
    request = json.loads(line)
    match request["method"]:
        case "initialize":
            assert "rawResponseItem/completed" in request["params"]["capabilities"]["optOutNotificationMethods"]
            result(request, {})
        case "initialized":
            pass
        case "model/list":
            result(request, {"data": [], "nextCursor": None})
        case "config/read":
            result(request, {"config": {"model": "fixture-model", "model_provider": "fixture", "model_reasoning_effort": "low"}})
        case "thread/start":
            assert request["params"]["experimentalRawEvents"]
            path = record(root, "session_meta", id=root, session_id=root, source="vscode")
            record(child, "session_meta", id=child, session_id=root,
                   source={"subagent": {"thread_spawn": {"parent_thread_id": root}}})
            result(request, {"thread": {"id": root, "path": path}})
        case "turn/start":
            root_turn = str(uuid.uuid4())
            result(request, {"turn": {"id": root_turn, "status": "inProgress", "items": []}})
            record(root, "turn_context", turn_id=root_turn, model="gpt-6.2-sol")
            for thread, turn, causal, count in [
                (root, root_turn, root_turn, 8000),
                (child, str(uuid.uuid4()), root_turn, 1350),
                (child, str(uuid.uuid4()), root_turn, 650),
                (unrelated, str(uuid.uuid4()), str(uuid.uuid4()), 999999),
            ]:
                send("turn/started", threadId=thread, turn={"id": turn, "rootTurnId": causal})
                last = {"totalTokens": count, "inputTokens": count - 20, "cachedInputTokens": 100,
                        "cacheWriteInputTokens": 25, "outputTokens": 20, "reasoningOutputTokens": 7}
                for _ in range(2):
                    send("rawResponse/completed", threadId=thread, turnId=turn, responseId="shared-id",
                         usageMetadata={"metadata": {
                             "total_tokens": count, "input_tokens": count - 20, "output_tokens": 20,
                             "input_tokens_details": {"cached_tokens": 100, "cache_write_tokens": 25},
                             "output_tokens_details": {"reasoning_tokens": 7},
                         }}, usage=last)
                data = {"thread_id": thread, "turn_id": turn, "root_turn_id": causal,
                        "session_id": root, "response_id": "shared-id",
                        "usage": {"total_tokens": count, "input_tokens": count - 20, "cached_input_tokens": 100,
                                  "cache_write_input_tokens": 25, "output_tokens": 20, "reasoning_output_tokens": 7},
                        "thread_token_usage": {"total_tokens": 800_000}}
                if thread == child:
                    trailing.extend([
                        ("turn_context", {"turn_id": turn, "model": "gpt-6.2-astra"}),
                        ("token_usage_record", data), ("token_usage_record", data),
                        ("token_usage_record", {**data, "thread_id": root, "turn_id": root_turn}),
                    ])
                    if count == 650:
                        for actual in ("gpt-6.2-sol", "gpt-6.2-astra"):
                            trailing.append(("token_usage_record", {
                                **data, "response_id": "conflicted-only", "response_model": actual,
                                "usage": {"total_tokens": 42, "input_tokens": 32, "cached_input_tokens": 4,
                                          "cache_write_input_tokens": 2, "output_tokens": 10, "reasoning_output_tokens": 5},
                            }))
                else:
                    record(thread, "token_usage_record", **data)
                send("thread/tokenUsage/updated", threadId=thread, turnId=turn,
                     tokenUsage={"last": last, "total": {"totalTokens": 24_000}})
            # Completed upstream response with no usage/model metadata.
            send("rawResponse/completed", threadId=root, turnId=root_turn, responseId="unknown-usage")
            send("thread/tokenUsage/updated", threadId=root, turnId=root_turn,
                 tokenUsage={"last": {"totalTokens": 800000}, "total": {"totalTokens": 800000}})
            send("turn/completed", threadId=root, turn={"id": root_turn, "status": "completed", "items": []})
        case _:
            raise AssertionError(request["method"])

for kind, payload in trailing:
    record(child, kind, **payload)
