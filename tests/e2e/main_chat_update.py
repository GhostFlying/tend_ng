"""Exercise a user-controlled Web update on a real loopback Tend Server."""
import argparse
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from main_chat_web import TOKEN, WEB, instance


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=lambda value: Path(value).resolve())
    parser.add_argument("--next-dist", type=lambda value: Path(value).resolve(), required=True)
    parser.add_argument("--legacy-dist", type=lambda value: Path(value).resolve())
    parser.add_argument("--node", default="node")
    parser.add_argument("--screenshots", type=lambda value: Path(value).resolve())
    args = parser.parse_args()
    cases = [(1440, WEB / "dist", "update"), (390, WEB / "dist", "update"),
             (1440, WEB / "dist", "retry"), (1440, WEB / "dist", "edited-retry")]
    if args.legacy_dist:
        cases.append((390, args.legacy_dist, "legacy"))
    for width, source, case in cases:
        with tempfile.TemporaryDirectory(prefix="tend-main-chat-update-") as tmp:
            root = Path(tmp)
            live = root / "live"
            shutil.copytree(source, live)
            with instance(args.server, live, root / "server") as address:
                env = {**os.environ, "TEND_URL": f"http://{address}", "TEND_TOKEN": TOKEN,
                       "TEND_LIVE_DIST": str(live), "TEND_NEXT_DIST": str(args.next_dist)}
                if args.screenshots:
                    env["TEND_SCREENSHOTS"] = str(args.screenshots)
                if args.legacy_dist:
                    env["TEND_LEGACY_DIST"] = str(args.legacy_dist)
                subprocess.run([args.node, WEB / "tests/main-chat-update.mjs", str(width), case],
                               env=env, check=True, timeout=100)


if __name__ == "__main__":
    main()
