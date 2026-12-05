"""Render the redacted #320 timeline and exercise its real history cursors."""

import argparse
import json
from pathlib import Path
import subprocess

from issue_review_receipts import WEB
from issue_timeline_http import fixture_server, revision_sync


def exercise(binary, fixture, screenshots):
    with fixture_server(binary, fixture, WEB / "dist") as (url, env):
        subprocess.run(
            ["node", WEB / "tests/issue-timeline-folding.mjs"],
            check=True,
            env={
                **env,
                "TEND_URL": url,
                "TEND_SCREENSHOTS": str(screenshots),
                "TEND_TIMELINE_REVISION_SYNC": json.dumps(revision_sync()),
            },
            timeout=120,
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("server", type=Path)
    parser.add_argument("fixture", type=Path)
    parser.add_argument("screenshots", type=Path)
    args = parser.parse_args()
    exercise(args.server.resolve(), args.fixture, args.screenshots)
