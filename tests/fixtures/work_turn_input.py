"""Decode work turns from current and legacy Runners for shared fixtures."""

import json


def assignment(items):
    return json.loads(next(item["text"] for item in items if item["text"].startswith("{")))


def context_text(items):
    return next((item["text"] for item in items
                 if item["text"].startswith("Read these durable coordination records")), "")


def context(items):
    text = context_text(items)
    if not text:
        return {}
    records = json.loads(text.split("\n", 1)[1])
    if "current_inputs" in records:
        records["child_inputs"] = records.pop("current_inputs")
    return records
