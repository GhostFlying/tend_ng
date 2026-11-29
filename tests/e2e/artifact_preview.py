"""Verify authenticated image thumbnails and in-page preview across Chat and Issue."""

import argparse
from contextlib import closing
import hashlib
import http.client
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile

from chat import server


ROOT = Path(__file__).resolve().parents[2]
WEB = ROOT / "web"
DESIGN = (
    ROOT
    / "docs"
    / "plans"
    / "designs"
    / "artifact-image-preview"
    / "chat-png-preview-design.png"
)
DESIGN_SHA256 = "a78efa80336a144570a7c0be50eb65bbec7b7d3f06c58da655eb1a628907897d"
IMAGE_NAME = "chat-png-preview-design.png"
DETAIL_IMAGE_NAME = "chat-png-preview-detail.png"
SMALL_IMAGE = ROOT / "docs" / "plans" / "images" / "chat-390.png"
SMALL_IMAGE_NAME = "chat-390.png"
ACCEPTANCE_IMAGE = (
    ROOT
    / "docs"
    / "plans"
    / "designs"
    / "artifact-image-preview"
    / "artifact-preview-lightbox-390.png"
)
ACCEPTANCE_IMAGE_NAME = "artifact-preview-lightbox-390.png"
WORK_IMAGE_NAME = "chat-png-preview-work.png"
NOTES_NAME = "verification.txt"
CORRUPT_NAME = "corrupt.png"
HISTORY_IMAGES = 30
CORRUPT_PNG = b"\x89PNG\r\n\x1a\n"
NATIVE_REPORT = """原生报告已交回。

[正式报告图](/api/v1/artifacts/design-copy)
"""
WORK_NOTES = b"[another report image](/api/v1/artifacts/design-png)\n"
REPORT_TEXT = f"""已找回并交付 #183 的同一份 Chat PNG 缩略图设计原稿，并附 390px 实际页面与验收渲染截图。

![设计原稿](/api/v1/artifacts/design-png)

[清晰版原图](/api/v1/artifacts/design-copy)

![外部图片](https://example.test/remote.png)

[未登记文件](/api/v1/artifacts/unknown-image)

[带查询参数](/api/v1/artifacts/design-png?download=1)

[点段地址](/api/v1/artifacts/./design-png)
"""


