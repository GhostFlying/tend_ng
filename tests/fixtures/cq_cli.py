#!/usr/bin/env python3
"""Only the read-only commands used by the scoped build observer."""
import json
import os
from pathlib import Path
import sys
import time

assert "TEND_TOKEN" not in os.environ
root = Path(os.environ["TEND_CQ_FIXTURE"])
args = sys.argv[1:]
stage = (root / "cq-stage").read_text()
with (root / "cq-reads").open("a") as log:
    print(json.dumps(args), file=log)
if args[:2] == ["job", "build-changes"]:
    build = args[3]
    assert args == ["job", "build-changes", "--build-id", build, "--json"] and build in {"71", "72", "73"}
    done = (build, stage) in {("71", "finished"), ("72", "next-finished"), ("73", "hold")}
    status = ("FAILURE" if build == "71" else "SUCCESS") if done else "UNKNOWN"
    output = {"build": {"id": int(build), "phase": "FINISHED" if done else "RUNNING", "status": status,
                        "workflow_run_ids": [int(build) + 10, int(build) + 20]},
              "changes": [{"external_id": "82", "web_url": "https://code.byted.org/example/guide/merge_requests/82"}]}
elif args[:2] == ["job", "workflow-runs"]:
    build = args[3]
    assert args == ["job", "workflow-runs", "--build-id", build, "--repo-name", "example/guide", "--json"]
    output = [{"id": int(build) + offset, "workflow_name": name, "num": int(build)}
              for offset, name in ((10, "build"), (20, "test"))]
else:
    name, build = args[5], args[7]
    assert args == ["job", "workflow-run-detail", "--repo-name", "example/guide", "--workflow", name,
                    "--run-number", build, "--failed-node", "--failed-node-status", "Fail", "--json"]
    failed = []
    if stage == "hold" and name == "build":
        (root / "cq-in-flight").touch()
        while not (root / "cq-continue").exists():
            time.sleep(0.05)
        (root / "cq-held-read-returned").touch()
    if stage == "hold" and name == "test":
        (root / "cq-last-read").touch()
    if name == "build" and stage not in {"initial", "next-finished"}:
        failed.append(("lint", 101))
    if name == "test" and stage in {"later", "retry", "finished"} and build == "71":
        failed.append(("unit", 102))
    if name == "build" and stage in {"retry", "finished"} and build == "71":
        failed.append(("lint", 103))
    output = {"workflow_run_detail": {"id": int(build) + (10 if name == "build" else 20),
              "num": int(build), "workflow": {"name": name}, "status": "Fail" if failed else "Building",
              "tags": [{"tag": "cq_build_id", "value": build}, {"tag": "commit", "value": ("a" if build == "71" else "b") * 40}]},
              "failed_nodes": [{"node_name": label, "node_run_id": attempt, "status": "Fail"}
                               for label, attempt in failed] or None}
print(json.dumps(output))
