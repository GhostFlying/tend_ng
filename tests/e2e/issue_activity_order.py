"""Serve a private copy exported by redacted_activity_order_302 for each viewport."""
import argparse
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from chat import server
from issue_chat import WEB


def exercise(binary, fixture, screenshots):
    for width in (1280, 390):
        with tempfile.TemporaryDirectory(prefix="activity-302-") as directory:
            root = Path(directory)
            shutil.copyfile(fixture, root / "server.sqlite")
            home = root / "codex"
            home.mkdir()
            env = {**os.environ, "CODEX_HOME": str(home), "TEND_TOKEN": "isolated-activity"}
            with server(binary, root, env, web_dir=WEB / "dist", codebase_cli="/bin/false",
                        github_cli="/bin/false") as address:
                subprocess.run(["node", WEB / "tests/issue-activity-order.mjs"], env={
                    **env, "TEND_URL": f"http://{address}", "TEND_WIDTH": str(width),
                    "TEND_SCREENSHOTS": str(screenshots)}, check=True, timeout=75)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("server", type=Path)
    parser.add_argument("fixture", type=Path)
    parser.add_argument("screenshots", type=Path)
    args = parser.parse_args()
    exercise(args.server.resolve(), args.fixture.resolve(), args.screenshots.resolve())
