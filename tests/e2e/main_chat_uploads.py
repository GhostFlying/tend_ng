"""Run the main Chat attachment browser regression on a local Tend Server."""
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
    parser.add_argument("--node", default="node")
    parser.add_argument("--previous-dist", type=Path, help="Optional previous Web build for the same-URL upgrade check")
    parser.add_argument("--screenshots", type=lambda value: Path(value).resolve())
    args = parser.parse_args()
    candidate = WEB / "dist"
    # Give each viewport its own timeline, Router fixture and previous build.
    for width in (1440, 390):
        with tempfile.TemporaryDirectory(prefix="tend-main-chat-uploads-") as tmp:
            root = Path(tmp)
            live = root / "live"
            shutil.copytree(args.previous_dist or candidate, live)
            with instance(args.server, live, root / "server") as address:
                env = {**os.environ, "TEND_URL": f"http://{address}", "TEND_TOKEN": TOKEN}
                if args.previous_dist:
                    env.update(TEND_LIVE_DIST=str(live), TEND_CANDIDATE_DIST=str(candidate))
                if args.screenshots:
                    env["TEND_SCREENSHOTS"] = str(args.screenshots)
                subprocess.run([args.node, WEB / "tests/main-chat-uploads.mjs", str(width)],
                               env=env, check=True, timeout=100)


if __name__ == "__main__":
    main()
