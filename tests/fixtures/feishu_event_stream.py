"""Shared fake long-connection contract for isolated lark-cli executables."""
import json
import os
import select
import signal
import subprocess
import sys


def consume(root, args, profile):
    assert len(args) == 5 and args[:2] == ["event", "consume"] and args[3:] == ["--as", "bot"]
    assert "TEND_TOKEN" not in os.environ and os.environ.get("TZ") == "UTC"
    key = args[2]
    assert key in {"im.message.receive_v1", "im.chat.member.user.added_v1",
                   "im.chat.member.user.deleted_v1", "application.bot.menu_v6", "card.action.trigger"}
    offline = (root / "lark-offline", root / f"lark-event-offline-{key}")
    if any(flag.exists() for flag in offline):
        sys.exit("fixture stream offline")
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    with (root / "lark-event-consumers").open("a") as log:
        print(json.dumps([key, profile, os.getpid()]), file=log)
    print(f"[event] ready event_key={key}", file=sys.stderr, flush=True)
    print("[source] feishu-websocket: connected", file=sys.stderr, flush=True)
    if key == "card.action.trigger" and (root / "quick-card-once").exists():
        marker = root / "quick-card-sent"
        if not marker.exists():
            marker.touch()
            # Put the valid event past the first read buffer, and never
            # replay it when the fixture consumer is relaunched.
            print(json.dumps({"operator_id":"ou_ignored","padding":"x" * 17000}), flush=True)
            print(json.dumps({"operator_id":"ou_owner","event_id":"local-card-before-exit",
                              "action_value":{"tend_action":"new_issue_group"}}), flush=True)
            sys.exit(0)
    if key == "application.bot.menu_v6" and (root / "consumer-shutdown-helper").exists():
        subprocess.Popen([sys.executable, "-c", """
import os, signal, sys
from pathlib import Path
signal.signal(signal.SIGTERM, signal.SIG_IGN)
Path(sys.argv[1]).write_text(f"{os.getpid()} {os.getpgrp()}")
while True:
    signal.pause()
""", str(root / "consumer-helper-pid")])
    events = root / f"lark-events-{key}.ndjson"
    diagnostics = root / f"lark-diagnostics-{key}"
    offset = 0
    diagnostic_offset = 0
    while True:
        if select.select([sys.stdin], [], [], 0.03)[0] and not os.read(sys.stdin.fileno(), 4096):
            sys.exit(0)
        if any(flag.exists() for flag in offline):
            sys.exit("fixture stream disconnected")
        if diagnostics.exists():
            with diagnostics.open("rb") as source:
                source.seek(diagnostic_offset)
                while line := source.readline():
                    if not line.endswith(b"\n"):
                        break
                    sys.stderr.buffer.write(line)
                    sys.stderr.buffer.flush()
                    diagnostic_offset = source.tell()
        if events.exists():
            with events.open("rb") as source:
                source.seek(offset)
                while line := source.readline():
                    if not line.endswith(b"\n"):
                        break
                    sys.stdout.buffer.write(line)
                    sys.stdout.buffer.flush()
                    offset = source.tell()


def publish(root, key, event):
    with (root / f"lark-events-{key}.ndjson").open("ab") as events:
        events.write(json.dumps(event).encode() + b"\n")


def publish_status(root, key, line):
    with (root / f"lark-diagnostics-{key}").open("ab") as diagnostics:
        diagnostics.write(line.encode() + b"\n")
