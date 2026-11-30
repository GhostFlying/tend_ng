"""Verify the Issue detail top navigation against a real Server and Chromium."""

import argparse
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile

from chat import server
from issue_chat import WEB

ISSUE_A = "navigation-a"
ISSUE_B = "navigation-b"
ISSUE_A_TITLE = "核对示例仓库的安装步骤与首次运行命令"
ISSUE_B_TITLE = "准备发布说明与验证记录"
ANCHOR = "navigation-note"
LONG_TITLE = (
    "调查 Krypton CQ 的 RTF filters 及其测试覆盖影响，核对筛选边界、转义规则、"
    "嵌套分组、异常输入、回归样例与性能表现，并整理所有受影响的测试、后续维护建议"
    "和验证结论，同时记录复现命令、样本来源、跨平台差异、已知限制与后续升级注意事项"
)


def seed(root):
    with sqlite3.connect(root / "server.sqlite") as db:
        db.execute("PRAGMA foreign_keys = ON")
        db.executemany(
            "INSERT INTO chat_messages (seq, id, chat_id, text, operation_id) "
            "VALUES (?, ?, 'main', '核对示例仓库说明。', ?)",
            [
                (1, "navigation-source-a", "navigation-source-a"),
                (2, "navigation-source-b", "navigation-source-b"),
            ],
        )
        db.executemany(
            "INSERT INTO issues "
            "(id, source_seq, title, objective, state, parent_issue_id, board_stage) "
            "VALUES (?, ?, ?, ?, 'open', ?, 'todo')",
            [
                (ISSUE_A, 1, ISSUE_A_TITLE, "核对安装与首次运行步骤。", None),
                (
                    ISSUE_B,
                    2,
                    ISSUE_B_TITLE,
                    "准备发布说明并保留验证记录。",
                    ISSUE_A,
                ),
            ],
        )
        db.executemany(
            "INSERT INTO tasks "
            "(id, issue_id, category, status, repo_ids, required_capabilities) "
            "VALUES (?, ?, ?, ?, '[]', '[]')",
            [
                ("navigation-task-a", ISSUE_A, "issue-router", "completed"),
                ("navigation-task-b", ISSUE_B, "implementation", "waiting"),
            ],
        )
        db.executemany(
            "INSERT INTO router_inputs (seq, chat_id, message_seq, outcome) "
            "VALUES (?, 'main', ?, 'completed')",
            [(1, 1), (2, 2)],
        )
        db.executemany(
            "INSERT INTO router_attempts (seq, number, id, thread_id) "
            "VALUES (?, 1, ?, ?)",
            [
                (1, "navigation-attempt-a", "navigation-thread-a"),
                (2, "navigation-attempt-b", "navigation-thread-b"),
            ],
        )
        db.executemany(
            "INSERT INTO router_dispatches "
            "(operation_id, issue_id, task_id, attempt_id, call_id, request) "
            "VALUES (?, ?, ?, ?, 'navigation-call', '{}')",
            [
                (
                    "navigation-dispatch-a",
                    ISSUE_A,
                    "navigation-task-a",
                    "navigation-attempt-a",
                ),
                (
                    "navigation-dispatch-b",
                    ISSUE_B,
                    "navigation-task-b",
                    "navigation-attempt-b",
                ),
            ],
        )
        db.execute(
            "INSERT INTO issue_messages (id, issue_id, kind, author, text) "
            "VALUES (?, ?, 'agent', 'Owner', '深链应保留并定位到这条消息。')",
            (ANCHOR, ISSUE_A),
        )
        return {
            issue_id: number
            for issue_id, number in db.execute(
                "SELECT issue_id, number FROM issue_short_numbers"
            )
        }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for executable in ("server", "cli"):
        parser.add_argument(executable, type=lambda value: Path(value).resolve())
    parser.add_argument("--web", action="store_true")
    parser.add_argument("--screenshots", type=Path)
    args = parser.parse_args()
    if not args.web:
        parser.error("--web is required")

    token = "issue-navigation-fixture"
    with tempfile.TemporaryDirectory(prefix="tend-issue-navigation-") as directory:
        root = Path(directory)
        env = {
            **os.environ,
            "CODEX_HOME": str(root / "fixture-codex"),
            "TEND_TOKEN": token,
        }
        with server(args.server, root, env, web_dir=WEB / "dist") as address:
            numbers = seed(root)
            env["TEND_URL"] = f"http://{address}"

            def cli(*words):
                result = subprocess.run(
                    [args.cli, *words],
                    env=env,
                    text=True,
                    capture_output=True,
                    timeout=10,
                )
                assert result.returncode == 0, result.stderr
                return json.loads(result.stdout)

            assert cli("issue", "read", f"#{numbers[ISSUE_A]}")["title"] == ISSUE_A_TITLE
            assert cli("issue", "read", f"#{numbers[ISSUE_B]}")["title"] == ISSUE_B_TITLE

            browser_env = {
                **env,
                "NAV_ISSUE_A": ISSUE_A,
                "NAV_ISSUE_A_NUMBER": str(numbers[ISSUE_A]),
                "NAV_ISSUE_A_TITLE": ISSUE_A_TITLE,
                "NAV_ISSUE_B": ISSUE_B,
                "NAV_ISSUE_B_NUMBER": str(numbers[ISSUE_B]),
                "NAV_ISSUE_B_TITLE": ISSUE_B_TITLE,
                "NAV_LONG_TITLE": LONG_TITLE,
                "NAV_ANCHOR": ANCHOR,
                "NAV_CLI": str(args.cli),
            }
            if args.screenshots:
                args.screenshots.mkdir(parents=True, exist_ok=True)
                browser_env["TEND_SCREENSHOTS"] = str(args.screenshots.resolve())
            subprocess.run(
                ["node", WEB / "tests/issue-navigation.mjs"],
                check=True,
                timeout=90,
                env=browser_env,
            )

            assert cli("issue", "read", f"#{numbers[ISSUE_B]}")["title"] == ISSUE_B_TITLE
            changes = cli("issue", "title-history", f"#{numbers[ISSUE_B]}")["changes"]
            assert changes[0]["new_title"] == ISSUE_B_TITLE
            assert any(change["new_title"] == LONG_TITLE for change in changes)

    print("PASS Issue navigation title, number, long labels, switch, rename, and links")


if __name__ == "__main__":
    main()