def seed(root: Path, address: str) -> None:
    design = DESIGN.read_bytes()
    assert hashlib.sha256(design).hexdigest() == DESIGN_SHA256
    small = SMALL_IMAGE.read_bytes()
    acceptance = ACCEPTANCE_IMAGE.read_bytes()
    notes = "图片附件保持下载，普通文本不进入图片预览。\n".encode()
    report_text = (
        REPORT_TEXT
        + f"""

[规范绝对原图](http://{address}/api/v1/artifacts/design-copy)

[![外层链接设计图](/api/v1/artifacts/design-png)](http://{address}/issues/design-issue)

[大写相对路径](/API/v1/ARTIFACTS/design-png)

[大写绝对路径](http://{address}/API/v1/ARTIFACTS/design-png)
"""
    )
    files = {
        "design-png": (IMAGE_NAME, design),
        "design-copy": (DETAIL_IMAGE_NAME, design),
        "small-image": (SMALL_IMAGE_NAME, small),
        "acceptance-image": (ACCEPTANCE_IMAGE_NAME, acceptance),
        "work-image": (WORK_IMAGE_NAME, design),
        "design-notes": (NOTES_NAME, notes),
        "corrupt-image": (CORRUPT_NAME, CORRUPT_PNG),
        "work-notes": ("work-notes.md", WORK_NOTES),
    }
    with sqlite3.connect(root / "server.sqlite") as db:
        db.execute("PRAGMA foreign_keys = ON")
        db.execute(
            "INSERT INTO chat_messages (seq, id, chat_id, text, operation_id) "
            "VALUES (1, 'design-source', 'main', ?, 'design-source-op')",
            ("请把 Chat PNG 缩略图设计稿交回主对话供评审。",),
        )
        db.execute(
            "INSERT INTO issues (id, source_seq, title, objective, state) "
            "VALUES ('design-issue', 1, 'Chat PNG 缩略图预览', "
            "'交付设计原稿并验证图片预览。', 'closed')"
        )
        db.execute(
            "INSERT INTO tasks (id, issue_id, category, status, repo_ids, "
            "required_capabilities) VALUES ('design-task', 'design-issue', "
            "'implementation', 'completed', '[]', '[]')"
        )
        db.execute(
            "INSERT INTO runners (id, host_id, profile, last_seen) "
            "VALUES ('fixture-runner', 'fixture-host', '{}', 0)"
        )
        db.execute(
            "INSERT INTO runner_operations (id, runner_id, operation) "
            "VALUES ('design-report-op', 'fixture-runner', ?)",
            (
                json.dumps(
                    {
                        "run_id": "run-1",
                        "action": {
                            "kind": "report_result",
                            "summary": NATIVE_REPORT,
                        },
                    }
                ),
            ),
        )
        db.execute(
            "INSERT INTO runner_assignments "
            "(id, task_id, runner_id, contract, state, expires_at) VALUES "
            "('design-assignment', 'design-task', 'fixture-runner', "
            "'{\"placement\":{\"agent\":{\"id\":\"Willow\"}}}', 'accepted', 0)"
        )
        db.execute(
            "INSERT INTO task_runs (id, assignment_id, task_id, observation) "
            "VALUES ('run-1', 'design-assignment', 'design-task', '{}')"
        )
        for artifact, (_, contents) in files.items():
            db.execute(
                "INSERT INTO runner_operations (id, runner_id, operation) "
                "VALUES (?, 'fixture-runner', '{}')",
                (artifact,),
            )
            db.execute(
                "INSERT INTO artifacts (id, issue_id, task_id, runner_id, name, "
                "bytes, published, available) VALUES "
                "(?, 'design-issue', 'design-task', 'fixture-runner', ?, ?, 1, 1)",
                (artifact, files[artifact][0], len(contents)),
            )
            (root / "server.artifacts" / artifact).write_bytes(contents)

        for index in range(HISTORY_IMAGES):
            artifact = f"history-image-{index:02d}"
            message = f"history-message-{index:02d}"
            db.execute(
                "INSERT INTO chat_messages (seq, id, chat_id, text) VALUES (?, ?, 'main', ?)",
                (index + 2, message, f"历史图片 {index:02d}"),
            )
            db.execute(
                "INSERT INTO runner_operations (id, runner_id, operation) "
                "VALUES (?, 'fixture-runner', '{}')",
                (artifact,),
            )
            db.execute(
                "INSERT INTO artifacts (id, issue_id, task_id, runner_id, name, "
                "bytes, published, available) VALUES "
                "(?, 'design-issue', 'design-task', 'fixture-runner', ?, ?, 1, 1)",
                (artifact, f"history-{index:02d}.png", len(small)),
            )
            db.execute(
                "INSERT INTO chat_artifacts VALUES (?, ?)",
                (message, artifact),
            )
            (root / "server.artifacts" / artifact).write_bytes(small)

        db.execute(
            "INSERT INTO issue_reports VALUES ('design-report-op', 'design-issue', "
            "'交回 Chat PNG 设计原稿')"
        )
        db.execute(
            "INSERT INTO chat_messages (seq, id, chat_id, text) "
            "VALUES (?, 'corrupt-message', 'main', '损坏图片测试')",
            (HISTORY_IMAGES + 2,),
        )
        db.execute(
            "INSERT INTO chat_artifacts VALUES ('corrupt-message', 'corrupt-image')"
        )
        db.execute(
            "INSERT INTO chat_messages (seq, id, chat_id, reply_to, text) "
            "VALUES (?, 'design-report', 'main', 'design-source', ?)",
            (HISTORY_IMAGES + 3, report_text),
        )
        db.execute(
            "INSERT INTO router_inputs (chat_id, message_seq, report_id, outcome) "
            "VALUES ('main', 1, 'design-report-op', 'completed')"
        )
        for artifact in (
            "design-png",
            "design-copy",
            "small-image",
            "acceptance-image",
            "design-notes",
        ):
            db.execute(
                "INSERT INTO report_artifacts VALUES ('design-report-op', ?)",
                (artifact,),
            )
            db.execute(
                "INSERT INTO chat_artifacts VALUES ('design-report', ?)",
                (artifact,),
            )
        db.execute(
            "INSERT INTO issue_messages (id, issue_id, kind, author, text) "
            "VALUES ('design-note', 'design-issue', 'agent', 'Willow', "
            "'原稿已附在报告中，过程图保留在其他工作交付。')"
        )
        db.execute(
            "INSERT INTO issue_messages "
            "(id, issue_id, kind, author, text, run_id) "
            "VALUES ('native-report', 'design-issue', 'agent', 'Willow', "
            "'原始报告正文', 'run-1')"
        )
        db.execute(
            "INSERT INTO issue_native_replies "
            "(run_id, message_id, user_message_ids, result_id) "
            "VALUES ('run-1', 'native-report', '[]', 'design-report-op')"
        )

        db.execute(
            "INSERT INTO discussions (chat_id, operation_id, creation, title, archived) "
            "VALUES ('discussion-image', 'discussion-image-op', '{}', "
            "'图片预览讨论', 0)"
        )
        db.execute(
            "INSERT INTO chat_messages (seq, id, chat_id, text) "
            "VALUES (?, 'discussion-artifact', 'discussion-image', ?)",
            (
                HISTORY_IMAGES + 4,
                "讨论里的设计稿：\n\n![设计稿](/api/v1/artifacts/design-png)",
            ),
        )
        db.execute(
            "INSERT INTO chat_artifacts VALUES ('discussion-artifact', 'design-png')"
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=lambda value: Path(value).resolve())
    parser.add_argument("--web", type=lambda value: Path(value).resolve(), default=WEB / "dist")
    args = parser.parse_args()
    token = "tend-artifact-preview-fixture"
    with tempfile.TemporaryDirectory(prefix="tend-artifact-preview-") as directory:
        root = Path(directory)
        env = {
            **os.environ,
            "CODEX_HOME": str(root / "fixture-codex"),
            "TEND_TOKEN": token,
        }
        with server(args.server, root, env, web_dir=args.web) as address:
            seed(root, address)
            with closing(http.client.HTTPConnection(address, timeout=5)) as connection:
                connection.request(
                    "GET",
                    "/api/v1/issues/design-issue/messages",
                    headers={"Authorization": f"Bearer {token}"},
                )
                response = connection.getresponse()
                assert response.status == 200
                messages = json.loads(response.read())["messages"]
            native = next(
                message for message in messages if message["id"] == "native-report"
            )
            assert native["native_reply"]["primary"] == "report"
            assert native["native_reply"]["source_id"] == "design-report-op"
            assert [artifact["id"] for artifact in native["artifacts"]] == [
                "design-png",
                "design-copy",
                "small-image",
                "acceptance-image",
                "design-notes",
            ]
            note = next(
                message for message in messages if message["id"] == "design-note"
            )
            assert not note.get("artifacts")
            subprocess.run(
                ["node", WEB / "tests/artifact-preview.mjs"],
                check=True,
                timeout=90,
                env={
                    **env,
                    "TEND_URL": f"http://{address}",
                    "TEND_DESIGN_IMAGE": str(DESIGN),
                    "TEND_SMALL_IMAGE": str(SMALL_IMAGE),
                    "TEND_NOTES": str(root / "server.artifacts" / "design-notes"),
                    "TEND_CORRUPT_IMAGE": str(
                        root / "server.artifacts" / "corrupt-image"
                    ),
                },
            )
    print("PASS Chat, Issue and Discussion image thumbnails, lightbox, downloads and safety")


if __name__ == "__main__":
    main()
