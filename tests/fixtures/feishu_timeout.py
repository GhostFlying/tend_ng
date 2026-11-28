"""Expose a timeout wrapper's pre-CLI start window in the local rule race."""
import json
import os
from pathlib import Path
import sys
import time

root = Path(__file__).parent
args = sys.argv[4:]
if args[:3] == ["api", "GET", "/open-apis/im/v1/messages"]:
    query = json.loads(args[args.index("--params") + 1])
    if query.get("container_id") == "oc_race_read" and query.get("page_size") == "12":
        hold = root / "hold-race-timeout"
        assert hold.exists()
        (root / "entered-race-timeout").touch()
        deadline = time.monotonic() + 10
        while hold.exists():
            assert time.monotonic() < deadline
            time.sleep(0.01)

# Remove the fixture directory so it cannot invoke itself.
env = {**os.environ, "PATH": os.environ["PATH"].split(os.pathsep, 1)[1]}
os.execvpe("timeout", sys.argv, env)
