"""Decode work turns from current and legacy Runners for shared fixtures."""

import json
import os
from pathlib import Path


def assignment(items, thread=None):
    payload = json.loads(next(item["text"] for item in items if item["text"].startswith("{")))
    if thread is None:
        return payload
    # A scripted App Server can consult the same native thread's first assignment.
    history = Path(os.environ["CODEX_HOME"]) / f"fixture-work-{thread}.json"
    if payload.get("resumed"):
        assert "work" not in payload and "review_history" not in payload and "handoff" not in payload
        return {**payload, "work": json.loads(history.read_text())}
    history.write_text(json.dumps(payload["work"]))
    return payload


def context_text(items):
    return next((item["text"] for item in items
                 if item["text"].startswith("Read these durable coordination records")), "")


def context(items):
    text = context_text(items)
    if not text:
        return {}
    records = json.loads(text.rsplit("\n", 1)[1])
    if "current_inputs" in records:
        records["child_inputs"] = records.pop("current_inputs")
    return records
